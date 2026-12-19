//! Native commit statuses, deliberately outside the check executor.
use cfrgf::model::Forge;
use cfrgl::{failure, Result};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Args)]
pub struct Options {
    /// Trusted operator configuration; never read from a contribution checkout.
    #[arg(long, env = "CFRG_STATUS_CONFIG")]
    pub config: PathBuf,
    /// Shared by all reporter invocations to serialize provider requests.
    #[arg(long, env = "CFRG_STATUS_STATE_DIR")]
    pub state_dir: PathBuf,
    #[arg(long)]
    pub commit: String,
    #[arg(long)]
    pub name: String,
    #[arg(long)]
    pub url: String,
    #[arg(long, value_enum)]
    pub state: State,
    /// Scheduler creation time, not the time the reporting process started.
    #[arg(long)]
    pub started: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Pending,
    Success,
    Failure,
}

/// How one forge authenticates status requests. The scheme selects the
/// header; the credential itself always comes from the target's `token_env`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthScheme {
    Token,
    PrivateToken,
    Bearer,
}

/// One fully resolved status HTTP request: origin, credential source,
/// authentication scheme, path and optional JSON body.
#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub origin: String,
    pub token_env: String,
    pub auth: AuthScheme,
    pub path: String,
    pub body: Option<Value>,
}

/// One forge's native status API. Implemented once per adapter (`cfgj`,
/// `cglb`, `cbkt`); the paced reporter stays forge-independent and receives
/// the table from the CLI. GitHub has no implementation: it is not a
/// supported status destination.
pub trait StatusTarget {
    fn validate(&self, origin: &str, repository: &str) -> Result<()>;
    fn auth(&self) -> AuthScheme;
    fn commit_path(&self, repository: &str, sha: &str) -> String;
    fn status_path(&self, repository: &str, sha: &str) -> String;
    fn status_body(&self, name: &str, url: &str, state: State) -> Value;
    fn commit_field(&self) -> &'static str;
}

/// Status API shapes for every supported forge, supplied by the CLI.
pub struct StatusTargets {
    pub forgejo: &'static dyn StatusTarget,
    pub gitlab: &'static dyn StatusTarget,
    pub bitbucket: &'static dyn StatusTarget,
}

impl StatusTargets {
    pub fn get(&self, forge: Forge) -> Option<&'static dyn StatusTarget> {
        match forge {
            Forge::Forgejo => Some(self.forgejo),
            Forge::Gitlab => Some(self.gitlab),
            Forge::Bitbucket => Some(self.bitbucket),
            Forge::Github => None,
        }
    }
}

/// Forges with a status adapter. GitHub is rejected: it is not a supported
/// status destination.
pub fn supported(forge: &Forge) -> bool {
    matches!(forge, Forge::Forgejo | Forge::Gitlab | Forge::Bitbucket)
}

/// Credential environment names belong to the reporter's `CFRG_STATUS_`
/// namespace and carry no values themselves.
fn validate_credential_name(token_env: &str) -> Result<()> {
    if !token_env.starts_with("CFRG_STATUS_")
        || !token_env
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err(failure(
            "Invalid status repository or credential environment name",
        ));
    }
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target {
    provider: Forge,
    origin: String,
    repository: String,
    token_env: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    schema: u32,
    targets: Vec<Target>,
}

fn origin(value: &str) -> Result<()> {
    let host = value.strip_prefix("https://").unwrap_or_default();
    if host.is_empty()
        || !host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-:".contains(&c))
        || host
            .to_ascii_lowercase()
            .split(':')
            .next()
            .is_some_and(|h| h == "github.com" || h.ends_with(".github.com"))
    {
        return Err(failure(
            "Status origins require HTTPS; GitHub is not a supported destination",
        ));
    }
    Ok(())
}

/// Bounded status transport: pacing, credential handling and plain HTTPS.
/// The core `Paced` implementation speaks to any origin; adapters resolve the
/// exact paths, bodies and credential headers per forge.
pub trait Transport {
    fn request(&mut self, spec: &RequestSpec) -> Result<(u16, Value)>;
}

#[derive(Serialize, Deserialize)]
struct Posted {
    started: u64,
    url: String,
    state: State,
}

/// Longest a reporter waits for another reporter's journal lock.
const LOCK_WAIT: Duration = Duration::from_secs(60);

struct Journal {
    root: PathBuf,
    _lock: File,
}
impl Journal {
    /// Wait up to `LOCK_WAIT` for the journal; concurrent reporters queue
    /// instead of failing after their real work already passed.
    fn open(root: PathBuf) -> Result<Self> {
        Self::open_waiting(root, LOCK_WAIT)
    }
    fn open_waiting(root: PathBuf, wait: Duration) -> Result<Self> {
        fs::create_dir_all(&root)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("lock"))?;
        let deadline = Instant::now() + wait;
        let mut pause = Duration::from_millis(20);
        while lock.try_lock().is_err() {
            if Instant::now() >= deadline {
                return Err(failure("Status reporter busy; retry from scheduler"));
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(500));
        }
        Ok(Self { root, _lock: lock })
    }
    fn save(&self, key: &str, value: &impl Serialize) -> Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(&mut temp, value)?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(self.root.join(format!("{key}.json")))?;
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
    fn load<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        match fs::read(self.root.join(format!("{key}.json"))) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

/// The longest one status exchange may take (the old curl `--max-time`).
const EXCHANGE: Duration = Duration::from_secs(30);
/// The largest answer the reporter reads.
const ANSWER_LIMIT: u64 = 4 * 1024 * 1024;

/// The settings of the reporter's client: HTTPS only, no redirect followed,
/// no proxy from the environment, 10 s to connect.
fn settings() -> cidf::http::Settings {
    cidf::http::Settings {
        user_agent: concat!("cfrg/", env!("CARGO_PKG_VERSION")).to_owned(),
        timeout: EXCHANGE,
        connect_timeout: Some(Duration::from_secs(10)),
        limit: ANSWER_LIMIT,
        redirects: cidf::http::Redirects::None,
        https_only: true,
        ambient_proxy: false,
        roots: cidf::http::Roots::System,
    }
}

/// The request of one spec: the scheme selects the credential header; a body makes it a JSON POST.
fn wire_request(spec: &RequestSpec, token: &str) -> cidf::http::Request {
    use cidf::http::{Method, Request};
    let url = format!("{}{}", spec.origin, spec.path);
    let request = match &spec.body {
        Some(body) => Request::new(Method::Post, url).json(body),
        None => Request::new(Method::Get, url),
    };
    let request = match spec.auth {
        AuthScheme::Token => request.header("Authorization", format!("token {token}")),
        AuthScheme::PrivateToken => request.header("PRIVATE-TOKEN", token),
        AuthScheme::Bearer => request.header("Authorization", format!("Bearer {token}")),
    };
    request.header("Accept", "application/json")
}

struct Paced<'a> {
    journal: &'a Journal,
    http: Arc<dyn cidf::http::Http>,
}
impl Transport for Paced<'_> {
    fn request(&mut self, spec: &RequestSpec) -> Result<(u16, Value)> {
        // Persist the next request BEFORE contact, including across process crashes.
        let key = format!(
            "pace-{}",
            (Sha256::digest(&spec.origin))
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        let next: u64 = self.journal.load(&key)?.unwrap_or_default();
        let delay = next.saturating_sub(now()?);
        if delay > 30 {
            return Err(failure("Provider cooldown active; retry later"));
        }
        std::thread::sleep(Duration::from_secs(delay));
        self.journal.save(&key, &(now()? + 2))?;
        let token =
            std::env::var(&spec.token_env).map_err(|_| failure("Missing status credential"))?;
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(failure("Invalid status credential"));
        }
        let answer = self.http.send(&wire_request(spec, &token))?;
        let code = answer.status;
        if code == 429 {
            let retry = answer
                .headers
                .iter()
                .find_map(|(name, value)| {
                    name.eq_ignore_ascii_case("retry-after")
                        .then(|| value.trim().parse::<u64>().ok())
                        .flatten()
                })
                .unwrap_or(300)
                .max(60);
            self.journal.save(&key, &(now()?.saturating_add(retry)))?;
        }
        // Do not surface response bodies, redirects, tokens or arbitrary server errors.
        let value = if (200..300).contains(&code) {
            serde_json::from_slice(&answer.body)?
        } else {
            Value::Null
        };
        Ok((code, value))
    }
}

fn report(
    api: &mut dyn Transport,
    journal: &Journal,
    config: &Config,
    options: &Options,
    targets: &StatusTargets,
) -> Result<Value> {
    let mut results = Vec::new();
    let mut complete = true;
    for target in &config.targets {
        let key = format!(
            "status-{}",
            (Sha256::digest(format!(
                "{}:{}:{}",
                serde_json::to_string(target)?,
                options.commit,
                options.name
            )))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
        );
        let outcome = (|| -> Result<&str> {
            if let Some(previous) = journal.load::<Posted>(&key)? {
                if previous.started > options.started {
                    return Ok("superseded");
                }
                if previous.started == options.started {
                    if previous.url != options.url {
                        return Err(failure(
                            "Ambiguous scheduler identity at the same start time",
                        ));
                    }
                    if previous.state == options.state {
                        return Ok("already_reported");
                    }
                    if previous.state != State::Pending {
                        return Err(failure("Terminal result cannot be replaced"));
                    }
                }
            }
            let Some(adapter) = targets.get(target.provider) else {
                return Err(failure("Unsupported status destination"));
            };
            let (code, commit) = api.request(&RequestSpec {
                origin: target.origin.clone(),
                token_env: target.token_env.clone(),
                auth: adapter.auth(),
                path: adapter.commit_path(&target.repository, &options.commit),
                body: None,
            })?;
            if code == 404 {
                return Ok("commit_absent");
            }
            if code != 200 || commit[adapter.commit_field()] != options.commit {
                return Err(failure(format!(
                    "Commit identity unavailable (HTTP {code})"
                )));
            }
            let intent = format!("intent-{key}");
            if let Some(previous) = journal.load::<Posted>(&intent)? {
                if previous.started == options.started && previous.state == options.state {
                    return Err(failure(
                        "Unresolved status POST; reconcile remotely before retrying",
                    ));
                }
            }
            journal.save(
                &intent,
                &Posted {
                    started: options.started,
                    url: options.url.clone(),
                    state: options.state,
                },
            )?;
            let (code, _) = api.request(&RequestSpec {
                origin: target.origin.clone(),
                token_env: target.token_env.clone(),
                auth: adapter.auth(),
                path: adapter.status_path(&target.repository, &options.commit),
                body: Some(adapter.status_body(&options.name, &options.url, options.state)),
            })?;
            if ![200, 201].contains(&code) {
                return Err(failure(format!(
                    "Status rejected (HTTP {code}); no automatic retry"
                )));
            }
            journal.save(
                &key,
                &Posted {
                    started: options.started,
                    url: options.url.clone(),
                    state: options.state,
                },
            )?;
            Ok("reported")
        })();
        match outcome {
            Ok(status) => results.push(
                json!({"provider":target.provider,"repository":target.repository,"status":status}),
            ),
            Err(error) => {
                complete = false;
                results.push(json!({"provider":target.provider,"repository":target.repository,"error":error.to_string()}));
            }
        }
    }
    Ok(
        json!({"complete":complete,"commit":options.commit,"name":options.name,"state":options.state,"results":results}),
    )
}

pub fn run(options: Options, targets: &StatusTargets) -> Result<Value> {
    let config: Config = toml::from_str(&fs::read_to_string(&options.config)?)?;
    if config.schema != 1 || config.targets.is_empty() || config.targets.len() > 32 {
        return Err(failure("Status config requires schema 1 and 1..32 targets"));
    }
    if options.commit.len() != 40
        || !options
            .commit
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || options.name.is_empty()
        || options.name.len() > 100
        || options.name.chars().any(char::is_control)
        || options.started == 0
        || options.started > now()?.saturating_add(60)
    {
        return Err(failure(
            "Invalid commit, check name or scheduler creation time",
        ));
    }
    let (scheme, rest) = options
        .url
        .split_once("://")
        .ok_or_else(|| failure("Run URL requires HTTPS"))?;
    let host = rest.split('/').next().unwrap_or_default();
    origin(&format!("{scheme}://{host}"))?;
    if options.url.len() > 2000
        || options.url.chars().any(char::is_whitespace)
        || options.url.contains('@')
    {
        return Err(failure("Invalid run URL"));
    }
    for (index, target) in config.targets.iter().enumerate() {
        if !supported(&target.provider) {
            return Err(failure(
                "Unsupported status destination; GitHub is not a supported destination",
            ));
        }
        let Some(adapter) = targets.get(target.provider) else {
            return Err(failure("Unsupported status destination"));
        };
        adapter.validate(&target.origin, &target.repository)?;
        validate_credential_name(&target.token_env)?;
        if config.targets[..index]
            .iter()
            .any(|t| t.origin == target.origin && t.repository == target.repository)
        {
            return Err(failure("Duplicate status target"));
        }
    }
    let journal = Journal::open(options.state_dir.clone())?;
    report(
        &mut Paced {
            journal: &journal,
            http: Arc::new(cidf::http::Client::with(settings())),
        },
        &journal,
        &config,
        &options,
        targets,
    )
}

#[cfg(test)]
mod tests;
