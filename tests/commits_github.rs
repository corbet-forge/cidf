//! Committing several files on a branch and listing branches: the requests the GitHub driver sends, step by step,
//! and what a failure between two requests leaves undone.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://api.github.com/repos/o/tap";

const HEAD: &str = "head-main";
const BASE_HEAD: &str = "head-base";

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
        Forge::new(Kind::Github, "github.com").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    )
}

fn request(method: Method, path: &str) -> Request {
    Request::new(method, format!("{API}{path}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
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

fn ref_sha(sha: &str) -> Value {
    json!({"ref": "refs/heads/main", "object": {"type": "commit", "sha": sha}})
}

fn tree_of(sha: &str) -> Value {
    json!({"sha": sha, "tree": {"sha": "tree-base"}})
}

fn moves() -> Vec<Change> {
    vec![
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
    ]
}

/// The exchanges of `moves()` up to and including the reads, on `branch` at `head`.
fn reads(branch: &str, head: &str) -> Script {
    Script::default()
        .then(
            request(Method::Get, &format!("/git/ref/heads/{branch}")),
            200,
            ref_sha(head),
        )
        .then(
            request(Method::Get, &format!("/contents/new.txt?ref={head}")),
            404,
            json!({}),
        )
        .then(
            request(Method::Get, &format!("/contents/old.txt?ref={head}")),
            200,
            held("blob-old", b"before"),
        )
        .then(
            request(Method::Get, &format!("/contents/gone.txt?ref={head}")),
            200,
            held("blob-gone", b"remove me"),
        )
}

fn blob(bytes: &[u8]) -> Request {
    request(Method::Post, "/git/blobs").json(&json!({
        "content": cidf::url::base64(bytes), "encoding": "base64"
    }))
}

fn tree_request() -> Request {
    request(Method::Post, "/git/trees").json(&json!({
        "base_tree": "tree-base",
        "tree": [
            {"path": "new.txt", "mode": "100644", "type": "blob", "sha": "blob-new"},
            {"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-after"},
            {"path": "gone.txt", "mode": "100644", "type": "blob", "sha": null}
        ]
    }))
}

fn commit_request(tree: &str, parent: &str) -> Request {
    request(Method::Post, "/git/commits").json(&json!({
        "message": "Record the files",
        "tree": tree,
        "parents": [parent],
        "author": {"name": "Ada", "email": "Ada@example.org"},
        "committer": {"name": "Carl", "email": "Carl@example.org"}
    }))
}

#[test]
fn a_commit_on_an_existing_branch_writes_blobs_tree_commit_and_ref_in_order() {
    let script = Arc::new(
        reads("main", HEAD)
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}, {"path": "gone.txt", "mode": "100644", "type": "blob", "sha": "blob-gone"}]}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(blob(b"after"), 201, json!({"sha": "blob-after"}))
            .then(tree_request(), 201, json!({"sha": "tree-made"}))
            .then(
                commit_request("tree-made", HEAD),
                201,
                json!({"sha": "commit-1"}),
            )
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-1", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-1"}}),
            ),
    );
    let outcome = api(&script)
        .commit_files(&tap(), &new_commit(moves()))
        .unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-1".into()
        }
    );
    script.finished();
}

#[test]
fn a_new_branch_is_created_from_the_base_with_one_post_to_the_refs() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/git/ref/heads/topic"), 404, json!({}))
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(BASE_HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/new.txt?ref={BASE_HEAD}")),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{BASE_HEAD}")),
                200,
                tree_of(BASE_HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": []}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [
                        {"path": "new.txt", "mode": "100644", "type": "blob", "sha": "blob-new"}
                    ]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(
                commit_request("tree-made", BASE_HEAD),
                201,
                json!({"sha": "commit-2"}),
            )
            .then(
                request(Method::Post, "/git/refs").json(&json!({
                    "ref": "refs/heads/topic", "sha": "commit-2"
                })),
                201,
                json!({"ref": "refs/heads/topic", "object": {"sha": "commit-2"}}),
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
fn changes_already_true_send_only_reads() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/same.txt?ref={HEAD}")),
                200,
                held("blob-same", b"same"),
            )
            .then(
                request(Method::Get, &format!("/contents/absent.txt?ref={HEAD}")),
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
fn a_failed_blob_post_ends_the_chain_with_no_tree_commit_or_ref() {
    let script = Arc::new(
        reads("main", HEAD)
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}, {"path": "gone.txt", "mode": "100644", "type": "blob", "sha": "blob-gone"}]}),
            )
            .then(blob(b"fresh"), 500, json!({"message": "boom"})),
    );
    let error = api(&script)
        .commit_files(&tap(), &new_commit(moves()))
        .unwrap_err();
    assert_eq!(
        error,
        Error::Status {
            status: 500,
            body: "boom".into()
        }
    );
    assert_eq!(script.requests(), 7);
    script.finished();
}

#[test]
fn a_failed_tree_post_ends_the_chain_with_no_commit_or_ref() {
    let script = Arc::new(
        reads("main", HEAD)
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}, {"path": "gone.txt", "mode": "100644", "type": "blob", "sha": "blob-gone"}]}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(blob(b"after"), 201, json!({"sha": "blob-after"}))
            .then(tree_request(), 500, json!({"message": "boom"})),
    );
    let error = api(&script)
        .commit_files(&tap(), &new_commit(moves()))
        .unwrap_err();
    assert_eq!(
        error,
        Error::Status {
            status: 500,
            body: "boom".into()
        }
    );
    assert_eq!(script.requests(), 9);
    script.finished();
}

#[test]
fn a_failed_commit_post_ends_the_chain_with_no_ref() {
    let script = Arc::new(
        reads("main", HEAD)
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}, {"path": "gone.txt", "mode": "100644", "type": "blob", "sha": "blob-gone"}]}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(blob(b"after"), 201, json!({"sha": "blob-after"}))
            .then(tree_request(), 201, json!({"sha": "tree-made"}))
            .then(
                commit_request("tree-made", HEAD),
                500,
                json!({"message": "boom"}),
            ),
    );
    let error = api(&script)
        .commit_files(&tap(), &new_commit(moves()))
        .unwrap_err();
    assert_eq!(
        error,
        Error::Status {
            status: 500,
            body: "boom".into()
        }
    );
    assert_eq!(script.requests(), 10);
    script.finished();
}

#[test]
fn a_refused_ref_patch_is_a_conflict_and_nothing_is_committed() {
    let script = Arc::new(
        reads("main", HEAD)
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}, {"path": "gone.txt", "mode": "100644", "type": "blob", "sha": "blob-gone"}]}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(blob(b"after"), 201, json!({"sha": "blob-after"}))
            .then(tree_request(), 201, json!({"sha": "tree-made"}))
            .then(
                commit_request("tree-made", HEAD),
                201,
                json!({"sha": "commit-1"}),
            )
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-1", "force": false
                })),
                422,
                json!({"message": "Reference does not match"}),
            ),
    );
    let error = api(&script)
        .commit_files(&tap(), &new_commit(moves()))
        .unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("Reference does not match")),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains("the forge refused the write as a conflict"),
        "{error}"
    );
    assert_eq!(script.requests(), 11);
    script.finished();
}

#[test]
fn a_missing_branch_without_a_base_is_refused_after_the_one_ref_read() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/git/ref/heads/topic"),
        404,
        json!({}),
    ));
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
            .then(request(Method::Get, "/git/ref/heads/topic"), 404, json!({}))
            .then(request(Method::Get, "/git/ref/heads/main"), 404, json!({})),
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
fn branches_are_read_over_two_pages_with_no_commit_reads() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, "/branches?page=1&per_page=100"),
                200,
                vec![(
                    "link".into(),
                    format!("<{API}/branches?page=2&per_page=100>; rel=\"next\""),
                )],
                json!([
                    {"name": "main", "commit": {"sha": "head-1"}},
                    {"name": "topic", "commit": {"sha": "head-1"}}
                ]),
            )
            .then(
                request(Method::Get, "/branches?page=2&per_page=100"),
                200,
                json!([{"name": "release", "commit": {"sha": "head-2"}}]),
            ),
    );
    let branches = api(&script).branches(&tap()).unwrap();
    assert_eq!(
        branches,
        vec![
            Branch {
                name: "main".into(),
                head: "head-1".into()
            },
            Branch {
                name: "topic".into(),
                head: "head-1".into()
            },
            Branch {
                name: "release".into(),
                head: "head-2".into()
            }
        ]
    );
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn an_expected_blob_that_differs_from_the_read_conflicts_with_no_write() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/old.txt?ref={HEAD}")),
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
fn an_absent_expected_on_an_existing_path_conflicts_with_no_write() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/old.txt?ref={HEAD}")),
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
            .then(request(Method::Get, "/git/ref/heads/main"), 200, ref_sha(HEAD))
            .then(
                request(Method::Get, &format!("/contents/old.txt?ref={HEAD}")),
                200,
                held("blob-old", b"before"),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-old"}]}),
            )
            .then(blob(b"after"), 201, json!({"sha": "blob-after"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [
                        {"path": "old.txt", "mode": "100644", "type": "blob", "sha": "blob-after"}
                    ]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(commit_request("tree-made", HEAD), 201, json!({"sha": "commit-9"}))
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-9", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-9"}}),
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
fn commit_maps_a_200_to_a_version_and_a_404_to_none() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let script = Arc::new(Script::default().then(
        request(Method::Get, &format!("/commits/{sha}")),
        200,
        json!({
            "sha": sha,
            "commit": {
                "author": {"name": "Ada", "date": "2026-03-04T05:06:07Z"},
                "committer": {"name": "Carl", "date": "2026-01-01T00:00:00Z"},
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
        request(Method::Get, &format!("/commits/{missing}")),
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
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/old.txt?ref={HEAD}")),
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
fn an_update_of_a_100755_file_sends_mode_100755_and_a_create_100644() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/git/ref/heads/main"), 200, ref_sha(HEAD))
            .then(
                request(Method::Get, &format!("/contents/run.sh?ref={HEAD}")),
                200,
                held("blob-run", b"before"),
            )
            .then(
                request(Method::Get, &format!("/contents/new.txt?ref={HEAD}")),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "run.sh", "mode": "100755", "type": "blob", "sha": "blob-run"}]}),
            )
            .then(blob(b"after"), 201, json!({"sha": "blob-after"}))
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [
                        {"path": "run.sh", "mode": "100755", "type": "blob", "sha": "blob-after"},
                        {"path": "new.txt", "mode": "100644", "type": "blob", "sha": "blob-new"}
                    ]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(commit_request("tree-made", HEAD), 201, json!({"sha": "commit-11"}))
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-11", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-11"}}),
            ),
    );
    let commit = new_commit(vec![
        Change::Write {
            path: "run.sh".into(),
            content: b"after".to_vec(),
            expected: None,
        },
        Change::Write {
            path: "new.txt".into(),
            content: b"fresh".to_vec(),
            expected: None,
        },
    ]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-11".into()
        }
    );
    script.finished();
}

fn commit_request_without_identity(tree: &str, parent: &str) -> Request {
    request(Method::Post, "/git/commits").json(&json!({
        "message": "Record the files",
        "tree": tree,
        "parents": [parent]
    }))
}

#[test]
fn a_commit_without_an_identity_sends_no_author_or_committer() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/new.txt?ref={HEAD}")),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": []}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [
                        {"path": "new.txt", "mode": "100644", "type": "blob", "sha": "blob-new"}
                    ]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(
                commit_request_without_identity("tree-made", HEAD),
                201,
                json!({"sha": "commit-none"}),
            )
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-none", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-none"}}),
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
fn a_cut_folder_listing_in_the_mode_lookup_is_refused_with_no_write() {
    // A truncated listing may leave out the file itself: it is never read as "absent" (100644 over an executable).
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/run.sh?ref={HEAD}")),
                200,
                held("blob-run", b"before"),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "truncated": true, "tree": [{"path": "other.txt", "mode": "100644", "type": "blob", "sha": "blob-other"}]}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "run.sh".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("run.sh") && m.contains("nothing was written")),
        "{error}"
    );
    assert_eq!(script.requests(), 4);
    script.finished();
}

#[test]
fn an_update_in_a_nested_folder_keeps_its_mode_reading_only_the_way() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/a/b/run.sh?ref={HEAD}")),
                200,
                held("blob-run", b"before"),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "a", "mode": "040000", "type": "tree", "sha": "tree-a"}]}),
            )
            .then(
                request(Method::Get, "/git/trees/tree-a"),
                200,
                json!({"sha": "tree-a", "tree": [{"path": "b", "mode": "040000", "type": "tree", "sha": "tree-b"}]}),
            )
            .then(
                request(Method::Get, "/git/trees/tree-b"),
                200,
                json!({"sha": "tree-b", "tree": [{"path": "run.sh", "mode": "100755", "type": "blob", "sha": "blob-run"}]}),
            )
            .then(blob(b"after"), 201, json!({"sha": "blob-after"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [
                        {"path": "a/b/run.sh", "mode": "100755", "type": "blob", "sha": "blob-after"}
                    ]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(commit_request("tree-made", HEAD), 201, json!({"sha": "commit-nested"}))
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-nested", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-nested"}}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "a/b/run.sh".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-nested".into()
        }
    );
    script.finished();
}

#[test]
fn a_create_in_a_missing_folder_succeeds_with_mode_100644() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/new/dir/file.txt?ref={HEAD}")),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": []}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [
                        {"path": "new/dir/file.txt", "mode": "100644", "type": "blob", "sha": "blob-new"}
                    ]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(commit_request("tree-made", HEAD), 201, json!({"sha": "commit-newdir"}))
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-newdir", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-newdir"}}),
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
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                ref_sha(HEAD),
            )
            .then(
                request(Method::Get, &format!("/contents/a/one.sh?ref={HEAD}")),
                200,
                held("blob-one", b"one before"),
            )
            .then(
                request(Method::Get, &format!("/contents/a/two.sh?ref={HEAD}")),
                200,
                held("blob-two", b"two before"),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": [{"path": "a", "mode": "040000", "type": "tree", "sha": "tree-a"}]}),
            )
            .then(
                request(Method::Get, "/git/trees/tree-a"),
                200,
                json!({"sha": "tree-a", "tree": [
                    {"path": "one.sh", "mode": "100755", "type": "blob", "sha": "blob-one"},
                    {"path": "two.sh", "mode": "100755", "type": "blob", "sha": "blob-two"},
                ]}),
            )
            .then(blob(b"one after"), 201, json!({"sha": "blob-one-after"}))
            .then(blob(b"two after"), 201, json!({"sha": "blob-two-after"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [
                        {"path": "a/one.sh", "mode": "100755", "type": "blob", "sha": "blob-one-after"},
                        {"path": "a/two.sh", "mode": "100755", "type": "blob", "sha": "blob-two-after"}
                    ]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(commit_request("tree-made", HEAD), 201, json!({"sha": "commit-samefolder"}))
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-samefolder", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-samefolder"}}),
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
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-samefolder".into()
        }
    );
    script.finished();
}

const EXPECTED_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn an_expected_head_equal_to_the_head_commits_on_that_parent() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/git/ref/heads/main"), 200, ref_sha(EXPECTED_HEAD))
            .then(
                request(Method::Get, &format!("/contents/new.txt?ref={EXPECTED_HEAD}")),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{EXPECTED_HEAD}")),
                200,
                tree_of(EXPECTED_HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": []}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [{"path": "new.txt", "mode": "100644", "type": "blob", "sha": "blob-new"}]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(
                commit_request("tree-made", EXPECTED_HEAD),
                201,
                json!({"sha": "commit-1"}),
            )
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-1", "force": false
                })),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": "commit-1"}}),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(EXPECTED_HEAD.into());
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
fn an_expected_head_that_differs_at_the_read_conflicts_with_no_write() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/git/ref/heads/main"),
        200,
        ref_sha(EXPECTED_HEAD),
    ));
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some("fedcba9876543210fedcba9876543210fedcba98".into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("fedcba9876543210fedcba9876543210fedcba98") && m.contains(EXPECTED_HEAD)),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn an_expected_head_that_moves_before_the_ref_update_conflicts_on_the_422() {
    // The head matches at the read, so the commit is built on the expected parent; the branch then moves,
    // and the non-force ref update refuses (422), which maps to Conflict.
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/git/ref/heads/main"), 200, ref_sha(EXPECTED_HEAD))
            .then(
                request(Method::Get, &format!("/contents/new.txt?ref={EXPECTED_HEAD}")),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, &format!("/git/commits/{EXPECTED_HEAD}")),
                200,
                tree_of(EXPECTED_HEAD),
            )
            .then(
                request(Method::Get, "/git/trees/tree-base"),
                200,
                json!({"sha": "tree-base", "tree": []}),
            )
            .then(blob(b"fresh"), 201, json!({"sha": "blob-new"}))
            .then(
                request(Method::Post, "/git/trees").json(&json!({
                    "base_tree": "tree-base",
                    "tree": [{"path": "new.txt", "mode": "100644", "type": "blob", "sha": "blob-new"}]
                })),
                201,
                json!({"sha": "tree-made"}),
            )
            .then(
                commit_request("tree-made", EXPECTED_HEAD),
                201,
                json!({"sha": "commit-1"}),
            )
            .then(
                request(Method::Patch, "/git/refs/heads/main").json(&json!({
                    "sha": "commit-1", "force": false
                })),
                422,
                json!({"message": "Update is not a fast forward"}),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(EXPECTED_HEAD.into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("Update is not a fast forward")),
        "{error}"
    );
    assert_eq!(script.requests(), 8);
    script.finished();
}
