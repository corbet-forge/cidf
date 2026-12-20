//! Committing several files on a branch and listing branches: the requests the Forgejo driver sends, and the same
//! calls through `FakeForgejo` (which applies them).
use cidf::http::{Http, Method, Request, Response};
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://f.example/api/v1/repos/o/tap";

type Exchange = (Request, u16, Vec<(String, String)>, Vec<u8>);

#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<Exchange>>,
    seen: Mutex<usize>,
}

impl Script {
    fn then(self, request: Request, status: u16, body: Value) -> Self {
        self.then_headers(request, status, vec![], body)
    }

    fn then_headers(
        self,
        request: Request,
        status: u16,
        headers: Vec<(String, String)>,
        body: Value,
    ) -> Self {
        self.expected.lock().unwrap().push_back((
            request,
            status,
            headers,
            body.to_string().into_bytes(),
        ));
        self
    }

    fn requests(&self) -> usize {
        *self.seen.lock().unwrap()
    }

    fn finished(&self) {
        assert!(self.expected.lock().unwrap().is_empty(), "unused exchanges");
    }
}

impl Http for Script {
    fn send(&self, request: &Request) -> Result<Response> {
        *self.seen.lock().unwrap() += 1;
        let (expected, status, headers, body) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected request: {request:?}"));
        assert_eq!(request, &expected, "the request");
        Ok(Response {
            status,
            headers,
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

fn tap() -> RepoId {
    RepoId::parse("o/tap").unwrap()
}

fn who(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{name}@example.org"),
    }
}

fn new_commit(changes: Vec<Change>) -> NewCommit {
    NewCommit {
        branch: "main".into(),
        base_if_absent: None,
        message: "Record the files".into(),
        author: who("Ada"),
        committer: who("Carl"),
        changes,
    }
}

fn held(sha: &str, bytes: &[u8]) -> Value {
    json!({"type": "file", "name": "x", "sha": sha, "content": cidf::url::base64(bytes), "encoding": "base64"})
}

fn head(sha: &str) -> Value {
    json!({"name": "main", "commit": {"id": sha, "timestamp": "2026-01-02T03:04:05Z"}})
}

#[test]
fn a_commit_on_an_existing_branch_creates_updates_and_deletes_in_one_post() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/new.txt?ref=main"),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, "/contents/old.txt?ref=main"),
                200,
                held("blob-old", b"before"),
            )
            .then(
                request(Method::Get, "/contents/gone.txt?ref=main"),
                200,
                held("blob-gone", b"remove me"),
            )
            .then(
                request(Method::Post, "/contents").json(&json!({
                    "message": "Record the files",
                    "author": {"name": "Ada", "email": "Ada@example.org"},
                    "committer": {"name": "Carl", "email": "Carl@example.org"},
                    "branch": "main",
                    "files": [
                        {"operation": "create", "path": "new.txt", "content": cidf::url::base64(b"fresh")},
                        {"operation": "update", "path": "old.txt", "content": cidf::url::base64(b"after"), "sha": "blob-old"},
                        {"operation": "delete", "path": "gone.txt", "sha": "blob-gone"}
                    ]
                })),
                201,
                json!({"commit": {"sha": "commit-1"}}),
            ),
    );
    let mut commit = new_commit(vec![
        Change::Write {
            path: "new.txt".into(),
            content: b"fresh".to_vec(),
        },
        Change::Write {
            path: "old.txt".into(),
            content: b"after".to_vec(),
        },
        Change::Delete {
            path: "gone.txt".into(),
        },
    ]);
    commit.branch = "main".into();
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-1".into()
        }
    );
    script.finished();
}

#[test]
fn a_new_branch_is_created_from_the_base() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/topic"), 404, json!({}))
            .then(
                request(Method::Get, "/contents/new.txt?ref=main"),
                404,
                json!({}),
            )
            .then(
                request(Method::Post, "/contents").json(&json!({
                    "message": "Record the files",
                    "author": {"name": "Ada", "email": "Ada@example.org"},
                    "committer": {"name": "Carl", "email": "Carl@example.org"},
                    "branch": "main",
                    "new_branch": "topic",
                    "files": [
                        {"operation": "create", "path": "new.txt", "content": cidf::url::base64(b"fresh")}
                    ]
                })),
                201,
                json!({"commit": {"sha": "commit-2"}}),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
    }]);
    commit.branch = "topic".into();
    commit.base_if_absent = Some("main".into());
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-2".into()
        }
    );
    script.finished();
}

#[test]
fn changes_already_true_send_no_write() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/main"),
                200,
                head("head-main"),
            )
            .then(
                request(Method::Get, "/contents/same.txt?ref=main"),
                200,
                held("blob-same", b"same"),
            )
            .then(
                request(Method::Get, "/contents/absent.txt?ref=main"),
                404,
                json!({}),
            ),
    );
    let commit = new_commit(vec![
        Change::Write {
            path: "same.txt".into(),
            content: b"same".to_vec(),
        },
        Change::Delete {
            path: "absent.txt".into(),
        },
    ]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(outcome, CommitWrite::Unchanged);
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn a_missing_branch_without_a_base_is_refused_before_any_write() {
    let script =
        Arc::new(Script::default().then(request(Method::Get, "/branches/topic"), 404, json!({})));
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
    }]);
    commit.branch = "topic".into();
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(matches!(error, Error::Invalid(_)), "{error}");
    assert_eq!(script.requests(), 1);
    script.finished();
    // An empty change list is refused with no request at all.
    let script = Arc::new(Script::default());
    let mut commit = new_commit(vec![]);
    commit.branch = "topic".into();
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(matches!(error, Error::Invalid(_)), "{error}");
    assert_eq!(script.requests(), 0);
}

#[test]
fn a_refused_commit_is_a_conflict_on_409_and_422() {
    for status in [409, 422] {
        let script = Arc::new(
            Script::default()
                .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
                .then(
                    request(Method::Get, "/contents/old.txt?ref=main"),
                    200,
                    held("blob-old", b"before"),
                )
                .then(
                    request(Method::Post, "/contents").json(&json!({
                        "message": "Record the files",
                        "author": {"name": "Ada", "email": "Ada@example.org"},
                        "committer": {"name": "Carl", "email": "Carl@example.org"},
                        "branch": "main",
                        "files": [
                            {"operation": "update", "path": "old.txt", "content": cidf::url::base64(b"after"), "sha": "blob-old"}
                        ]
                    })),
                    status,
                    json!({"message": "sha does not match"}),
                ),
        );
        let commit = new_commit(vec![Change::Write {
            path: "old.txt".into(),
            content: b"after".to_vec(),
        }]);
        let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
        assert!(
            matches!(&error, Error::Conflict(m) if m.contains("sha does not match")),
            "{status}: {error}"
        );
        script.finished();
    }
}

#[test]
fn a_path_outside_the_repository_is_refused_with_no_request() {
    let script = Arc::new(Script::default());
    let commit = new_commit(vec![Change::Write {
        path: "../escape.txt".into(),
        content: b"x".to_vec(),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(matches!(error, Error::Address(_)), "{error}");
    assert_eq!(script.requests(), 0);
    script.finished();
}

#[test]
fn branches_are_read_over_two_pages() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, "/branches?page=1&limit=50"),
                200,
                vec![(
                    "link".into(),
                    format!("<{API}/branches?page=2&limit=50>; rel=\"next\""),
                )],
                json!([
                    {"name": "main", "commit": {"id": "head-main", "timestamp": "2026-01-02T03:04:05Z"}},
                    {"name": "topic", "commit": {"id": "head-topic", "timestamp": "2026-02-03T04:05:06Z"}}
                ]),
            )
            .then(
                request(Method::Get, "/branches?page=2&limit=50"),
                200,
                json!([
                    {"name": "release", "commit": {"id": "head-release", "timestamp": "2026-03-04T05:06:07Z"}}
                ]),
            ),
    );
    let branches = api(&script).branches(&tap()).unwrap();
    assert_eq!(
        branches,
        vec![
            Branch {
                name: "main".into(),
                head: "head-main".into(),
                date: "2026-01-02T03:04:05Z".into()
            },
            Branch {
                name: "topic".into(),
                head: "head-topic".into(),
                date: "2026-02-03T04:05:06Z".into()
            },
            Branch {
                name: "release".into(),
                head: "head-release".into(),
                date: "2026-03-04T05:06:07Z".into()
            }
        ]
    );
    script.finished();
}

#[test]
fn other_forges_answer_not_supported() {
    // Forgejo and GitHub do both calls now (tests/commits_github.rs for GitHub); a forge without a driver still
    // answers "not supported" and sends nothing.
    let script = Arc::new(Script::default());
    let gitlab = connect(
        Forge::new(Kind::Gitlab, "https://gitlab.example").unwrap(),
        script.clone(),
        None,
    );
    let commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"x".to_vec(),
    }]);
    assert!(matches!(
        gitlab.commit_files(&tap(), &commit).unwrap_err(),
        Error::NotSupported { .. }
    ));
    assert!(matches!(
        gitlab.branches(&tap()).unwrap_err(),
        Error::NotSupported { .. }
    ));
    assert_eq!(script.requests(), 0);
}

// ----- through the fake forge -----

fn fake_client(fake: &Arc<FakeForgejo>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(),
        fake.clone(),
        Some(Token::new("t0k")),
    )
}

#[test]
fn the_fake_applies_a_commit_and_moves_the_branch() {
    let fake = Arc::new(FakeForgejo::new());
    fake.repo(json!({"full_name": "o/tap", "default_branch": "main"}));
    fake.branch("o/tap", "main", "head-main", "2026-01-02T03:04:05Z");
    fake.branch_file("o/tap", "main", "old.txt", b"before");
    fake.branch_file("o/tap", "main", "gone.txt", b"remove me");
    let api = fake_client(&fake);
    let outcome = api
        .commit_files(
            &tap(),
            &new_commit(vec![
                Change::Write {
                    path: "new.txt".into(),
                    content: b"fresh".to_vec(),
                },
                Change::Write {
                    path: "old.txt".into(),
                    content: b"after".to_vec(),
                },
                Change::Delete {
                    path: "gone.txt".into(),
                },
            ]),
        )
        .unwrap();
    let CommitWrite::Committed { commit: made } = outcome else {
        panic!("a commit was made: {outcome:?}");
    };
    assert!(!made.is_empty());
    assert_eq!(
        fake.stored_branch_file("o/tap", "main", "new.txt")
            .as_deref(),
        Some(b"fresh".as_slice())
    );
    assert_eq!(
        fake.stored_branch_file("o/tap", "main", "old.txt")
            .as_deref(),
        Some(b"after".as_slice())
    );
    assert_eq!(fake.stored_branch_file("o/tap", "main", "gone.txt"), None);
    assert_eq!(
        api.branches(&tap()).unwrap(),
        vec![Branch {
            name: "main".into(),
            head: made,
            date: "2026-01-01T00:00:00Z".into()
        }]
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].method, Method::Post);
    assert_eq!(writes[0].path, "/repos/o/tap/contents");
    let body = writes[0].body.clone().unwrap();
    assert_eq!(body["branch"], json!("main"));
    assert_eq!(
        body["author"],
        json!({"name": "Ada", "email": "Ada@example.org"})
    );
    assert_eq!(
        body["committer"],
        json!({"name": "Carl", "email": "Carl@example.org"})
    );
    assert_eq!(
        fake.reads(),
        vec![
            "/repos/o/tap/branches/main",
            "/repos/o/tap/contents/new.txt?ref=main",
            "/repos/o/tap/contents/old.txt?ref=main",
            "/repos/o/tap/contents/gone.txt?ref=main",
            "/repos/o/tap/branches?page=1&limit=50"
        ]
    );
}

#[test]
fn the_fake_creates_a_branch_from_its_base_and_refuses_a_stale_blob() {
    let fake = Arc::new(FakeForgejo::new());
    fake.repo(json!({"full_name": "o/tap", "default_branch": "main"}));
    fake.branch("o/tap", "main", "head-main", "2026-01-02T03:04:05Z");
    fake.branch_file("o/tap", "main", "kept.txt", b"kept");
    let api = fake_client(&fake);
    let mut commit = new_commit(vec![Change::Write {
        path: "topic.txt".into(),
        content: b"on topic".to_vec(),
    }]);
    commit.branch = "topic".into();
    commit.base_if_absent = Some("main".into());
    let outcome = api.commit_files(&tap(), &commit).unwrap();
    assert!(matches!(outcome, CommitWrite::Committed { .. }));
    assert_eq!(
        fake.stored_branch_file("o/tap", "topic", "topic.txt")
            .as_deref(),
        Some(b"on topic".as_slice())
    );
    assert_eq!(
        fake.stored_branch_file("o/tap", "topic", "kept.txt")
            .as_deref(),
        Some(b"kept".as_slice())
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 1);
    let body = writes[0].body.clone().unwrap();
    assert_eq!(body["branch"], json!("main"));
    assert_eq!(body["new_branch"], json!("topic"));
    // A write whose blob is not today's is refused by the fake (409) and nothing is applied. The driver's own
    // read-then-write refusal is the scripted test above; here the fake's refusal is exercised directly.
    let forged = Request::new(
        Method::Post,
        format!("{}/api/v1/repos/o/tap/contents", FakeForgejo::BASE),
    )
    .header("Authorization", "Bearer t0k")
    .json(&json!({
        "branch": "main", "message": "forged",
        "author": {"name": "Ada", "email": "Ada@example.org"},
        "committer": {"name": "Carl", "email": "Carl@example.org"},
        "files": [{"operation": "update", "path": "kept.txt", "content": cidf::url::base64(b"changed"), "sha": "not-todays"}]
    }));
    let answer = fake.send(&forged).unwrap();
    assert_eq!(answer.status, 409);
    assert_eq!(
        fake.stored_branch_file("o/tap", "main", "kept.txt")
            .as_deref(),
        Some(b"kept".as_slice())
    );
}
