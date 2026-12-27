//! Bounded HTTP transport for the contribution bridge.
//!
//! One executor for every forge call, a decorator on `cidf::http::Http`: the
//! credential is a header of one request, no redirects or ambient proxy, bounded
//! sizes and timeouts, one shared request budget and pacing. Adapters (`cglb`, `cfgj`)
//! resolve exact endpoints, payloads and response shapes through typed
//! capabilities; this transport only executes fully resolved requests. The
//! only mutations any caller can express are the typed mutating methods on
//! those capabilities (GitLab note post + MR close; Forgejo pull create +
//! pull close); there is no generic mutation path.
use crate::{failure, Environment, Result, INTERRUPTED};
use cidf::http::Http;
use serde_json::Value;
use std::{
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

/// HTTP verbs the bridge may use. Mutations exist only as typed capability
/// methods in the adapters, never as free-form requests from orchestration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeMethod {
    Get,
    Post,
    Put,
    Patch,
}

impl BridgeMethod {
    fn as_str(&self) -> &'static str {
        match self {
            BridgeMethod::Get => "GET",
            BridgeMethod::Post => "POST",
            BridgeMethod::Put => "PUT",
            BridgeMethod::Patch => "PATCH",
        }
    }

    fn expected_status(&self) -> u16 {
        match self {
            BridgeMethod::Post => 201,
            _ => 200,
        }
    }
}

/// How one forge authenticates bridge requests. The scheme selects the
/// header; the credential itself always comes from `token_env`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeAuth {
    Token,
    PrivateToken,
}

/// One fully resolved bridge HTTP request.
#[derive(Debug, Clone)]
pub struct BridgeRequest {
    pub origin: String,
    pub token_env: &'static str,
    pub auth: BridgeAuth,
    pub method: BridgeMethod,
    pub path: String,
    pub body: Option<Value>,
}

/// Bounded bridge transport. Implementations execute fully resolved
/// requests; endpoint knowledge lives in the adapters. Production
/// execution additionally passes every request through the authorization
/// policies before any credential lookup (see [`HttpTransport`]).
pub trait BridgeTransport {
    fn execute(&mut self, request: &BridgeRequest) -> Result<Value>;
}

/// Narrow authorization policy for bridge HTTP, owned by the adapters: the
/// exact endpoint, origin and credential rules for one forge. The transport
/// invokes every policy before credential lookup and any network I/O, for
/// EVERY request; anything no policy allows fails closed. There is no
/// permissive default and no fallback.
pub trait MutationPolicy {
    fn authorize(&self, request: &BridgeRequest) -> Result<()>;
}

/// Shared path hygiene for policies: absolute paths only, no traversal,
/// empty segments, backslashes, whitespace or control characters. Adapters
/// add their exact endpoint shapes on top.
pub fn reject_path_tricks(path: &str) -> Result<()> {
    if path.is_empty()
        || !path.starts_with('/')
        || path.contains('\\')
        || path.split('/').skip(1).any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.chars().any(|c| c.is_whitespace() || c.is_control())
        })
    {
        return Err(failure(format!("Refusing unsafe bridge path: {path}")));
    }
    Ok(())
}

/// A child (git, a sandboxed check) receives only an allowlisted environment, never the other forge's token or
/// ambient Git configuration.
pub fn environment() -> Environment {
    let mut result = Environment::new();
    for key in ["PATH", "TMPDIR", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if let Some(value) = std::env::var_os(key) {
            result.insert(key.into(), value);
        }
    }
    result
}

pub fn token(name: &str) -> Result<String> {
    let value = std::env::var(name).map_err(|_| failure(format!("Set {name}")))?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(failure("Invalid credential format"));
    }
    Ok(value)
}

/// Paginated inventory with the bridge bounds: requests until an EMPTY page
/// (instances may cap page size), at most 20 pages, and repeated pages fail
/// closed so an older entry can never hide behind a stuck page.
pub fn fetch_pages(
    transport: &mut dyn BridgeTransport,
    origin: &str,
    token_env: &'static str,
    auth: BridgeAuth,
    path: &str,
    page_param: &str,
) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    let mut previous = Vec::new();
    let separator = if path.contains('?') { '&' } else { '?' };
    for page in 1..=20 {
        let value = transport.execute(&BridgeRequest {
            origin: origin.into(),
            token_env,
            auth,
            method: BridgeMethod::Get,
            path: format!("{path}{separator}{page_param}=50&page={page}"),
            body: None,
        })?;
        let values = value
            .as_array()
            .ok_or_else(|| failure("Expected a paginated array"))?;
        if values.is_empty() {
            return Ok(result);
        }
        // Instance limits can cap a requested page below 50. Only an empty
        // page proves completion; repeated pages must not hide an older PR.
        if values == &previous {
            return Err(failure("Forge repeated an inventory page"));
        }
        previous = values.clone();
        result.extend(values.iter().cloned());
    }
    Err(failure(
        "Bridge inventory exceeds 20 pages; refusing incomplete reconciliation",
    ))
}

/// The longest one bridge exchange may take (the old curl `--max-time`); the transport's deadline can cut it shorter.
const EXCHANGE: Duration = Duration::from_secs(30);
/// The largest answer the bridge reads.
const ANSWER_LIMIT: u64 = 4 * 1024 * 1024;

/// The settings of the bridge's client for one exchange of at most `timeout`: HTTPS only, no redirect followed, no
/// proxy from the environment, 10 s to connect.
fn settings(timeout: Duration) -> cidf::http::Settings {
    cidf::http::Settings {
        user_agent: crate::agent::user_agent(),
        timeout,
        stall: None,
        stall_sending: None,
        connect_timeout: Some(Duration::from_secs(10)),
        limit: ANSWER_LIMIT,
        redirects: cidf::http::Redirects::None,
        https_only: true,
        ambient_proxy: false,
        roots: cidf::http::Roots::System,
    }
}

/// The request of one bridge call: the scheme selects the credential header; a body makes it JSON.
fn wire_request(request: &BridgeRequest, token: &str) -> cidf::http::Request {
    use cidf::http::{Method, Request};
    let method = match request.method {
        BridgeMethod::Get => Method::Get,
        BridgeMethod::Post => Method::Post,
        BridgeMethod::Put => Method::Put,
        BridgeMethod::Patch => Method::Patch,
    };
    let url = format!("{}{}", request.origin, request.path);
    let wire = match &request.body {
        Some(body) => Request::new(method, url).json(body),
        None => Request::new(method, url),
    };
    let wire = match request.auth {
        BridgeAuth::Token => wire.header("Authorization", format!("token {token}")),
        BridgeAuth::PrivateToken => wire.header("PRIVATE-TOKEN", token),
    };
    wire.header("Accept", "application/json")
}

/// The policy, budget, deadline and pace of the bridge around a `cidf::http::Http`. Without an injected `Http` every
/// exchange gets a client with `settings`, its time cut to what is left of the deadline.
pub struct HttpTransport {
    deadline: Instant,
    last_request: Option<Instant>,
    count: usize,
    policies: Vec<Box<dyn MutationPolicy>>,
    http: Option<Arc<dyn Http>>,
}

impl HttpTransport {
    pub fn new(timeout: Duration, policies: Vec<Box<dyn MutationPolicy>>) -> Result<Self> {
        Ok(Self {
            deadline: Instant::now()
                .checked_add(timeout)
                .ok_or_else(|| failure("Bridge deadline is out of range"))?,
            last_request: None,
            count: 0,
            policies,
            http: None,
        })
    }

    /// The same transport over a test double: its own settings apply, so the exchange is not cut to the deadline.
    #[cfg(test)]
    fn with_http(
        http: Arc<dyn Http>,
        timeout: Duration,
        policies: Vec<Box<dyn MutationPolicy>>,
    ) -> Result<Self> {
        Ok(Self {
            http: Some(http),
            ..Self::new(timeout, policies)?
        })
    }
}

impl BridgeTransport for HttpTransport {
    fn execute(&mut self, request: &BridgeRequest) -> Result<Value> {
        // Authorize before credential lookup and before any network I/O.
        // An empty policy set refuses everything: there is no default allow.
        if !self
            .policies
            .iter()
            .any(|policy| policy.authorize(request).is_ok())
        {
            return Err(failure("Bridge request outside authorized scope"));
        }
        if self.count >= 200 {
            return Err(failure("Bridge API request budget exhausted"));
        }
        if let Some(last) = self.last_request {
            std::thread::sleep(Duration::from_secs(1).saturating_sub(last.elapsed()));
        }
        self.count += 1;
        self.last_request = Some(Instant::now());
        let wire = wire_request(request, &token(request.token_env)?);
        let left = self.deadline.saturating_duration_since(Instant::now());
        if INTERRUPTED.load(Ordering::SeqCst) || left.is_zero() {
            return Err(failure("Command interrupted or total deadline exceeded"));
        }
        // No redirects, retry, response bodies in errors, or ambient proxy.
        let answer = match &self.http {
            Some(http) => http.send(&wire)?,
            None => cidf::http::Client::with(settings(EXCHANGE.min(left))).send(&wire)?,
        };
        if answer.status != request.method.expected_status() {
            return Err(failure(format!(
                "Bridge API {} failed with HTTP {}; no automatic retry",
                request.method.as_str(),
                answer.status
            )));
        }
        Ok(serde_json::from_slice(&answer.body)?)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Author {
    pub id: u64,
    pub username: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeRequest {
    pub iid: u64,
    pub project_id: u64,
    pub target_project_id: u64,
    pub state: String,
    pub title: String,
    pub sha: String,
    pub target_branch: String,
    pub author: Author,
}

/// The GitLab side of the bridge: merge-request reads plus the two feedback
/// writes (note post, MR close). Implemented once in `cglb`; the orchestrator
/// below only names these typed operations, never GitLab paths or payloads.
/// Mutations are exactly `post_note` and `close_merge_request` — there is no
/// generic mutation path.
pub trait GitlabBridge {
    fn mr_project(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        project: u64,
    ) -> Result<GitlabProject>;
    fn merge_request(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        project: u64,
        iid: u64,
    ) -> Result<MergeRequest>;
    fn open_merge_requests(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        project: u64,
    ) -> Result<Vec<MergeRequestRef>>;
    fn merge_request_notes(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        project: u64,
        iid: u64,
    ) -> Result<Vec<GitlabNote>>;
    fn post_note(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        project: u64,
        iid: u64,
        body: &str,
    ) -> Result<GitlabNote>;
    fn close_merge_request(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        project: u64,
        iid: u64,
    ) -> Result<()>;
    fn current_user_id(&self, transport: &mut dyn BridgeTransport, origin: &str) -> Result<u64>;
    /// Pure constructor for the Git fetch endpoint: the trusted target
    /// project URL plus the merge-request head ref. No I/O.
    fn git_source(&self, origin: &str, repository: &str, iid: u64) -> GitSource;
    /// Authorization scope for exactly this deployment: the validated
    /// origin and project the orchestrator was configured with. The
    /// transport enforces it before any credential lookup.
    fn policy(&self, origin: &str, project: u64) -> Box<dyn MutationPolicy>;
}

/// The Forgejo side of the bridge: repository, pull and review reads plus
/// the two import writes (pull create, predecessor close). Implemented once
/// in `cfgj`. Mutations are exactly `create_pull` and `close_pull`.
pub trait ForgejoBridge {
    fn repository(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        path: &str,
    ) -> Result<ForgejoRepo>;
    fn current_user_id(&self, transport: &mut dyn BridgeTransport, origin: &str) -> Result<u64>;
    fn webhooks_empty(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        path: &str,
    ) -> Result<bool>;
    fn pulls(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        repository: &str,
    ) -> Result<Vec<PullRequest>>;
    fn pull(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        repository: &str,
        index: u64,
    ) -> Result<PullRequest>;
    // Eight explicit arguments (adapter, transport, origin, repository,
    // head, base, title, body): kept separate so each trust-relevant input
    // stays visible at every call site instead of hiding in a struct.
    #[allow(clippy::too_many_arguments)]
    fn create_pull(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        repository: &str,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<PullRequest>;
    fn close_pull(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        repository: &str,
        index: u64,
        body: &str,
    ) -> Result<PullRequest>;
    fn pull_review(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        repository: &str,
        index: u64,
        review: u64,
    ) -> Result<PullReview>;
    fn collaborator_permission(
        &self,
        transport: &mut dyn BridgeTransport,
        origin: &str,
        repository: &str,
        user: &str,
    ) -> Result<CollaboratorPermission>;
    /// Pure constructor for the Git push endpoint: the pre-created import
    /// fork URL plus its owner as the push username. No I/O.
    fn git_dest(&self, origin: &str, repository: &str) -> GitDest;
    /// Authorization scope for exactly this deployment: the validated
    /// origin and primary repository. Enforced before any credential lookup.
    fn policy(&self, origin: &str, primary: &str) -> Box<dyn MutationPolicy>;
}

/// Validated GitLab project identity: numeric id plus exact repository path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitlabProject {
    pub id: u64,
    pub path_with_namespace: String,
    pub visibility: String,
}

/// One open merge request reference from the source inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRequestRef {
    pub iid: u64,
}

/// One GitLab note: id, exact body and author id. Body and author are
/// optional so malformed notes filter out of matching exactly like the
/// untyped reads did; only matched notes must carry a positive id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitlabNote {
    pub id: Option<u64>,
    pub body: Option<String>,
    pub author_id: Option<u64>,
}

/// Validated Forgejo repository identity and safety posture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgejoRepo {
    pub id: u64,
    pub full_name: String,
    pub private: bool,
    pub has_actions: bool,
    pub fork: bool,
    pub parent_id: Option<u64>,
    pub owner_id: u64,
}

/// One Forgejo pull request, as the bridge identity checks need it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub state: String,
    pub merged: Option<bool>,
    pub head_ref: String,
    pub head_repo_id: u64,
    pub head_sha: String,
    pub base_ref: String,
    pub base_repo_id: u64,
    pub base_sha: String,
    pub user_id: u64,
    pub body: Option<String>,
}

/// One Forgejo review, as the approval binding needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullReview {
    pub id: u64,
    pub user_id: u64,
    pub login: String,
    pub state: String,
    pub dismissed: bool,
    pub stale: bool,
    pub commit_id: String,
    pub body: String,
}

/// One Forgejo collaborator permission answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollaboratorPermission {
    pub user_id: u64,
    pub permission: String,
}

/// Git fetch endpoint for one merge-request head. `token_env` is `None`
/// only for local test transports, never for live forges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitSource {
    pub url: String,
    pub token_env: Option<&'static str>,
    pub username: String,
    pub mr_ref: String,
}

/// Git push endpoint for one pre-created import fork.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitDest {
    pub url: String,
    pub token_env: Option<&'static str>,
    pub username: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Allow;
    struct Deny;
    impl MutationPolicy for Allow {
        fn authorize(&self, _request: &BridgeRequest) -> Result<()> {
            Ok(())
        }
    }
    impl MutationPolicy for Deny {
        fn authorize(&self, _request: &BridgeRequest) -> Result<()> {
            Err(failure("denied"))
        }
    }

    fn get(token_env: &'static str) -> BridgeRequest {
        BridgeRequest {
            origin: "https://forge.example".into(),
            token_env,
            auth: BridgeAuth::Token,
            method: BridgeMethod::Get,
            path: "/api/v1/repos/team/project".into(),
            body: None,
        }
    }

    /// An `Http` that records what it was asked and answers with one status and body.
    struct Fake {
        status: u16,
        body: &'static str,
        seen: Mutex<Vec<(Instant, cidf::http::Request)>>,
    }
    impl Http for Fake {
        fn send(&self, request: &cidf::http::Request) -> cidf::Result<cidf::http::Response> {
            self.seen
                .lock()
                .unwrap()
                .push((Instant::now(), request.clone()));
            Ok(cidf::http::Response {
                status: self.status,
                headers: Vec::new(),
                body: self.body.as_bytes().to_vec(),
                url: request.url.clone(),
            })
        }
    }

    fn fake(status: u16, body: &'static str) -> Arc<Fake> {
        Arc::new(Fake {
            status,
            body,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn transport(fake: &Arc<Fake>) -> HttpTransport {
        HttpTransport::with_http(fake.clone(), Duration::from_secs(60), vec![Box::new(Allow)])
            .unwrap()
    }

    fn header(request: &cidf::http::Request, name: &str) -> Option<String> {
        request
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }

    #[test]
    fn the_scheme_selects_the_credential_header_and_only_that_credential_is_sent() {
        // Unique variable names: parallel tests and ambient provider tokens cannot collide; values are ASCII-graphic
        // per token() rules. The other provider's token (a decoy) never appears in the request.
        for (auth, lookup, name, value) in [
            (
                BridgeAuth::Token,
                "CFRG_BRIDGE_TEST_TOKEN_A",
                "authorization",
                "token s3cr3t-test-value",
            ),
            (
                BridgeAuth::PrivateToken,
                "CFRG_BRIDGE_TEST_TOKEN_B",
                "private-token",
                "s3cr3t-test-value",
            ),
        ] {
            std::env::set_var(lookup, "s3cr3t-test-value");
            std::env::set_var("CFRG_BRIDGE_TEST_TOKEN_DECOY", "decoy-value");
            let request = BridgeRequest {
                origin: "https://forge.example".into(),
                token_env: lookup,
                auth,
                method: BridgeMethod::Get,
                path: "/api/v1/repos/team/project".into(),
                body: None,
            };
            let server = fake(200, "{}");
            transport(&server).execute(&request).unwrap();
            let seen = server.seen.lock().unwrap();
            let sent = &seen[0].1;
            assert_eq!(sent.url, "https://forge.example/api/v1/repos/team/project");
            assert_eq!(header(sent, name).as_deref(), Some(value));
            assert_eq!(header(sent, "accept").as_deref(), Some("application/json"));
            let other = if name == "authorization" {
                "private-token"
            } else {
                "authorization"
            };
            assert_eq!(header(sent, other), None);
            assert!(sent
                .headers
                .iter()
                .all(|(k, v)| !v.contains("decoy-value") && !k.contains(lookup)));
            std::env::remove_var(lookup);
            std::env::remove_var("CFRG_BRIDGE_TEST_TOKEN_DECOY");
        }
    }

    #[test]
    fn the_client_keeps_what_the_curl_flags_said() {
        let s = settings(EXCHANGE);
        assert!(s.https_only, "--proto =https");
        assert_eq!(s.redirects, cidf::http::Redirects::None);
        assert!(!s.ambient_proxy);
        assert_eq!(s.connect_timeout, Some(Duration::from_secs(10)));
        assert_eq!(s.timeout, Duration::from_secs(30), "--max-time");
        assert_eq!(s.limit, 4 * 1024 * 1024, "--max-filesize");
    }

    #[test]
    fn a_body_makes_a_json_request_with_the_method_of_the_call() {
        std::env::set_var("CFRG_BRIDGE_TEST_TOKEN_C", "t");
        let request = BridgeRequest {
            method: BridgeMethod::Patch,
            body: Some(serde_json::json!({"state": "closed"})),
            token_env: "CFRG_BRIDGE_TEST_TOKEN_C",
            ..get("CFRG_BRIDGE_TEST_TOKEN_C")
        };
        let server = fake(200, "{}");
        transport(&server).execute(&request).unwrap();
        let seen = server.seen.lock().unwrap();
        assert_eq!(seen[0].1.method, cidf::http::Method::Patch);
        assert_eq!(
            seen[0].1.body.as_deref(),
            Some(br#"{"state":"closed"}"#.as_slice())
        );
        assert_eq!(
            header(&seen[0].1, "content-type").as_deref(),
            Some("application/json")
        );
    }

    #[test]
    fn only_the_exact_status_is_success_and_nothing_is_retried() {
        std::env::set_var("CFRG_BRIDGE_TEST_TOKEN_D", "t");
        let get = || get("CFRG_BRIDGE_TEST_TOKEN_D");
        let post = || BridgeRequest {
            method: BridgeMethod::Post,
            body: Some(serde_json::json!({})),
            ..get()
        };
        // 201 for a POST, 200 for the rest.
        assert!(transport(&fake(201, "{}")).execute(&post()).is_ok());
        assert!(transport(&fake(200, "{}")).execute(&get()).is_ok());
        // 200 for a POST and 201 for a GET are failures, as is every other status, and the answer's body stays out of the error.
        let wrong = fake(200, "{\"secret\":1}");
        let error = transport(&wrong).execute(&post()).unwrap_err().to_string();
        assert_eq!(
            error,
            "Bridge API POST failed with HTTP 200; no automatic retry"
        );
        assert!(transport(&fake(201, "{}")).execute(&get()).is_err());
        let failing = fake(500, "boom");
        let error = transport(&failing).execute(&get()).unwrap_err().to_string();
        assert_eq!(
            error,
            "Bridge API GET failed with HTTP 500; no automatic retry"
        );
        assert_eq!(failing.seen.lock().unwrap().len(), 1, "no retry");
        assert!(transport(&fake(200, "not json")).execute(&get()).is_err());
    }

    #[test]
    fn requests_are_paced_a_second_apart_and_counted_to_200() {
        std::env::set_var("CFRG_BRIDGE_TEST_TOKEN_E", "t");
        let server = fake(200, "{}");
        let mut transport = transport(&server);
        transport.execute(&get("CFRG_BRIDGE_TEST_TOKEN_E")).unwrap();
        transport.execute(&get("CFRG_BRIDGE_TEST_TOKEN_E")).unwrap();
        let seen = server.seen.lock().unwrap();
        assert!(seen[1].0.duration_since(seen[0].0) >= Duration::from_millis(990));
        drop(seen);
        // The budget is spent: the 201st request is refused before anything is sent.
        transport.count = 200;
        let error = transport
            .execute(&get("CFRG_BRIDGE_TEST_TOKEN_E"))
            .unwrap_err();
        assert_eq!(error.to_string(), "Bridge API request budget exhausted");
        assert_eq!(server.seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn the_deadline_ends_the_transport_before_a_request_is_sent() {
        std::env::set_var("CFRG_BRIDGE_TEST_TOKEN_F", "t");
        let server = fake(200, "{}");
        let mut transport = HttpTransport::with_http(
            server.clone(),
            Duration::from_millis(1),
            vec![Box::new(Allow)],
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let error = transport
            .execute(&get("CFRG_BRIDGE_TEST_TOKEN_F"))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Command interrupted or total deadline exceeded"
        );
        assert!(server.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn refusal_precedes_credential_lookup_and_network() {
        // The token variable does not exist, yet refusal (not a credential
        // error) must surface: the gate runs before credential lookup, and
        // nothing is sent.
        let mut transport =
            HttpTransport::new(Duration::from_secs(5), vec![Box::new(Deny)]).unwrap();
        let error = transport
            .execute(&get("CFRG_BRIDGE_MISSING_TOKEN"))
            .unwrap_err();
        assert_eq!(error.to_string(), "Bridge request outside authorized scope");
    }

    #[test]
    fn empty_policies_refuse_everything_and_lookup_survives_allow() {
        let mut transport = HttpTransport::new(Duration::from_secs(5), Vec::new()).unwrap();
        assert!(transport.execute(&get("CFRG_BRIDGE_TOKEN")).is_err());
        let mut transport =
            HttpTransport::new(Duration::from_secs(5), vec![Box::new(Allow)]).unwrap();
        // Allowed through the gate, then refused at credential lookup
        // instead of sending anything: lookup still enforced after the gate.
        let error = transport
            .execute(&get("CFRG_BRIDGE_MISSING_TOKEN"))
            .unwrap_err();
        assert_eq!(error.to_string(), "Set CFRG_BRIDGE_MISSING_TOKEN");
    }

    #[test]
    fn path_hygiene_rejects_tricks() {
        for bad in [
            "",
            "relative/path",
            "/api/../escape",
            "/api//double",
            "/api/./dot",
            "/api/back\\slash",
            "/api/with space",
            "/api/with\nnewline",
        ] {
            assert!(reject_path_tricks(bad).is_err(), "{bad:?}");
        }
        assert!(reject_path_tricks("/api/v4/projects/42").is_ok());
    }
}
