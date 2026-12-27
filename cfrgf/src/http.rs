//! Bounded, paced transport with durable rate windows and uncertain-write holds.
use crate::endpoint::{env_name, Endpoint};
use crate::{api::token, failure, Result};
use cidf::{
    http::{Method, Redirects, Roots, Settings},
    TransportKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub enum Auth {
    Token,
    PrivateToken,
    Bearer,
}

/// Constructed only by adapters, never accepted as arbitrary CLI input.
#[derive(Clone)]
pub struct Request {
    pub endpoint: Endpoint,
    pub auth: Auth,
    pub method: &'static str,
    pub path: String,
    pub body: Option<Value>,
    pub scope: String,
    pub creation: bool,
}
pub struct Response {
    pub status: u16,
    pub body: Value,
}
pub trait Transport {
    fn send(&mut self, request: Request) -> Result<Response>;
    /// Drop the recorded uncertain-write intent for `scope`. Call only after
    /// the provider state was read back and the outcome is known.
    fn resolve(&mut self, _scope: &str) -> Result<()> {
        Ok(())
    }
    /// Record a request that must never be repeated, or the pacing owed after it, in the durable state. Called right before
    /// the request is sent, so a crash after it cannot repeat it. `github-transfer` sets the request and the next-transfer
    /// time (`value` plus the three minutes the pacing policy asks); `github-transfer-clear` forgets the request.
    fn note(&mut self, _kind: &str, _key: &str, _value: &str) -> Result<()> {
        Ok(())
    }
    /// What `note` recorded: `bitbucket-transfer` (old uuid to the new one), `bitbucket-transfer-by-new` (the old uuid of a new
    /// one), `github-transfer` (a requested transfer's time).
    fn recorded(&self, _kind: &str, _key: &str) -> Option<String> {
        None
    }
    /// A credential by its environment name (the credentials directory first, the process environment as the fallback).
    fn credential(&self, _env: &str, _path: &str) -> Option<String> {
        None
    }
}

/// Minimum spacing between two GitHub repository transfers (the pacing policy: at least three minutes).
pub const GITHUB_TRANSFER_SPACING: u64 = 180;
const _: () = assert!(GITHUB_TRANSFER_SPACING >= 180);

/// Minimum spacing, in seconds, between requests. Reads never shorten the
/// spacing owed after a write or a creation.
#[derive(Clone, Copy, Debug)]
pub struct Pacing {
    pub read: u64,
    pub write: u64,
    pub creation: u64,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            read: 2,
            write: 12,
            creation: 60,
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// Ownership is derived, never stored (design 3.7). An older state file may still carry the
    /// retired key: it is read, dropped, and never written back.
    #[serde(default, skip_serializing, rename = "owned")]
    #[allow(dead_code)]
    retired_owned: serde::de::IgnoredAny,
    pub windows: BTreeMap<String, Window>,
    pub pending: BTreeMap<String, String>,
    pub next_request: u64,
    #[serde(default)]
    pub next_mutation: u64,
    pub next_creation: u64,
    /// Earliest time of the next GitHub repository transfer (the pacing policy: at least three minutes apart). Kept here, not
    /// slept on: a transfer that is not yet due is reported `transfer-blocked: paced`.
    #[serde(default)]
    pub next_github_transfer: u64,
    /// GitHub repository id to the time its transfer was requested and not yet seen at the new owner: never requested twice.
    #[serde(default)]
    pub github_transfers: BTreeMap<String, u64>,
    /// Bitbucket old repository uuid to the uuid of the repository created for its move. The description marker of the new
    /// repository can be rewritten by `settings`; this record cannot.
    #[serde(default)]
    pub bitbucket_transfers: BTreeMap<String, String>,
    /// Old uuids whose Bitbucket move is complete (the old repository is deleted).
    #[serde(default)]
    pub bitbucket_transfers_done: std::collections::BTreeSet<String>,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct Window {
    pub observed_at: u64,
    pub status: u16,
    /// None means operator intervention, not permission to retry.
    pub retry_at: Option<u64>,
}

impl State {
    fn deadline(&self, write: bool, creation: bool) -> u64 {
        self.next_request
            .max(if write { self.next_mutation } else { 0 })
            .max(if creation { self.next_creation } else { 0 })
    }
}

/// What one service is owed before its next request. Kept for the run only: the state file holds the latest of all of them.
#[derive(Clone, Copy, Default)]
struct Clock {
    next_request: u64,
    next_mutation: u64,
    next_creation: u64,
}

impl Clock {
    fn deadline(&self, write: bool, creation: bool) -> u64 {
        self.next_request
            .max(if write { self.next_mutation } else { 0 })
            .max(if creation { self.next_creation } else { 0 })
    }
}

/// GitHub waits for every earlier request of the run, whichever service it went to (the pacing policy).
const GITHUB_ORIGIN: &str = "https://api.github.com";

/// Resolves a token by the endpoint's `token_env` name and the request path (a GitHub App token is per owner).
pub type SecretFn = Box<dyn Fn(&str, &str) -> Result<String>>;

pub struct Http {
    state_path: PathBuf,
    lock_path: PathBuf,
    pub state: State,
    count: u32,
    apply: bool,
    pacing: Pacing,
    /// The spacing of one service (by origin) where it is not `pacing`.
    spacings: BTreeMap<String, Pacing>,
    /// One clock per service (by origin): one service does not wait for another.
    clocks: BTreeMap<String, Clock>,
    /// Where a token comes from when it is not in the process environment (a credentials directory).
    secrets: Option<SecretFn>,
    /// Consecutive permission refusals (HTTP 403 without a rate limit) per scope; any answer below 400 resets it.
    refusals: std::collections::BTreeMap<String, u32>,
    /// The transport and the pause function. `None`: a cidf client with [`settings`] per request; tests swap both.
    http: Option<Arc<dyn cidf::http::Http>>,
    sleep: fn(u64),
}

/// Marks a 403 that refuses one request (a permission the credential does not hold, e.g. a GitHub App with
/// `Administration: read` asked to change a setting). It is not a stop: the caller fails that one row.
pub const REFUSED_MARK: &str = "refused for this request";

/// Permission refusals in a row, on one scope and without a success in between, that still end the run: an account
/// that is flagged or suspended answers every request with 403, and the run must not go on asking.
const MAX_CONSECUTIVE_REFUSALS: u32 = 3;

/// Counts one more permission refusal on `scope`; true when it is the one that ends the run.
fn refusal_ends_the_run(
    refusals: &mut std::collections::BTreeMap<String, u32>,
    scope: &str,
) -> bool {
    let streak = refusals.entry(scope.to_string()).or_default();
    *streak += 1;
    *streak >= MAX_CONSECUTIVE_REFUSALS
}

/// Whether the response headers say the 403 is a rate limit (primary: `x-ratelimit-remaining: 0`; secondary: `retry-after`).
fn is_rate_limited(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("retry-after")
            || (key.eq_ignore_ascii_case("x-ratelimit-remaining") && value.trim() == "0")
    })
}

pub fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

impl Http {
    pub fn open(path: &Path, apply: bool) -> Result<Self> {
        let lock_path = path.with_extension("lock");
        let mut lock = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .map_err(|_| {
                failure("Native state locked; inspect owner before recovering a stale lock")
            })?;
        writeln!(lock, "{}", std::process::id())?;
        let state = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => {
                fs::remove_file(&lock_path)?;
                return Err(e.into());
            }
        };
        match state {
            Ok(state) => Ok(Self {
                state_path: path.into(),
                lock_path,
                state,
                count: 0,
                apply,
                pacing: Pacing::default(),
                spacings: Default::default(),
                clocks: Default::default(),
                secrets: None,
                refusals: Default::default(),
                http: None,
                sleep: |seconds| std::thread::sleep(Duration::from_secs(seconds)),
            }),
            Err(e) => {
                fs::remove_file(&lock_path)?;
                Err(e.into())
            }
        }
    }
    /// A credential by its environment name: the credentials directory first, the process environment as the fallback of a hand run.
    pub fn credential(&self, env: &str, path: &str) -> Option<String> {
        if let Some(resolve) = &self.secrets {
            if let Ok(value) = resolve(env, path) {
                return Some(value);
            }
        }
        std::env::var(env).ok()
    }

    /// Resolve tokens through `secrets` (by the endpoint's `token_env` name) instead of the environment.
    pub fn with_secrets(mut self, secrets: SecretFn) -> Self {
        self.secrets = Some(secrets);
        self
    }
    /// Use a tighter or looser request spacing than the conservative default.
    pub fn paced(mut self, pacing: Pacing) -> Self {
        self.pacing = pacing;
        self
    }
    /// The request spacing of one service (our own forge needs no provider spacing).
    pub fn pace(&mut self, origin: &str, pacing: Pacing) {
        self.spacings.insert(origin.to_string(), pacing);
    }
    /// The earliest time of the next request to `origin`. A service not asked yet in this run waits for what the state
    /// file owes.
    fn deadline(&self, origin: &str, write: bool, creation: bool) -> u64 {
        match self.clocks.get(origin) {
            Some(clock) if origin != GITHUB_ORIGIN => clock.deadline(write, creation),
            _ => self.state.deadline(write, creation),
        }
    }
    /// Records what a request sent at `at` leaves owed. The state file keeps the latest of all services, so another
    /// service's shorter spacing never shortens it.
    fn sent(&mut self, origin: &str, write: bool, creation: bool, at: u64) {
        let pacing = *self.spacings.get(origin).unwrap_or(&self.pacing);
        let clock = self.clocks.entry(origin.to_string()).or_default();
        clock.next_request = at + pacing.read;
        self.state.next_request = self.state.next_request.max(at + pacing.read);
        if write {
            clock.next_mutation = at + pacing.write;
            self.state.next_mutation = self.state.next_mutation.max(at + pacing.write);
        }
        if creation {
            clock.next_creation = at + pacing.creation;
            self.state.next_creation = self.state.next_creation.max(at + pacing.creation);
        }
    }
    /// Change the request spacing in the middle of a run.
    pub fn set_pacing(&mut self, pacing: Pacing) {
        self.pacing = pacing;
    }
    pub fn save(&self) -> Result<()> {
        let parent = self
            .state_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, &self.state)?;
        file.as_file().sync_all()?;
        file.persist(&self.state_path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    }
}
impl Drop for Http {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// A read is tried at most this many times (one try plus the retries) when the failure is transient.
const READ_ATTEMPTS: u32 = 5;
/// The pause before retry `n` (0-based) doubles from 2 s and never exceeds this many seconds, jitter included.
const READ_PAUSE_CAP: u64 = 30;

/// Exponential pause before retry `retry` with up to half again of jitter, capped at `READ_PAUSE_CAP`.
fn backoff(retry: u32, jitter: u64) -> u64 {
    let base = (2u64 << retry.min(10)).min(READ_PAUSE_CAP);
    (base + jitter % (base / 2 + 1)).min(READ_PAUSE_CAP)
}

fn jitter_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0)
}

/// An exchange that gave no answer: cidf's kind of failure and the client's words. The kind decides whether a read is
/// tried again; the text (`Native transport failed: <detail>`) is for the person.
#[derive(Debug)]
struct TransportFailed {
    kind: TransportKind,
    detail: String,
}

impl std::fmt::Display for TransportFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Native transport failed: {}", self.detail)
    }
}

impl std::error::Error for TransportFailed {}

/// The reason recorded for a transport failure that may pass on the next try, or `None` when trying again cannot help: a
/// timeout, a connection that was not made, a connection that broke (reset, closed early, a body that stalled) are
/// transient. A certificate the client does not trust, an answer over the size limit and a request it cannot send are final.
fn transport_reason(kind: TransportKind) -> Option<&'static str> {
    match kind {
        TransportKind::Timeout => Some("timeout"),
        TransportKind::Connect => Some("connect"),
        TransportKind::Reset => Some("reset"),
        TransportKind::Certificate | TransportKind::Limit | TransportKind::Other => None,
    }
}

/// Why a failed read is worth another try, if it is: a 5xx, or a transport failure that can pass. Everything else
/// (4xx, a malformed answer, a refused credential, an untrusted certificate) is final.
fn transient_reason(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    if let Some(failed) = error.downcast_ref::<TransportFailed>() {
        return transport_reason(failed.kind).map(|reason| format!("transport-{reason}"));
    }
    let text = error.to_string();
    let rest = text.strip_prefix("Native API HTTP 5")?;
    Some(format!("http-5{}", &rest[..rest.len().min(2)]))
}
/// A throttled request (429) is retried at most this many times, and only when the wait the provider names is at most
/// this many seconds; a longer window stays the recorded hold it always was.
const THROTTLE_RETRIES: u32 = 2;
const THROTTLE_MAX_WAIT: u64 = 120;

/// Run `attempt`; a failure for which `transient` holds is run again after each pause of
/// `pauses` (through `sleep`), so a flaky server costs time and never the whole run.
fn retried<T>(
    pauses: &[u64],
    sleep: &mut dyn FnMut(u64),
    transient: impl Fn(&(dyn std::error::Error + 'static)) -> Option<String>,
    mut attempt: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut pauses = pauses.iter();
    let mut tries = 0u32;
    loop {
        tries += 1;
        match attempt() {
            Err(error) => match (transient(error.as_ref()), pauses.next()) {
                (Some(reason), Some(seconds)) => {
                    // Reason and counts only: never a URL, header or token.
                    eprintln!(
                        "{}",
                        serde_json::json!({"event":"native-retry","attempt":tries,"reason":reason,"after_seconds":seconds})
                    );
                    sleep(*seconds);
                }
                _ => return Err(error),
            },
            other => return other,
        }
    }
}

impl Transport for Http {
    fn send(&mut self, request: Request) -> Result<Response> {
        // A read has no side effect, so a server error is retried; a write never is (it may
        // have been committed), and no 5xx records a window. A 429 is another matter for both:
        // the provider did not take the request, so it is sent again once the wait it names is over.
        let read = request.method == "GET";
        let seed = jitter_seed();
        let pauses: Vec<u64> = (0..READ_ATTEMPTS - 1)
            .map(|n| backoff(n, seed.rotate_left(n * 7)))
            .collect();
        let sleep = self.sleep;
        let mut throttled = 0;
        loop {
            let result = if read {
                retried(
                    &pauses,
                    &mut |seconds| sleep(seconds),
                    transient_reason,
                    || self.send_once(request.clone()),
                )
            } else {
                self.send_once(request.clone())
            };
            // A throttled request (429) is retried once the provider's own wait has passed, when that is
            // short: the window is already recorded, so the retry waits for exactly the time the provider asked for.
            let Err(error) = &result else { return result };
            if throttled >= THROTTLE_RETRIES
                || !error.to_string().starts_with("Native API HTTP 429")
            {
                return result;
            }
            let wait = match (self.state.windows.get(&request.scope), now()) {
                (Some(window), Ok(at)) => window.retry_at.map(|until| until.saturating_sub(at)),
                _ => None,
            };
            match wait {
                Some(seconds) if seconds <= THROTTLE_MAX_WAIT => {
                    eprintln!(
                        "{}",
                        serde_json::json!({"event":"native-retry","status":429,"after_seconds":seconds + 1})
                    );
                    sleep(seconds + 1);
                    throttled += 1;
                }
                _ => return result,
            }
        }
    }

    fn resolve(&mut self, scope: &str) -> Result<()> {
        self.state.pending.remove(scope);
        self.save()
    }

    fn note(&mut self, kind: &str, key: &str, value: &str) -> Result<()> {
        match kind {
            "github-transfer" => {
                let at: u64 = value
                    .parse()
                    .map_err(|_| failure("Invalid transfer time"))?;
                self.state.github_transfers.insert(key.to_string(), at);
                self.state.next_github_transfer = at + GITHUB_TRANSFER_SPACING;
            }
            "github-transfer-clear" => {
                self.state.github_transfers.remove(key);
            }
            "bitbucket-transfer" => {
                self.state
                    .bitbucket_transfers
                    .insert(key.to_string(), value.to_string());
            }
            "bitbucket-transfer-done" => {
                self.state.bitbucket_transfers_done.insert(key.to_string());
            }
            _ => return Err(failure("Unknown state note")),
        }
        self.save()
    }

    fn recorded(&self, kind: &str, key: &str) -> Option<String> {
        match kind {
            "github-transfer" => self
                .state
                .github_transfers
                .get(key)
                .map(|at| at.to_string()),
            "bitbucket-transfer" => self.state.bitbucket_transfers.get(key).cloned(),
            "bitbucket-transfer-done" => self
                .state
                .bitbucket_transfers_done
                .contains(key)
                .then(|| "1".to_string()),
            "bitbucket-transfer-by-new" => self
                .state
                .bitbucket_transfers
                .iter()
                .find(|(_, new)| new.as_str() == key)
                .map(|(old, _)| old.clone()),
            _ => None,
        }
    }

    fn credential(&self, env: &str, path: &str) -> Option<String> {
        Http::credential(self, env, path)
    }
}

impl Http {
    fn send_once(&mut self, request: Request) -> Result<Response> {
        request.endpoint.validate()?;
        env_name(&request.endpoint.token_env)?;
        crate::api::reject_path_tricks(&request.path)?;
        let write = request.method != "GET";
        let method = match wire_method(request.method) {
            Some(method) if !write || self.apply => method,
            _ => return Err(failure("Native mutation requires apply mode")),
        };
        if self.count >= 10000 {
            return Err(failure("Native request budget exhausted"));
        }
        let timestamp = now()?;
        if let Some(window) = self.state.windows.get(&request.scope) {
            if (window.status != 402 || write)
                && window.retry_at.is_none_or(|until| timestamp < until)
            {
                return Err(failure(format!(
                    "Native rate/plan hold for {}; inspect recorded window",
                    request.scope
                )));
            }
        }
        if write && self.state.pending.contains_key(&request.scope) {
            return Err(failure("Uncertain prior write; read provider state and resolve the recorded intent before retrying"));
        }
        let deadline = self.deadline(&request.endpoint.origin, write, request.creation);
        if deadline.saturating_sub(timestamp) > 120 {
            return Err(failure("Pacing deadline is invalid or not yet due"));
        }
        std::thread::sleep(Duration::from_secs(deadline.saturating_sub(timestamp)));
        let timestamp = now()?;
        self.sent(&request.endpoint.origin, write, request.creation, timestamp);
        if write {
            self.state.pending.insert(
                request.scope.clone(),
                format!("{} {} at {}", request.method, request.path, timestamp),
            );
        }
        self.save()?;
        self.count += 1;
        if write {
            eprintln!(
                "{}",
                serde_json::json!({"event":"native-intent","method":request.method,"path":request.path,"scope":request.scope})
            );
        }
        let secret = match &self.secrets {
            Some(resolve) => resolve(&request.endpoint.token_env, &request.path)?,
            None => token(&request.endpoint.token_env)?,
        };
        let wire = wire_request(&request, method, &secret);
        // No redirects, ambient credentials/proxies, stderr, retries or response-body diagnostics.
        let http: Arc<dyn cidf::http::Http> = match &self.http {
            Some(http) => http.clone(),
            None => Arc::new(cidf::http::Client::with(settings())),
        };
        let answer =
            http.send(&wire)
                .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> {
                    match error {
                        cidf::Error::Transport { kind, detail } => {
                            Box::new(TransportFailed { kind, detail })
                        }
                        other => other.into(),
                    }
                })?;
        let status = answer.status;
        eprintln!(
            "{}",
            serde_json::json!({"event":"native-response","method":request.method,"path":request.path,"status":status,"scope":request.scope})
        );
        // A server error on a mutation may have occurred after it committed.
        if write && status < 500 {
            self.state.pending.remove(&request.scope);
        }
        let headers = &answer.headers;
        let rate_limited_403 = status == 403 && is_rate_limited(headers);
        if status < 400 {
            self.refusals.remove(&request.scope);
        }
        if status == 429 || status == 402 || rate_limited_403 {
            let observed_at = now()?;
            let retry_at = if status == 402 {
                None
            } else {
                retry_after(headers, observed_at)
            };
            self.state.windows.insert(
                request.scope.clone(),
                Window {
                    observed_at,
                    status,
                    retry_at,
                },
            );
        }
        self.save()?;
        if status == 403
            && !rate_limited_403
            && !refusal_ends_the_run(&mut self.refusals, &request.scope)
        {
            return Err(failure(format!(
                "Native API HTTP 403; {REFUSED_MARK}; the run goes on"
            )));
        }
        if matches!(status, 401 | 403 | 429 | 402) || status >= 500 {
            return Err(failure(format!(
                "Native API HTTP {status}; stopped without retry; window/intent recorded"
            )));
        }
        let bytes = answer.body;
        if status == 422 {
            // Static diagnostic only, never the provider's potentially secret body.
            let kind = if String::from_utf8_lossy(&bytes).contains("already been taken") {
                "duplicate-value"
            } else {
                "validation-rejected"
            };
            eprintln!(
                "{}",
                serde_json::json!({"event":"native-rejection","status":status,"kind":kind})
            );
        }
        // Never parse or echo error bodies (may contain credentials). Two things of a refusal are told to the caller, as
        // words of our own: where a redirect points (never followed here, and never logged), and that a value is taken.
        let body = if matches!(status, 301 | 302 | 307 | 308) {
            headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("location"))
                .map_or(Value::Null, |(_, to)| serde_json::json!({"location": to}))
        } else if status == 400 && String::from_utf8_lossy(&bytes).contains("already been taken") {
            serde_json::json!({"kind": "duplicate-value"})
        } else if (200..300).contains(&status) && !bytes.is_empty() {
            serde_json::from_slice(&bytes)
                .map_err(|_| failure("Malformed native API success response"))?
        } else {
            Value::Null
        };
        Ok(Response { status, body })
    }
}

/// The longest one exchange may take (the old curl `--max-time`).
const EXCHANGE: Duration = Duration::from_secs(30);
/// The largest answer read (the old curl `--max-filesize`).
const ANSWER_LIMIT: u64 = 4 * 1024 * 1024;

/// The settings of the transport's client: HTTPS only, no redirect followed, no proxy from the environment, 10 s to
/// connect, the system's certificates (`SSL_CERT_FILE` and `SSL_CERT_DIR` count).
fn settings() -> Settings {
    Settings {
        user_agent: crate::agent::user_agent(),
        timeout: EXCHANGE,
        stall: None,
        stall_sending: None,
        connect_timeout: Some(Duration::from_secs(10)),
        limit: ANSWER_LIMIT,
        redirects: Redirects::None,
        https_only: true,
        ambient_proxy: false,
        roots: Roots::System,
    }
}

/// The verbs a request may carry; anything else is refused before the window, the state or the credential is touched.
fn wire_method(method: &str) -> Option<Method> {
    Some(match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "PATCH" => Method::Patch,
        "DELETE" => Method::Delete,
        _ => return None,
    })
}

/// The request on the wire: the credential is a header of this one request; a body makes it JSON.
fn wire_request(request: &Request, method: Method, secret: &str) -> cidf::http::Request {
    let url = format!("{}{}", request.endpoint.origin, request.path);
    let wire = match &request.body {
        Some(body) => cidf::http::Request::new(method, url).json(body),
        None => cidf::http::Request::new(method, url),
    };
    let wire = match request.auth {
        Auth::Token => wire.header("Authorization", format!("token {secret}")),
        Auth::PrivateToken => wire.header("PRIVATE-TOKEN", secret),
        Auth::Bearer => wire.header("Authorization", format!("Bearer {secret}")),
    };
    wire.header("Accept", "application/json")
}

pub fn expect(response: Response, statuses: &[u16]) -> Result<Value> {
    if !statuses.contains(&response.status) {
        return Err(failure(format!(
            "Native API HTTP {}; no retry",
            response.status
        )));
    }
    Ok(response.body)
}

fn retry_after(headers: &[(String, String)], now: u64) -> Option<u64> {
    let number = |name: &str| {
        headers
            .iter()
            .rfind(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.trim().parse::<u64>().ok())
    };
    // `Retry-After` is a delay in seconds; without it, `RateLimit-Reset` (GitLab) is the epoch second the window ends.
    // An HTTP-date, or a missing or invalid value, stays held until explicit review.
    match number("retry-after") {
        Some(delay) => now.checked_add(delay),
        None => number("ratelimit-reset").filter(|until| *until >= now),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_credential_comes_from_the_directory_resolver_before_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let http = Http::open(&dir.path().join("state.json"), false)
            .unwrap()
            .with_secrets(Box::new(|env, _| {
                if env == "CFRG_TEST_FROM_DIR" {
                    Ok("from-dir".to_string())
                } else {
                    Err("none".into())
                }
            }));
        assert_eq!(
            http.credential("CFRG_TEST_FROM_DIR", "a/b").as_deref(),
            Some("from-dir")
        );
        assert_eq!(http.credential("CFRG_TEST_ABSENT_9z", "a/b"), None);
    }
    use super::*;
    #[test]
    fn a_403_without_a_rate_limit_fails_one_request_and_three_in_a_row_end_the_run() {
        let mut refusals = std::collections::BTreeMap::new();
        assert!(!refusal_ends_the_run(&mut refusals, "github/corbet-libre"));
        assert!(!refusal_ends_the_run(&mut refusals, "github/corbet-libre"));
        // another scope has its own streak
        assert!(!refusal_ends_the_run(&mut refusals, "gitlab/x"));
        assert!(refusal_ends_the_run(&mut refusals, "github/corbet-libre"));
        // the refusal message must not look like a stop to the callers that match on it
        assert!(
            !format!("Native API HTTP 403; {REFUSED_MARK}; the run goes on")
                .contains("stopped without retry")
        );
    }
    #[test]
    fn only_rate_limit_headers_make_a_403_a_rate_limit() {
        let headers = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert!(is_rate_limited(&headers(&[("Retry-After", "60")])));
        assert!(is_rate_limited(&headers(&[("x-ratelimit-remaining", "0")])));
        assert!(!is_rate_limited(&headers(&[
            ("x-ratelimit-remaining", "4999"),
            ("content-type", "application/json")
        ])));
        assert!(!is_rate_limited(&headers(&[])));
    }
    #[test]
    fn each_service_has_its_own_clock_and_github_waits_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let mut http = Http::open(&dir.path().join("state.json"), false).unwrap();
        let (forge, gitlab, github) =
            ("https://forge.example", "https://gitlab.com", GITHUB_ORIGIN);
        http.pace(
            forge,
            Pacing {
                read: 1,
                write: 2,
                creation: 0,
            },
        );
        http.sent(gitlab, false, false, 100);
        http.sent(forge, false, false, 101);
        // Its own last request only, not the forge's after it.
        assert_eq!(http.deadline(gitlab, false, false), 102);
        assert_eq!(http.deadline(forge, false, false), 102);
        http.sent(gitlab, true, false, 102);
        assert_eq!(http.deadline(gitlab, true, false), 114);
        assert_eq!(http.deadline(forge, true, false), 102);
        // GitHub: 2 s after any request, 12 s after any write, 60 s after any creation.
        http.sent(github, true, true, 200);
        http.sent(forge, true, false, 201);
        http.sent(gitlab, false, false, 201);
        assert_eq!(http.deadline(github, false, false), 203);
        assert_eq!(http.deadline(github, true, false), 212);
        assert_eq!(http.deadline(github, true, true), 260);
        http.sent(gitlab, true, false, 300);
        assert_eq!(http.deadline(github, false, false), 302);
        assert_eq!(http.deadline(github, true, false), 312);
    }

    #[test]
    fn reads_cannot_shorten_write_or_creation_pacing() {
        let mut state = State {
            next_request: 102,
            next_mutation: 112,
            next_creation: 160,
            ..State::default()
        };
        assert_eq!(state.deadline(false, false), 102);
        state.next_request = 107;
        assert_eq!(state.deadline(true, false), 112);
        assert_eq!(state.deadline(true, true), 160);
    }
    #[test]
    fn transfer_records_survive_a_save_and_an_old_state_file_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(
            &path,
            r#"{"windows":{},"pending":{},"next_request":0,"next_creation":0}"#,
        )
        .unwrap();
        let mut http = Http::open(&path, true).unwrap();
        http.note("github-transfer", "5", "1000").unwrap();
        http.note("bitbucket-transfer", "{old}", "{new}").unwrap();
        assert_eq!(
            http.state.next_github_transfer,
            1000 + GITHUB_TRANSFER_SPACING
        );
        drop(http);
        let mut http = Http::open(&path, true).unwrap();
        assert_eq!(
            http.recorded("github-transfer", "5").as_deref(),
            Some("1000")
        );
        assert_eq!(
            http.recorded("bitbucket-transfer", "{old}").as_deref(),
            Some("{new}")
        );
        assert_eq!(
            http.recorded("bitbucket-transfer-by-new", "{new}")
                .as_deref(),
            Some("{old}")
        );
        http.note("github-transfer-clear", "5", "").unwrap();
        assert!(http.recorded("github-transfer", "5").is_none());
        assert!(http.note("nonsense", "k", "v").is_err());
    }
    #[test]
    fn windows_do_not_guess_missing_or_date_delays() {
        let header = |value: &str| vec![("retry-after".to_string(), value.to_string())];
        assert_eq!(retry_after(&header("86400"), 100), Some(86500));
        assert_eq!(
            retry_after(&header("Wed, 07 Oct 2026 05:54:02 GMT"), 100),
            None
        );
        assert_eq!(retry_after(&[], 100), None);
        // the last Retry-After wins, as the last line of the dumped headers did
        let two = vec![
            ("retry-after".to_string(), "5".to_string()),
            ("Retry-After".to_string(), "9".to_string()),
        ];
        assert_eq!(retry_after(&two, 100), Some(109));
    }
    #[test]
    fn exclusive_state_lock_and_pending_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut http = Http::open(&path, true).unwrap();
        assert!(Http::open(&path, true).is_err());
        http.state.pending.insert("create".into(), "unknown".into());
        http.save().unwrap();
        drop(http);
        assert_eq!(
            Http::open(&path, true).unwrap().state.pending["create"],
            "unknown"
        );
    }

    #[test]
    fn recorded_limit_and_unknown_write_refuse_before_credentials_or_network() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut http = Http::open(&path, true).unwrap();
        let request = || Request {
            endpoint: Endpoint {
                origin: "https://forge.invalid".into(),
                token_env: "UNSET_NATIVE_TEST_TOKEN".into(),
            },
            auth: Auth::Token,
            method: "POST",
            path: "/api/repo".into(),
            body: None,
            scope: "create".into(),
            creation: true,
        };
        http.state.windows.insert(
            "create".into(),
            Window {
                observed_at: now().unwrap(),
                status: 429,
                retry_at: None,
            },
        );
        assert!(http
            .send(request())
            .err()
            .unwrap()
            .to_string()
            .contains("rate/plan hold"));
        http.state.windows.clear();
        http.state
            .pending
            .insert("create".into(), "POST unknown".into());
        assert!(http
            .send(request())
            .err()
            .unwrap()
            .to_string()
            .contains("Uncertain prior write"));
    }

    #[test]
    fn a_transient_server_error_is_retried_with_growing_pauses_and_then_gives_up() {
        let transient = transient_reason;
        let mut slept = Vec::new();
        let mut calls = 0;
        let ok = retried(&[5, 20, 60], &mut |s| slept.push(s), transient, || {
            calls += 1;
            if calls < 3 {
                Err(failure("Native API HTTP 500; stopped"))
            } else {
                Ok(calls)
            }
        });
        assert_eq!((ok.unwrap(), slept), (3, vec![5, 20]));
        let mut slept = Vec::new();
        let mut calls = 0;
        let gave_up = retried(
            &[5, 20, 60],
            &mut |s| slept.push(s),
            transient,
            || -> Result<()> {
                calls += 1;
                Err(failure("Native API HTTP 502; stopped"))
            },
        );
        assert!(gave_up.is_err());
        assert_eq!((calls, slept), (4, vec![5, 20, 60]));
        // Anything else (403, 429, a malformed answer) is never retried.
        let mut calls = 0;
        let refused = retried(&[5], &mut |_| {}, transient, || -> Result<()> {
            calls += 1;
            Err(failure("Native API HTTP 403; stopped"))
        });
        assert!(refused.is_err() && calls == 1);
    }

    #[test]
    fn the_pauses_double_with_jitter_and_stay_under_the_cap() {
        assert_eq!(backoff(0, 0), 2);
        assert_eq!(backoff(1, 0), 4);
        assert_eq!(backoff(3, 0), 16);
        for retry in 0..20 {
            for jitter in [0, 1, 7, u64::MAX] {
                assert!(backoff(retry, jitter) <= READ_PAUSE_CAP);
            }
        }
        assert!(backoff(2, 3) >= 8);
    }

    #[test]
    fn only_server_errors_and_transport_failures_that_can_pass_are_transient() {
        let reason = |text: &str| transient_reason(failure(text).as_ref());
        assert_eq!(
            reason("Native API HTTP 503; stopped").as_deref(),
            Some("http-503")
        );
        let failed = |kind| {
            let error = TransportFailed {
                kind,
                detail: "x".into(),
            };
            transient_reason(&error)
        };
        for (kind, want) in [
            (TransportKind::Timeout, "transport-timeout"),
            (TransportKind::Connect, "transport-connect"),
            (TransportKind::Reset, "transport-reset"),
        ] {
            assert_eq!(failed(kind).as_deref(), Some(want), "{kind:?}");
        }
        for kind in [
            TransportKind::Certificate,
            TransportKind::Limit,
            TransportKind::Other,
        ] {
            assert!(failed(kind).is_none(), "{kind:?}");
        }
        for fatal in [
            "Native API HTTP 401; stopped",
            "Native API HTTP 404; no retry",
            "Native API HTTP 429; stopped",
            "Malformed native API success response",
            // the words of a failure never decide: only its kind does
            "Native transport failed: io: Connection reset by peer (os error 104)",
            "Native transport failed: timeout: global",
        ] {
            assert!(reason(fatal).is_none(), "{fatal}");
        }
    }

    #[test]
    fn a_transport_failure_reads_native_transport_failed_with_the_clients_words() {
        let error = TransportFailed {
            kind: TransportKind::Reset,
            detail: "io: Connection reset by peer (os error 104)".into(),
        };
        assert_eq!(
            error.to_string(),
            "Native transport failed: io: Connection reset by peer (os error 104)"
        );
    }

    /// An `Http` stand-in: the first `resets` calls fail like a connection reset; later calls answer `status` with `{}`.
    /// It counts every call.
    struct Scripted {
        resets: u32,
        status: u16,
        headers: Vec<(String, String)>,
        seen: std::sync::Mutex<Vec<cidf::http::Request>>,
    }

    impl cidf::http::Http for Scripted {
        fn send(&self, request: &cidf::http::Request) -> cidf::Result<cidf::http::Response> {
            let mut seen = self.seen.lock().unwrap();
            seen.push(request.clone());
            if seen.len() as u32 <= self.resets {
                return Err(cidf::Error::Transport {
                    kind: TransportKind::Reset,
                    detail: "io: Connection reset by peer (os error 104)".into(),
                });
            }
            Ok(cidf::http::Response {
                status: self.status,
                headers: self.headers.clone(),
                body: b"{}".to_vec(),
                url: request.url.clone(),
            })
        }
    }

    fn scripted(resets: u32, status: u16) -> Arc<Scripted> {
        Arc::new(Scripted {
            resets,
            status,
            headers: Vec::new(),
            seen: Default::default(),
        })
    }

    fn fake_http(dir: &Path, script: &Arc<Scripted>) -> Http {
        let mut http = Http::open(&dir.join("state.json"), true)
            .unwrap()
            .with_secrets(Box::new(|_, _| Ok("test-token".into())));
        http.http = Some(script.clone());
        http.sleep = |_| {};
        http
    }

    fn request(method: &'static str) -> Request {
        Request {
            endpoint: Endpoint {
                origin: "https://forge.invalid".into(),
                token_env: "UNSET_NATIVE_TEST_TOKEN".into(),
            },
            auth: Auth::Token,
            method,
            path: "/api/v1/x".into(),
            body: None,
            scope: "read".into(),
            creation: false,
        }
    }

    fn call_count(script: &Scripted) -> usize {
        script.seen.lock().unwrap().len()
    }

    #[test]
    fn a_read_survives_resets_and_gives_up_after_five_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let script = scripted(3, 200);
        let mut http = fake_http(dir.path(), &script);
        let response = http.send(request("GET")).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(call_count(&script), 4);

        let dir = tempfile::tempdir().unwrap();
        let script = scripted(100, 200);
        let mut http = fake_http(dir.path(), &script);
        assert!(http.send(request("GET")).is_err());
        assert_eq!(call_count(&script), 5);
    }

    #[test]
    fn a_real_error_on_a_read_is_fatal_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let script = scripted(0, 404);
        let mut http = fake_http(dir.path(), &script);
        assert_eq!(http.send(request("GET")).unwrap().status, 404);
        assert_eq!(call_count(&script), 1);

        let dir = tempfile::tempdir().unwrap();
        let script = scripted(0, 401);
        let mut http = fake_http(dir.path(), &script);
        assert!(http.send(request("GET")).is_err());
        assert_eq!(call_count(&script), 1);
    }

    #[test]
    fn a_write_is_never_retried() {
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let dir = tempfile::tempdir().unwrap();
            let script = scripted(100, 200);
            let mut http = fake_http(dir.path(), &script);
            assert!(http.send(request(method)).is_err());
            assert_eq!(call_count(&script), 1, "{method}");
            // the write may have reached the server: its intent stays recorded
            assert!(http.state.pending.contains_key("read"), "{method}");
        }
    }

    #[test]
    fn an_untrusted_certificate_is_not_retried() {
        struct Untrusted(std::sync::atomic::AtomicUsize);
        impl cidf::http::Http for Untrusted {
            fn send(&self, _: &cidf::http::Request) -> cidf::Result<cidf::http::Response> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(cidf::Error::Transport {
                    kind: TransportKind::Certificate,
                    detail: "rustls: invalid peer certificate: UnknownIssuer".into(),
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let untrusted = Arc::new(Untrusted(Default::default()));
        let mut http = fake_http(dir.path(), &scripted(0, 200));
        http.http = Some(untrusted.clone());
        let error = http.send(request("GET")).err().unwrap().to_string();
        assert!(error.starts_with("Native transport failed: "), "{error}");
        assert_eq!(untrusted.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn the_request_on_the_wire_carries_the_credential_and_the_settings_of_the_curl_flags() {
        for (auth, name, value) in [
            (Auth::Token, "Authorization", "token test-token"),
            (Auth::PrivateToken, "PRIVATE-TOKEN", "test-token"),
            (Auth::Bearer, "Authorization", "Bearer test-token"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let script = scripted(0, 200);
            let mut http = fake_http(dir.path(), &script);
            let mut asked = request("POST");
            asked.auth = auth;
            asked.body = Some(serde_json::json!({"name": "n"}));
            http.send(asked).unwrap();
            let seen = script.seen.lock().unwrap();
            let wire = &seen[0];
            let header = |n: &str| {
                wire.headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(n))
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(wire.method, Method::Post);
            assert_eq!(wire.url, "https://forge.invalid/api/v1/x");
            assert_eq!(header(name), Some(value));
            assert_eq!(header("accept"), Some("application/json"));
            assert_eq!(header("content-type"), Some("application/json"));
            assert_eq!(wire.body.as_deref(), Some(br#"{"name":"n"}"#.as_slice()));
        }
        let s = settings();
        assert!(s.https_only, "--proto =https");
        assert_eq!(s.redirects, Redirects::None, "no --location");
        assert!(
            !s.ambient_proxy,
            "--disable and an environment without a proxy"
        );
        assert_eq!(s.connect_timeout, Some(Duration::from_secs(10)));
        assert_eq!(s.timeout, Duration::from_secs(30), "--max-time");
        assert_eq!(s.limit, 4 * 1024 * 1024, "--max-filesize");
    }

    /// Answers 429 with `headers` for the first `times` requests and 204 afterwards.
    struct Throttled {
        times: usize,
        headers: Vec<(String, String)>,
        seen: std::sync::Mutex<Vec<cidf::http::Request>>,
    }

    impl cidf::http::Http for Throttled {
        fn send(&self, request: &cidf::http::Request) -> cidf::Result<cidf::http::Response> {
            let mut seen = self.seen.lock().unwrap();
            seen.push(request.clone());
            let throttled = seen.len() <= self.times;
            Ok(cidf::http::Response {
                status: if throttled { 429 } else { 204 },
                headers: if throttled {
                    self.headers.clone()
                } else {
                    Vec::new()
                },
                body: Vec::new(),
                url: request.url.clone(),
            })
        }
    }

    #[test]
    fn a_throttled_write_is_sent_again_after_the_wait_the_answer_names() {
        for (times, ok, sent) in [(1, true, 2), (2, true, 3), (3, false, 3)] {
            let dir = tempfile::tempdir().unwrap();
            let throttle = Arc::new(Throttled {
                times,
                headers: vec![("Retry-After".into(), "0".into())],
                seen: Default::default(),
            });
            let mut http = fake_http(dir.path(), &scripted(0, 200));
            http.http = Some(throttle.clone());
            http.set_pacing(Pacing {
                read: 0,
                write: 0,
                creation: 0,
            });
            let answer = http.send(request("DELETE"));
            assert_eq!(answer.is_ok(), ok, "{times} times");
            assert_eq!(throttle.seen.lock().unwrap().len(), sent, "{times} times");
            // Refused writes were not taken: none of them is left as uncertain.
            assert!(http.state.pending.is_empty());
        }
    }

    #[test]
    fn a_redirect_tells_where_and_a_taken_value_tells_that() {
        for (status, headers, body, told) in [
            (
                301,
                vec![(
                    "Location".to_string(),
                    "https://forge.invalid/x".to_string(),
                )],
                "",
                serde_json::json!({"location": "https://forge.invalid/x"}),
            ),
            (301, Vec::new(), "", Value::Null),
            (
                400,
                Vec::new(),
                r#"{"message":{"path":["has already been taken"]}}"#,
                serde_json::json!({"kind": "duplicate-value"}),
            ),
            (
                400,
                Vec::new(),
                r#"{"message":"something else"}"#,
                Value::Null,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut http = fake_http(dir.path(), &scripted(0, 200));
            http.http = Some(Arc::new(Answer {
                status,
                headers,
                body: body.into(),
            }));
            let answer = http.send(request("GET")).unwrap();
            assert_eq!(
                (answer.status, answer.body),
                (status, told),
                "{status} {body}"
            );
        }
    }

    struct Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl cidf::http::Http for Answer {
        fn send(&self, request: &cidf::http::Request) -> cidf::Result<cidf::http::Response> {
            Ok(cidf::http::Response {
                status: self.status,
                headers: self.headers.clone(),
                body: self.body.clone().into_bytes(),
                url: request.url.clone(),
            })
        }
    }

    #[test]
    fn the_wait_is_read_from_retry_after_or_from_ratelimit_reset() {
        let headers = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            retry_after(&headers(&[("RateLimit-Reset", "1060")]), 1000),
            Some(1060)
        );
        assert_eq!(
            retry_after(
                &headers(&[("RateLimit-Reset", "1060"), ("Retry-After", "7")]),
                1000
            ),
            Some(1007)
        );
        // A reset in the past is no wait to go by.
        assert_eq!(
            retry_after(&headers(&[("RateLimit-Reset", "999")]), 1000),
            None
        );
        assert_eq!(retry_after(&headers(&[]), 1000), None);
    }

    #[test]
    fn a_throttled_read_records_the_window_from_the_answer_headers() {
        let dir = tempfile::tempdir().unwrap();
        let script = Arc::new(Scripted {
            resets: 0,
            status: 429,
            headers: vec![("retry-after".into(), "3600".into())],
            seen: Default::default(),
        });
        let mut http = fake_http(dir.path(), &script);
        let error = http.send(request("GET")).err().unwrap().to_string();
        assert!(error.starts_with("Native API HTTP 429"), "{error}");
        let window = &http.state.windows["read"];
        assert_eq!(window.status, 429);
        assert!(window.retry_at.unwrap() >= window.observed_at + 3600);
        // 3600 s is over the 120 s a read waits for: one call, the hold stays
        assert_eq!(call_count(&script), 1);
    }

    #[test]
    fn a_403_with_a_rate_limit_header_is_a_hold_and_without_one_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let script = Arc::new(Scripted {
            resets: 0,
            status: 403,
            headers: vec![("x-ratelimit-remaining".into(), "0".into())],
            seen: Default::default(),
        });
        let mut http = fake_http(dir.path(), &script);
        let error = http.send(request("GET")).err().unwrap().to_string();
        assert!(error.contains("stopped without retry"), "{error}");
        assert_eq!(http.state.windows["read"].status, 403);

        let dir = tempfile::tempdir().unwrap();
        let mut http = fake_http(dir.path(), &scripted(0, 403));
        let error = http.send(request("GET")).err().unwrap().to_string();
        assert!(error.contains(REFUSED_MARK), "{error}");
        assert!(http.state.windows.is_empty());
    }
}
