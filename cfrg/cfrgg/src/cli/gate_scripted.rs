//! The gate's GitHub calls against a scripted GitHub, in process: `gate::transport` hands out the `Http` installed on the
//! test's thread (so tests run in parallel), `gate::say` hands the result lines to the test. What the tests used to do with
//! a fake `curl` on `PATH` (`tests/it/gate_create.rs`, `tests/it/gate_rename.rs`) they do here with a fake `Http`; the
//! assertions are the same ones. No network.
use crate::cli::gate::{self, Options};
use cidf::http::{Http, Method, Request, Response};
use clap::Parser;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Once},
    time::{SystemTime, UNIX_EPOCH},
};

thread_local! {
    static HTTP: RefCell<Option<Arc<dyn Http>>> = const { RefCell::new(None) };
    static OUT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// The transport installed for this thread, if any.
pub(crate) fn installed() -> Option<Arc<dyn Http>> {
    HTTP.with(|h| h.borrow().clone())
}

/// Keeps `line` for the test when this thread captures; false when it does not.
pub(crate) fn captured(line: &str) -> bool {
    OUT.with(|o| match o.borrow_mut().as_mut() {
        Some(lines) => {
            lines.push(line.to_owned());
            true
        }
        None => false,
    })
}

/// One request as the scripted GitHub saw it.
#[derive(Clone)]
struct Seen {
    /// `METHOD url`
    line: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

/// A GitHub that answers by method and path. `script`: lines `METHOD path status body` (the path is what follows
/// `https://api.example`; any other address is matched whole; `* *` matches every request); the first matching line answers; a request no line matches
/// fails like a transport that gave no answer. `headers` ride on every answer.
struct Scripted {
    script: String,
    headers: Vec<(String, String)>,
    log: Mutex<Vec<Seen>>,
}

impl Http for Scripted {
    fn send(&self, request: &Request) -> cidf::Result<Response> {
        self.log.lock().unwrap().push(Seen {
            line: format!("{} {}", request.method.as_str(), request.url),
            headers: request.headers.clone(),
            body: request.body.clone(),
        });
        let path = request
            .url
            .strip_prefix("https://api.example")
            .unwrap_or(&request.url);
        let prefix = format!("{} {path} ", request.method.as_str());
        let line = self
            .script
            .lines()
            .find(|l| l.starts_with(&prefix) || l.starts_with("* * "))
            .ok_or_else(|| cidf::Error::Transport {
                kind: cidf::TransportKind::Other,
                detail: "no scripted answer".into(),
            })?;
        let rest = line.strip_prefix(&prefix).unwrap_or(&line[4..]);
        let mut fields = rest.splitn(2, ' ');
        let status = fields.next().unwrap_or("0").parse().unwrap_or(0);
        Ok(Response {
            status,
            headers: self.headers.clone(),
            body: fields.next().unwrap_or("").as_bytes().to_vec(),
            url: request.url.clone(),
        })
    }
}

/// The scripted GitHub of one test.
struct Github(Arc<Scripted>);

impl Github {
    fn script(script: &str) -> Self {
        Self::answering(script, &[])
    }

    fn answering(script: &str, headers: &[(&str, &str)]) -> Self {
        let scripted = Arc::new(Scripted {
            script: script.to_owned(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            log: Mutex::new(Vec::new()),
        });
        HTTP.with(|h| *h.borrow_mut() = Some(scripted.clone()));
        Github(scripted)
    }

    /// `METHOD url` per request so far.
    fn log(&self) -> Vec<String> {
        self.0
            .log
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.line.clone())
            .collect()
    }

    fn seen(&self) -> Vec<Seen> {
        self.0.log.lock().unwrap().clone()
    }
}

impl Drop for Github {
    fn drop(&mut self) {
        HTTP.with(|h| *h.borrow_mut() = None);
    }
}

/// The credential variable of these tests: set once, shared, never changed.
const TOKEN_ENV: &str = "CFRG_GATE_SCRIPTED_TOKEN";

/// The key of the sync hint of these tests.
const HINT_KEY_ENV: &str = "CFRG_GATE_SCRIPTED_HINT_KEY";

fn token() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::env::set_var(TOKEN_ENV, "dummy");
        std::env::set_var(HINT_KEY_ENV, "k");
        // the git children of a flush read no configuration of the person who runs the tests
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
    });
}

/// What `cfrg gate ...` did: its error text (what the command line prints on stderr) and its result lines.
struct Out {
    error: Option<String>,
    stdout: String,
}

impl Out {
    fn success(&self) -> bool {
        self.error.is_none()
    }

    fn stderr(&self) -> String {
        self.error.clone().unwrap_or_default()
    }

    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.lines().last().unwrap_or(""))
            .unwrap_or_else(|_| panic!("{} {:?}", self.stdout, self.error))
    }

    fn verdict(&self) -> String {
        self.json()["verdict"].as_str().unwrap().to_string()
    }
}

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    options: Options,
}

/// Runs `cfrg gate --config <root>/cfg.json --api https://api.example <args>` in this process, with the credential variable
/// set, unless `with_token` is false.
fn gate_with(root: &Path, with_token: bool, args: &[&str]) -> Out {
    gate_at(root, with_token, None, args)
}

/// `gate_with`, with the destination `origin` of the pushes (`--origin`) when given.
fn gate_at(root: &Path, with_token: bool, origin: Option<&str>, args: &[&str]) -> Out {
    token();
    let config = root.join("cfg.json");
    let token_env = if with_token {
        TOKEN_ENV
    } else {
        "CFRG_GATE_SCRIPTED_NO_TOKEN"
    };
    let mut argv = vec![
        "gate",
        "--config",
        config.to_str().unwrap(),
        "--token-env",
        token_env,
        "--api",
        "https://api.example",
    ];
    if let Some(origin) = origin {
        argv.extend(["--origin", origin]);
    }
    argv.extend(args);
    let options = Cli::try_parse_from(argv).unwrap().options;
    OUT.with(|o| *o.borrow_mut() = Some(Vec::new()));
    let result = gate::run(options);
    let lines = OUT.with(|o| o.borrow_mut().take()).unwrap_or_default();
    Out {
        error: result.err().map(|e| e.to_string()),
        stdout: lines.join("\n"),
    }
}

fn gate(root: &Path, args: &[&str]) -> Out {
    gate_with(root, true, args)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn setup(repos: Value) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::write(
        root.join("cfg.json"),
        json!({
            "repos": repos,
            "state_dir": root.join("state"),
            "paused_dir": root.join("paused"),
            "kill_switch": root.join("kill")
        })
        .to_string(),
    )
    .unwrap();
    (dir, root)
}

// ---- the settings and the request, which the scripted transport does not exercise ----

#[test]
fn the_gate_client_keeps_what_the_curl_flags_said() {
    let s = gate::settings();
    assert!(s.https_only, "--proto =https");
    assert_eq!(s.redirects, cidf::http::Redirects::None, "no --location");
    assert!(
        !s.ambient_proxy,
        "--disable and an environment of four names"
    );
    assert_eq!(s.connect_timeout, Some(std::time::Duration::from_secs(10)));
    assert_eq!(s.timeout, std::time::Duration::from_secs(30), "--max-time");
    assert_eq!(s.limit, 4 * 1024 * 1024, "--max-filesize");
}

#[test]
fn the_credential_is_a_header_of_the_one_request() {
    let get = gate::wire_request("https://api.example", "t0k", "GET", "/repos/o/r", None).unwrap();
    assert_eq!(get.method, Method::Get);
    assert_eq!(get.url, "https://api.example/repos/o/r");
    assert!(get.body.is_none());
    let header = |r: &Request, name: &str| {
        r.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(header(&get, "authorization").as_deref(), Some("token t0k"));
    assert_eq!(header(&get, "accept").as_deref(), Some("application/json"));
    assert_eq!(header(&get, "content-type"), None);
    let patch = gate::wire_request(
        "https://api.example",
        "t0k",
        "PATCH",
        "/repos/o/r",
        Some(&json!({"name": "n"})),
    )
    .unwrap();
    assert_eq!(patch.method, Method::Patch);
    assert_eq!(patch.body.as_deref(), Some(br#"{"name":"n"}"#.as_slice()));
    assert_eq!(
        header(&patch, "content-type").as_deref(),
        Some("application/json")
    );
    for (name, method) in [
        ("PUT", Method::Put),
        ("DELETE", Method::Delete),
        ("POST", Method::Post),
    ] {
        assert_eq!(
            gate::wire_request("https://a", "t", name, "/", None)
                .unwrap()
                .method,
            method
        );
    }
    assert!(gate::wire_request("https://a", "t", "TRACE", "/", None).is_err());
}

#[test]
fn the_notice_keeps_the_environment_proxy_and_sends_no_credential() {
    let s = crate::cli::github_rename::notice_settings();
    assert!(s.ambient_proxy, "curl inherited the whole environment");
    assert!(s.https_only);
    assert_eq!(s.redirects, cidf::http::Redirects::None);
    assert_eq!(s.connect_timeout, Some(std::time::Duration::from_secs(10)));
    assert_eq!(s.timeout, std::time::Duration::from_secs(30));
    let r = crate::cli::github_rename::notice_request("https://notice.example/t", "text");
    assert_eq!(r.method, Method::Post);
    assert_eq!(r.body.as_deref(), Some(b"text".as_slice()));
    assert!(r
        .headers
        .iter()
        .all(|(k, _)| !k.eq_ignore_ascii_case("authorization")));
}

// ---- gate create: GitHub's rate limit (was tests/it/gate_create.rs, fake curl) ----

fn create_setup() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    setup(json!({
        "o/build": {"lane": "build", "source": source},
        "o/bulk": {"lane": "bulk", "source": source}
    }))
}

fn create(root: &Path) -> Out {
    gate(root, &["create", "o/bulk", "--execute"])
}

fn pace_of(root: &Path) -> Value {
    let out = gate(root, &["status"]);
    assert!(out.success(), "{}", out.stderr());
    out.json()["pace"].clone()
}

#[test]
fn a_rate_limit_answer_is_waited_out_exactly_and_the_pace_is_halved() {
    let (_dir, root) = create_setup();
    let github = Github::answering(
        "* * 429 {\"message\":\"You have exceeded a secondary rate limit.\"}\n",
        &[("retry-after", "120")],
    );
    let out = create(&root);
    assert!(!out.success(), "the call fails, so the flush ends");
    assert_eq!(github.log().len(), 1);
    let pace = pace_of(&root);
    let wait = pace["wait_seconds"].as_u64().unwrap();
    assert!(
        (100..=120).contains(&wait),
        "exactly what GitHub said: {pace}"
    );
    assert_eq!(pace["halvings"], 1);
    // The default budgets: 20 an hour and a 600 s gap per repository become 10 and 1200 s, a 300 s creation gap becomes 600 s.
    assert_eq!(pace["pushes_per_hour"], 10);
    assert_eq!(pace["repo_min_gap_secs"], 1200);
    assert_eq!(pace["create_min_gap_secs"], 600);
    // While GitHub's wait runs the gate does not ask GitHub anything at all.
    let again = create(&root);
    assert!(!again.success());
    assert!(again.stdout.contains("GitHub asked to wait"));
    assert_eq!(github.log().len(), 1, "no request went out during the wait");
    // The credential went as a header of that one request, to the address the gate was given.
    let seen = github.seen();
    assert_eq!(seen[0].line, "GET https://api.example/repos/o/bulk");
    assert!(seen[0]
        .headers
        .contains(&("Authorization".into(), "token dummy".into())));
    // The wait and the halving end by themselves: the record of an answer from two hours ago holds nothing.
    let t = now();
    fs::write(
        root.join("paused/pace.json"),
        format!(
            r#"[{{"at":{},"wait_until":{},"cause":"HTTP 429"}}]"#,
            t - 7200,
            t - 7080
        ),
    )
    .unwrap();
    let pace = pace_of(&root);
    assert_eq!(
        (pace["wait_seconds"].clone(), pace["halvings"].clone()),
        (json!(0), json!(0))
    );
    assert_eq!(pace["pushes_per_hour"], 20);
}

#[test]
fn the_primary_limit_is_waited_out_until_its_reset_and_a_plain_refusal_is_no_rate_limit() {
    let (_dir, root) = create_setup();
    let reset = (now() + 300).to_string();
    let _github = Github::answering(
        "* * 403 {\"message\":\"API rate limit exceeded\"}\n",
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", &reset),
        ],
    );
    assert!(!create(&root).success());
    let wait = pace_of(&root)["wait_seconds"].as_u64().unwrap();
    assert!(
        (298..=300).contains(&wait),
        "until x-ratelimit-reset: {wait}"
    );

    let (_dir, root) = create_setup();
    let _github = Github::answering(
        "* * 403 {\"message\":\"Resource not accessible by integration\"}\n",
        &[("x-ratelimit-remaining", "4000")],
    );
    assert!(!create(&root).success());
    assert!(
        !root.join("paused/pace.json").exists(),
        "a permission refusal is an ordinary error"
    );
    let pace = pace_of(&root);
    assert_eq!(
        (pace["wait_seconds"].clone(), pace["halvings"].clone()),
        (json!(0), json!(0))
    );
}

// ---- gate rename and the renames of a flush (was tests/it/gate_rename.rs, fake curl) ----

fn rename_setup() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    setup(json!({"o/new": {"lane": "bulk", "source": source}}))
}

fn rename(root: &Path, execute: bool) -> Out {
    let mut args = vec!["rename", "o/old", "--to", "new"];
    if execute {
        args.push("--execute");
    }
    gate(root, &args)
}

const HERE: &str =
    "GET /repos/o/old 200 {\"full_name\":\"o/old\",\"archived\":false}\nGET /repos/o/new 404 {}\n";

fn only_reads(github: &Github) -> bool {
    github.log().iter().all(|l| l.starts_with("GET "))
}

#[test]
fn a_dry_run_reads_twice_and_writes_nothing() {
    let (_d, root) = rename_setup();
    let github = Github::script(HERE);
    let out = rename(&root, false);
    assert!(out.success(), "{}", out.stderr());
    assert_eq!(out.verdict(), "would rename");
    assert_eq!(github.log().len(), 2);
    assert!(only_reads(&github));
    assert!(!root.join("state/ledger.jsonl").exists());
}

#[test]
fn execute_patches_once_and_counts_the_rename_with_the_creations() {
    let (_d, root) = rename_setup();
    let github = Github::script(&format!(
        "{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\n"
    ));
    let out = rename(&root, true);
    assert!(out.success(), "{}", out.stderr());
    assert_eq!(out.verdict(), "renamed");
    assert_eq!(
        github.log(),
        [
            "GET https://api.example/repos/o/old",
            "GET https://api.example/repos/o/new",
            "PATCH https://api.example/repos/o/old"
        ]
    );
    // The rename is one PATCH with the new name, and the credential is a header of every call.
    let seen = github.seen();
    assert_eq!(
        seen[2].body.as_deref(),
        Some(br#"{"name":"new"}"#.as_slice())
    );
    assert!(seen.iter().all(|s| s
        .headers
        .contains(&("Authorization".into(), "token dummy".into()))));
    let ledger = fs::read_to_string(root.join("state/ledger.jsonl")).unwrap();
    assert!(ledger.contains("\"kind\":\"rename\"") && ledger.contains("\"repo\":\"old\""));
    // the creation gap now holds the next write: a second rename right away is refused, before any write
    let again = rename(&root, true);
    assert!(!again.success());
    assert!(again.stdout.contains("creation gap"));
    assert_eq!(
        github
            .log()
            .iter()
            .filter(|l| l.starts_with("PATCH"))
            .count(),
        1
    );
}

#[test]
fn renames_use_up_the_daily_creation_budget() {
    let (_d, root) = rename_setup();
    fs::create_dir_all(root.join("state")).unwrap();
    let t = now() - 3600;
    let lines: Vec<String> = (0..3)
        .map(|i| json!({"ts": t - i, "kind": "rename", "org": "o", "repo": format!("r{i}"), "lane": "bulk"}).to_string())
        .collect();
    fs::write(root.join("state/ledger.jsonl"), lines.join("\n") + "\n").unwrap();
    let github = Github::script(&format!(
        "{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\n"
    ));
    let out = rename(&root, true);
    assert!(!out.success());
    assert!(out.stdout.contains("daily budget"));
    assert!(only_reads(&github));
}

#[test]
fn an_already_renamed_copy_is_left_alone_and_the_run_is_repeatable() {
    let (_d, root) = rename_setup();
    let github =
        Github::script("GET /repos/o/old 404 {}\nGET /repos/o/new 200 {\"full_name\":\"o/new\"}\n");
    let out = rename(&root, true);
    assert!(out.success());
    assert_eq!(out.verdict(), "already renamed");
    assert!(only_reads(&github));
    assert!(!root.join("state/ledger.jsonl").exists());
}

#[test]
fn a_taken_new_name_an_archived_copy_and_a_missing_copy_write_nothing() {
    let (_d, root) = rename_setup();
    let _github = Github::script("GET /repos/o/old 200 {\"full_name\":\"o/old\"}\nGET /repos/o/new 200 {\"full_name\":\"o/new\"}\n");
    let out = rename(&root, true);
    assert!(!out.success());
    assert_eq!(out.verdict(), "refused");
    let (_d, root) = rename_setup();
    let _github = Github::script("GET /repos/o/old 200 {\"full_name\":\"o/old\",\"archived\":true}\nGET /repos/o/new 404 {}\n");
    assert!(!rename(&root, true).success());
    let (_d, root) = rename_setup();
    let _github = Github::script("GET /repos/o/old 404 {}\nGET /repos/o/new 404 {}\n");
    let out = rename(&root, true);
    assert!(out.success());
    assert_eq!(out.verdict(), "no GitHub copy under either name");
}

#[test]
fn the_kill_switch_and_githubs_wait_stop_even_the_reads() {
    let (_d, root) = rename_setup();
    let github = Github::script(HERE);
    fs::write(root.join("kill"), "").unwrap();
    let out = rename(&root, true);
    assert!(!out.success());
    assert!(out.stdout.contains("kill switch"));
    assert!(github.log().is_empty());
    fs::remove_file(root.join("kill")).unwrap();
    fs::create_dir_all(root.join("paused")).unwrap();
    let t = now();
    fs::write(
        root.join("paused/pace.json"),
        format!(
            r#"[{{"at":{t},"wait_until":{},"cause":"HTTP 429"}}]"#,
            t + 600
        ),
    )
    .unwrap();
    let out = rename(&root, true);
    assert!(!out.success());
    assert!(out.stdout.contains("GitHub asked to wait"));
    assert!(github.log().is_empty());
}

#[test]
fn an_unlisted_pair_and_a_bad_name_are_refused_before_anything_is_read() {
    let (_d, root) = rename_setup();
    let github = Github::script(HERE);
    let out = gate(&root, &["rename", "o/x", "--to", "y"]);
    assert!(!out.success());
    assert!(out.stderr().contains("neither"));
    let out = gate_with(&root, false, &["rename", "o/old", "--to", "a/b"]);
    assert!(!out.success());
    assert!(github.log().is_empty());
}

// The renames list of the gate configuration: `cfrg gate flush` takes due renames first, at the creation pace, and writes the
// end of a batch once into the event log (and posts it once to the notice URL).

fn setup_renames(root: &Path, rows: Value) {
    fs::write(
        root.join("cfg.json"),
        json!({
            "repos": {"o/old": {"lane": "bulk", "source": root.join("source")}},
            "state_dir": root.join("state"),
            "paused_dir": root.join("paused"),
            "kill_switch": root.join("kill"),
            "renames": rows,
            "notice_url": "https://notice.example/topic"
        })
        .to_string(),
    )
    .unwrap();
}

fn flush(root: &Path, execute: bool) -> Value {
    let out = gate(
        root,
        if execute {
            &["flush", "--execute"]
        } else {
            &["flush"]
        },
    );
    assert!(out.success(), "{}", out.stderr());
    out.json()
}

fn events(root: &Path) -> Vec<Value> {
    fs::read_to_string(root.join("events.log")).map_or(vec![], |t| {
        t.lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    })
}

#[test]
fn a_flush_renames_a_due_batch_and_records_its_end_once() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}]),
    );
    fs::write(
        root.join("events.log"),
        "2000-01-01T00:00:00Z o normal -> normal (expected normal)\n",
    )
    .unwrap();
    let script = format!("{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\nPOST https://notice.example/topic 200 ok\n");
    let github = Github::script(&script);
    let report = flush(&root, true);
    let rows = report["flush"].as_array().unwrap();
    assert_eq!(rows[0]["verdict"], "renamed", "{report}");
    assert_eq!(rows[1]["event"], "rename-batch-done");
    assert_eq!(rows[1]["batch"], "A2");
    assert_eq!(rows[1]["notice"]["status"], "200");
    let calls = github.log();
    assert_eq!(calls.iter().filter(|l| l.starts_with("PATCH ")).count(), 1);
    assert_eq!(calls.iter().filter(|l| l.starts_with("POST ")).count(), 1);
    // The notice carries the text of the batch and no credential.
    let notice = github
        .seen()
        .into_iter()
        .find(|s| s.line.starts_with("POST "))
        .unwrap();
    assert_eq!(
        String::from_utf8(notice.body.unwrap()).unwrap(),
        "GitHub rename batch A2 is complete (1 repositories)"
    );
    assert!(notice
        .headers
        .iter()
        .all(|(k, _)| !k.eq_ignore_ascii_case("authorization")));
    let ev = events(&root);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["batch"], "A2");
    assert_eq!(ev[0]["repositories"][0]["to"], "o/new");
    let ledger = fs::read_to_string(root.join("state/ledger.jsonl")).unwrap();
    assert!(ledger.contains("\"rename\""), "{ledger}");
    // A second flush reads nothing, writes nothing and does not repeat the event or the notice.
    let before = github.log().len();
    let again = flush(&root, true);
    assert_eq!(github.log().len(), before, "{again}");
    assert_eq!(events(&root).len(), 1);
}

#[test]
fn a_flush_takes_one_rename_per_creation_gap_and_the_batch_waits() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}, {"from": "o/two", "to": "o/twonew", "batch": "A2"}]),
    );
    let script = format!(
        "{HERE}PATCH /repos/o/old 200 {{\"name\":\"new\"}}\nGET /repos/o/two 200 {{\"full_name\":\"o/two\",\"archived\":false}}\nGET /repos/o/twonew 404 {{}}\n"
    );
    let github = Github::script(&script);
    let report = flush(&root, true);
    let rows = report["flush"].as_array().unwrap();
    assert_eq!(rows[0]["verdict"], "renamed", "{report}");
    assert!(
        rows[1]["verdict"]
            .as_str()
            .unwrap()
            .starts_with("rename held"),
        "{report}"
    );
    assert_eq!(
        github
            .log()
            .iter()
            .filter(|l| l.starts_with("PATCH "))
            .count(),
        1
    );
    assert!(events(&root).is_empty());
}

#[test]
fn a_dry_flush_lists_due_renames_and_asks_github_nothing() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}]),
    );
    let github = Github::script(HERE);
    let report = flush(&root, false);
    assert_eq!(report["flush"][0]["verdict"], "due (dry run: nothing read)");
    assert!(github.log().is_empty());
    assert!(events(&root).is_empty());
}

#[test]
fn the_kill_switch_stops_the_renames_and_the_whole_flush() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "o/new", "batch": "A2"}]),
    );
    fs::create_dir_all(root.join("kill")).unwrap();
    let github = Github::script(HERE);
    let report = flush(&root, true);
    assert!(
        report["flush"][0]["verdict"]
            .as_str()
            .unwrap()
            .starts_with("rename held"),
        "{report}"
    );
    assert!(github.log().is_empty());
}

#[test]
fn a_rename_row_must_stay_in_its_organisation() {
    let (_d, root) = rename_setup();
    setup_renames(
        &root,
        json!([{"from": "o/old", "to": "p/new", "batch": "A2"}]),
    );
    let out = gate_with(&root, false, &["flush"]);
    assert!(!out.success());
    assert!(out.stderr().contains("organisation"));
}

// ---- the tag hint to the forge bridge (was tests/it/gate_flush.rs, fake curl) ----

/// `git` in `dir`, as the fixtures of the flush tests need it.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The forge router keeps relay pull request heads on the copy under `refs/heads/cforge/` (cfrg wiki "Bridge design" §3.3): a flush
/// leaves them alone, does not count them (the repository is in sync afterwards, so it is not pushed again on every flush), never
/// pushes a primary branch of that namespace, and hints the forge bridge about each tag it brought to the copy (R45).
#[test]
fn a_relay_head_on_the_copy_survives_the_flush_and_each_arriving_tag_is_hinted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("dest/o")).unwrap();
    git(root, &["init", "-q", "--bare", "src.git"]);
    git(root, &["init", "-q", "--bare", "dest/o/r.git"]);
    git(root, &["init", "-q", "work"]);
    let work = root.join("work");
    git(&work, &["commit", "-q", "--allow-empty", "-m", "old"]);
    git(
        &work,
        &[
            "push",
            "-q",
            "../dest/o/r.git",
            "HEAD:refs/heads/main",
            "HEAD:refs/heads/cforge/gitlab-7",
        ],
    );
    let relay = git(
        root,
        &["-C", "dest/o/r.git", "rev-parse", "cforge/gitlab-7"],
    );
    git(&work, &["commit", "-q", "--allow-empty", "-m", "new"]);
    git(&work, &["tag", "v1"]);
    git(
        &work,
        &[
            "push",
            "-q",
            "../src.git",
            "HEAD:refs/heads/main",
            "HEAD:refs/heads/cforge/own",
            "refs/tags/v1",
        ],
    );

    // The scripted bridge answers 202 and records the request it was given.
    let bridge = Github::script("POST https://bridge.test/hooks/sync 202 \n");
    fs::write(
        root.join("cfg.json"),
        json!({
            "repos": {"o/r": {"lane": "bulk", "source": root.join("src.git")}},
            "state_dir": root.join("state"),
            "paused_dir": root.join("paused"),
            "kill_switch": root.join("kill"),
            "quiet_fill": false,
            "sync_hint": {"url": "https://bridge.test/hooks/sync", "key_env": HINT_KEY_ENV}
        })
        .to_string(),
    )
    .unwrap();
    let origin = format!("file://{}", root.join("dest").display());
    let flush = |args: &[&str]| -> Value {
        let out = gate_at(root, true, Some(&origin), args);
        assert!(out.success(), "{}", out.stderr());
        out.json()
    };

    flush(&["enqueue", "o/r"]);
    let done = flush(&["flush", "--execute"]);
    assert_eq!(done["flush"][0]["verdict"], "pushed", "{done}");
    assert_eq!(
        done["flush"][0]["sync_hints"],
        json!([{"tag": "v1", "status": 202}])
    );
    let dest = |rev: &str| {
        git(
            root,
            &["-C", "dest/o/r.git", "rev-parse", "--verify", "-q", rev],
        )
    };
    assert_eq!(
        dest("main"),
        git(root, &["-C", "src.git", "rev-parse", "main"])
    );
    assert_eq!(dest("v1"), git(root, &["-C", "src.git", "rev-parse", "v1"]));
    assert_eq!(
        dest("cforge/gitlab-7"),
        relay,
        "the relay head is untouched"
    );
    assert!(
        git(
            root,
            &[
                "-C",
                "dest/o/r.git",
                "for-each-ref",
                "refs/heads/cforge/own"
            ]
        )
        .is_empty(),
        "a primary branch in the relay namespace is never pushed"
    );

    // The hint is the bridge's interface: the body names repository and tag, the signature is its HMAC with the key.
    let seen = bridge.seen();
    assert_eq!(seen.len(), 1, "one tag arrived, one hint");
    assert_eq!(seen[0].line, "POST https://bridge.test/hooks/sync");
    let body = String::from_utf8(seen[0].body.clone().unwrap()).unwrap();
    assert_eq!(body, r#"{"repository":"o/r","tag":"v1"}"#);
    let sig = seen[0]
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-forgejo-signature"))
        .map(|(_, v)| v.clone())
        .unwrap();
    assert!(cfrgl::hmac::verify_signature(b"k", body.as_bytes(), &sig));
    assert!(
        !seen[0].line.contains(&sig) && !body.contains(&sig),
        "the signature is a header, never part of the address or the body"
    );

    // The relay head does not count: the next flush finds the repository in sync instead of pushing it again.
    flush(&["enqueue", "o/r"]);
    let again = flush(&["flush", "--execute"]);
    assert_eq!(again["flush"][0]["verdict"], "in sync, dequeued", "{again}");
    assert_eq!(bridge.log().len(), 1, "no second hint");
}
