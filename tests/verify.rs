//! What the forge says of a signature and of the runs on a commit.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://f.example/api/v1/repos/o/r";

#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<(Request, u16, Vec<u8>)>>,
}

impl Script {
    fn then(self, request: Request, status: u16, body: Value) -> Self {
        self.expected
            .lock()
            .unwrap()
            .push_back((request, status, body.to_string().into_bytes()));
        self
    }

    fn finished(&self) {
        assert!(self.expected.lock().unwrap().is_empty(), "unused exchanges");
    }
}

impl Http for Script {
    fn send(&self, request: &Request) -> Result<Response> {
        let (expected, status, body) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected request: {request:?}"));
        assert_eq!(request, &expected, "the request");
        Ok(Response {
            status,
            headers: vec![],
            body,
            url: request.url.clone(),
        })
    }
}

fn api(script: &Arc<Script>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Forgejo, "https://f.example").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    )
}

fn request(method: Method, path: &str) -> Request {
    Request::new(method, format!("{API}{path}"))
        .header("Accept", "application/json")
        .header("Authorization", "Bearer t0k")
}

fn repo() -> RepoId {
    RepoId::parse("o/r").unwrap()
}

const TAG: &str = "1111111111111111111111111111111111111111";
const COMMIT: &str = "2222222222222222222222222222222222222222";

#[test]
fn an_annotated_tag_is_read_through_its_tag_object() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/tags/v1.0.0"),
                200,
                json!({"name": "v1.0.0", "id": TAG, "commit": {"sha": COMMIT}}),
            )
            .then(
                request(Method::Get, &format!("/git/tags/{TAG}")),
                200,
                json!({"sha": TAG, "object": {"type": "commit", "sha": COMMIT}, "verification": {"verified": true, "reason": "signer / ABCDEF", "signature": "x"}}),
            ),
    );
    let got = api(&script)
        .tag_verification(&repo(), "v1.0.0")
        .unwrap()
        .unwrap();
    assert_eq!(
        (got.verified, got.reason.as_str()),
        (true, "signer / ABCDEF")
    );
    script.finished();
}

#[test]
fn a_lightweight_tag_an_absent_tag_and_an_unverified_one() {
    // The tag object is the commit itself: nothing was signed.
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/tags/v1"),
        200,
        json!({"name": "v1", "id": COMMIT, "commit": {"sha": COMMIT}}),
    ));
    assert_eq!(api(&script).tag_verification(&repo(), "v1").unwrap(), None);
    let script =
        Arc::new(Script::default().then(request(Method::Get, "/tags/nope"), 404, json!({})));
    assert_eq!(
        api(&script).tag_verification(&repo(), "nope").unwrap(),
        None
    );
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/tags/v2"),
                200,
                json!({"name": "v2", "id": TAG, "commit": {"sha": COMMIT}}),
            )
            .then(
                request(Method::Get, &format!("/git/tags/{TAG}")),
                200,
                json!({"object": {"type": "commit"}, "verification": {"verified": false, "reason": "gpg.error.not_signed_commit"}}),
            ),
    );
    let got = api(&script)
        .tag_verification(&repo(), "v2")
        .unwrap()
        .unwrap();
    assert!(!got.verified && got.reason.contains("not_signed"));
}

#[test]
fn a_commit_is_verified_by_what_the_forge_says_of_its_signature() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, &format!("/git/commits/{COMMIT}")),
                200,
                json!({"commit": {"verification": {"verified": true, "reason": "signer / KEY"}}}),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{COMMIT}")),
                404,
                json!({}),
            ),
    );
    let api = api(&script);
    assert!(
        api.commit_verification(&repo(), COMMIT)
            .unwrap()
            .unwrap()
            .verified
    );
    assert_eq!(api.commit_verification(&repo(), COMMIT).unwrap(), None);
    // Only a full commit id is asked about.
    assert!(matches!(
        api.commit_verification(&repo(), "main"),
        Err(Error::Address(_))
    ));
}

fn runs_path(page: u32) -> String {
    format!("/actions/runs?head_sha={COMMIT}&page={page}&limit=50")
}

#[test]
fn the_runs_on_a_commit_are_listed_and_another_commits_are_left_out() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, &runs_path(1)),
        200,
        json!({"workflow_runs": [
            {"id": 3, "workflow_id": "ci.yml", "status": "success", "commit_sha": COMMIT},
            {"id": 2, "workflow_id": "ci.yml", "status": "failure", "commit_sha": TAG},
            {"id": 1, "workflow_id": "render.yml", "status": "running", "commit_sha": COMMIT}
        ]}),
    ));
    let runs = api(&script).commit_runs(&repo(), COMMIT).unwrap();
    assert_eq!(
        runs,
        vec![
            WorkflowRun {
                id: 3,
                workflow: "ci.yml".into(),
                status: "success".into()
            },
            WorkflowRun {
                id: 1,
                workflow: "render.yml".into(),
                status: "running".into()
            }
        ]
    );
    script.finished();
}

#[test]
fn a_run_without_a_commit_fails_the_listing() {
    // fail closed: a run that names no commit cannot be told from the asked commit's
    let script = Arc::new(Script::default().then(
        request(Method::Get, &runs_path(1)),
        200,
        json!({"workflow_runs": [
            {"id": 3, "workflow_id": "ci.yml", "status": "success", "commit_sha": COMMIT},
            {"id": 1, "workflow_id": "ci.yml", "status": "success"}
        ]}),
    ));
    assert!(api(&script).commit_runs(&repo(), COMMIT).is_err());
}

#[test]
fn the_runs_on_a_commit_are_read_beyond_the_first_page() {
    let page = |from: u64, n: u64| -> Value {
        let runs: Vec<Value> = (from..from + n)
            .map(|id| json!({"id": id, "workflow_id": "ci.yml", "status": "success", "commit_sha": COMMIT}))
            .collect();
        json!({"workflow_runs": runs, "total_count": 60})
    };
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, &runs_path(1)), 200, page(100, 50))
            .then(request(Method::Get, &runs_path(2)), 200, page(200, 10)),
    );
    let runs = api(&script).commit_runs(&repo(), COMMIT).unwrap();
    assert_eq!(runs.len(), 60);
    script.finished();
}

#[test]
fn a_tag_of_a_tag_never_verifies() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/tags/v3"),
                200,
                json!({"name": "v3", "id": TAG, "commit": {"sha": COMMIT}}),
            )
            .then(
                request(Method::Get, &format!("/git/tags/{TAG}")),
                200,
                json!({"object": {"type": "tag", "sha": COMMIT},
                       "verification": {"verified": true, "reason": "signer / ABCDEF"}}),
            ),
    );
    let got = api(&script)
        .tag_verification(&repo(), "v3")
        .unwrap()
        .unwrap();
    assert!(
        !got.verified && got.reason.contains("not a commit"),
        "{got:?}"
    );
}

#[test]
fn an_answer_that_does_not_say_what_the_tag_names_never_verifies() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/tags/v4"),
                200,
                json!({"name": "v4", "id": TAG, "commit": {"sha": COMMIT}}),
            )
            .then(
                request(Method::Get, &format!("/git/tags/{TAG}")),
                200,
                json!({"verification": {"verified": true, "reason": "signer / ABCDEF"}}),
            ),
    );
    let got = api(&script)
        .tag_verification(&repo(), "v4")
        .unwrap()
        .unwrap();
    assert!(!got.verified, "{got:?}");
}
