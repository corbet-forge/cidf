//! `cfrg resolve`: run bounded store probes for a validated clmr request and
//! emit the JSON response or rendered git config. Plus `cfrg
//! credential-helper`, the git-credential `get` responder reading tokens
//! from per-job env only.
use cfrgc::status::StatusTarget;
use cfrgl::{process::Runner, Environment, Result};
use cidf::http::{Client, Http, Method, Redirects, Request as Wire, Roots, Settings};
use clmr::{Outcome, PrimarySource, Prober, RefKind, Request, Store};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

/// Config keys that must never appear in a probed filesystem repository.
/// Lowercase substring match over a size-capped config read.
const FORBIDDEN_CONFIG_KEYS: &[&str] = &[
    "hookspath",
    "fsmonitor",
    "sshcommand",
    "askpass",
    "include",
    "alternates",
    "partialclone",
    "promisor",
];

pub fn run_resolve(request_path: PathBuf, emit: &str) -> Result<()> {
    if emit != "json" && emit != "gitconfig" {
        return Err("resolve --emit accepts json or gitconfig".into());
    }
    let mut request: Request = serde_json::from_slice(&std::fs::read(request_path)?)?;
    request.validate()?;
    let root = std::env::current_dir()?;
    enrich_primaries(&mut request);
    let prober = CliProber {
        stores: request.stores.clone(),
        timeout_secs: request.timeout_secs,
        canonical_base: request.canonical_base.clone(),
        root,
    };
    let response = clmr::select(&request, &prober)?;
    match emit {
        "json" => println!("{}", serde_json::to_string_pretty(&response)?),
        _ => print!("{}", response.git_config),
    }
    Ok(())
}

/// Fill unknown primaries for moving refs from the declared redirect
/// authority (explicit request primaries win; pinned refs skip lookup).
/// Every lookup failure leaves null (canonical fallback), never guessed.
fn enrich_primaries(request: &mut Request) {
    let Some(source) = request.primary_source.clone() else {
        return;
    };
    // Read the declared file once. Never fall back to a network lookup when
    // a declared file is missing or malformed: unknown stays on the pointer.
    let placement = source.placement_file.as_ref().and_then(|path| {
        let file = std::fs::File::open(path).ok()?;
        let mut bytes = Vec::new();
        file.take(1_048_577).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 1_048_576 {
            return None;
        }
        let placement: clmr::Placement = serde_json::from_slice(&bytes).ok()?;
        placement.validate().ok()?;
        Some(placement)
    });
    for repo in &mut request.repositories {
        if repo.primary.is_some() {
            continue;
        }
        if !matches!(repo.r#ref, RefKind::Moving(_)) {
            continue;
        }
        if source.placement_file.is_some() {
            repo.primary = placement
                .as_ref()
                .and_then(|p| source.identities.get(p.primary(&repo.path)).cloned());
            continue;
        }
        let bound = source.timeout_secs.min(request.timeout_secs).max(1);
        if let Some(identity) = lookup_primary(&source, &repo.path, bound) {
            repo.primary = Some(identity);
        }
    }
}

/// Bounded unauthenticated HEAD at the exact canonical repo URL. Returns the
/// mapped identity iff the 302 Location equals an allowlisted
/// `<base>/<path>` exactly. Anything else (timeout, denial, malformed,
/// unknown base) yields unknown. No authorization is ever sent; the target
/// is never contacted (no redirect followed); no payload is read.
fn lookup_primary(source: &PrimarySource, path: &str, bound_secs: u64) -> Option<String> {
    let url = format!("{}/{path}", source.pointer_base);
    if url.contains('@') || url.contains(['?', '#', ' ', '\t', '\n', '\0']) {
        return None;
    }
    let bound = bound_secs.max(1);
    let client = Client::with(settings(
        source.pointer_base.starts_with("https://"),
        Redirects::None,
        10,
        bound,
        HEAD_LIMIT,
    ));
    let answer = client.send(&Wire::new(Method::Head, url.clone())).ok()?;
    // Only the status and the `Location` are ever read (bodies never touched). A relative Location is resolved against
    // the request URL; the redirect may legally contain spaces.
    let raw = answer.header("location").filter(|l| !l.is_empty())?;
    if answer.status != 302 {
        return None;
    }
    let location = cidf::url::join(&url, raw)?;
    // Exact match only: allowlisted base + the requested path, nothing else.
    for (base, identity) in &source.identities {
        if location == format!("{base}/{path}") {
            return Some(identity.clone());
        }
    }
    None
}

/// The largest answer a probe reads (curl's `--max-filesize 4194304`).
const PROBE_LIMIT: u64 = 4 * 1024 * 1024;
/// A HEAD has no body to read; this only bounds a server that sends one anyway.
const HEAD_LIMIT: u64 = 64 * 1024;

/// The client of one probe: no credential outside the request, no proxy and no netrc from the environment (curl ran with
/// `--disable --no-netrc` and an environment of four names), the system's certificates, `https_only` unless the store's own
/// address is plain HTTP, `connect` seconds to open and `bound` seconds for the exchange.
fn settings(
    https_only: bool,
    redirects: Redirects,
    connect: u64,
    bound: u64,
    limit: u64,
) -> Settings {
    // Every field that matters here is named; any later field takes its hermetic value from cidf.
    Settings {
        user_agent: cfrgf::agent::user_agent(),
        timeout: Duration::from_secs(bound),
        connect_timeout: Some(Duration::from_secs(connect)),
        limit,
        redirects,
        https_only,
        ambient_proxy: false,
        roots: Roots::System,
        ..Settings::hermetic()
    }
}

struct CliProber {
    stores: Vec<Store>,
    timeout_secs: u64,
    canonical_base: String,
    root: PathBuf,
}

impl Prober for CliProber {
    fn probe(&self, store: usize, path: &str, need: &RefKind) -> Outcome {
        let Some(target) = self.stores.get(store) else {
            return Outcome::Error;
        };
        match target.kind {
            clmr::StoreKind::HttpForge => self.http_probe(target, path, need),
            clmr::StoreKind::Filesystem => self.fs_probe(target, path, need),
        }
    }

    fn canonical_reachable(&self, path: &str) -> Option<bool> {
        canonical_reachable(&self.canonical_base, path, self.timeout_secs)
    }
}

/// Does the canonical pointer, and the primary forge it points at, answer for
/// this repository right now? One bounded, UNAUTHENTICATED GET of the smart
/// HTTP advertisement, following at most two redirects (the pointer redirects
/// or proxies to the primary), with no credential, cookie or netrc anywhere in
/// the request, so the primary host never receives anything of ours. The
/// answer is only liveness: a 2xx/3xx/4xx status (a private repository
/// answers 401 or 404 anonymously) means the path is up, while a transport
/// failure, a timeout, a server error and 429 (the Workers quota answer, as on
/// 2026-10-07) mean it is down. `None` when the probe itself could not run, so
/// an unusable probe never changes a routing.
fn canonical_reachable(base: &str, path: &str, bound_secs: u64) -> Option<bool> {
    let url = format!("{base}/{path}.git/info/refs?service=git-upload-pack");
    if url.contains('@') || url.contains(['#', ' ', '\t', '\n', '\0']) {
        return None;
    }
    let bound = bound_secs.clamp(1, 30);
    // A failed exchange (connection refused, DNS failure, timeout, a redirect that is refused or one too many) is the
    // pointer being down. Only an unusable address is "unknown".
    let Ok(status) = canonical_status(base, &url, bound) else {
        return Some(false);
    };
    Some(!(status == 429 || status >= 500))
}

/// The status of the pointer's advertisement after at most two redirects, every redirect target HTTPS. An HTTPS pointer
/// is one client that refuses anything else; a plain-HTTP pointer (a test loopback, an old install) gets its first hop
/// on a client that allows HTTP, and whatever it redirects to on one that does not.
fn canonical_status(base: &str, url: &str, bound: u64) -> cidf::Result<u16> {
    let request = Wire::new(Method::Get, url.to_owned());
    if base.starts_with("https://") {
        let client = Client::with(settings(
            true,
            Redirects::Follow(2),
            5,
            bound,
            PROBE_LIMIT / 4,
        ));
        return Ok(client.send(&request)?.status);
    }
    let first =
        Client::with(settings(false, Redirects::None, 5, bound, PROBE_LIMIT / 4)).send(&request)?;
    let target = match (first.status, first.header("location")) {
        (301 | 302 | 303 | 307 | 308, Some(location)) => cidf::url::join(url, location)
            .ok_or_else(|| cidf::Error::Address(format!("redirect from {url} to {location}")))?,
        _ => return Ok(first.status),
    };
    let rest = Client::with(settings(
        true,
        Redirects::Follow(1),
        5,
        bound,
        PROBE_LIMIT / 4,
    ));
    Ok(rest.send(&Wire::new(Method::Get, target))?.status)
}

/// Credential posture for one store probe. A token is used only when a
/// valid reference names a set, well-formed value; otherwise the probe is
/// anonymous (public jobs carry no token). Malformed references or values
/// fail closed instead of silently downgrading.
enum Credential {
    Token(String),
    Anonymous,
}

fn credential_for(store: &Store) -> Result<Credential> {
    let Some(name) = store.credential_env.as_deref() else {
        return Ok(Credential::Anonymous);
    };
    if !name.starts_with("CFRG_RESOLVER_")
        || !name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err("Invalid resolver credential reference".into());
    }
    match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => Ok(Credential::Anonymous),
        Err(std::env::VarError::NotUnicode(_)) => Err("Invalid resolver credential".into()),
        Ok(token) => {
            if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
                return Err("Invalid resolver credential".into());
            }
            Ok(Credential::Token(token))
        }
    }
}

fn token_from(env_name: &str) -> Result<String> {
    if !env_name.starts_with("CFRG_RESOLVER_")
        || !env_name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err("Invalid resolver credential reference".into());
    }
    let token = std::env::var(env_name).map_err(|error| match error {
        std::env::VarError::NotPresent => "Missing resolver credential".to_string(),
        std::env::VarError::NotUnicode(_) => "Invalid resolver credential".to_string(),
    })?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Invalid resolver credential".into());
    }
    Ok(token)
}

fn api_path(path: &str, need: &RefKind) -> Option<String> {
    match need {
        RefKind::Pinned(sha) => Some(cfgj::STATUS.commit_path(path, sha)),
        RefKind::Moving(gitref) => {
            let (api, name) = gitref
                .strip_prefix("refs/heads/")
                .map(|b| ("branches", b))
                .or_else(|| gitref.strip_prefix("refs/tags/").map(|t| ("tags", t)))?;
            Some(format!(
                "/api/v1/repos/{path}/{api}/{}",
                cidf::url::encode(name)
            ))
        }
    }
}

impl CliProber {
    fn http_probe(&self, store: &Store, path: &str, need: &RefKind) -> Outcome {
        // Only the Forgejo probe kind exists. Anything else is skipped here
        // (no hit, never guessed via ls-remote: ls-remote cannot prove a
        // pinned commit exists).
        if store.provider.as_deref() != Some("forgejo") {
            return Outcome::Unsupported;
        }
        let Some(suffix) = api_path(path, need) else {
            return Outcome::Unsupported;
        };
        let credential = match credential_for(store) {
            Ok(credential) => credential,
            Err(_) => return Outcome::Error,
        };
        // Authenticated only with a set, well-formed token: an anonymous probe sends no Authorization header at all.
        let mut request = Wire::new(Method::Get, format!("{}{suffix}", store.location))
            .header("Accept", "application/json");
        if let Credential::Token(token) = credential {
            request = request.header("Authorization", format!("token {token}"));
        }
        let client = Client::with(settings(
            store.location.starts_with("https://"),
            Redirects::None,
            10,
            self.timeout_secs.max(1),
            PROBE_LIMIT,
        ));
        // Never print bodies or transport diagnostics: they may carry credential-bearing input. Only the status class
        // leaves this fn.
        let answer = match client.send(&request) {
            Ok(answer) => answer,
            Err(_) => return Outcome::Error,
        };
        match answer.status {
            200 => (),
            404 => return Outcome::Miss,
            401 | 403 => return Outcome::Denied,
            _ => return Outcome::Error,
        }
        let body: serde_json::Value = match serde_json::from_slice(&answer.body).ok() {
            Some(body) => body,
            None => return Outcome::Error,
        };
        let hit = match need {
            RefKind::Pinned(sha) => body.get("sha").and_then(|v| v.as_str()) == Some(sha.as_str()),
            RefKind::Moving(gitref) => {
                let name = gitref
                    .strip_prefix("refs/heads/")
                    .or_else(|| gitref.strip_prefix("refs/tags/"))
                    .unwrap_or_default();
                body.get("name").and_then(|v| v.as_str()) == Some(name)
            }
        };
        if hit {
            Outcome::Hit
        } else {
            Outcome::Miss
        }
    }

    fn fs_probe(&self, store: &Store, path: &str, need: &RefKind) -> Outcome {
        let root = Path::new(&store.location);
        let canonical_root = match root.canonicalize() {
            Ok(canonical) => canonical,
            Err(_) => return Outcome::Error,
        };
        // The contract probes exactly `{root}/{path}.git`: the same
        // repository the renderer emits as `via`. No fallback form exists,
        // so presence and emission can never designate different repos.
        match self.fs_candidate(&canonical_root, root, &format!("{path}.git"), need) {
            Some(outcome) => outcome,
            None => Outcome::Miss,
        }
    }

    /// `None` = candidate absent; `Some` = definitive answer.
    fn fs_candidate(
        &self,
        canonical_root: &Path,
        root: &Path,
        candidate: &str,
        need: &RefKind,
    ) -> Option<Outcome> {
        let joined = root.join(candidate);
        // Reject every symlink on the resolved chain before touching git.
        let mut prefix = PathBuf::from(root);
        let Ok(relative) = joined.strip_prefix(root) else {
            return Some(Outcome::Miss);
        };
        for component in relative.components() {
            prefix.push(component);
            match std::fs::symlink_metadata(&prefix) {
                Ok(meta) if meta.file_type().is_symlink() => return Some(Outcome::Miss),
                Ok(_) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
                Err(_) => return Some(Outcome::Error),
            }
        }
        let canonical = match joined.canonicalize() {
            Ok(canonical) => canonical,
            Err(_) => return None,
        };
        if !canonical.starts_with(canonical_root) {
            return Some(Outcome::Miss);
        }
        // Git metadata symlinks would redirect the probe outside the
        // chain verified above; confinement claims cover these explicitly.
        for guarded in ["config", "objects", "HEAD"] {
            match std::fs::symlink_metadata(canonical.join(guarded)) {
                Ok(meta) if meta.file_type().is_symlink() => return Some(Outcome::Miss),
                Ok(_) => (),
                Err(_) => return Some(Outcome::Miss),
            }
        }
        if !canonical.join("objects").is_dir() || !canonical.join("HEAD").is_file() {
            return Some(Outcome::Miss);
        }
        // Promisor/lazy content must never satisfy a probe.
        if canonical.join("objects/info/alternates").exists() {
            return Some(Outcome::Miss);
        }
        // Config read errors fail closed (pointer), never blind probing.
        match std::fs::metadata(canonical.join("config")) {
            Ok(meta) if meta.len() <= 65536 => (),
            _ => return Some(Outcome::Miss),
        }
        match std::fs::read_to_string(canonical.join("config")) {
            Ok(text) => {
                let lower = text.to_ascii_lowercase();
                if FORBIDDEN_CONFIG_KEYS.iter().any(|key| lower.contains(key)) {
                    return Some(Outcome::Miss);
                }
            }
            Err(_) => return Some(Outcome::Miss),
        }
        // Inherited Git settings (notably GIT_CONFIG_COUNT/KEY_n/VALUE_n)
        // would bypass the hardened config below: drop ALL GIT_* first.
        let mut environment: Environment = std::env::vars_os().collect();
        environment.retain(|key, _| !key.to_string_lossy().starts_with("GIT_"));
        for (key, value) in [
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_LFS_SKIP_SMUDGE", "1"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_PROTOCOL_FROM_USER", "0"),
            ("LC_ALL", "C"),
        ] {
            environment.insert(key.into(), value.into());
        }
        let runner = match Runner::new(
            self.root.clone(),
            environment,
            Duration::from_secs(self.timeout_secs),
        ) {
            Ok(runner) => runner.with_stderr_events().without_child_stderr(),
            Err(_) => return Some(Outcome::Error),
        };
        let dir = canonical.display().to_string();
        let mut argv = vec![
            "git".to_owned(),
            "-c".into(),
            "core.hooksPath=/dev/null".into(),
            "-c".into(),
            "protocol.file.allow=never".into(),
            "-c".into(),
            format!("safe.directory={dir}"),
            "--git-dir".into(),
            dir,
        ];
        match need {
            RefKind::Pinned(sha) => {
                // `-t` plus exact output: `-e` proves any object exists
                // (blob included), but a pinned fetch needs a commit.
                argv.extend(["cat-file".into(), "-t".into(), sha.clone()]);
            }
            RefKind::Moving(gitref) => {
                argv.extend(["show-ref".into(), "--verify".into(), gitref.clone()]);
            }
        }
        match runner.run(&argv, true) {
            Ok(output) => match need {
                RefKind::Pinned(_) if output == "commit" => Some(Outcome::Hit),
                RefKind::Pinned(_) => Some(Outcome::Miss),
                RefKind::Moving(_) => Some(Outcome::Hit),
            },
            Err(error) => {
                let message = error.to_string();
                if message.contains("timed out")
                    || message.contains("deadline exceeded")
                    || message.contains("interrupted")
                {
                    Some(Outcome::Error)
                } else {
                    Some(Outcome::Miss)
                }
            }
        }
    }
}

/// Git credential helper protocol: `cfrg credential-helper --env E
/// --expect-origin O [--username U] get`. Only `get` is answered; `store`
/// and `erase` are no-ops. The token travels env -> stdout only, never
/// argv/log/config, and only for the exact normalized origin.
pub fn run_credential_helper(
    env: String,
    expect_origin: String,
    username: Option<String>,
    action: String,
) -> Result<()> {
    if action != "get" {
        return Ok(());
    }
    let expected = clmr::normalize_origin(&expect_origin)
        .ok_or_else(|| "Invalid credential helper origin".to_string())?;
    let mut input = Vec::new();
    std::io::stdin()
        .take(65537)
        .read_to_end(&mut input)
        .map_err(|_| "Cannot read credential request".to_string())?;
    if input.len() > 65536 {
        return Err("Credential request too large".into());
    }
    let text = String::from_utf8(input).map_err(|_| "Invalid credential request".to_string())?;
    let mut protocol = None;
    let mut host = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "protocol" => protocol = Some(value.trim().to_owned()),
            "host" => host = Some(value.trim().to_owned()),
            _ => (),
        }
    }
    let actual = clmr::normalize_origin(&format!(
        "{}://{}",
        protocol.as_deref().unwrap_or_default(),
        host.as_deref().unwrap_or_default()
    ))
    .ok_or_else(|| "Invalid credential request origin".to_string())?;
    if actual != expected {
        return Err("Credential helper refuses foreign origin".into());
    }
    let token = token_from(&env)?;
    if let Some(user) = username {
        if !clmr::valid_username(&user) {
            return Err("Invalid credential helper username".into());
        }
        println!("username={user}");
    }
    // Token to stdout: git's pipe, not a log. Nothing else prints it.
    println!("password={token}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A loopback server that answers each connection with the next canned response.
    fn serve(responses: Vec<String>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0; 4096];
                let size = stream.read(&mut buffer).unwrap_or(0);
                requests.push(String::from_utf8_lossy(&buffer[..size]).into_owned());
                let _ = stream.write_all(response.as_bytes());
            }
            requests
        });
        (port, handle)
    }

    #[test]
    fn a_ref_name_is_encoded_as_encode_segment_did_on_every_name_the_request_allows() {
        // The reference is the removed `encode_segment`: only `/` and `+` were encoded. Request validation lets a ref name
        // through only if it is made of ASCII letters and digits and `/._-+`; on that alphabet `cidf::url::encode` is the
        // same function. Every string of up to three characters of it, and some real names:
        fn old(value: &str) -> String {
            value
                .bytes()
                .map(|b| match b {
                    b'/' => "%2F".to_owned(),
                    b'+' => "%2B".to_owned(),
                    _ => (b as char).to_string(),
                })
                .collect()
        }
        let alphabet: Vec<char> = ('a'..='z')
            .chain('A'..='Z')
            .chain('0'..='9')
            .chain("/._-+".chars())
            .collect();
        let mut names = vec![String::new()];
        let mut level = vec![String::new()];
        for _ in 0..3 {
            level = level
                .iter()
                .flat_map(|prefix| alphabet.iter().map(move |c| format!("{prefix}{c}")))
                .collect();
            names.extend(level.iter().cloned());
        }
        for name in ["feature/a+b", "release-1.2.3", "v1.0.0+build.5", "x/y/z_w"] {
            names.push(name.to_owned());
        }
        for name in &names {
            assert_eq!(cidf::url::encode(name), old(name), "{name}");
        }
        assert_eq!(cidf::url::encode("feature/a+b"), "feature%2Fa%2Bb");
        assert_eq!(
            api_path(
                "acme/widget",
                &RefKind::Moving("refs/heads/feature/a+b".into())
            )
            .unwrap(),
            "/api/v1/repos/acme/widget/branches/feature%2Fa%2Bb"
        );
    }

    #[test]
    fn the_probe_client_keeps_what_the_curl_flags_said() {
        let s = settings(true, Redirects::None, 10, 7, PROBE_LIMIT);
        assert!(s.https_only, "--proto =https");
        assert_eq!(s.redirects, Redirects::None, "no --location");
        assert!(
            !s.ambient_proxy,
            "--disable and an environment of four names"
        );
        assert_eq!(s.connect_timeout, Some(Duration::from_secs(10)));
        assert_eq!(s.timeout, Duration::from_secs(7), "--max-time");
        assert_eq!(s.limit, 4 * 1024 * 1024, "--max-filesize");
        assert!(matches!(s.roots, Roots::System));
    }

    #[test]
    fn a_plain_http_pointer_may_redirect_only_to_https() {
        let (port, server) = serve(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        ]);
        let base = format!("http://127.0.0.1:{port}");
        let url = format!("{base}/a/b.git/info/refs?service=git-upload-pack");
        assert_eq!(canonical_status(&base, &url, 5).unwrap(), 200);
        let requests = server.join().unwrap();
        assert!(
            requests[0].starts_with("GET /a/b.git/info/refs?service=git-upload-pack "),
            "{}",
            requests[0]
        );
        assert!(!requests[0].to_ascii_lowercase().contains("authorization"));

        // a redirect to plain http is refused, as `--proto-redir =https` did
        let (port, server) = serve(vec![format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )]);
        let base = format!("http://127.0.0.1:{port}");
        let url = format!("{base}/a/b.git/info/refs?service=git-upload-pack");
        assert!(canonical_status(&base, &url, 5).is_err());
        server.join().unwrap();
        // and a pointer that cannot be reached is down, not unknown
        assert_eq!(
            canonical_reachable("http://127.0.0.1:1", "a/b", 5),
            Some(false)
        );
        assert_eq!(canonical_reachable("https://u@h", "a/b", 5), None);
    }

    #[test]
    fn the_primary_lookup_reads_the_302_without_following_it() {
        let (port, server) = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: /acme/widget\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        ]);
        let base = format!("http://127.0.0.1:{port}");
        let source = PrimarySource {
            pointer_base: base.clone(),
            identities: [(base.clone(), "forgejo".to_owned())].into(),
            ..serde_json::from_value(serde_json::json!({
                "pointer_base": "x", "identities": {}
            }))
            .unwrap()
        };
        // a relative Location resolves against the request URL, which is the allowlisted base plus the path
        assert_eq!(
            lookup_primary(&source, "acme/widget", 5).as_deref(),
            Some("forgejo")
        );
        let requests = server.join().unwrap();
        assert!(
            requests[0].starts_with("HEAD /acme/widget "),
            "{}",
            requests[0]
        );
    }
}
