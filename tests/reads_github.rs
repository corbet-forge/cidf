//! Resolving a ref, listing a tree and reading a path's history on GitHub: the requests the driver sends.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://api.github.com/repos/o/tap";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const TREE: &str = "fedcba9876543210fedcba9876543210fedcba98";

type Exchange = (
    Request,
    u16,
    Vec<(String, String)>,
    Vec<u8>,
    Option<Arc<dyn Fn(&Request) + Send + Sync>>,
    Option<Reply>,
);

/// A reply built from the request actually sent: `(status, body)` from the request.
type Reply = Arc<dyn Fn(&Request) -> (u16, Value) + Send + Sync>;

#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<Exchange>>,
    seen: Mutex<usize>,
}

impl Script {
    fn then(self, request: Request, status: u16, body: Value) -> Self {
        self.then_headers(request, status, vec![], body)
    }

    /// Any request: `check` sees (and may assert on) the request actually sent.
    fn then_any_check(
        self,
        status: u16,
        headers: Vec<(String, String)>,
        body: Value,
        check: impl Fn(&Request) + Send + Sync + 'static,
    ) -> Self {
        self.expected.lock().unwrap().push_back((
            Request::new(Method::Get, "any://check"),
            status,
            headers,
            body.to_string().into_bytes(),
            Some(Arc::new(check) as Arc<dyn Fn(&Request) + Send + Sync>),
            None,
        ));
        self
    }

    fn then_any(self, status: u16, body: Value) -> Self {
        self.then_any_check(status, vec![], body, |_| {})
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
            None,
            None,
        ));
        self
    }

    /// A reply built from the request actually sent: `reply` returns the status and body.
    fn then_dynamic(
        self,
        reply: impl Fn(&Request) -> (u16, Value) + Send + Sync + 'static,
    ) -> Self {
        self.expected.lock().unwrap().push_back((
            Request::new(Method::Get, "any://dynamic"),
            0,
            vec![],
            vec![],
            None,
            Some(Arc::new(reply) as Reply),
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
        let (expected, status, headers, body, check, reply) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected request: {request:?}"));
        if let Some(reply) = reply {
            let (status, body) = reply(request);
            return Ok(Response {
                status,
                headers: vec![],
                body: body.to_string().into_bytes(),
                url: request.url.clone(),
            });
        }
        match check {
            Some(check) => check(request),
            None => assert_eq!(request, &expected, "the request"),
        }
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
            "author": {"name": author, "date": date},
            "committer": {"name": "Carl", "date": "2026-01-01T00:00:00Z"},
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
    let script = Arc::new(Script::default().then(
        request(Method::Get, &format!("/git/trees/{COMMIT}?recursive=1")),
        200,
        json!({
            "sha": TREE, "truncated": false,
            "tree": [
                {"path": "a.txt", "mode": "100644", "type": "blob", "size": 3, "sha": "blob-a"},
                {"path": "docs", "mode": "040000", "type": "tree", "sha": "tree-docs"},
                {"path": "docs/b.txt", "mode": "100644", "type": "blob", "sha": "blob-b"},
            ],
        }),
    ));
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
fn a_truncated_tree_is_walked_folder_by_folder() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, &format!("/git/trees/{COMMIT}?recursive=1")),
                200,
                json!({
                    "sha": TREE, "truncated": true,
                    "tree": [{"path": "a.txt", "type": "blob"}],
                }),
            )
            .then(
                request(Method::Get, &format!("/git/trees/{COMMIT}")),
                200,
                json!({
                    "sha": TREE, "truncated": false,
                    "tree": [
                        {"path": "a.txt", "mode": "100644", "type": "blob", "size": 3, "sha": "blob-a"},
                        {"path": "docs", "mode": "040000", "type": "tree", "sha": "tree-docs"},
                        {"path": "other", "mode": "040000", "type": "tree", "sha": "tree-other"},
                    ],
                }),
            )
            .then(
                request(Method::Get, "/git/trees/tree-docs"),
                200,
                json!({
                    "sha": "tree-docs", "truncated": false,
                    "tree": [
                        {"path": "b.txt", "mode": "100755", "type": "blob", "size": 1, "sha": "blob-b"},
                        {"path": "sub", "mode": "040000", "type": "tree", "sha": "tree-sub"},
                    ],
                }),
            )
            .then(
                request(Method::Get, "/git/trees/tree-sub"),
                200,
                json!({
                    "sha": "tree-sub", "truncated": false,
                    "tree": [
                        {"path": "c.txt", "mode": "100644", "type": "blob", "size": 2, "sha": "blob-c"},
                    ],
                }),
            )
            .then(
                request(Method::Get, "/git/trees/tree-other"),
                200,
                json!({
                    "sha": "tree-other", "truncated": false,
                    "tree": [
                        {"path": "d.txt", "mode": "120000", "type": "blob", "size": 4, "sha": "blob-d"},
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
                size: Some(1),
                sha: Some("blob-b".into()),
                mode: Some("100755".into()),
            },
            TreeFile {
                path: "docs/sub/c.txt".into(),
                size: Some(2),
                sha: Some("blob-c".into()),
                mode: Some("100644".into()),
            },
            TreeFile {
                path: "other/d.txt".into(),
                size: Some(4),
                sha: Some("blob-d".into()),
                mode: Some("120000".into()),
            },
        ]
    );
    script.finished();
}

#[test]
fn a_tree_walk_past_its_bound_is_an_error() {
    // The folder-by-folder walk reads at most 5,000 folder listings (one hour of GitHub's rate limit): a root of
    // 5,000 folders needs 5,001 reads, so the walk stops at the bound with an error, never a cut list.
    let folders: Vec<Value> = (0..5_000)
        .map(|i| json!({"path": format!("d{i}"), "mode": "040000", "type": "tree", "sha": format!("tree-{i}")}))
        .collect();
    let mut script = Script::default()
        .then(
            request(Method::Get, &format!("/git/trees/{COMMIT}?recursive=1")),
            200,
            json!({"sha": TREE, "truncated": true, "tree": []}),
        )
        .then(
            request(Method::Get, &format!("/git/trees/{COMMIT}")),
            200,
            json!({"sha": TREE, "truncated": false, "tree": folders}),
        );
    for i in 0..4_999 {
        script = script.then(
            request(Method::Get, &format!("/git/trees/tree-{i}")),
            200,
            json!({"sha": format!("tree-{i}"), "truncated": false, "tree": []}),
        );
    }
    let script = Arc::new(script);
    let error = api(&script).tree(&tap(), COMMIT).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("5000 folder reads")),
        "{error}"
    );
    script.finished();
}

#[test]
fn a_complete_tree_is_read_in_full_however_large() {
    // An uncut recursive answer is read whole: 25,000 entries, one request, no bound.
    let all: Vec<Value> = (0..25_000)
        .map(|i| json!({"path": format!("f{i}.txt"), "mode": "100644", "type": "blob", "size": 1, "sha": "blob-f"}))
        .collect();
    let script = Arc::new(Script::default().then(
        request(Method::Get, &format!("/git/trees/{COMMIT}?recursive=1")),
        200,
        json!({"sha": TREE, "truncated": false, "tree": all}),
    ));
    let tree = api(&script).tree(&tap(), COMMIT).unwrap();
    assert_eq!(tree.len(), 25_000);
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn a_folder_listing_cut_during_the_walk_is_an_error() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, &format!("/git/trees/{COMMIT}?recursive=1")),
                200,
                json!({"sha": TREE, "truncated": true, "tree": []}),
            )
            .then(
                request(Method::Get, &format!("/git/trees/{COMMIT}")),
                200,
                json!({"sha": TREE, "truncated": true, "tree": [{"path": "a.txt", "mode": "100644", "type": "blob", "sha": "blob-a"}]}),
            ),
    );
    let error = api(&script).tree(&tap(), COMMIT).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("cut the listing")),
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

#[test]
fn a_link_next_on_another_host_is_never_requested() {
    // The next page is built from the page number against the forge's own API; the URL in the `Link` header
    // is never requested, so a hostile one gets nothing, the credential least of all.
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
                    "<https://evil.example/commits?page=2>; rel=\"next\"".into(),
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
                json!([]),
            ),
    );
    let history = api(&script)
        .history(&tap(), "main", "notes.md", None)
        .unwrap();
    assert_eq!(history.len(), 1);
    script.finished();
}

// ----- tags -----

const TAG_OBJ: &str = "1111111111111111111111111111111111111111";
const TAG_COMMIT: &str = "2222222222222222222222222222222222222222";

#[test]
fn an_annotated_tag_reads_its_message_and_commit() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/tags/v1"),
                200,
                json!({"ref": "refs/tags/v1", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            .then(
                request(Method::Get, &format!("/git/tags/{TAG_OBJ}")),
                200,
                json!({
                    "sha": TAG_OBJ, "tag": "v1", "message": "for the lock\n",
                    "object": {"sha": TAG_COMMIT, "type": "commit"},
                }),
            ),
    );
    assert_eq!(
        api(&script).tag(&tap(), "v1").unwrap(),
        Some(Tag {
            name: "v1".into(),
            sha: TAG_COMMIT.into(),
            message: "for the lock".into(),
        })
    );
    script.finished();
}

#[test]
fn a_lightweight_tag_reads_with_an_empty_message() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/git/ref/tags/v1"),
        200,
        json!({"ref": "refs/tags/v1", "object": {"sha": COMMIT, "type": "commit"}}),
    ));
    assert_eq!(
        api(&script).tag(&tap(), "v1").unwrap(),
        Some(Tag {
            name: "v1".into(),
            sha: COMMIT.into(),
            message: String::new(),
        })
    );
    script.finished();
}

#[test]
fn an_absent_tag_is_none_and_deleting_one_is_false() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/git/ref/tags/nope"), 404, json!({}))
            .then(
                request(Method::Delete, "/git/refs/tags/nope"),
                404,
                json!({}),
            ),
    );
    assert_eq!(api(&script).tag(&tap(), "nope").unwrap(), None);
    assert!(!api(&script).delete_tag(&tap(), "nope").unwrap());
    script.finished();
}

#[test]
fn deleting_a_tag_uses_the_ref_endpoint_and_is_true_on_204() {
    let script = Arc::new(Script::default().then(
        request(Method::Delete, "/git/refs/tags/v1"),
        204,
        json!(null),
    ));
    assert!(api(&script).delete_tag(&tap(), "v1").unwrap());
    script.finished();
}

#[test]
fn creating_a_tag_objects_then_refs_and_resolves_a_branch_target() {
    // A branch target is resolved to its commit first; then the tag object, then the ref.
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": COMMIT, "type": "commit"}}),
            )
            .then(
                request(Method::Post, "/git/tags").json(
                    &json!({"tag": "v1", "message": "held", "object": COMMIT, "type": "commit"}),
                ),
                201,
                json!({"sha": TAG_OBJ}),
            )
            .then(
                request(Method::Post, "/git/refs")
                    .json(&json!({"ref": "refs/tags/v1", "sha": TAG_OBJ})),
                201,
                json!({"ref": "refs/tags/v1", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            ),
    );
    assert_eq!(
        api(&script)
            .create_tag(&tap(), "v1", "main", "held")
            .unwrap(),
        Tag {
            name: "v1".into(),
            sha: COMMIT.into(),
            message: "held".into(),
        }
    );
    script.finished();
}

#[test]
fn creating_a_tag_on_a_commit_id_sends_no_resolve() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Post, "/git/tags").json(
                    &json!({"tag": "v1", "message": "held", "object": COMMIT, "type": "commit"}),
                ),
                201,
                json!({"sha": TAG_OBJ}),
            )
            .then(
                request(Method::Post, "/git/refs")
                    .json(&json!({"ref": "refs/tags/v1", "sha": TAG_OBJ})),
                201,
                json!({"ref": "refs/tags/v1", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            ),
    );
    assert_eq!(
        api(&script)
            .create_tag(&tap(), "v1", COMMIT, "held")
            .unwrap()
            .sha,
        COMMIT
    );
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn creating_an_existing_tag_is_a_conflict_at_the_ref() {
    let exists =
        json!({"message": "Reference already exists", "documentation_url": "https://docs.example"});
    // At the ref: the tag object is made, then the ref is refused 422 saying it already exists.
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Post, "/git/tags").json(
                    &json!({"tag": "v1", "message": "held", "object": COMMIT, "type": "commit"}),
                ),
                201,
                json!({"sha": TAG_OBJ}),
            )
            .then(
                request(Method::Post, "/git/refs")
                    .json(&json!({"ref": "refs/tags/v1", "sha": TAG_OBJ})),
                422,
                exists,
            ),
    );
    let error = api(&script)
        .create_tag(&tap(), "v1", COMMIT, "held")
        .unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("already exists")),
        "{error}"
    );
    script.finished();
}

#[test]
fn a_422_at_the_tag_object_is_not_a_conflict_on_github() {
    // The tag-object request never looks at the name, so its 422 is the ordinary failure, never Conflict,
    // even when its message says "already exists".
    let script = Arc::new(
        Script::default().then(
            request(Method::Post, "/git/tags")
                .json(&json!({"tag": "v1", "message": "held", "object": COMMIT, "type": "commit"})),
            422,
            json!({"message": "Reference already exists"}),
        ),
    );
    let error = api(&script)
        .create_tag(&tap(), "v1", COMMIT, "held")
        .unwrap_err();
    assert!(!matches!(error, Error::Conflict(_)), "{error}");
    assert!(
        matches!(&error, Error::Status { status: 422, .. }),
        "{error}"
    );
    script.finished();
}

#[test]
fn a_ref_refusal_that_does_not_say_already_exists_is_not_a_conflict_on_github() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Post, "/git/tags").json(
                    &json!({"tag": "v1", "message": "held", "object": COMMIT, "type": "commit"}),
                ),
                201,
                json!({"sha": TAG_OBJ}),
            )
            .then(
                request(Method::Post, "/git/refs")
                    .json(&json!({"ref": "refs/tags/v1", "sha": TAG_OBJ})),
                422,
                json!({"message": "Validation failed: name is invalid"}),
            ),
    );
    let error = api(&script)
        .create_tag(&tap(), "v1", COMMIT, "held")
        .unwrap_err();
    assert!(!matches!(error, Error::Conflict(_)), "{error}");
    assert!(
        matches!(&error, Error::Status { status: 422, .. }),
        "{error}"
    );
    script.finished();
}

#[test]
fn deleting_an_absent_tag_refused_422_does_not_exist_is_false_on_github() {
    let script = Arc::new(Script::default().then(
        request(Method::Delete, "/git/refs/tags/nope"),
        422,
        json!({"message": "Reference does not exist"}),
    ));
    assert!(!api(&script).delete_tag(&tap(), "nope").unwrap());
    script.finished();
    // A 422 whose message does not say that is an error.
    let script = Arc::new(Script::default().then(
        request(Method::Delete, "/git/refs/tags/nope"),
        422,
        json!({"message": "Validation failed"}),
    ));
    let error = api(&script).delete_tag(&tap(), "nope").unwrap_err();
    assert!(
        matches!(&error, Error::Status { status: 422, .. }),
        "{error}"
    );
    script.finished();
}

#[test]
fn a_bad_tag_name_or_target_sends_nothing() {
    for bad in ["..", "a b", "a/../b", "-x", ""] {
        for call in 0..3 {
            let script = Arc::new(Script::default());
            let error = match call {
                0 => api(&script).tag(&tap(), bad).unwrap_err(),
                1 => api(&script).delete_tag(&tap(), bad).unwrap_err(),
                _ => api(&script)
                    .create_tag(&tap(), bad, COMMIT, "held")
                    .unwrap_err(),
            };
            assert!(
                matches!(error, Error::Invalid(_)),
                "name {bad:?} call {call}: {error}"
            );
            assert_eq!(script.requests(), 0, "name {bad:?} call {call}");
            script.finished();
        }
        let script = Arc::new(Script::default());
        let error = api(&script)
            .create_tag(&tap(), "v1", bad, "held")
            .unwrap_err();
        assert!(
            matches!(error, Error::Invalid(_)),
            "target {bad:?}: {error}"
        );
        assert_eq!(script.requests(), 0, "target {bad:?}");
        script.finished();
    }
}

#[test]
fn listing_tags_pages_and_carries_no_message() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, "/tags?page=1&per_page=2"),
                200,
                vec![(
                    "link".into(),
                    format!(
                        "<{API}/tags?page=2&per_page=2>; rel=\"next\", <{API}/tags?page=2&per_page=2>; rel=\"last\""
                    ),
                )],
                json!([
                    {"name": "v1", "commit": {"sha": COMMIT}},
                    {"name": "v2", "object": {"sha": TAG_OBJ, "type": "tag"}},
                ]),
            )
            .then(
                request(Method::Get, "/tags?page=2&per_page=2"),
                200,
                json!([{"name": "v3", "commit": {"sha": TAG_COMMIT}}]),
            ),
    );
    let page = api(&script)
        .list_tags(
            &tap(),
            PageRequest {
                page: 1,
                per_page: 2,
            },
        )
        .unwrap();
    assert_eq!(
        page.items,
        vec![
            Tag {
                name: "v1".into(),
                sha: COMMIT.into(),
                message: String::new(),
            },
            Tag {
                name: "v2".into(),
                sha: TAG_OBJ.into(),
                message: String::new(),
            },
        ]
    );
    assert_eq!(
        page.next,
        Some(PageRequest {
            page: 2,
            per_page: 2
        })
    );
    let rest = api(&script).list_tags(&tap(), page.next.unwrap()).unwrap();
    assert_eq!(rest.next, None);
    assert_eq!(rest.items[0].name, "v3");
    script.finished();
}

// ----- RepoLock on the scripted GitHub -----

fn github_repo_json() -> Value {
    json!({
        "full_name": "o/tap", "private": false, "size": 3, "default_branch": "main",
        "description": "A tap",
        "html_url": "https://github.example/o/tap",
        "clone_url": "https://github.example/o/tap.git",
        "permissions": {"pull": true, "push": true, "admin": false},
    })
}

#[test]
fn the_suite_lock_on_github_free_held_and_stale() {
    // Free: repository, resolve the default branch, tag object, ref; the read-back and, on drop, the
    // release read carry the message the create sent (captured from the POST), and the tag is deleted.
    let sent_message: Arc<std::sync::Mutex<String>> =
        Arc::new(std::sync::Mutex::new(String::new()));
    let captured = sent_message.clone();
    let tag_read = {
        let held = sent_message.clone();
        move |request: &Request| {
            assert_eq!(request.method, Method::Get);
            (
                200,
                json!({"sha": TAG_OBJ, "tag": "suite-lock", "message": held.lock().unwrap().clone(), "object": {"sha": COMMIT, "type": "commit"}}),
            )
        }
    };
    let release_read = tag_read.clone();
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, ""), 200, github_repo_json())
            .then(
                request(Method::Get, "/git/ref/heads/main"),
                200,
                json!({"ref": "refs/heads/main", "object": {"sha": COMMIT, "type": "commit"}}),
            )
            .then_any_check(201, vec![], json!({"sha": TAG_OBJ}), move |request| {
                let body: Value =
                    serde_json::from_slice(request.body.as_deref().unwrap_or(&[])).unwrap();
                assert_eq!(request.method, Method::Post);
                assert!(body["message"].as_str().unwrap().starts_with("cidf "));
                *captured.lock().unwrap() = body["message"].as_str().unwrap().to_owned();
            })
            .then_any(
                201,
                json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            // take reads the tag back (ref, then the tag object with its message)
            .then(
                request(Method::Get, "/git/ref/tags/suite-lock"),
                200,
                json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            .then_dynamic(tag_read)
            // drop reads it back again and deletes it
            .then(
                request(Method::Get, "/git/ref/tags/suite-lock"),
                200,
                json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            .then_dynamic(release_read)
            .then(
                request(Method::Delete, "/git/refs/tags/suite-lock"),
                204,
                json!(null),
            ),
    );
    let a = api(&script);
    let lock = cidf::RepoLock::take(
        &*a,
        &tap(),
        "suite-lock",
        "cidf",
        std::time::Duration::from_secs(3600),
    )
    .unwrap();
    assert!(sent_message.lock().unwrap().starts_with("cidf "));
    drop(lock);
    script.finished();
}

#[test]
fn the_suite_lock_on_github_is_locked_while_held_and_taken_over_when_stale() {
    let repo_read = || request(Method::Get, "");
    let resolve_main = || request(Method::Get, "/git/ref/heads/main");
    let branch_answer =
        json!({"ref": "refs/heads/main", "object": {"sha": COMMIT, "type": "commit"}});
    // Held: the ref create is refused 422, the held tag reads fresh, so the take is Locked by its holder.
    let script = Arc::new(
        Script::default()
            .then(repo_read(), 200, github_repo_json())
            .then(resolve_main(), 200, branch_answer.clone())
            .then_any(201, json!({"sha": TAG_OBJ}))
            .then_any(
                422,
                json!({"message": "Reference already exists"}),
            )
            .then(
                request(Method::Get, "/git/ref/tags/suite-lock"),
                200,
                json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            .then(
                request(Method::Get, &format!("/git/tags/{TAG_OBJ}")),
                200,
                json!({"sha": TAG_OBJ, "tag": "suite-lock", "message": "kit 9999999999", "object": {"sha": COMMIT, "type": "commit"}}),
            ),
    );
    let error = cidf::RepoLock::take(
        &*api(&script),
        &tap(),
        "suite-lock",
        "cidf",
        std::time::Duration::from_secs(3600),
    )
    .err()
    .unwrap();
    assert!(
        matches!(&error, Error::Locked { holder, since } if holder == "kit" && *since == 9999999999),
        "{error}"
    );
    script.finished();

    // Stale: refused, the held tag is old, so it is deleted and recreated; the read-back and the drop's
    // read carry the message the second create sent, and the drop deletes it.
    let sent_message: Arc<std::sync::Mutex<String>> =
        Arc::new(std::sync::Mutex::new(String::new()));
    let captured = sent_message.clone();
    let tag_read = {
        let held = sent_message.clone();
        move |request: &Request| {
            assert_eq!(request.method, Method::Get);
            (
                200,
                json!({"sha": TAG_OBJ, "tag": "suite-lock", "message": held.lock().unwrap().clone(), "object": {"sha": COMMIT, "type": "commit"}}),
            )
        }
    };
    let release_read = tag_read.clone();
    let script = Arc::new(
        Script::default()
            .then(repo_read(), 200, github_repo_json())
            .then(resolve_main(), 200, branch_answer.clone())
            .then_any(201, json!({"sha": TAG_OBJ}))
            .then_any(422, json!({"message": "Reference already exists"}))
            .then(
                request(Method::Get, "/git/ref/tags/suite-lock"),
                200,
                json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            .then(
                request(Method::Get, &format!("/git/tags/{TAG_OBJ}")),
                200,
                json!({"sha": TAG_OBJ, "tag": "suite-lock", "message": "kit 1000", "object": {"sha": COMMIT, "type": "commit"}}),
            )
            .then(request(Method::Delete, "/git/refs/tags/suite-lock"), 204, json!(null))
            .then(resolve_main(), 200, branch_answer.clone())
            .then_any_check(201, vec![], json!({"sha": TAG_OBJ}), move |request| {
                let body: Value = serde_json::from_slice(request.body.as_deref().unwrap_or(&[])).unwrap();
                *captured.lock().unwrap() = body["message"].as_str().unwrap().to_owned();
            })
            .then_any(201, json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}))
            .then(
                request(Method::Get, "/git/ref/tags/suite-lock"),
                200,
                json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            .then_dynamic(tag_read)
            .then(
                request(Method::Get, "/git/ref/tags/suite-lock"),
                200,
                json!({"ref": "refs/tags/suite-lock", "object": {"sha": TAG_OBJ, "type": "tag"}}),
            )
            .then_dynamic(release_read)
            .then(request(Method::Delete, "/git/refs/tags/suite-lock"), 204, json!(null)),
    );
    let bound = api(&script);
    let lock = cidf::RepoLock::take(
        &*bound,
        &tap(),
        "suite-lock",
        "cidf",
        std::time::Duration::from_secs(3600),
    )
    .unwrap();
    drop(lock);
    script.finished();
}
