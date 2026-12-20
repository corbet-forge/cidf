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
        author: Some(who("Ada")),
        committer: Some(who("Carl")),
        expected_head: None,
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
                request(
                    Method::Get,
                    "/git/trees/head-main?per_page=1000&page=1",
                ),
                200,
                json!({"sha": "head-main", "truncated": false, "total_count": 1, "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}]}),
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
            expected: None,
        },
        Change::Write {
            path: "old.txt".into(),
            content: b"after".to_vec(),
            expected: None,
        },
        Change::Delete {
            path: "gone.txt".into(),
            expected: None,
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
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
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
        expected: None,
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
            expected: None,
        },
        Change::Delete {
            path: "absent.txt".into(),
            expected: None,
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
        expected: None,
    }]);
    commit.branch = "topic".into();
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(m) if m.contains("no base was given")),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
    // A base that is also missing names the base: a new branch whose base is also missing.
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/topic"), 404, json!({}))
            .then(request(Method::Get, "/branches/main"), 404, json!({})),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.branch = "topic".into();
    commit.base_if_absent = Some("main".into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(m) if m.contains("base main does not exist")),
        "{error}"
    );
    assert_eq!(script.requests(), 2);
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
                    request(
                        Method::Get,
                        "/git/trees/head-main?per_page=1000&page=1",
                    ),
                    200,
                    json!({"sha": "head-main", "truncated": false, "total_count": 1, "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}]}),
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
            expected: None,
        }]);
        let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
        assert!(
            matches!(&error, Error::Conflict(m) if m.contains("sha does not match")),
            "{status}: {error}"
        );
        assert!(
            error
                .to_string()
                .contains("the forge refused the write as a conflict"),
            "{error}"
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
        expected: None,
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
                head: "head-main".into()
            },
            Branch {
                name: "topic".into(),
                head: "head-topic".into()
            },
            Branch {
                name: "release".into(),
                head: "head-release".into()
            }
        ]
    );
    script.finished();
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
                    expected: None,
                },
                Change::Write {
                    path: "old.txt".into(),
                    content: b"after".to_vec(),
                    expected: None,
                },
                Change::Delete {
                    path: "gone.txt".into(),
                    expected: None,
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
            head: made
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
            "/repos/o/tap/git/trees/head-main?per_page=1000&page=1",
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
        expected: None,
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

#[test]
fn an_expected_blob_that_differs_from_the_read_conflicts_with_no_post() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/main"),
                200,
                head("head-main"),
            )
            .then(
                request(Method::Get, "/contents/old.txt?ref=main"),
                200,
                held("blob-old", b"before"),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: Some(Expected::Blob("blob-stale".into())),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("old.txt") && m.contains("blob-stale") && m.contains("blob-old")),
        "{error}"
    );
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn an_absent_expected_on_an_existing_path_conflicts_with_no_post() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/main"),
                200,
                head("head-main"),
            )
            .then(
                request(Method::Get, "/contents/old.txt?ref=main"),
                200,
                held("blob-old", b"before"),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: Some(Expected::Absent),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("old.txt") && m.contains("no file") && m.contains("blob-old")),
        "{error}"
    );
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn an_expected_blob_that_matches_goes_through_with_that_sha() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/old.txt?ref=main"),
                200,
                held("blob-old", b"before"),
            )
            .then(
                request(
                    Method::Get,
                    "/git/trees/head-main?per_page=1000&page=1",
                ),
                200,
                json!({"sha": "head-main", "truncated": false, "total_count": 1, "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}]}),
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
                201,
                json!({"commit": {"sha": "commit-9"}}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: Some(Expected::Blob("blob-old".into())),
    }]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-9".into()
        }
    );
    script.finished();
}

#[test]
fn a_repeated_path_is_invalid_before_the_first_request() {
    let script = Arc::new(Script::default());
    let commit = new_commit(vec![
        Change::Write {
            path: "same.txt".into(),
            content: b"one".to_vec(),
            expected: None,
        },
        Change::Delete {
            path: "same.txt".into(),
            expected: None,
        },
    ]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(m) if m.contains("same.txt")),
        "{error}"
    );
    assert_eq!(script.requests(), 0);
    script.finished();
}

#[test]
fn a_second_path_read_500_sends_no_post() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/main"),
                200,
                head("head-main"),
            )
            .then(
                request(Method::Get, "/contents/one.txt?ref=main"),
                200,
                held("blob-one", b"one"),
            )
            .then(
                request(Method::Get, "/contents/two.txt?ref=main"),
                500,
                json!({"message": "boom"}),
            ),
    );
    let commit = new_commit(vec![
        Change::Write {
            path: "one.txt".into(),
            content: b"changed".to_vec(),
            expected: None,
        },
        Change::Write {
            path: "two.txt".into(),
            content: b"changed".to_vec(),
            expected: None,
        },
    ]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert_eq!(
        error,
        Error::Status {
            status: 500,
            body: "boom".into()
        }
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn a_second_path_read_as_a_non_file_sends_no_post() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/main"),
                200,
                head("head-main"),
            )
            .then(
                request(Method::Get, "/contents/one.txt?ref=main"),
                200,
                held("blob-one", b"one"),
            )
            .then(
                request(Method::Get, "/contents/two.txt?ref=main"),
                200,
                json!({"type": "dir", "name": "two"}),
            ),
    );
    let commit = new_commit(vec![
        Change::Write {
            path: "one.txt".into(),
            content: b"changed".to_vec(),
            expected: None,
        },
        Change::Write {
            path: "two.txt".into(),
            content: b"changed".to_vec(),
            expected: None,
        },
    ]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Status { status: 409, .. }),
        "{error}"
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn commit_maps_a_200_to_a_version_and_a_404_to_none() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let script = Arc::new(Script::default().then(
        request(Method::Get, &format!("/git/commits/{sha}")),
        200,
        json!({
            "sha": sha,
            "commit": {
                "author": {"name": "Ada", "date": "2026-03-04T05:06:07Z"},
                "message": "Record the notes\n\nBody.",
            },
        }),
    ));
    let got = api(&script).commit(&tap(), sha).unwrap();
    assert_eq!(
        got,
        Some(Version {
            commit: sha.into(),
            date: "2026-03-04T05:06:07Z".into(),
            subject: "Record the notes".into(),
            author: "Ada".into(),
        })
    );
    script.finished();
    let missing = "fedcba9876543210fedcba9876543210fedcba98";
    let script = Arc::new(Script::default().then(
        request(Method::Get, &format!("/git/commits/{missing}")),
        404,
        json!({}),
    ));
    assert_eq!(api(&script).commit(&tap(), missing).unwrap(), None);
    script.finished();
}

#[test]
fn commit_refuses_anything_but_a_full_commit_id_before_any_request() {
    let script = Arc::new(Script::default());
    for bad in ["nope", "main", "../branches/main", "0123456789abcdef"] {
        assert!(matches!(
            api(&script).commit(&tap(), bad).unwrap_err(),
            Error::Address(_)
        ));
    }
    assert_eq!(script.requests(), 0);
}

#[test]
fn an_already_true_change_with_a_stale_expected_still_conflicts() {
    // The bytes already match, so without the check the change would be judged done (Unchanged); the caller's
    // stale expectation must still refuse it, with no write.
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/main"),
                200,
                head("head-main"),
            )
            .then(
                request(Method::Get, "/contents/old.txt?ref=main"),
                200,
                held("blob-old", b"same"),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"same".to_vec(),
        expected: Some(Expected::Blob("blob-stale".into())),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("blob-stale")),
        "{error}"
    );
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn an_update_of_a_100755_file_is_refused_as_a_file_mode_with_no_post() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/run.sh?ref=main"),
                200,
                held("blob-run", b"before"),
            )
            .then(
                request(
                    Method::Get,
                    "/git/trees/head-main?per_page=1000&page=1",
                ),
                200,
                json!({"sha": "head-main", "truncated": false, "total_count": 1, "tree": [{"path": "run.sh", "mode": "100755", "type": "blob", "sha": "blob-run"}]}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "run.sh".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert_eq!(
        error,
        Error::FileMode {
            path: "run.sh".into(),
            mode: "100755".into()
        }
    );
    assert_eq!(
        error.to_string(),
        "the forge cannot keep mode 100755 of run.sh on an update"
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn a_delete_of_a_100755_file_is_allowed() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/main"),
                200,
                head("head-main"),
            )
            .then(
                request(Method::Get, "/contents/run.sh?ref=main"),
                200,
                held("blob-run", b"before"),
            )
            .then(
                request(Method::Post, "/contents").json(&json!({
                    "message": "Record the files",
                    "author": {"name": "Ada", "email": "Ada@example.org"},
                    "committer": {"name": "Carl", "email": "Carl@example.org"},
                    "branch": "main",
                    "files": [
                        {"operation": "delete", "path": "run.sh", "sha": "blob-run"}
                    ]
                })),
                201,
                json!({"commit": {"sha": "commit-10"}}),
            ),
    );
    let commit = new_commit(vec![Change::Delete {
        path: "run.sh".into(),
        expected: None,
    }]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-10".into()
        }
    );
    script.finished();
}

#[test]
fn the_fake_refuses_a_stale_expected_sha_and_keeps_the_file() {
    let fake = Arc::new(FakeForgejo::new());
    fake.repo(json!({"full_name": "o/tap", "default_branch": "main"}));
    fake.branch("o/tap", "main", "head-main", "2026-01-02T03:04:05Z");
    fake.branch_file("o/tap", "main", "notes.txt", b"first");
    let api = fake_client(&fake);
    let seen = fake.stored_blob_sha("o/tap", "main", "notes.txt").unwrap();
    fake.edit_branch_file("o/tap", "main", "notes.txt", b"second writer");
    fake.clear_log();
    let commit = new_commit(vec![Change::Write {
        path: "notes.txt".into(),
        content: b"mine".to_vec(),
        expected: Some(Expected::Blob(seen)),
    }]);
    let error = api.commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("notes.txt")),
        "{error}"
    );
    assert_eq!(
        fake.stored_branch_file("o/tap", "main", "notes.txt")
            .as_deref(),
        Some(b"second writer".as_slice())
    );
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

#[test]
fn a_commit_without_an_identity_sends_no_author_or_committer() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/new.txt?ref=main"),
                404,
                json!({}),
            )
            .then(
                request(Method::Post, "/contents").json(&json!({
                    "message": "Record the files",
                    "branch": "main",
                    "files": [
                        {"operation": "create", "path": "new.txt", "content": cidf::url::base64(b"fresh")}
                    ]
                })),
                201,
                json!({"commit": {"sha": "commit-none"}}),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.author = None;
    commit.committer = None;
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-none".into()
        }
    );
    script.finished();
}

#[test]
fn an_update_in_a_nested_folder_reads_only_the_directories_on_the_way() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/a/b/run.sh?ref=main"),
                200,
                held("blob-run", b"before"),
            )
            .then(
                request(Method::Get, "/git/trees/head-main?per_page=1000&page=1"),
                200,
                json!({"sha": "head-main", "truncated": false, "total_count": 1, "tree": [{"path": "a", "mode": "040000", "type": "tree", "sha": "tree-a"}]}),
            )
            .then(
                request(Method::Get, "/git/trees/tree-a?per_page=1000&page=1"),
                200,
                json!({"sha": "tree-a", "truncated": false, "total_count": 1, "tree": [{"path": "b", "mode": "040000", "type": "tree", "sha": "tree-b"}]}),
            )
            .then(
                request(Method::Get, "/git/trees/tree-b?per_page=1000&page=1"),
                200,
                json!({"sha": "tree-b", "truncated": false, "total_count": 1, "tree": [{"path": "run.sh", "mode": "100755", "type": "blob", "sha": "blob-run"}]}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "a/b/run.sh".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert_eq!(
        error,
        Error::FileMode {
            path: "a/b/run.sh".into(),
            mode: "100755".into()
        }
    );
    assert_eq!(script.requests(), 5);
    script.finished();
}

#[test]
fn a_directory_listed_over_two_pages_is_read_to_its_end_before_the_mode_is_judged() {
    // The root lists `run.sh` only on its second page: both pages are read, and the mode found there decides.
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/run.sh?ref=main"),
                200,
                held("blob-run", b"before"),
            )
            .then(
                request(Method::Get, "/git/trees/head-main?per_page=1000&page=1"),
                200,
                json!({"sha": "head-main", "truncated": true, "total_count": 2, "tree": [{"path": "other.txt", "mode": "100644", "type": "blob", "sha": "blob-other"}]}),
            )
            .then(
                request(Method::Get, "/git/trees/head-main?per_page=1000&page=2"),
                200,
                json!({"sha": "head-main", "truncated": false, "total_count": 2, "tree": [{"path": "run.sh", "mode": "100755", "type": "blob", "sha": "blob-run"}]}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "run.sh".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert_eq!(
        error,
        Error::FileMode {
            path: "run.sh".into(),
            mode: "100755".into()
        }
    );
    assert_eq!(script.requests(), 4);
    script.finished();
}

#[test]
fn a_create_in_a_missing_folder_needs_no_directory_read() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/new/dir/file.txt?ref=main"),
                404,
                json!({}),
            )
            .then(
                request(Method::Post, "/contents").json(&json!({
                    "message": "Record the files",
                    "author": {"name": "Ada", "email": "Ada@example.org"},
                    "committer": {"name": "Carl", "email": "Carl@example.org"},
                    "branch": "main",
                    "files": [
                        {"operation": "create", "path": "new/dir/file.txt", "content": cidf::url::base64(b"fresh")}
                    ]
                })),
                201,
                json!({"commit": {"sha": "commit-newdir"}}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "new/dir/file.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-newdir".into()
        }
    );
    script.finished();
}

#[test]
fn two_updates_in_one_folder_read_that_folder_once() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head("head-main"))
            .then(
                request(Method::Get, "/contents/a/one.sh?ref=main"),
                200,
                held("blob-one", b"one before"),
            )
            .then(
                request(Method::Get, "/contents/a/two.sh?ref=main"),
                200,
                held("blob-two", b"two before"),
            )
            .then(
                request(Method::Get, "/git/trees/head-main?per_page=1000&page=1"),
                200,
                json!({"sha": "head-main", "truncated": false, "total_count": 1, "tree": [{"path": "a", "mode": "040000", "type": "tree", "sha": "tree-a"}]}),
            )
            .then(
                request(Method::Get, "/git/trees/tree-a?per_page=1000&page=1"),
                200,
                json!({"sha": "tree-a", "truncated": false, "total_count": 2, "tree": [
                    {"path": "one.sh", "mode": "100755", "type": "blob", "sha": "blob-one"},
                    {"path": "two.sh", "mode": "100644", "type": "blob", "sha": "blob-two"},
                ]}),
            ),
    );
    let commit = new_commit(vec![
        Change::Write {
            path: "a/one.sh".into(),
            content: b"one after".to_vec(),
            expected: None,
        },
        Change::Write {
            path: "a/two.sh".into(),
            content: b"two after".to_vec(),
            expected: None,
        },
    ]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert_eq!(
        error,
        Error::FileMode {
            path: "a/one.sh".into(),
            mode: "100755".into()
        }
    );
    assert_eq!(script.requests(), 5);
    script.finished();
}

const HEAD_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const MOVED_SHA: &str = "fedcba9876543210fedcba9876543210fedcba98";

#[test]
fn an_expected_head_equal_to_the_head_commits_after_the_recheck() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head(HEAD_SHA))
            .then(
                request(Method::Get, "/contents/new.txt?ref=main"),
                404,
                json!({}),
            )
            .then(request(Method::Get, "/branches/main"), 200, head(HEAD_SHA))
            .then(
                request(Method::Post, "/contents").json(&json!({
                    "message": "Record the files",
                    "author": {"name": "Ada", "email": "Ada@example.org"},
                    "committer": {"name": "Carl", "email": "Carl@example.org"},
                    "branch": "main",
                    "files": [
                        {"operation": "create", "path": "new.txt", "content": cidf::url::base64(b"fresh")}
                    ]
                })),
                201,
                json!({"commit": {"sha": "commit-1"}}),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(HEAD_SHA.into());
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
fn an_expected_head_that_differs_at_the_read_conflicts_with_no_post() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/branches/main"),
        200,
        head(HEAD_SHA),
    ));
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some("fedcba9876543210fedcba9876543210fedcba98".into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("fedcba9876543210fedcba9876543210fedcba98") && m.contains(HEAD_SHA)),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn an_expected_head_that_differs_at_the_recheck_conflicts_with_no_post() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/main"), 200, head(HEAD_SHA))
            .then(
                request(Method::Get, "/contents/new.txt?ref=main"),
                404,
                json!({}),
            )
            .then(request(Method::Get, "/branches/main"), 200, head(MOVED_SHA)),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(HEAD_SHA.into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains(HEAD_SHA) && m.contains(MOVED_SHA)),
        "{error}"
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}
