//! Resolving a ref, listing a tree and reading a path's history on GitHub: the requests the driver sends.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://api.github.com/repos/o/tap";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const TREE: &str = "fedcba9876543210fedcba9876543210fedcba98";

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

fn version_json(sha: &str, date: &str, subject: &str, author: &str) -> Value {
    json!({
        "sha": sha,
        "commit": {
            "author": {"name": author, "date": "2026-01-01T00:00:00Z"},
            "committer": {"name": "Carl", "date": date},
            "message": format!("{subject}\n\nA body the subject does not hold."),
        },
    })
}

fn version(sha: &str, date: &str, subject: &str, author: &str) -> Version {
    Version {
        commit: sha.into(),
        date: date.into(),
        subject: subject.into(),
        author: author.into(),
    }
}

#[test]
fn resolve_a_branch_asks_the_branch_first() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/branches/main"),
        200,
        json!({"name": "main", "commit": {"sha": "head-main"}}),
    ));
    let resolved = api(&script).resolve(&tap(), "main").unwrap();
    assert_eq!(
        resolved,
        Some(Resolved {
            commit: "head-main".into(),
            branch: Some("main".into()),
        })
    );
    script.finished();
}

#[test]
fn resolve_a_commit_after_the_branch_404() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/v1"), 404, json!({}))
            .then(
                request(Method::Get, "/commits/v1"),
                200,
                json!({"sha": COMMIT}),
            ),
    );
    let resolved = api(&script).resolve(&tap(), "v1").unwrap();
    assert_eq!(
        resolved,
        Some(Resolved {
            commit: COMMIT.into(),
            branch: None,
        })
    );
    script.finished();
}

#[test]
fn resolve_422_on_the_commit_is_none() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/nope"), 404, json!({}))
            .then(
                request(Method::Get, "/commits/nope"),
                422,
                json!({"message": "No commit found"}),
            ),
    );
    assert_eq!(api(&script).resolve(&tap(), "nope").unwrap(), None);
    script.finished();
}

#[test]
fn resolve_nothing_when_both_404() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/nope"), 404, json!({}))
            .then(request(Method::Get, "/commits/nope"), 404, json!({})),
    );
    assert_eq!(api(&script).resolve(&tap(), "nope").unwrap(), None);
    script.finished();
}

#[test]
fn resolve_an_unsafe_name_sends_no_request() {
    for name in ["", "..", "a/../b", "-x", "a\nb"] {
        let script = Arc::new(Script::default());
        let error = api(&script).resolve(&tap(), name).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{name:?}: {error}");
        assert_eq!(script.requests(), 0, "{name:?}");
        script.finished();
    }
}

#[test]
fn a_tree_lists_blobs_only() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, &format!("/git/commits/{COMMIT}")),
                200,
                json!({"sha": COMMIT, "tree": {"sha": TREE}}),
            )
            .then(
                request(Method::Get, &format!("/git/trees/{TREE}?recursive=1")),
                200,
                json!({
                    "sha": TREE, "truncated": false,
                    "tree": [
                        {"path": "a.txt", "mode": "100644", "type": "blob", "size": 3, "sha": "blob-a"},
                        {"path": "docs", "mode": "040000", "type": "tree", "sha": "tree-docs"},
                        {"path": "docs/b.txt", "mode": "100644", "type": "blob", "sha": "blob-b"},
                    ],
                }),
            ),
    );
    let tree = api(&script).tree(&tap(), COMMIT).unwrap();
    assert_eq!(
        tree,
        vec![
            TreeFile {
                path: "a.txt".into(),
                size: Some(3),
                sha: Some("blob-a".into()),
                mode: Some("100644".into()),
            },
            TreeFile {
                path: "docs/b.txt".into(),
                size: None,
                sha: Some("blob-b".into()),
                mode: Some("100644".into()),
            },
        ]
    );
    script.finished();
}

#[test]
fn a_truncated_tree_is_an_error() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, &format!("/git/commits/{COMMIT}")),
                200,
                json!({"sha": COMMIT, "tree": {"sha": TREE}}),
            )
            .then(
                request(Method::Get, &format!("/git/trees/{TREE}?recursive=1")),
                200,
                json!({
                    "sha": TREE, "truncated": true,
                    "tree": [{"path": "a.txt", "type": "blob"}],
                }),
            ),
    );
    let error = api(&script).tree(&tap(), COMMIT).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("larger than GitHub lists")),
        "{error}"
    );
    script.finished();
}

#[test]
fn a_history_is_cut_at_the_limit_without_asking_the_next_page() {
    let script = Arc::new(Script::default().then_headers(
        request(
            Method::Get,
            "/commits?sha=main&path=notes.md&per_page=100&page=1",
        ),
        200,
        vec![(
            "link".into(),
            format!("<{API}/commits?sha=main&path=notes.md&per_page=100&page=2>; rel=\"next\""),
        )],
        json!([
            version_json("c3", "2026-03-04T05:06:07Z", "Third", "Ada"),
            version_json("c2", "2026-02-03T04:05:06Z", "Second", "Ada"),
            version_json("c1", "2026-01-02T03:04:05Z", "First", "Carl"),
        ]),
    ));
    let history = api(&script)
        .history(&tap(), "main", "notes.md", Some(2))
        .unwrap();
    assert_eq!(
        history,
        vec![
            version("c3", "2026-03-04T05:06:07Z", "Third", "Ada"),
            version("c2", "2026-02-03T04:05:06Z", "Second", "Ada"),
        ]
    );
    // The limit is reached on page 1: the page the Link header promises is never asked for.
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn a_history_over_two_pages_reads_both() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(
                    Method::Get,
                    "/commits?sha=main&path=notes.md&per_page=100&page=1",
                ),
                200,
                vec![(
                    "link".into(),
                    format!(
                        "<{API}/commits?sha=main&path=notes.md&per_page=100&page=2>; rel=\"next\""
                    ),
                )],
                json!([version_json(
                    "c1",
                    "2026-03-04T05:06:07Z",
                    "Record the notes",
                    "Ada"
                )]),
            )
            .then(
                request(
                    Method::Get,
                    "/commits?sha=main&path=notes.md&per_page=100&page=2",
                ),
                200,
                json!([version_json(
                    "c0",
                    "2026-01-02T03:04:05Z",
                    "Open the notes",
                    "Carl"
                )]),
            ),
    );
    let history = api(&script)
        .history(&tap(), "main", "notes.md", None)
        .unwrap();
    assert_eq!(
        history,
        vec![
            version("c1", "2026-03-04T05:06:07Z", "Record the notes", "Ada"),
            version("c0", "2026-01-02T03:04:05Z", "Open the notes", "Carl"),
        ]
    );
    script.finished();
}

#[test]
fn a_history_with_an_empty_path_omits_it_from_the_query() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/commits?sha=main&per_page=100&page=1"),
        200,
        json!([version_json(
            "c1",
            "2026-03-04T05:06:07Z",
            "Record the files",
            "Ada"
        )]),
    ));
    let history = api(&script).history(&tap(), "main", "", None).unwrap();
    assert_eq!(
        history,
        vec![version(
            "c1",
            "2026-03-04T05:06:07Z",
            "Record the files",
            "Ada"
        )]
    );
    script.finished();
}

#[test]
fn a_history_past_its_page_bound_is_an_error() {
    let mut script = Script::default();
    for page in 1..=10u32 {
        let next = page + 1;
        script = script.then_headers(
            request(
                Method::Get,
                &format!("/commits?sha=main&per_page=100&page={page}"),
            ),
            200,
            vec![(
                "link".into(),
                format!("<{API}/commits?sha=main&per_page=100&page={next}>; rel=\"next\""),
            )],
            json!([version_json("c1", "2026-01-02T03:04:05Z", "One", "Ada")]),
        );
    }
    let script = Arc::new(script);
    let error = api(&script).history(&tap(), "main", "", None).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("commits")),
        "{error}"
    );
    // Ten pages were read; the 11th ask is refused without a request.
    assert_eq!(script.requests(), 10);
    script.finished();
}

#[test]
fn resolve_a_tag_with_a_slash_is_not_sent_encoded() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/branches/release/1.0"),
                404,
                json!({}),
            )
            .then(
                request(Method::Get, "/commits/release/1.0"),
                200,
                json!({"sha": COMMIT}),
            ),
    );
    let resolved = api(&script).resolve(&tap(), "release/1.0").unwrap();
    assert_eq!(
        resolved,
        Some(Resolved {
            commit: COMMIT.into(),
            branch: None,
        })
    );
    script.finished();
}
