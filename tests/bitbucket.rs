//! Bitbucket Cloud: each call's request and answer mapping, the `next` paging and bounds, the folder-by-folder
//! tree walk, and `commit_files` (multipart fields, parents = head, 201 + Location, 409/412 conflicts, the
//! expected-version rules, the executable rule, and Basic vs Bearer).
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://api.bitbucket.org/2.0/repositories/o/tap";
const ROOT: &str = "https://api.bitbucket.org/2.0";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const HEAD: &str = "head-main-sha";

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
    seen: Mutex<Vec<Request>>,
}

impl Script {
    fn then(self, request: Request, status: u16, body: Value) -> Self {
        self.then_headers(request, status, vec![], body)
    }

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

    fn then_raw(self, request: Request, status: u16, body: &[u8]) -> Self {
        self.then_headers_raw(request, status, vec![], body.to_vec())
    }

    fn then_headers(
        self,
        request: Request,
        status: u16,
        headers: Vec<(String, String)>,
        body: Value,
    ) -> Self {
        self.then_headers_raw(request, status, headers, body.to_string().into_bytes())
    }

    fn then_headers_raw(
        self,
        request: Request,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Self {
        self.expected
            .lock()
            .unwrap()
            .push_back((request, status, headers, body, None, None));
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
        self.seen.lock().unwrap().len()
    }

    fn finished(&self) {
        assert!(self.expected.lock().unwrap().is_empty(), "unused exchanges");
    }
}

impl Http for Script {
    fn send(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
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
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    )
}

fn api_with(script: &Arc<Script>, token: Option<Token>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        script.clone(),
        token,
    )
}

fn request(method: Method, url: String) -> Request {
    Request::new(method, url)
        .header("Accept", "application/json")
        .header("Authorization", "Bearer t0k")
}

fn get(path: &str) -> Request {
    request(Method::Get, format!("{API}{path}"))
}

fn get_root(path: &str) -> Request {
    request(Method::Get, format!("{ROOT}{path}"))
}

fn tap() -> RepoId {
    RepoId::parse("o/tap").unwrap()
}

fn who(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{}@example.org", name.to_ascii_lowercase()),
    }
}

fn new_commit(changes: Vec<Change>) -> NewCommit {
    NewCommit {
        branch: "main".into(),
        base_if_absent: None,
        message: "Record the files".into(),
        author: Some(who("Ada")),
        committer: Some(who("Ada")),
        expected_head: None,
        changes,
    }
}

fn branch_json(name: &str, hash: &str) -> Value {
    json!({"name": name, "target": {"type": "commit", "hash": hash}})
}

fn commit_json(hash: &str, date: &str, message: &str, author: &str) -> Value {
    json!({"hash": hash, "date": date, "message": message, "author": {"raw": author}})
}

/// The `?format=meta` answer for a file or a directory at `path`, as Bitbucket documents it.
fn meta_json(path: &str, kind: &str, attributes: &[&str]) -> Value {
    let mut v = json!({
        "path": path,
        "commit": {"hash": HEAD},
        "type": kind,
        "attributes": attributes,
    });
    if kind == "commit_file" {
        v["size"] = json!(TOKEN_SIZE);
    }
    v
}

const TOKEN_SIZE: u64 = 6;

fn repo_json(full: &str) -> Value {
    json!({
        "full_name": full, "is_private": true, "size": 42,
        "mainbranch": {"name": "main"},
        "description": "A tap",
        "links": {
            "html": {"href": format!("https://bitbucket.org/{full}")},
            "clone": [
                {"name": "https", "href": format!("https://bitbucket.org/{full}.git")},
                {"name": "ssh", "href": format!("git@bitbucket.org:{full}.git")},
            ],
        },
    })
}

fn boundary_of(request: &Request) -> String {
    let ct = request
        .headers
        .iter()
        .find(|(k, _)| k == "Content-Type")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    ct.split("boundary=")
        .nth(1)
        .map(str::to_owned)
        .unwrap_or_default()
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

fn moves_script() -> Script {
    Script::default()
        .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
        .then(
            get(&format!("/src/{HEAD}/new.txt?format=meta")),
            404,
            json!({}),
        )
        .then(
            get(&format!("/src/{HEAD}/old.txt?format=meta")),
            200,
            meta_json("old.txt", "commit_file", &[]),
        )
        .then_raw(get(&format!("/src/{HEAD}/old.txt")), 200, b"before")
        .then(
            get(&format!("/src/{HEAD}/gone.txt?format=meta")),
            200,
            meta_json("gone.txt", "commit_file", &[]),
        )
        .then_raw(get(&format!("/src/{HEAD}/gone.txt")), 200, b"remove me")
}

#[test]
fn whoami_maps_bitbucket_user() {
    let script = Arc::new(Script::default().then(
        get_root("/user"),
        200,
        json!({"nickname": "ada", "display_name": "Ada Example", "account_id": "12345", "email": "ada@example.org"}),
    ));
    let me = api(&script).whoami().unwrap();
    assert_eq!(
        me,
        User {
            login: "ada".into(),
            id: 12345,
            name: Some("Ada Example".into()),
            email: Some("ada@example.org".into()),
        }
    );
    script.finished();
}

#[test]
fn repositories_pages_by_whole_url_next() {
    let next1 = format!("{ROOT}/repositories?role=member&page=2&pagelen=2");
    let script = Arc::new(
        Script::default()
            .then(
                get_root("/repositories?role=member&page=1&pagelen=2"),
                200,
                json!({"values": [repo_json("o/one"), repo_json("o/two")], "next": next1}),
            )
            .then(
                request(Method::Get, next1.clone()),
                200,
                json!({"values": [repo_json("o/three")]}),
            ),
    );
    let page = api(&script).repositories(PageRequest::first(2)).unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(
        page.items[0],
        Repository {
            id: RepoId::parse("o/one").unwrap(),
            private: true,
            archived: false,
            empty: false,
            default_branch: "main".into(),
            description: "A tap".into(),
            web_url: "https://bitbucket.org/o/one".into(),
            clone_url: "https://bitbucket.org/o/one.git".into(),
            permission: Permission::default(),
        }
    );
    assert_eq!(
        page.next,
        Some(PageRequest {
            page: 2,
            per_page: 2
        })
    );
    let page2 = api(&script).repositories(page.next.unwrap()).unwrap();
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.next, None);
    script.finished();
}

#[test]
fn repositories_past_the_page_bound_is_an_error() {
    let script = Arc::new(Script::default().then(
        get_root("/repositories?role=member&page=21&pagelen=100"),
        200,
        json!({"values": [repo_json("o/one")], "next": format!("{ROOT}/repositories?role=member&page=22&pagelen=100")}),
    ));
    let error = api(&script)
        .repositories(PageRequest {
            page: 21,
            per_page: 100,
        })
        .unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("more than")),
        "{error}"
    );
    script.finished();
}

#[test]
fn repository_maps_mainbranch_private_and_empty() {
    let script = Arc::new(
        Script::default()
            .then(get(""), 200, repo_json("o/tap"))
            .then(get(""), 404, json!({})),
    );
    let got = api(&script).repository(&tap()).unwrap().unwrap();
    assert_eq!(got.default_branch, "main");
    assert!(got.private);
    assert!(!got.empty);
    assert_eq!(api(&script).repository(&tap()).unwrap(), None);

    let empty_json = json!({"full_name": "o/empty", "is_private": false, "size": 0});
    let script = Arc::new(Script::default().then(get(""), 200, empty_json));
    let got = api(&script).repository(&tap()).unwrap().unwrap();
    assert!(got.empty);
    assert_eq!(got.default_branch, "");
    script.finished();
}

#[test]
fn file_and_exists_distinguish_file_listing_and_absent() {
    let script = Arc::new(
        Script::default()
            .then(
                get("/src/main/docs/a.md?format=meta"),
                200,
                meta_json("docs/a.md", "commit_file", &[]),
            )
            .then(
                get("/src/main/docs?format=meta"),
                200,
                meta_json("docs", "commit_directory", &[]),
            )
            .then(get("/src/main/none?format=meta"), 404, json!({}))
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/docs/a.md?format=meta")),
                200,
                meta_json("docs/a.md", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{HEAD}/docs/a.md")), 200, b"hello")
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/docs?format=meta")),
                200,
                meta_json("docs", "commit_directory", &[]),
            )
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/none?format=meta")),
                404,
                json!({}),
            ),
    );
    let a = api(&script);
    assert!(a.file_exists(&tap(), "docs/a.md", "main").unwrap());
    assert!(!a.file_exists(&tap(), "docs", "main").unwrap());
    assert!(!a.file_exists(&tap(), "none", "main").unwrap());
    assert_eq!(
        a.file(&tap(), "docs/a.md", "main").unwrap().as_deref(),
        Some(&b"hello"[..])
    );
    assert_eq!(a.file(&tap(), "docs", "main").unwrap(), None);
    assert_eq!(a.file(&tap(), "none", "main").unwrap(), None);
    script.finished();
}

#[test]
fn a_values_json_file_reads_as_a_file_and_deletes_and_matches_its_blob() {
    // A file whose bytes are `{"values": []}` is a listing-shaped file: the meta answer, not the body,
    // says it is a file, so it reads, deletes, and its expected blob matches.
    let held_bytes = b"{\"values\": []}".to_vec();
    let script = Arc::new(
        Script::default()
            .then(
                get("/src/main/values.json?format=meta"),
                200,
                meta_json("values.json", "commit_file", &[]),
            )
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/values.json?format=meta")),
                200,
                meta_json("values.json", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{HEAD}/values.json")), 200, &held_bytes),
    );
    let a = api(&script);
    assert!(a.file_exists(&tap(), "values.json", "main").unwrap());
    assert_eq!(
        a.file(&tap(), "values.json", "main").unwrap().as_deref(),
        Some(&held_bytes[..])
    );

    // Deleting it is a real pending change (not silently Unchanged), with its expected blob matching.
    let mut queue = VecDeque::new();
    let script2 = Script::default()
        .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
        .then(
            get(&format!("/src/{HEAD}/values.json?format=meta")),
            200,
            meta_json("values.json", "commit_file", &[]),
        )
        .then_raw(get(&format!("/src/{HEAD}/values.json")), 200, &held_bytes);
    for (req, st, headers, body, _check, _reply) in script2.expected.lock().unwrap().drain(..) {
        queue.push_back((req, st, headers, body, None, None));
    }
    let transport = Arc::new(AnyPost {
        seen: Mutex::new(vec![]),
        queue: Mutex::new(queue),
    });
    let a2 = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        transport.clone(),
        Some(Token::new("t0k")),
    );
    let commit = new_commit(vec![Change::Delete {
        path: "values.json".into(),
        expected: Some(Expected::Blob(cidf::blob_id(&held_bytes))),
    }]);
    let outcome = a2.commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-1".into()
        }
    );
    let seen = transport.seen.lock().unwrap();
    let post = seen.last().unwrap();
    let body = String::from_utf8_lossy(post.body.as_ref().unwrap()).into_owned();
    assert!(
        body.contains("values.json"),
        "the delete field names the path: {body}"
    );
    script.finished();
}

#[test]
fn a_directory_still_reads_as_absent_for_file() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/docs?format=meta")),
                200,
                meta_json("docs", "commit_directory", &[]),
            )
            .then(
                get("/src/main/docs?format=meta"),
                200,
                meta_json("docs", "commit_directory", &[]),
            )
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/none?format=meta")),
                404,
                json!({}),
            ),
    );
    let a = api(&script);
    assert_eq!(a.file(&tap(), "docs", "main").unwrap(), None);
    assert!(!a.file_exists(&tap(), "docs", "main").unwrap());
    assert_eq!(a.file(&tap(), "none", "main").unwrap(), None);
    script.finished();
}

#[test]
fn resolve_branch_then_commit_then_none() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(get(&format!("/refs/branches/{COMMIT}")), 404, json!({}))
            .then(
                get(&format!("/commit/{COMMIT}")),
                200,
                json!({"hash": COMMIT}),
            )
            .then(get("/refs/branches/nope"), 404, json!({}))
            .then(get("/commit/nope"), 404, json!({})),
    );
    let a = api(&script);
    assert_eq!(
        a.resolve(&tap(), "main").unwrap(),
        Some(Resolved {
            commit: HEAD.into(),
            branch: Some("main".into())
        })
    );
    assert_eq!(
        a.resolve(&tap(), COMMIT).unwrap(),
        Some(Resolved {
            commit: COMMIT.into(),
            branch: None
        })
    );
    assert_eq!(a.resolve(&tap(), "nope").unwrap(), None);
    script.finished();
}

#[test]
fn resolve_an_unsafe_name_sends_no_request() {
    for name in ["", "..", "a/../b", "-x"] {
        let script = Arc::new(Script::default());
        let error = api(&script).resolve(&tap(), name).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{name:?}: {error}");
        assert_eq!(script.requests(), 0, "{name:?}");
        script.finished();
    }
}

#[test]
fn tree_walks_folders_and_reads_modes() {
    let script = Arc::new(
        Script::default()
            .then(
                get(&format!("/src/{COMMIT}?pagelen=100")),
                200,
                json!({"values": [
                    {"path": "a.txt", "type": "commit_file", "size": 3},
                    {"path": "docs", "type": "commit_directory"},
                    {"path": "run.sh", "type": "commit_file", "size": 1, "attributes": ["executable"]},
                    {"path": "link", "type": "commit_file", "size": 4, "attributes": ["link"]},
                ]}),
            )
            .then(
                get(&format!("/src/{COMMIT}/docs?pagelen=100")),
                200,
                json!({"values": [
                    {"path": "docs/b.txt", "type": "commit_file", "size": 2},
                ]}),
            ),
    );
    let tree = api(&script).tree(&tap(), COMMIT).unwrap();
    assert_eq!(
        tree,
        vec![
            TreeFile {
                path: "a.txt".into(),
                size: Some(3),
                sha: None,
                mode: Some("100644".into())
            },
            TreeFile {
                path: "run.sh".into(),
                size: Some(1),
                sha: None,
                mode: Some("100755".into())
            },
            TreeFile {
                path: "link".into(),
                size: Some(4),
                sha: None,
                mode: Some("120000".into())
            },
            TreeFile {
                path: "docs/b.txt".into(),
                size: Some(2),
                sha: None,
                mode: Some("100644".into())
            },
        ]
    );
    script.finished();
}

#[test]
fn tree_follows_a_folder_next_page_before_walking_on() {
    let next = format!("{API}/src/{COMMIT}?pagelen=100&page=2");
    let script = Arc::new(
        Script::default()
            .then(
                get(&format!("/src/{COMMIT}?pagelen=100")),
                200,
                json!({"values": [{"path": "a.txt", "type": "commit_file", "size": 1}], "next": next}),
            )
            .then(
                request(Method::Get, next),
                200,
                json!({"values": [{"path": "b.txt", "type": "commit_file", "size": 1}]}),
            ),
    );
    let tree = api(&script).tree(&tap(), COMMIT).unwrap();
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[1].path, "b.txt");
    script.finished();
}

#[test]
fn tree_refuses_a_bad_commit_id_before_any_request() {
    let script = Arc::new(Script::default());
    assert!(matches!(
        api(&script).tree(&tap(), "main").unwrap_err(),
        Error::Address(_)
    ));
    assert_eq!(script.requests(), 0);
}

#[test]
fn history_pages_and_cuts_at_the_limit() {
    let next = format!("{API}/commits/main?pagelen=100&page=2&path=notes.md");
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(Method::Get, format!("{API}/commits/main?pagelen=100&path=notes.md")),
                200,
                vec![],
                json!({"values": [
                    commit_json("c3", "2026-03-04T05:06:07+00:00", "Third\n\nbody", "Ada <ada@example.org>"),
                    commit_json("c2", "2026-02-03T04:05:06+00:00", "Second", "Ada <ada@example.org>"),
                ], "next": next}),
            )
            .then(
                request(Method::Get, format!("{API}/commits/main?pagelen=100&page=2&path=notes.md")),
                200,
                json!({"values": [commit_json("c1", "2026-01-02T03:04:05+00:00", "First", "Carl <carl@example.org>")]}),
            ),
    );
    let a = api(&script);
    let all = a.history(&tap(), "main", "notes.md", None).unwrap();
    assert_eq!(
        all,
        vec![
            Version {
                commit: "c3".into(),
                date: "2026-03-04T05:06:07+00:00".into(),
                subject: "Third".into(),
                author: "Ada <ada@example.org>".into()
            },
            Version {
                commit: "c2".into(),
                date: "2026-02-03T04:05:06+00:00".into(),
                subject: "Second".into(),
                author: "Ada <ada@example.org>".into()
            },
            Version {
                commit: "c1".into(),
                date: "2026-01-02T03:04:05+00:00".into(),
                subject: "First".into(),
                author: "Carl <carl@example.org>".into()
            },
        ]
    );
    script.finished();

    // Limit reached on page 1: the promised page is never asked for.
    let next = format!("{API}/commits/main?pagelen=100&page=2&path=notes.md");
    let script = Arc::new(Script::default().then(
        request(
            Method::Get,
            format!("{API}/commits/main?pagelen=100&path=notes.md"),
        ),
        200,
        json!({"values": [
            commit_json("c3", "2026-03-04T05:06:07+00:00", "Third", "Ada <ada@example.org>"),
            commit_json("c2", "2026-02-03T04:05:06+00:00", "Second", "Ada <ada@example.org>"),
            commit_json("c1", "2026-01-02T03:04:05+00:00", "First", "Carl <carl@example.org>"),
        ], "next": next}),
    ));
    let cut = api(&script)
        .history(&tap(), "main", "notes.md", Some(2))
        .unwrap();
    assert_eq!(cut.len(), 2);
    assert_eq!(script.requests(), 1);
    script.finished();

    // Empty path omits the query parameter.
    let script = Arc::new(Script::default().then(
        request(Method::Get, format!("{API}/commits/main?pagelen=100")),
        200,
        json!({"values": [commit_json("c1", "2026-01-02T03:04:05+00:00", "First", "Carl <carl@example.org>")]}),
    ));
    assert_eq!(
        api(&script)
            .history(&tap(), "main", "", None)
            .unwrap()
            .len(),
        1
    );
    script.finished();
}

#[test]
fn history_past_its_page_bound_is_an_error() {
    let mut script = Script::default();
    for page in 1..=10u32 {
        let at = if page == 1 {
            format!("{API}/commits/main?pagelen=100")
        } else {
            format!("{API}/commits/main?pagelen=100&page={page}")
        };
        let next = format!("{API}/commits/main?pagelen=100&page={}", page + 1);
        script = script.then(
            request(Method::Get, at),
            200,
            json!({"values": [commit_json("c1", "2026-01-02T03:04:05+00:00", "One", "Ada <ada@example.org>")], "next": next}),
        );
    }
    let script = Arc::new(script);
    let error = api(&script).history(&tap(), "main", "", None).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("commits")),
        "{error}"
    );
    assert_eq!(script.requests(), 10);
    script.finished();
}

#[test]
fn commit_maps_a_200_to_a_version_and_404_to_none() {
    let sha = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                get(&format!("/commit/{sha}")),
                200,
                commit_json(
                    sha,
                    "2026-03-04T05:06:07+00:00",
                    "Record the notes\n\nBody.",
                    "Ada <ada@example.org>",
                ),
            )
            .then(
                get("/commit/fedcba9876543210fedcba9876543210fedcba98"),
                404,
                json!({}),
            ),
    );
    let a = api(&script);
    assert_eq!(
        a.commit(&tap(), sha).unwrap(),
        Some(Version {
            commit: sha.into(),
            date: "2026-03-04T05:06:07+00:00".into(),
            subject: "Record the notes".into(),
            author: "Ada <ada@example.org>".into(),
        })
    );
    assert_eq!(
        a.commit(&tap(), "fedcba9876543210fedcba9876543210fedcba98")
            .unwrap(),
        None
    );
    script.finished();
}

#[test]
fn commit_refuses_anything_but_a_full_id_before_any_request() {
    let script = Arc::new(Script::default());
    for bad in ["nope", "main", "0123456789abcdef"] {
        assert!(matches!(
            api(&script).commit(&tap(), bad).unwrap_err(),
            Error::Address(_)
        ));
    }
    assert_eq!(script.requests(), 0);
}

#[test]
fn branches_page_over_next() {
    let next = format!("{API}/refs/branches?pagelen=100&page=2");
    let script = Arc::new(
        Script::default()
            .then(
                get("/refs/branches?pagelen=100"),
                200,
                json!({"values": [branch_json("main", "h1"), branch_json("topic", "h1")], "next": next}),
            )
            .then(
                request(Method::Get, next),
                200,
                json!({"values": [branch_json("release", "h2")]}),
            ),
    );
    let branches = api(&script).branches(&tap()).unwrap();
    assert_eq!(
        branches,
        vec![
            Branch {
                name: "main".into(),
                head: "h1".into()
            },
            Branch {
                name: "topic".into(),
                head: "h1".into()
            },
            Branch {
                name: "release".into(),
                head: "h2".into()
            },
        ]
    );
    script.finished();
}

#[test]
fn commit_files_posts_multipart_with_parents_head_and_location() {
    assert!(commit_files_body_has_fields());
}

#[derive(Default)]
struct AnyPost {
    seen: Mutex<Vec<Request>>,
    queue: Mutex<VecDeque<Exchange>>,
}

impl Http for AnyPost {
    fn send(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
        if request.method == Method::Post {
            return Ok(Response {
                status: 201,
                headers: vec![("location".into(), format!("{API}/commit/commit-1"))],
                body: vec![],
                url: request.url.clone(),
            });
        }
        let (expected, status, headers, body, _check, _reply) = self
            .queue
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

fn commit_files_body_has_fields() -> bool {
    let mut queue = VecDeque::new();
    let script = moves_script();
    for (req, status, headers, body, _check, _reply) in script.expected.lock().unwrap().drain(..) {
        queue.push_back((req, status, headers, body, None, None));
    }
    let transport = Arc::new(AnyPost {
        seen: Mutex::new(vec![]),
        queue: Mutex::new(queue),
    });
    let a = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        transport.clone(),
        Some(Token::new("t0k")),
    );
    let outcome = a.commit_files(&tap(), &new_commit(moves())).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-1".into()
        }
    );
    let seen = transport.seen.lock().unwrap();
    let post = seen.iter().find(|r| r.method == Method::Post).unwrap();
    let body = String::from_utf8_lossy(post.body.as_ref().unwrap()).into_owned();
    let boundary = boundary_of(post);
    assert!(!boundary.is_empty());
    for needle in [
        "name=\"message\"\r\n\r\nRecord the files",
        "name=\"branch\"\r\n\r\nmain",
        &format!("name=\"parents\"\r\n\r\n{HEAD}"),
        "name=\"author\"\r\n\r\nAda <ada@example.org>",
        "name=\"new.txt\"; filename=\"new.txt\"",
        "name=\"old.txt\"; filename=\"old.txt\"",
        "name=\"files\"\r\n\r\ngone.txt",
    ] {
        assert!(body.contains(needle), "missing {needle:?} in:\n{body}");
    }
    assert!(body.contains("fresh"), "written bytes present");
    // parents comes before author, both before the file parts.
    let parents_at = body.find("parents").unwrap();
    let author_at = body.find("author").unwrap();
    let file_at = body.find("new.txt").unwrap();
    assert!(parents_at < author_at && author_at < file_at, "field order");
    true
}

#[test]
fn commit_files_409_and_412_are_conflicts() {
    for status in [409u16, 412] {
        let mut queue = VecDeque::new();
        let script = moves_script();
        for (req, st, headers, body, _check, _reply) in script.expected.lock().unwrap().drain(..) {
            queue.push_back((req, st, headers, body, None, None));
        }
        let transport = Arc::new(PostStatus {
            queue: Mutex::new(queue),
            status,
            seen: Mutex::new(vec![]),
        });
        let a = connect(
            Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
            transport.clone(),
            Some(Token::new("t0k")),
        );
        let error = a.commit_files(&tap(), &new_commit(moves())).unwrap_err();
        assert!(
            matches!(&error, Error::Conflict(m) if m.contains("moved")),
            "{status}: {error}"
        );
        assert_eq!(transport.seen.lock().unwrap().len(), 7);
    }
}

struct PostStatus {
    queue: Mutex<VecDeque<Exchange>>,
    status: u16,
    seen: Mutex<Vec<Request>>,
}

impl Http for PostStatus {
    fn send(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
        if request.method == Method::Post {
            let body = json!({"error": {"message": "moved"}})
                .to_string()
                .into_bytes();
            return Ok(Response {
                status: self.status,
                headers: vec![],
                body,
                url: request.url.clone(),
            });
        }
        let (expected, status, headers, body, _check, _reply) = self
            .queue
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

#[test]
fn commit_files_absent_on_existing_path_conflicts_with_no_post() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/old.txt?format=meta")),
                200,
                meta_json("old.txt", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{HEAD}/old.txt")), 200, b"before"),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: Some(Expected::Absent),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("old.txt")),
        "{error}"
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn commit_files_blob_expected_is_checked_against_the_bytes_at_the_head() {
    // A stale expected blob is a conflict after the one read, before any write.
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/old.txt?format=meta")),
                200,
                meta_json("old.txt", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{HEAD}/old.txt")), 200, b"theirs"),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: Some(Expected::Blob(cidf::blob_id(b"before"))),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("old.txt") && m.contains(&cidf::blob_id(b"theirs"))),
        "{error}"
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn the_blob_id_is_gits() {
    // `printf 'hello\n' | git hash-object --stdin` and the empty blob.
    assert_eq!(
        cidf::blob_id(b"hello\n"),
        "ce013625030ba8dba906f756967f9e9ca394464a"
    );
    assert_eq!(
        cidf::blob_id(b""),
        "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
    );
}

#[test]
fn commit_files_already_true_sends_no_post() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/same.txt?format=meta")),
                200,
                meta_json("same.txt", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{HEAD}/same.txt")), 200, b"same")
            .then(
                get(&format!("/src/{HEAD}/absent.txt?format=meta")),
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
    assert_eq!(script.requests(), 4);
    script.finished();
}

#[test]
fn commit_files_repeated_path_is_refused_before_any_request() {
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
fn commit_files_executable_update_is_refused_as_file_mode() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/run.sh?format=meta")),
                200,
                meta_json("run.sh", "commit_file", &["executable"]),
            )
            .then_raw(get(&format!("/src/{HEAD}/run.sh")), 200, b"before"),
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
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn commit_files_link_update_is_refused_as_file_mode() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/link?format=meta")),
                200,
                meta_json("link", "commit_file", &["link"]),
            )
            .then_raw(get(&format!("/src/{HEAD}/link")), 200, b"before"),
    );
    let commit = new_commit(vec![Change::Write {
        path: "link".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert_eq!(
        error,
        Error::FileMode {
            path: "link".into(),
            mode: "120000".into()
        }
    );
    script.finished();
}

#[test]
fn commit_files_delete_of_an_executable_is_allowed() {
    // A delete list carries only `files=<path>`; a pure delete needs no mode read and no POST-mode refusal.
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/run.sh?format=meta")),
                200,
                meta_json("run.sh", "commit_file", &["executable"]),
            )
            .then_raw(get(&format!("/src/{HEAD}/run.sh")), 200, b"before"),
    );
    let mut queue = VecDeque::new();
    for (req, st, headers, body, _check, _reply) in script.expected.lock().unwrap().drain(..) {
        queue.push_back((req, st, headers, body, None, None));
    }
    let transport = Arc::new(AnyPost {
        seen: Mutex::new(vec![]),
        queue: Mutex::new(queue),
    });
    let a = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        transport.clone(),
        Some(Token::new("t0k")),
    );
    let commit = new_commit(vec![Change::Delete {
        path: "run.sh".into(),
        expected: None,
    }]);
    let outcome = a.commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-1".into()
        }
    );
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen.len(), 4, "branch read, meta read, bytes read, POST");
    let body = String::from_utf8_lossy(seen.last().unwrap().body.as_ref().unwrap()).into_owned();
    assert!(body.contains("name=\"files\"\r\n\r\nrun.sh"), "{body}");
    assert!(
        !body.contains("filename="),
        "no file part for a delete: {body}"
    );
}

#[test]
fn commit_files_none_identity_sends_no_author() {
    let mut queue = VecDeque::new();
    let script = Script::default()
        .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
        .then(
            get(&format!("/src/{HEAD}/new.txt?format=meta")),
            404,
            json!({}),
        );
    for (req, st, headers, body, _check, _reply) in script.expected.lock().unwrap().drain(..) {
        queue.push_back((req, st, headers, body, None, None));
    }
    let transport = Arc::new(AnyPost {
        seen: Mutex::new(vec![]),
        queue: Mutex::new(queue),
    });
    let a = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        transport.clone(),
        Some(Token::new("t0k")),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.author = None;
    commit.committer = None;
    let outcome = a.commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-1".into()
        }
    );
    let seen = transport.seen.lock().unwrap();
    let body = String::from_utf8_lossy(seen.last().unwrap().body.as_ref().unwrap()).into_owned();
    assert!(
        !body.contains("name=\"author\""),
        "no author field when None: {body}"
    );
}

#[test]
fn commit_files_differing_committer_is_refused_before_any_request() {
    let script = Arc::new(Script::default());
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.committer = Some(who("Carl"));
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(m) if m.contains("committer")),
        "{error}"
    );
    assert_eq!(script.requests(), 0);
    script.finished();

    // A committer with no author differs too (Bitbucket cannot record it as the author).
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.author = None;
    commit.committer = Some(who("Ada"));
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Invalid(m) if m.contains("committer")),
        "{error}"
    );
    assert_eq!(script.requests(), 0);
}

#[test]
fn commit_files_missing_branch_without_base_is_refused() {
    let script = Arc::new(Script::default().then(get("/refs/branches/topic"), 404, json!({})));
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
}

#[test]
fn basic_vs_bearer_header_choice() {
    // `user:app-password` goes as Basic base64; a plain token as Bearer. Neither is ever printed.
    let basic_req = Request::new(Method::Get, format!("{ROOT}/user"))
        .header("Accept", "application/json")
        .header(
            "Authorization",
            format!("Basic {}", cidf::url::base64(b"me:apppw")),
        );
    let basic_script =
        Arc::new(Script::default().then(basic_req.clone(), 200, json!({"nickname": "me"})));
    let me = api_with(&basic_script, Some(Token::new("me:apppw")))
        .whoami()
        .unwrap();
    assert_eq!(me.login, "me");
    assert!(
        !format!("{basic_req:?}").contains("apppw"),
        "secret never in Debug"
    );

    let bearer_script =
        Arc::new(Script::default().then(get_root("/user"), 200, json!({"nickname": "me"})));
    let me = api_with(&bearer_script, Some(Token::new("t0k")))
        .whoami()
        .unwrap();
    assert_eq!(me.login, "me");
    let _ = basic_script;
}

#[test]
fn an_off_origin_next_is_refused_and_nothing_is_sent_to_it() {
    // Another host, http for https, and another port: each `next` the driver follows is refused before
    // anything is sent to it (`repositories` itself only hands back the page request).
    for bad in [
        "https://evil.example/2.0/repositories/o/tap/refs/branches?pagelen=100&page=2",
        "http://api.bitbucket.org/2.0/repositories/o/tap/refs/branches?pagelen=100&page=2",
        "https://api.bitbucket.org:8443/2.0/repositories/o/tap/refs/branches?pagelen=100&page=2",
    ] {
        let script = Arc::new(Script::default().then(
            get("/refs/branches?pagelen=100"),
            200,
            json!({"values": [branch_json("main", "h1")], "next": bad}),
        ));
        let error = api(&script).branches(&tap()).unwrap_err();
        assert!(
            matches!(&error, Error::OffOrigin { url } if url == bad),
            "{bad}: {error}"
        );
        assert_eq!(script.requests(), 1, "{bad}: nothing sent to it");
        script.finished();
    }

    // A `next` on the forge's own API origin is followed as before.
    let script = Arc::new(
        Script::default()
            .then(
                get("/refs/branches?pagelen=100"),
                200,
                json!({"values": [branch_json("main", "h1")], "next": format!("{API}/refs/branches?pagelen=100&page=2")}),
            )
            .then(
                request(Method::Get, format!("{API}/refs/branches?pagelen=100&page=2")),
                200,
                json!({"values": [branch_json("topic", "h1")]}),
            ),
    );
    assert_eq!(api(&script).branches(&tap()).unwrap().len(), 2);
    script.finished();
}

#[test]
fn a_multipart_path_with_a_quote_or_control_is_refused_before_any_request() {
    for path in [
        "a\"b.txt".to_owned(),
        "a\rb.txt".to_owned(),
        "a\nb.txt".to_owned(),
        "a\tb.txt".to_owned(),
    ] {
        let script = Arc::new(Script::default());
        let commit = new_commit(vec![Change::Write {
            path: path.clone(),
            content: b"x".to_vec(),
            expected: None,
        }]);
        let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(m) if m.contains(&format!("{path:?}"))),
            "{path:?}: {error}"
        );
        assert_eq!(script.requests(), 0, "{path:?}");
        script.finished();
    }
}

#[test]
fn bitbucket_server_is_refused_on_every_call_with_nothing_sent() {
    let script = Arc::new(Script::default());
    let a = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.example").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    );
    let is_server = |error: &Error| matches!(error, Error::NotSupported { kind: Kind::Bitbucket, operation } if operation.contains("Bitbucket Server (self-hosted)"));
    assert!(is_server(&a.whoami().unwrap_err()), "whoami");
    assert!(
        is_server(&a.file(&tap(), "a.txt", "main").unwrap_err()),
        "file"
    );
    assert!(
        is_server(&a.file_exists(&tap(), "a.txt", "main").unwrap_err()),
        "file_exists"
    );
    assert!(is_server(&a.branches(&tap()).unwrap_err()), "branches");
    assert!(
        is_server(&a.resolve(&tap(), "main").unwrap_err()),
        "resolve"
    );
    assert!(
        is_server(&a.commit_files(&tap(), &new_commit(moves())).unwrap_err()),
        "commit_files"
    );
    assert_eq!(script.requests(), 0);
    script.finished();
}

#[test]
fn an_unsafe_ref_name_sends_no_request() {
    for name in ["..", "a b", "a/../b", "-x", ""] {
        let script = Arc::new(Script::default());
        let a = api(&script);
        assert!(
            matches!(a.resolve(&tap(), name).unwrap_err(), Error::Invalid(_)),
            "resolve {name:?}"
        );
        assert!(
            matches!(
                a.file(&tap(), "a.txt", name).unwrap_err(),
                Error::Invalid(_)
            ),
            "file rev {name:?}"
        );
        let mut commit = new_commit(vec![Change::Write {
            path: "new.txt".into(),
            content: b"x".to_vec(),
            expected: None,
        }]);
        commit.branch = name.to_owned();
        assert!(
            matches!(
                a.commit_files(&tap(), &commit).unwrap_err(),
                Error::Invalid(_)
            ),
            "commit branch {name:?}"
        );
        let mut commit = new_commit(vec![Change::Write {
            path: "new.txt".into(),
            content: b"x".to_vec(),
            expected: None,
        }]);
        commit.branch = "topic".into();
        commit.base_if_absent = Some(name.to_owned());
        assert!(
            matches!(
                a.commit_files(&tap(), &commit).unwrap_err(),
                Error::Invalid(_)
            ),
            "commit base {name:?}"
        );
        assert_eq!(script.requests(), 0, "{name:?}");
        script.finished();
    }
}

#[test]
fn file_at_a_branch_resolves_first_then_reads_both_at_the_resolved_id() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", HEAD))
            .then(
                get(&format!("/src/{HEAD}/docs/a.md?format=meta")),
                200,
                meta_json("docs/a.md", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{HEAD}/docs/a.md")), 200, b"hello"),
    );
    let got = api(&script).file(&tap(), "docs/a.md", "main").unwrap();
    assert_eq!(got.as_deref(), Some(&b"hello"[..]));
    assert_eq!(script.requests(), 3);
    script.finished();
}

#[test]
fn file_at_a_full_commit_id_sends_no_resolve_request() {
    let script = Arc::new(
        Script::default()
            .then(
                get(&format!("/src/{COMMIT}/docs/a.md?format=meta")),
                200,
                meta_json("docs/a.md", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{COMMIT}/docs/a.md")), 200, b"hello"),
    );
    let got = api(&script).file(&tap(), "docs/a.md", COMMIT).unwrap();
    assert_eq!(got.as_deref(), Some(&b"hello"[..]));
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn file_at_a_tag_resolves_through_the_commit_read_and_reads_both_at_that_id() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/v1.0"), 404, json!({}))
            .then(get("/commit/v1.0"), 200, json!({"hash": COMMIT}))
            .then(
                get(&format!("/src/{COMMIT}/docs/a.md?format=meta")),
                200,
                meta_json("docs/a.md", "commit_file", &[]),
            )
            .then_raw(get(&format!("/src/{COMMIT}/docs/a.md")), 200, b"tagged"),
    );
    let got = api(&script).file(&tap(), "docs/a.md", "v1.0").unwrap();
    assert_eq!(got.as_deref(), Some(&b"tagged"[..]));
    assert_eq!(script.requests(), 4);
    script.finished();
}

#[test]
fn file_at_a_rev_that_does_not_resolve_is_none_with_only_the_resolve_requests() {
    // As `resolve`: the branch first, then the revision as Bitbucket names a commit (a tag included).
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/nope"), 404, json!({}))
            .then(get("/commit/nope"), 404, json!({})),
    );
    assert_eq!(
        api(&script).file(&tap(), "docs/a.md", "nope").unwrap(),
        None
    );
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn a_401_with_the_nested_message_is_unauthorized_with_that_message() {
    let nested = json!({"type": "error", "error": {"message": "Account is inactive"}});
    // A listing, a commit read and a sign-in read each refuse through the same mapping.
    let script = Arc::new(Script::default().then(
        get_root("/repositories?role=member&page=1&pagelen=30"),
        401,
        nested.clone(),
    ));
    let error = api(&script)
        .repositories(PageRequest::first(30))
        .unwrap_err();
    assert_eq!(error, Error::Unauthorized("Account is inactive".into()));

    let script = Arc::new(Script::default().then(get(&format!("/commit/{COMMIT}")), 401, nested));
    let error = api(&script).commit(&tap(), COMMIT).unwrap_err();
    assert_eq!(error, Error::Unauthorized("Account is inactive".into()));

    let script = Arc::new(Script::default().then(
        get_root("/user"),
        401,
        json!({"type": "error", "error": {"message": "Account is inactive"}}),
    ));
    let error = api(&script).whoami().unwrap_err();
    assert_eq!(error, Error::Unauthorized("Account is inactive".into()));
}

#[test]
fn an_explicit_cloud_base_reaches_the_cloud_driver_and_keeps_the_serdef_shape() {
    // The constructor normalizes the web address and drops the API base's trailing slash.
    let forge =
        Forge::bitbucket_cloud("https://bitbucket.example/", "http://127.0.0.1:9000/2.0/").unwrap();
    assert_eq!(forge.kind, Kind::Bitbucket);
    assert_eq!(forge.api_base(), "http://127.0.0.1:9000/2.0");
    assert_eq!(forge.base, "https://bitbucket.example");

    // Calls go to the explicit base, and the forge is not refused as Server.
    let cloud = "http://127.0.0.1:9000/2.0/repositories/o/tap";
    let who_req = Request::new(Method::Get, "http://127.0.0.1:9000/2.0/user")
        .header("Accept", "application/json")
        .header("Authorization", "Bearer t0k");
    let script = Arc::new(
        Script::default()
            .then(who_req, 200, json!({"nickname": "ada"}))
            .then(request_at(cloud, ""), 200, repo_json("o/tap")),
    );
    let a = connect(forge.clone(), script.clone(), Some(Token::new("t0k")));
    assert_eq!(a.whoami().unwrap().login, "ada");
    assert_eq!(a.repository(&tap()).unwrap().unwrap().id, tap());
    script.finished();

    // The plain constructor on the same host is still Server and still refused, sending nothing.
    let plain = Forge::new(Kind::Bitbucket, "https://bitbucket.example").unwrap();
    assert_eq!(plain.api_base(), "https://bitbucket.example/rest/api/1.0");
    let script = Arc::new(Script::default());
    let a = connect(plain, script.clone(), Some(Token::new("t0k")));
    assert!(matches!(
        a.whoami().unwrap_err(),
        Error::NotSupported {
            kind: Kind::Bitbucket,
            ..
        }
    ));
    assert_eq!(script.requests(), 0);

    // A bad API base is refused: no scheme, a wrong scheme, no host.
    for bad in [
        "127.0.0.1:9000/2.0",
        "ftp://example.org/2.0",
        "https://",
        "http:///2.0",
        "",
    ] {
        assert!(
            Forge::bitbucket_cloud("https://bitbucket.example", bad).is_err(),
            "{bad:?}"
        );
    }

    // A forge without the override serializes exactly as before; one with it names the field.
    let plain_json =
        serde_json::to_value(Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap())
            .unwrap();
    assert_eq!(
        plain_json,
        json!({"kind": "bitbucket", "base": "https://bitbucket.org"})
    );
    let back: Forge = serde_json::from_value(plain_json).unwrap();
    assert_eq!(back.bitbucket_api_base, None);
    let cloud_json = serde_json::to_value(forge.clone()).unwrap();
    assert_eq!(
        cloud_json["bitbucket_api_base"],
        "http://127.0.0.1:9000/2.0"
    );
    let back: Forge = serde_json::from_value(cloud_json).unwrap();
    assert_eq!(back, forge);
}

fn request_at(base: &str, path: &str) -> Request {
    Request::new(Method::Get, format!("{base}{path}"))
        .header("Accept", "application/json")
        .header("Authorization", "Bearer t0k")
}

// ----- tags -----

fn tag_json(name: &str, hash: &str, message: &str) -> Value {
    json!({
        "name": name, "message": message,
        "target": {"type": "commit", "hash": hash},
    })
}

#[test]
fn a_tag_reads_with_its_message_and_hash_and_an_absent_one_is_none() {
    let script = Arc::new(
        Script::default()
            .then(
                get("/refs/tags/v1"),
                200,
                tag_json("v1", COMMIT, "for the lock"),
            )
            .then(
                get("/refs/tags/nope"),
                404,
                json!({"type": "error", "error": {"message": "not found"}}),
            ),
    );
    assert_eq!(
        api(&script).tag(&tap(), "v1").unwrap(),
        Some(Tag {
            name: "v1".into(),
            sha: COMMIT.into(),
            message: "for the lock".into(),
        })
    );
    assert_eq!(api(&script).tag(&tap(), "nope").unwrap(), None);
    script.finished();
}

#[test]
fn creating_a_tag_on_a_commit_posts_name_target_and_message() {
    let script = Arc::new(
        Script::default().then(
            request(Method::Post, format!("{API}/refs/tags"))
                .json(&json!({"name": "v1", "target": {"hash": COMMIT}, "message": "held"})),
            201,
            tag_json("v1", COMMIT, "held"),
        ),
    );
    assert_eq!(
        api(&script)
            .create_tag(&tap(), "v1", COMMIT, "held")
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
fn creating_a_tag_on_a_branch_resolves_it_first() {
    let script = Arc::new(
        Script::default()
            .then(get("/refs/branches/main"), 200, branch_json("main", COMMIT))
            .then(
                request(Method::Post, format!("{API}/refs/tags"))
                    .json(&json!({"name": "v1", "target": {"hash": COMMIT}, "message": "held"})),
                201,
                tag_json("v1", COMMIT, "held"),
            ),
    );
    assert_eq!(
        api(&script)
            .create_tag(&tap(), "v1", "main", "held")
            .unwrap()
            .sha,
        COMMIT
    );
    script.finished();
}

#[test]
fn creating_an_existing_tag_is_the_one_conflict() {
    let script = Arc::new(
        Script::default().then(
            request(Method::Post, format!("{API}/refs/tags"))
                .json(&json!({"name": "v1", "target": {"hash": COMMIT}, "message": "held"})),
            400,
            json!({"type": "error", "error": {"message": "A tag with this name already exists"}}),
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
fn a_refusal_that_does_not_say_already_exists_is_not_a_conflict_on_bitbucket() {
    for (status, message) in [
        (400, "Invalid tag name"),
        (422, "Validation failed"),
        (409, "Something else entirely"),
    ] {
        let script = Arc::new(
            Script::default().then(
                request(Method::Post, format!("{API}/refs/tags"))
                    .json(&json!({"name": "v1", "target": {"hash": COMMIT}, "message": "held"})),
                status,
                json!({"type": "error", "error": {"message": message}}),
            ),
        );
        let error = api(&script)
            .create_tag(&tap(), "v1", COMMIT, "held")
            .unwrap_err();
        assert!(
            !matches!(error, Error::Conflict(_)),
            "status {status}: {error}"
        );
        assert!(
            matches!(&error, Error::Status { status: s, .. } if *s == status),
            "status {status}: {error}"
        );
        script.finished();
    }
}

#[test]
fn deleting_a_tag_is_true_on_204_and_false_when_absent() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Delete, format!("{API}/refs/tags/v1")),
                204,
                json!(null),
            )
            .then(
                request(Method::Delete, format!("{API}/refs/tags/nope")),
                404,
                json!({"type": "error", "error": {"message": "not found"}}),
            ),
    );
    assert!(api(&script).delete_tag(&tap(), "v1").unwrap());
    assert!(!api(&script).delete_tag(&tap(), "nope").unwrap());
    script.finished();
}

#[test]
fn listing_tags_pages_by_next_and_carries_messages() {
    let next1 = format!("{API}/refs/tags?page=2&pagelen=2");
    let script = Arc::new(
        Script::default()
            .then(
                get("/refs/tags?page=1&pagelen=2"),
                200,
                json!({"values": [tag_json("v1", COMMIT, "one"), tag_json("v2", HEAD, "")], "next": next1}),
            )
            .then(
                request(Method::Get, next1.clone()),
                200,
                json!({"values": [tag_json("v3", COMMIT, "three")]}),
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
    assert_eq!(page.items[0].message, "one");
    assert_eq!(page.items[1].message, "");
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

#[test]
fn an_off_origin_tag_next_is_refused_and_nothing_is_sent_to_it() {
    let bad = "https://evil.example/2.0/repositories/o/tap/refs/tags?page=2&pagelen=50";
    let script = Arc::new(Script::default().then(
        get("/refs/tags?page=1&pagelen=50"),
        200,
        json!({"values": [tag_json("v1", COMMIT, "one")], "next": bad}),
    ));
    let error = api(&script)
        .list_tags(&tap(), PageRequest::first(50))
        .unwrap_err();
    assert!(
        matches!(&error, Error::OffOrigin { url } if url == bad),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn a_bad_tag_name_or_target_sends_nothing_on_bitbucket() {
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

// ----- RepoLock on the scripted Bitbucket -----

#[test]
fn the_suite_lock_on_bitbucket_free_held_and_stale() {
    // Free: repository, resolve the default branch, create; the read-back and the release read on drop
    // carry the message the create sent (message captured from the POST).
    let sent: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let captured = sent.clone();
    let read_back = {
        let held = sent.clone();
        move |request: &Request| {
            assert_eq!(request.method, Method::Get);
            (
                200,
                tag_json("suite-lock", COMMIT, &held.lock().unwrap().clone()),
            )
        }
    };
    let release_read = read_back.clone();
    let script = Arc::new(
        Script::default()
            .then(get(""), 200, repo_json("o/tap"))
            .then(get("/refs/branches/main"), 200, branch_json("main", COMMIT))
            .then_any_check(
                201,
                vec![],
                tag_json("suite-lock", COMMIT, "held"),
                move |request| {
                    let body: Value =
                        serde_json::from_slice(request.body.as_deref().unwrap_or(&[])).unwrap();
                    assert_eq!(request.method, Method::Post);
                    assert!(
                        body["message"].as_str().unwrap().starts_with("cidf "),
                        "{body}"
                    );
                    *captured.lock().unwrap() = body["message"].as_str().unwrap().to_owned();
                },
            )
            .then_dynamic(read_back)
            .then_dynamic(release_read)
            .then(
                request(Method::Delete, format!("{API}/refs/tags/suite-lock")),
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
    assert!(sent.lock().unwrap().starts_with("cidf "));
    let _ = lock.release();
    script.finished();

    // Held: create refused 400, read back fresh -> Locked by its holder.
    let script = Arc::new(
        Script::default()
            .then(get(""), 200, repo_json("o/tap"))
            .then(get("/refs/branches/main"), 200, branch_json("main", COMMIT))
            .then_any(400, json!({"type": "error", "error": {"message": "A tag with this name already exists"}}))
            .then(get("/refs/tags/suite-lock"), 200, tag_json("suite-lock", COMMIT, "kit 9999999999")),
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

    // Stale: refused, read back old, deleted and recreated; the read-back and the release read carry the
    // message the second create sent.
    let sent2: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let captured2 = sent2.clone();
    let read_back2 = {
        let held = sent2.clone();
        move |request: &Request| {
            assert_eq!(request.method, Method::Get);
            (
                200,
                tag_json("suite-lock", COMMIT, &held.lock().unwrap().clone()),
            )
        }
    };
    let release_read2 = read_back2.clone();
    let script = Arc::new(
        Script::default()
            .then(get(""), 200, repo_json("o/tap"))
            .then(get("/refs/branches/main"), 200, branch_json("main", COMMIT))
            .then_any(400, json!({"type": "error", "error": {"message": "A tag with this name already exists"}}))
            .then(get("/refs/tags/suite-lock"), 200, tag_json("suite-lock", COMMIT, "kit 1000"))
            .then(request(Method::Delete, format!("{API}/refs/tags/suite-lock")), 204, json!(null))
            .then(get("/refs/branches/main"), 200, branch_json("main", COMMIT))
            .then_any_check(
                201,
                vec![],
                tag_json("suite-lock", COMMIT, "held"),
                move |request| {
                    let body: Value =
                        serde_json::from_slice(request.body.as_deref().unwrap_or(&[])).unwrap();
                    *captured2.lock().unwrap() = body["message"].as_str().unwrap().to_owned();
                },
            )
            .then_dynamic(read_back2)
            .then_dynamic(release_read2)
            .then(
                request(Method::Delete, format!("{API}/refs/tags/suite-lock")),
                204,
                json!(null),
            ),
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
    let _ = lock.release();
    script.finished();
}

const EXPECTED_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn commit_files_with_an_expected_head_posts_that_parent() {
    let mut queue = VecDeque::new();
    let script = Script::default()
        .then(
            get("/refs/branches/main"),
            200,
            branch_json("main", EXPECTED_HEAD),
        )
        .then(
            get(&format!("/src/{EXPECTED_HEAD}/new.txt?format=meta")),
            404,
            json!({}),
        );
    for (req, st, headers, body, _check, _reply) in script.expected.lock().unwrap().drain(..) {
        queue.push_back((req, st, headers, body, None, None));
    }
    let transport = Arc::new(AnyPost {
        seen: Mutex::new(vec![]),
        queue: Mutex::new(queue),
    });
    let a = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        transport.clone(),
        Some(Token::new("t0k")),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(EXPECTED_HEAD.into());
    let outcome = a.commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-1".into()
        }
    );
    let seen = transport.seen.lock().unwrap();
    let post = seen.iter().find(|r| r.method == Method::Post).unwrap();
    let body = String::from_utf8_lossy(post.body.as_ref().unwrap()).into_owned();
    assert!(
        body.contains(&format!("name=\"parents\"\r\n\r\n{EXPECTED_HEAD}")),
        "parents field:\n{body}"
    );
}

#[test]
fn commit_files_expected_head_that_differs_at_the_read_conflicts_with_no_post() {
    let script = Arc::new(Script::default().then(
        get("/refs/branches/main"),
        200,
        branch_json("main", EXPECTED_HEAD),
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
fn commit_files_expected_head_on_an_absent_branch_conflicts_before_the_base_is_read() {
    // The branch is gone (404); with base_if_absent and expected_head both set, the driver must not
    // read the base or post: the head the caller checked is no branch's head now.
    let script = Arc::new(Script::default().then(get("/refs/branches/gone"), 404, json!({})));
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.branch = "gone".into();
    commit.base_if_absent = Some("main".into());
    commit.expected_head = Some(EXPECTED_HEAD.into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("no branch") && m.contains(EXPECTED_HEAD)),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn commit_files_expected_head_on_an_absent_branch_without_a_base_conflicts() {
    // The branch is gone (404) and no base was given either: with an expected_head the answer is Conflict
    // ("expected head X, found no branch"), not Invalid, so a caller retrying on Conflict sees it.
    let script = Arc::new(Script::default().then(get("/refs/branches/gone"), 404, json!({})));
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.branch = "gone".into();
    commit.base_if_absent = None;
    commit.expected_head = Some(EXPECTED_HEAD.into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("no branch") && m.contains(EXPECTED_HEAD)),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn commit_files_expected_head_that_moves_before_the_post_conflicts_on_the_409() {
    // The head matches at the read, so the parents field carries the expected head; the branch then
    // moves, and Bitbucket refuses (409, as it documents for a parent that is not the branch tip).
    let mut queue = VecDeque::new();
    let script = Script::default()
        .then(
            get("/refs/branches/main"),
            200,
            branch_json("main", EXPECTED_HEAD),
        )
        .then(
            get(&format!("/src/{EXPECTED_HEAD}/new.txt?format=meta")),
            404,
            json!({}),
        );
    for (req, st, headers, body, _check, _reply) in script.expected.lock().unwrap().drain(..) {
        queue.push_back((req, st, headers, body, None, None));
    }
    let transport = Arc::new(PostStatus {
        queue: Mutex::new(queue),
        status: 409,
        seen: Mutex::new(vec![]),
    });
    let a = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        transport.clone(),
        Some(Token::new("t0k")),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(EXPECTED_HEAD.into());
    let error = a.commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("moved")),
        "{error}"
    );
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "branch read, meta read, refused POST");
    let post = seen.iter().find(|r| r.method == Method::Post).unwrap();
    let body = String::from_utf8_lossy(post.body.as_ref().unwrap()).into_owned();
    assert!(
        body.contains(&format!("name=\"parents\"\r\n\r\n{EXPECTED_HEAD}")),
        "parents field:\n{body}"
    );
}

#[test]
fn commit_statuses_have_no_id_and_follow_next() {
    // Bitbucket's commit status object, after its public API description: a `key`, no numeric id.
    let first = json!({
        "size": 2,
        "next": format!("{API}/commit/{COMMIT}/statuses?page=2"),
        "values": [{"type": "build", "key": "BB-DEPLOY", "name": "BB-DEPLOY-1", "state": "SUCCESSFUL",
                    "url": "https://ci.example/1", "description": "Unit tests",
                    "created_on": "2026-01-01T00:00:00Z", "updated_on": "2026-01-02T00:00:00Z"}],
    });
    let second = json!({"values": [{"type": "build", "key": "lint", "state": "STOPPED"}]});
    let script = Arc::new(
        Script::default()
            .then(
                Request::new(
                    Method::Get,
                    format!("{API}/commit/{COMMIT}/statuses?sort=-updated_on&pagelen=100"),
                )
                .header("Accept", "application/json")
                .header("Authorization", "Bearer t0k"),
                200,
                first,
            )
            .then(
                Request::new(
                    Method::Get,
                    format!("{API}/commit/{COMMIT}/statuses?page=2"),
                )
                .header("Accept", "application/json")
                .header("Authorization", "Bearer t0k"),
                200,
                second,
            ),
    );
    let api = connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    );
    let listing = api
        .statuses_listing(&RepoId::new("o", "tap"), COMMIT)
        .unwrap();
    assert!(listing.is_complete());
    let read: Vec<_> = listing
        .items
        .iter()
        .map(|s| (s.id, s.context.as_str(), s.state, s.created.as_str()))
        .collect();
    assert_eq!(
        read,
        [
            (
                None,
                "BB-DEPLOY",
                StatusState::Success,
                "2026-01-02T00:00:00Z"
            ),
            (None, "lint", StatusState::Error, ""),
        ]
    );
    script.finished();
}

// ----- Pull requests, ancestry and branch heads; the answers follow Bitbucket's public API description -----

fn pull_side(repo: Option<&str>, branch: &str, hash: &str) -> Value {
    json!({"branch": {"name": branch}, "commit": {"hash": hash},
           "repository": repo.map(|full| json!({"full_name": full}))})
}

fn pull_request_json(id: u64, state: &str, source: Value) -> Value {
    json!({
        "id": id, "title": "A change", "state": state, "draft": false,
        "summary": {"raw": "why"}, "author": {"nickname": "ada"},
        "source": source, "destination": pull_side(Some("o/tap"), "main", "bbbbbbbbbbbb"),
        "links": {"html": {"href": format!("https://bitbucket.org/o/tap/pull-requests/{id}")}},
    })
}

fn cloud(script: &Arc<Script>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Bitbucket, "https://bitbucket.org").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    )
}

fn get_url(url: String) -> Request {
    Request::new(Method::Get, url)
        .header("Accept", "application/json")
        .header("Authorization", "Bearer t0k")
}

#[test]
fn pull_requests_carry_full_commit_ids_each_read_once() {
    let (head, base) = ("a".repeat(40), "b".repeat(40));
    let script = Arc::new(
        Script::default()
            .then(
                get_url(format!(
                    "{API}/pullrequests?state=MERGED&state=DECLINED&state=SUPERSEDED&page=1&pagelen=50"
                )),
                200,
                json!({"values": [
                    pull_request_json(1, "MERGED", pull_side(Some("ada/tap"), "topic", "aaaaaaaaaaaa")),
                    pull_request_json(2, "DECLINED", pull_side(None, "gone", "cccccccccccc")),
                ], "next": format!("{API}/pullrequests?page=2")}),
            )
            .then(
                get_url(format!("{ROOT}/repositories/ada/tap/commit/aaaaaaaaaaaa")),
                200,
                json!({"hash": head}),
            )
            .then(
                get_url(format!("{API}/commit/bbbbbbbbbbbb")),
                200,
                json!({"hash": base}),
            ),
    );
    let page = cloud(&script)
        .pulls(
            &RepoId::new("o", "tap"),
            PullFilter::Closed,
            PageRequest::first(100),
        )
        .unwrap();
    assert_eq!(
        page.next,
        Some(PageRequest {
            page: 2,
            per_page: 50
        })
    );
    let read: Vec<_> = page
        .items
        .iter()
        .map(|p| (p.number, p.state, p.head.sha.clone(), p.base.sha.clone()))
        .collect();
    assert_eq!(
        read,
        [
            (1, PullState::Merged, head.clone(), base.clone()),
            // The fork is gone: its short id is not passed on as a commit id.
            (2, PullState::Closed, String::new(), base),
        ]
    );
    assert_eq!(page.items[0].head.repo, Some(RepoId::new("ada", "tap")));
    assert_eq!(page.items[0].body, "why");
    script.finished();
}

#[test]
fn one_pull_request_and_a_missing_one() {
    let script = Arc::new(
        Script::default()
            .then(
                get_url(format!("{API}/pullrequests/3")),
                200,
                pull_request_json(3, "OPEN", pull_side(Some("o/tap"), "topic", COMMIT)),
            )
            .then(
                get_url(format!("{API}/commit/bbbbbbbbbbbb")),
                404,
                json!({}),
            )
            .then(get_url(format!("{API}/pullrequests/4")), 404, json!({})),
    );
    let api = cloud(&script);
    let repo = RepoId::new("o", "tap");
    let pull = api.pull(&repo, 3).unwrap().unwrap();
    assert_eq!(
        (pull.state, pull.head.sha.as_str(), pull.base.sha.as_str()),
        (PullState::Open, COMMIT, "")
    );
    assert_eq!(api.pull(&repo, 4).unwrap(), None);
    script.finished();
}

#[test]
fn ancestry_by_the_merge_base_and_a_branch_head() {
    let other = "c".repeat(40);
    let at = format!("{API}/merge-base/{COMMIT}..{other}");
    let script = Arc::new(
        Script::default()
            .then(
                get_url(at.clone()),
                200,
                json!({"type": "commit", "hash": COMMIT}),
            )
            .then(
                get_url(at.clone()),
                200,
                json!({"type": "commit", "hash": other}),
            )
            .then(get_url(at), 404, json!({}))
            .then(
                get_url(format!("{API}/refs/branches/main")),
                200,
                json!({"name": "main", "target": {"hash": COMMIT}}),
            )
            .then(get_url(format!("{API}/refs/branches/none")), 404, json!({})),
    );
    let api = cloud(&script);
    let repo = RepoId::new("o", "tap");
    assert!(api.is_ancestor(&repo, COMMIT, &other).unwrap());
    assert!(!api.is_ancestor(&repo, COMMIT, &other).unwrap());
    assert!(api.is_ancestor(&repo, COMMIT, &other).is_err());
    assert_eq!(
        api.branch_head(&repo, "main").unwrap().as_deref(),
        Some(COMMIT)
    );
    assert_eq!(api.branch_head(&repo, "none").unwrap(), None);
    script.finished();
}
