//! Resolving a ref, listing a tree and reading a path's history: the requests the Forgejo driver sends, and the
//! same calls through `FakeForgejo` (which serves them).
use cidf::http::{Http, Method, Request, Response};
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://f.example/api/v1/repos/o/tap";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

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

fn version_json(sha: &str, date: &str, subject: &str, author: &str) -> Value {
    json!({
        "sha": sha,
        "commit": {
            "author": {"name": author, "date": date},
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
        json!({"name": "main", "commit": {"id": "head-main"}}),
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
fn resolve_a_tag_or_commit_after_the_branch_404() {
    for name in ["v1.2", COMMIT] {
        // A tag is read here as the commit it names; a commit id reads the same way.
        let script = Arc::new(
            Script::default()
                .then(
                    request(Method::Get, &format!("/branches/{name}")),
                    404,
                    json!({}),
                )
                .then(
                    request(Method::Get, &format!("/git/commits/{name}")),
                    200,
                    json!({"sha": COMMIT}),
                ),
        );
        let resolved = api(&script).resolve(&tap(), name).unwrap();
        assert_eq!(
            resolved,
            Some(Resolved {
                commit: COMMIT.into(),
                branch: None,
            }),
            "{name}"
        );
        script.finished();
    }
}

#[test]
fn resolve_nothing_when_both_404() {
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/branches/nope"), 404, json!({}))
            .then(request(Method::Get, "/git/commits/nope"), 404, json!({})),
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
fn a_tree_over_two_pages_skips_the_non_blob() {
    let script = Arc::new(
        Script::default()
            .then(
                request(
                    Method::Get,
                    &format!("/git/trees/{COMMIT}?recursive=true&per_page=1000&page=1"),
                ),
                200,
                json!({
                    "sha": COMMIT, "truncated": true, "page": 1, "total_count": 3,
                    "tree": [
                        {"path": "a.txt", "mode": "100644", "type": "blob", "size": 3, "sha": "blob-a"},
                        {"path": "docs", "mode": "040000", "type": "tree", "sha": "tree-docs"},
                    ],
                }),
            )
            .then(
                request(
                    Method::Get,
                    &format!("/git/trees/{COMMIT}?recursive=true&per_page=1000&page=2"),
                ),
                200,
                json!({
                    "sha": COMMIT, "truncated": false, "page": 2, "total_count": 3,
                    "tree": [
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
fn a_tree_past_its_page_bound_is_an_error() {
    let mut script = Script::default();
    for page in 1..=20 {
        script = script.then(
            request(
                Method::Get,
                &format!("/git/trees/{COMMIT}?recursive=true&per_page=1000&page={page}"),
            ),
            200,
            json!({
                "sha": COMMIT, "truncated": true, "page": page, "total_count": 100_000,
                "tree": [{"path": "a.txt", "type": "blob"}],
            }),
        );
    }
    let script = Arc::new(script);
    let error = api(&script).tree(&tap(), COMMIT).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("entries")),
        "{error}"
    );
    // Twenty pages were read; the 21st ask is refused without a request.
    assert_eq!(script.requests(), 20);
    script.finished();
}

#[test]
fn a_history_over_two_pages_follows_x_hasmore() {
    let query = "/commits?sha=main&stat=false&verification=false&files=false&limit=50&page=";
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, &format!("{query}1&path=notes.md")),
                200,
                vec![("x-hasmore".into(), "true".into())],
                json!([version_json(
                    "c1",
                    "2026-03-04T05:06:07Z",
                    "Record the notes",
                    "Ada"
                )]),
            )
            .then(
                request(Method::Get, &format!("{query}2&path=notes.md")),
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
fn a_history_is_cut_at_the_limit() {
    // The forge is asked for the two commits wanted (`limit=2`), and answers more than it was asked for.
    let query =
        "/commits?sha=main&stat=false&verification=false&files=false&limit=2&page=1&path=notes.md";
    let script = Arc::new(Script::default().then_headers(
        request(Method::Get, query),
        200,
        vec![("x-hasmore".into(), "true".into())],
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
    assert_eq!(script.requests(), 1);
    script.finished();
}

/// `count` commits, newest first, numbered from `first` down.
fn commits(first: usize, count: usize) -> Value {
    Value::Array(
        (0..count)
            .map(|i| {
                let n = first - i;
                version_json(
                    &format!("c{n}"),
                    "2026-03-04T05:06:07Z",
                    &format!("S{n}"),
                    "Ada",
                )
            })
            .collect(),
    )
}

fn history_query(limit: usize, page: u32) -> String {
    format!("/commits?sha=main&stat=false&verification=false&files=false&limit={limit}&page={page}")
}

#[test]
fn a_history_of_one_asks_for_one_commit_in_one_request() {
    let script = Arc::new(Script::default().then_headers(
        request(Method::Get, &history_query(1, 1)),
        200,
        vec![("x-hasmore".into(), "true".into())],
        commits(9, 1),
    ));
    let got = api(&script).history(&tap(), "main", "", Some(1)).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].commit, "c9");
    assert_eq!(script.requests(), 1, "no page beyond the one commit wanted");
    script.finished();
}

#[test]
fn a_history_of_three_asks_for_three_and_of_fifty_for_one_full_page() {
    for want in [3usize, 50] {
        let script = Arc::new(Script::default().then_headers(
            request(Method::Get, &history_query(want, 1)),
            200,
            vec![("x-hasmore".into(), "true".into())],
            commits(99, want),
        ));
        let got = api(&script)
            .history(&tap(), "main", "", Some(want))
            .unwrap();
        assert_eq!(got.len(), want);
        assert_eq!(script.requests(), 1, "limit {want}");
        script.finished();
    }
}

#[test]
fn a_history_of_a_hundred_and_twenty_pages_fifty_fifty_and_twenty() {
    let more = || vec![("x-hasmore".into(), "true".into())];
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, &history_query(50, 1)),
                200,
                more(),
                commits(120, 50),
            )
            .then_headers(
                request(Method::Get, &history_query(50, 2)),
                200,
                more(),
                commits(70, 50),
            )
            .then(
                request(Method::Get, &history_query(50, 3)),
                200,
                commits(20, 20),
            ),
    );
    let got = api(&script).history(&tap(), "main", "", Some(120)).unwrap();
    assert_eq!(got.len(), 120);
    assert_eq!(
        (got[0].commit.as_str(), got[119].commit.as_str()),
        ("c120", "c1")
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn a_history_of_a_hundred_and_ten_cuts_the_third_page_at_the_limit() {
    let more = || vec![("x-hasmore".into(), "true".into())];
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, &history_query(50, 1)),
                200,
                more(),
                commits(200, 50),
            )
            .then_headers(
                request(Method::Get, &history_query(50, 2)),
                200,
                more(),
                commits(150, 50),
            )
            .then_headers(
                request(Method::Get, &history_query(50, 3)),
                200,
                more(),
                commits(100, 50),
            ),
    );
    let got = api(&script).history(&tap(), "main", "", Some(110)).unwrap();
    assert_eq!(got.len(), 110);
    assert_eq!(script.requests(), 3, "no fourth page");
    script.finished();
}

#[test]
fn a_history_of_zero_sends_no_request_and_none_still_asks_fifty() {
    let script = Arc::new(Script::default());
    assert_eq!(
        api(&script).history(&tap(), "main", "", Some(0)).unwrap(),
        vec![]
    );
    assert_eq!(script.requests(), 0);
    // `None`: fifty a page, as before (the two-page test above and the empty-path test below pin the query).
    let script = Arc::new(Script::default().then(
        request(Method::Get, &history_query(50, 1)),
        200,
        commits(5, 5),
    ));
    assert_eq!(
        api(&script)
            .history(&tap(), "main", "", None)
            .unwrap()
            .len(),
        5
    );
    script.finished();
}

#[test]
fn a_history_with_an_empty_path_omits_it_from_the_query() {
    let script = Arc::new(Script::default().then(
        request(
            Method::Get,
            "/commits?sha=main&stat=false&verification=false&files=false&limit=50&page=1",
        ),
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

// ----- through the fake forge -----

fn fake_client(fake: &Arc<FakeForgejo>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(),
        fake.clone(),
        Some(Token::new("t0k")),
    )
}

#[test]
fn the_fake_resolves_serves_a_tree_and_reads_a_history() {
    let fake = Arc::new(FakeForgejo::new());
    fake.repo(json!({"full_name": "o/tap", "default_branch": "main"}));
    fake.branch("o/tap", "main", COMMIT, "2026-03-04T05:06:07Z");
    fake.branch_file("o/tap", "main", "a.txt", b"aaa");
    fake.branch_file("o/tap", "main", "docs/b.txt", b"b");
    fake.commit("o/tap", COMMIT);
    fake.version(
        "o/tap",
        json!({
            "sha": "c1",
            "commit": {"author": {"name": "Ada", "date": "2026-03-04T05:06:07Z"}, "message": "Record the notes\n\nBody."},
            "files": ["notes.md"],
        }),
    );
    fake.version(
        "o/tap",
        json!({
            "sha": "c0",
            "commit": {"author": {"name": "Carl", "date": "2026-01-02T03:04:05Z"}, "message": "Open the notes"},
            "files": ["notes.md", "a.txt"],
        }),
    );
    let api = fake_client(&fake);
    assert_eq!(
        api.resolve(&tap(), "main").unwrap(),
        Some(Resolved {
            commit: COMMIT.into(),
            branch: Some("main".into()),
        })
    );
    // A name the fake holds no branch for reads the commit it holds.
    assert_eq!(
        api.resolve(&tap(), COMMIT).unwrap(),
        Some(Resolved {
            commit: COMMIT.into(),
            branch: None,
        })
    );
    assert_eq!(api.resolve(&tap(), "nope").unwrap(), None);
    let tree = api.tree(&tap(), COMMIT).unwrap();
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[0].path, "a.txt");
    assert_eq!(tree[0].size, Some(3));
    assert!(tree[0].sha.is_some());
    assert_eq!(tree[1].path, "docs/b.txt");
    assert_eq!(tree[1].size, Some(1));
    assert_eq!(
        api.history(&tap(), "main", "notes.md", None).unwrap(),
        vec![
            version("c1", "2026-03-04T05:06:07Z", "Record the notes", "Ada"),
            version("c0", "2026-01-02T03:04:05Z", "Open the notes", "Carl"),
        ]
    );
    assert_eq!(fake.stored_versions("o/tap").len(), 2);
    assert_eq!(fake.reads()[0], "/repos/o/tap/branches/main");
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
                request(Method::Get, "/git/commits/release/1.0"),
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
    let first =
        "/commits?sha=main&stat=false&verification=false&files=false&limit=50&page=1&path=notes.md";
    let second =
        "/commits?sha=main&stat=false&verification=false&files=false&limit=50&page=2&path=notes.md";
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, first),
                200,
                vec![(
                    "link".into(),
                    "<https://evil.example/commits?page=2>; rel=\"next\"".into(),
                )],
                json!([version_json("c1", "2026-01-02T03:04:05Z", "First", "Carl")]),
            )
            .then(request(Method::Get, second), 200, json!([])),
    );
    let history = api(&script)
        .history(&tap(), "main", "notes.md", None)
        .unwrap();
    assert_eq!(history.len(), 1);
    script.finished();
}
