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
        author: who("Ada"),
        committer: who("Carl"),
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
        },
        Change::Write {
            path: "old.txt".into(),
            content: b"after".to_vec(),
        },
        Change::Delete {
            path: "gone.txt".into(),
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
fn a_failed_blob_post_ends_the_chain_with_no_tree_commit_or_ref() {
    let script = Arc::new(
        reads("main", HEAD)
            .then(
                request(Method::Get, &format!("/git/commits/{HEAD}")),
                200,
                tree_of(HEAD),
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
    assert_eq!(script.requests(), 6);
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
    assert_eq!(script.requests(), 8);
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
    assert_eq!(script.requests(), 9);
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
    assert_eq!(script.requests(), 10);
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
    }]);
    commit.branch = "topic".into();
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(matches!(error, Error::Invalid(_)), "{error}");
    assert_eq!(script.requests(), 1);
    script.finished();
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
fn branches_are_read_over_two_pages_sharing_a_head_s_date_once() {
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
            )
            .then(
                request(Method::Get, "/commits/head-1"),
                200,
                json!({"commit": {"committer": {"date": "2026-01-02T03:04:05Z"}}}),
            )
            .then(
                request(Method::Get, "/commits/head-2"),
                200,
                json!({"commit": {"committer": {"date": "2026-03-04T05:06:07Z"}}}),
            ),
    );
    let branches = api(&script).branches(&tap()).unwrap();
    assert_eq!(
        branches,
        vec![
            Branch {
                name: "main".into(),
                head: "head-1".into(),
                date: "2026-01-02T03:04:05Z".into()
            },
            Branch {
                name: "topic".into(),
                head: "head-1".into(),
                date: "2026-01-02T03:04:05Z".into()
            },
            Branch {
                name: "release".into(),
                head: "head-2".into(),
                date: "2026-03-04T05:06:07Z".into()
            }
        ]
    );
    assert_eq!(script.requests(), 4);
    script.finished();
}
