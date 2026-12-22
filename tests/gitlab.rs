//! The GitLab driver: the requests it sends, scripted step by step, and what each answer maps to.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://gitlab.example/api/v4";
const PROJECT: &str = "/projects/o%2Ftap";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const BASE_HEAD: &str = "fedcba9876543210fedcba9876543210fedcba98";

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

    /// Any request: the evaluated expected request is built by `check` from the request actually sent
    /// (for a lock POST, whose message carries the current second).
    fn then_any(self, status: u16, body: Value) -> Self {
        self.then_any_check(status, vec![], body, |_| {})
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

    fn then_bytes(self, request: Request, status: u16, body: &[u8]) -> Self {
        self.expected.lock().unwrap().push_back((
            request,
            status,
            vec![],
            body.to_vec(),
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
        Forge::new(Kind::Gitlab, "https://gitlab.example").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    )
}

fn request(method: Method, path: &str) -> Request {
    Request::new(method, format!("{API}{path}"))
        .header("Accept", "application/json")
        .header("Authorization", "Bearer t0k")
}

fn proj(method: Method, suffix: &str) -> Request {
    request(method, &format!("{PROJECT}{suffix}"))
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
        committer: Some(who("Ada")),
        expected_head: None,
        changes,
    }
}

fn project_json(full: &str, visibility: &str) -> Value {
    json!({
        "id": 55,
        "name": full.rsplit('/').next().unwrap_or(full),
        "path_with_namespace": full,
        "visibility": visibility,
        "description": "A project",
        "default_branch": "main",
        "archived": false,
        "empty_repo": false,
        "web_url": format!("https://gitlab.example/{full}"),
        "http_url_to_repo": format!("https://gitlab.example/{full}.git"),
    })
}

fn branch_json(name: &str, head: &str) -> Value {
    json!({"name": name, "commit": {"id": head}})
}

fn held_meta(blob_id: &str, bytes: &[u8]) -> Value {
    held_meta_at(blob_id, bytes, "file-last-commit")
}

fn held_meta_at(blob_id: &str, bytes: &[u8], last_commit_id: &str) -> Value {
    json!({
        "file_path": "x", "blob_id": blob_id, "last_commit_id": last_commit_id,
        "content": cidf::url::base64(bytes), "encoding": "base64",
    })
}

fn version_json(id: &str, subject: &str, author: &str) -> Value {
    json!({
        "id": id,
        "title": subject,
        "message": format!("{subject}\n\nA body the subject does not hold."),
        "author_name": author,
        "authored_date": "2026-03-04T05:06:07Z",
        "committed_date": "2026-04-05T06:07:08Z",
    })
}

fn version(id: &str, subject: &str, author: &str) -> Version {
    Version {
        commit: id.into(),
        // The author date, not the (later) committer date.
        date: "2026-03-04T05:06:07Z".into(),
        subject: subject.into(),
        author: author.into(),
    }
}

#[test]
fn whoami_asks_the_user_and_reads_the_username() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/user"),
        200,
        json!({"id": 7, "username": "bob", "name": "Bob Example", "email": "bob@example.org"}),
    ));
    let user = api(&script).whoami().unwrap();
    assert_eq!(
        user,
        User {
            login: "bob".into(),
            id: 7,
            name: Some("Bob Example".into()),
            email: Some("bob@example.org".into()),
        }
    );
    script.finished();
}

#[test]
fn repositories_page_by_x_next_page_and_need_no_permissions_in_a_simple_listing() {
    let first = {
        let mut v = project_json("team/first", "private");
        v["permissions"] = json!({"project_access": {"access_level": 40}});
        v
    };
    let mut second = project_json("team/second", "public");
    second["empty_repo"] = json!(true);
    // A `simple=true` listing leaves the links and the permissions out.
    second.as_object_mut().unwrap().remove("web_url");
    second.as_object_mut().unwrap().remove("http_url_to_repo");
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(
                    Method::Get,
                    "/projects?membership=true&simple=true&page=1&per_page=2",
                ),
                200,
                vec![("x-next-page".into(), "2".into())],
                json!([first, second]),
            )
            .then_headers(
                request(
                    Method::Get,
                    "/projects?membership=true&simple=true&page=2&per_page=2",
                ),
                200,
                vec![("x-next-page".into(), String::new())],
                json!([project_json("team/third", "internal")]),
            ),
    );
    let page = api(&script)
        .repositories(PageRequest {
            page: 1,
            per_page: 2,
        })
        .unwrap();
    assert_eq!(
        page.next,
        Some(PageRequest {
            page: 2,
            per_page: 2
        })
    );
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].id, RepoId::parse("team/first").unwrap());
    assert!(page.items[0].private);
    assert_eq!(
        page.items[0].permission,
        Permission {
            read: true,
            write: true,
            admin: false
        }
    );
    assert_eq!(page.items[1].permission, Permission::default());
    assert!(page.items[1].empty);
    assert_eq!(page.items[1].web_url, "https://gitlab.example/team/second");
    assert_eq!(
        page.items[1].clone_url,
        "https://gitlab.example/team/second.git"
    );
    let rest = api(&script)
        .repositories(PageRequest {
            page: 2,
            per_page: 2,
        })
        .unwrap();
    assert_eq!(rest.next, None);
    assert_eq!(rest.items.len(), 1);
    script.finished();
}

#[test]
fn a_nested_group_project_is_named_by_its_encoded_full_path() {
    let full = {
        let mut v = project_json("group/sub/project", "internal");
        v["permissions"] = json!({"group_access": {"access_level": 50}});
        v
    };
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/projects/group%2Fsub%2Fproject"),
        200,
        full,
    ));
    let repo = RepoId::parse("group/sub/project").unwrap();
    assert_eq!(
        (repo.owner.as_str(), repo.name.as_str()),
        ("group/sub", "project")
    );
    let got = api(&script).repository(&repo).unwrap().unwrap();
    assert_eq!(got.id, repo);
    assert!(got.private);
    assert_eq!(
        got.permission,
        Permission {
            read: true,
            write: true,
            admin: true
        }
    );
    script.finished();
}

#[test]
fn a_repository_the_forge_does_not_find_is_none() {
    let script = Arc::new(Script::default().then(
        proj(Method::Get, ""),
        404,
        json!({"message": "404 Project Not Found"}),
    ));
    assert_eq!(api(&script).repository(&tap()).unwrap(), None);
    script.finished();
}

#[test]
fn a_file_reads_the_raw_endpoint_and_a_missing_one_is_none() {
    let script = Arc::new(
        Script::default()
            .then_bytes(
                proj(
                    Method::Get,
                    "/repository/files/docs%2Fhello.txt/raw?ref=main",
                ),
                200,
                b"hello\n",
            )
            .then(
                proj(Method::Get, "/repository/files/nope.txt/raw?ref=main"),
                404,
                json!({"message": "404 File Not Found"}),
            ),
    );
    assert_eq!(
        api(&script).file(&tap(), "docs/hello.txt", "main").unwrap(),
        Some(b"hello\n".to_vec())
    );
    assert_eq!(api(&script).file(&tap(), "nope.txt", "main").unwrap(), None);
    script.finished();
}

#[test]
fn file_exists_reads_the_metadata_endpoint() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/old.txt?ref={COMMIT}"),
                ),
                200,
                held_meta("blob-old", b"before"),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/nope.txt?ref={COMMIT}"),
                ),
                404,
                json!({}),
            ),
    );
    assert!(api(&script).file_exists(&tap(), "old.txt", COMMIT).unwrap());
    assert!(!api(&script)
        .file_exists(&tap(), "nope.txt", COMMIT)
        .unwrap());
    script.finished();
}

#[test]
fn resolve_a_branch_asks_the_branch_first() {
    let script = Arc::new(Script::default().then(
        proj(Method::Get, "/repository/branches/main"),
        200,
        branch_json("main", COMMIT),
    ));
    assert_eq!(
        api(&script).resolve(&tap(), "main").unwrap(),
        Some(Resolved {
            commit: COMMIT.into(),
            branch: Some("main".into()),
        })
    );
    script.finished();
}

#[test]
fn resolve_a_name_that_is_no_branch_goes_to_the_commit() {
    let script = Arc::new(
        Script::default()
            .then(proj(Method::Get, "/repository/branches/v1"), 404, json!({}))
            .then(
                proj(Method::Get, "/repository/commits/v1"),
                200,
                json!({"id": COMMIT}),
            )
            .then(
                proj(Method::Get, "/repository/branches/nope"),
                404,
                json!({}),
            )
            .then(
                proj(Method::Get, "/repository/commits/nope"),
                404,
                json!({}),
            ),
    );
    assert_eq!(
        api(&script).resolve(&tap(), "v1").unwrap(),
        Some(Resolved {
            commit: COMMIT.into(),
            branch: None,
        })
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
fn commit_takes_a_full_id_only_and_a_missing_commit_is_none() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, &format!("/repository/commits/{COMMIT}")),
                200,
                version_json(COMMIT, "Record the files", "Ada"),
            )
            .then(
                proj(
                    Method::Get,
                    "/repository/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ),
                404,
                json!({}),
            ),
    );
    assert_eq!(
        api(&script).commit(&tap(), COMMIT).unwrap(),
        Some(version(COMMIT, "Record the files", "Ada"))
    );
    assert_eq!(
        api(&script)
            .commit(&tap(), "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .unwrap(),
        None
    );
    let script = Arc::new(Script::default());
    let error = api(&script).commit(&tap(), "main").unwrap_err();
    assert!(matches!(error, Error::Address(_)), "{error}");
    assert_eq!(script.requests(), 0);
    script.finished();
}

#[test]
fn branches_page_by_the_link_header_with_name_and_head_only() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                proj(Method::Get, "/repository/branches?page=1&per_page=100"),
                200,
                vec![(
                    "link".into(),
                    format!(
                        "<{API}{PROJECT}/repository/branches?page=2&per_page=100>; rel=\"next\""
                    ),
                )],
                json!([branch_json("main", COMMIT)]),
            )
            .then(
                proj(Method::Get, "/repository/branches?page=2&per_page=100"),
                200,
                json!([branch_json("topic", BASE_HEAD)]),
            ),
    );
    assert_eq!(
        api(&script).branches(&tap()).unwrap(),
        vec![
            Branch {
                name: "main".into(),
                head: COMMIT.into()
            },
            Branch {
                name: "topic".into(),
                head: BASE_HEAD.into()
            },
        ]
    );
    script.finished();
}

#[test]
fn branches_past_the_page_bound_are_an_error() {
    let mut script = Script::default();
    for page in 1..=10u32 {
        script = script.then_headers(
            proj(
                Method::Get,
                &format!("/repository/branches?page={page}&per_page=100"),
            ),
            200,
            vec![("x-next-page".into(), (page + 1).to_string())],
            json!([branch_json("main", COMMIT)]),
        );
    }
    let script = Arc::new(script);
    let error = api(&script).branches(&tap()).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("branches")),
        "{error}"
    );
    assert_eq!(script.requests(), 10);
    script.finished();
}

#[test]
fn a_tree_lists_blobs_only_with_the_blob_id_as_sha_and_pages_by_link() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                proj(
                    Method::Get,
                    &format!("/repository/tree?ref={COMMIT}&recursive=true&page=1&per_page=100"),
                ),
                200,
                vec![(
                    "link".into(),
                    format!(
                        "<{API}{PROJECT}/repository/tree?ref={COMMIT}&recursive=true&page=2&per_page=100>; rel=\"next\""
                    ),
                )],
                json!([
                    {"id": "blob-a", "name": "a.txt", "type": "blob", "path": "a.txt", "mode": "100644"},
                    {"id": "tree-docs", "name": "docs", "type": "tree", "path": "docs", "mode": "040000"},
                ]),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/tree?ref={COMMIT}&recursive=true&page=2&per_page=100"),
                ),
                200,
                json!([
                    {"id": "blob-b", "name": "run.sh", "type": "blob", "path": "docs/run.sh", "mode": "100755"},
                ]),
            ),
    );
    let tree = api(&script).tree(&tap(), COMMIT).unwrap();
    assert_eq!(
        tree,
        vec![
            TreeFile {
                path: "a.txt".into(),
                size: None,
                sha: Some("blob-a".into()),
                mode: Some("100644".into()),
            },
            TreeFile {
                path: "docs/run.sh".into(),
                size: None,
                sha: Some("blob-b".into()),
                mode: Some("100755".into()),
            },
        ]
    );
    script.finished();
}

#[test]
fn a_tree_past_its_page_bound_is_an_error_never_a_cut_list() {
    let mut script = Script::default();
    for page in 1..=20u32 {
        script = script.then_headers(
            proj(
                Method::Get,
                &format!("/repository/tree?ref={COMMIT}&recursive=true&page={page}&per_page=100"),
            ),
            200,
            vec![("x-next-page".into(), (page + 1).to_string())],
            json!([
                {"id": "blob-a", "name": "a.txt", "type": "blob", "path": "a.txt", "mode": "100644"},
            ]),
        );
    }
    let script = Arc::new(script);
    let error = api(&script).tree(&tap(), COMMIT).unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("2000 entries")),
        "{error}"
    );
    // Twenty pages were read; the 21st ask is refused without a request.
    assert_eq!(script.requests(), 20);
    script.finished();
}

#[test]
fn a_tree_of_a_name_is_refused_before_any_request() {
    let script = Arc::new(Script::default());
    let error = api(&script).tree(&tap(), "main").unwrap_err();
    assert!(matches!(error, Error::Address(_)), "{error}");
    assert_eq!(script.requests(), 0);
    script.finished();
}

#[test]
fn a_history_is_cut_at_the_limit_without_asking_the_next_page() {
    let script = Arc::new(Script::default().then_headers(
        proj(
            Method::Get,
            "/repository/commits?ref_name=main&path=notes.md&page=1&per_page=100",
        ),
        200,
        vec![(
            "link".into(),
            format!(
                "<{API}{PROJECT}/repository/commits?ref_name=main&path=notes.md&page=2&per_page=100>; rel=\"next\""
            ),
        )],
        json!([
            version_json("c3", "Third", "Ada"),
            version_json("c2", "Second", "Ada"),
            version_json("c1", "First", "Carl"),
        ]),
    ));
    let history = api(&script)
        .history(&tap(), "main", "notes.md", Some(2))
        .unwrap();
    assert_eq!(
        history,
        vec![
            version("c3", "Third", "Ada"),
            version("c2", "Second", "Ada")
        ]
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn a_history_over_two_pages_reads_both_and_an_empty_path_is_omitted() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                proj(
                    Method::Get,
                    "/repository/commits?ref_name=main&page=1&per_page=100",
                ),
                200,
                vec![("x-next-page".into(), "2".into())],
                json!([version_json("c1", "Record the files", "Ada")]),
            )
            .then(
                proj(
                    Method::Get,
                    "/repository/commits?ref_name=main&page=2&per_page=100",
                ),
                200,
                json!([version_json("c0", "Open the files", "Carl")]),
            ),
    );
    let history = api(&script).history(&tap(), "main", "", None).unwrap();
    assert_eq!(
        history,
        vec![
            version("c1", "Record the files", "Ada"),
            version("c0", "Open the files", "Carl"),
        ]
    );
    script.finished();
}

#[test]
fn a_history_past_its_page_bound_is_an_error() {
    let mut script = Script::default();
    for page in 1..=10u32 {
        script = script.then_headers(
            proj(
                Method::Get,
                &format!("/repository/commits?ref_name=main&page={page}&per_page=100"),
            ),
            200,
            vec![("x-next-page".into(), (page + 1).to_string())],
            json!([version_json("c1", "One", "Ada")]),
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

// ----- commit_files -----

fn post_commit(actions: Value, extra: Value) -> Request {
    let mut body = json!({
        "branch": "main",
        "commit_message": "Record the files",
        "actions": actions,
    });
    if let Value::Object(extra) = extra {
        body.as_object_mut().unwrap().extend(extra);
    }
    proj(Method::Post, "/repository/commits").json(&body)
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
        Change::Write {
            path: "run.sh".into(),
            content: b"new-run".to_vec(),
            expected: None,
        },
        Change::Delete {
            path: "gone.txt".into(),
            expected: None,
        },
    ]
}

/// The branch read and the four path reads of `moves()` on `main` at `head`.
fn reads(head: &str) -> Script {
    Script::default()
        .then(
            proj(Method::Get, "/repository/branches/main"),
            200,
            branch_json("main", head),
        )
        .then(
            proj(
                Method::Get,
                &format!("/repository/files/new.txt?ref={head}"),
            ),
            404,
            json!({}),
        )
        .then(
            proj(
                Method::Get,
                &format!("/repository/files/old.txt?ref={head}"),
            ),
            200,
            held_meta("blob-old", b"before"),
        )
        .then(
            proj(Method::Get, &format!("/repository/files/run.sh?ref={head}")),
            200,
            held_meta("blob-run", b"old-run"),
        )
        .then(
            proj(
                Method::Get,
                &format!("/repository/files/gone.txt?ref={head}"),
            ),
            200,
            held_meta("blob-gone", b"remove me"),
        )
}

fn root_listing(head: &str) -> Request {
    proj(
        Method::Get,
        &format!("/repository/tree?ref={head}&page=1&per_page=100"),
    )
}

#[test]
fn a_commit_on_an_existing_branch_reads_every_path_then_posts_once() {
    let head = COMMIT;
    let script = Arc::new(
        reads(head)
            .then(
                root_listing(head),
                200,
                json!([
                    {"id": "blob-old", "name": "old.txt", "type": "blob", "path": "old.txt", "mode": "100644"},
                    {"id": "blob-run", "name": "run.sh", "type": "blob", "path": "run.sh", "mode": "100755"},
                    {"id": "blob-gone", "name": "gone.txt", "type": "blob", "path": "gone.txt", "mode": "100644"},
                ]),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "create", "file_path": "new.txt", "content": cidf::url::base64(b"fresh"), "encoding": "base64"},
                        {"action": "update", "file_path": "old.txt", "content": cidf::url::base64(b"after"), "encoding": "base64", "last_commit_id": "file-last-commit", "execute_filemode": false},
                        {"action": "update", "file_path": "run.sh", "content": cidf::url::base64(b"new-run"), "encoding": "base64", "last_commit_id": "file-last-commit", "execute_filemode": true},
                        {"action": "delete", "file_path": "gone.txt", "last_commit_id": "file-last-commit"},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                201,
                json!({"id": "commit-1"}),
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
fn a_create_on_a_new_branch_starts_from_the_base() {
    let script = Arc::new(
        Script::default()
            .then(proj(Method::Get, "/repository/branches/topic"), 404, json!({}))
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", BASE_HEAD),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/new.txt?ref={BASE_HEAD}"),
                ),
                404,
                json!({}),
            )
            .then(
                proj(Method::Post, "/repository/commits").json(&json!({
                    "branch": "topic",
                    "commit_message": "Record the files",
                    "start_branch": "main",
                    "author_name": "Ada",
                    "author_email": "Ada@example.org",
                    "actions": [
                        {"action": "create", "file_path": "new.txt", "content": cidf::url::base64(b"fresh"), "encoding": "base64"}
                    ]
                })),
                201,
                json!({"id": "commit-2"}),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: Some(Expected::Absent),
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
fn an_update_with_the_right_expected_version_is_sent() {
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(Method::Get, &format!("/repository/files/old.txt?ref={head}")),
                200,
                held_meta("blob-old", b"before"),
            )
            .then(
                root_listing(head),
                200,
                json!([
                    {"id": "blob-old", "name": "old.txt", "type": "blob", "path": "old.txt", "mode": "100644"},
                ]),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "update", "file_path": "old.txt", "content": cidf::url::base64(b"after"), "encoding": "base64", "last_commit_id": "file-last-commit", "execute_filemode": false},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                201,
                json!({"id": "commit-3"}),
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
            commit: "commit-3".into()
        }
    );
    script.finished();
}

#[test]
fn a_stale_expected_version_conflicts_and_no_post_is_sent() {
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/old.txt?ref={head}"),
                ),
                200,
                held_meta("blob-old", b"before"),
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
fn a_stale_expected_version_conflicts_even_when_the_bytes_are_already_there() {
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/old.txt?ref={head}"),
                ),
                200,
                held_meta("blob-old", b"after"),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: Some(Expected::Blob("blob-stale".into())),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(matches!(error, Error::Conflict(_)), "{error}");
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn absent_expected_on_a_path_that_exists_conflicts_and_no_post_is_sent() {
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/old.txt?ref={head}"),
                ),
                200,
                held_meta("blob-old", b"before"),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: Some(Expected::Absent),
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("no file") && m.contains("blob-old")),
        "{error}"
    );
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn changes_already_true_send_only_the_reads() {
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/same.txt?ref={head}"),
                ),
                200,
                held_meta("blob-same", b"same"),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/absent.txt?ref={head}"),
                ),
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
fn a_repeated_path_is_refused_before_any_request() {
    let script = Arc::new(Script::default());
    let commit = new_commit(vec![
        Change::Write {
            path: "new.txt".into(),
            content: b"one".to_vec(),
            expected: None,
        },
        Change::Write {
            path: "new.txt".into(),
            content: b"two".to_vec(),
            expected: None,
        },
    ]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(matches!(error, Error::Invalid(_)), "{error}");
    assert_eq!(script.requests(), 0);
    script.finished();
}

#[test]
fn a_missing_branch_without_a_base_is_refused_after_the_branch_read() {
    let script = Arc::new(Script::default().then(
        proj(Method::Get, "/repository/branches/topic"),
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
        matches!(&error, Error::Invalid(m) if m.contains("topic") && m.contains("no base")),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn a_refused_post_is_a_conflict_for_already_exists_does_not_exist_and_409() {
    // A create the forge says already exists (400, its own words).
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(Method::Get, &format!("/repository/files/new.txt?ref={head}")),
                404,
                json!({}),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "create", "file_path": "new.txt", "content": cidf::url::base64(b"fresh"), "encoding": "base64"},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                400,
                json!({"message": "A file with this name already exists: new.txt"}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("already exists")),
        "{error}"
    );
    script.finished();

    // An update of a file that is no longer there (400, its own words).
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(Method::Get, &format!("/repository/files/old.txt?ref={head}")),
                200,
                held_meta("blob-old", b"before"),
            )
            .then(
                root_listing(head),
                200,
                json!([
                    {"id": "blob-old", "name": "old.txt", "type": "blob", "path": "old.txt", "mode": "100644"},
                ]),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "update", "file_path": "old.txt", "content": cidf::url::base64(b"after"), "encoding": "base64", "last_commit_id": "file-last-commit", "execute_filemode": false},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                400,
                json!({"message": "A file with this name doesn't exist: old.txt"}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("doesn't exist")),
        "{error}"
    );
    script.finished();

    // A 409 of the commit endpoint.
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(Method::Get, &format!("/repository/files/new.txt?ref={head}")),
                404,
                json!({}),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "create", "file_path": "new.txt", "content": cidf::url::base64(b"fresh"), "encoding": "base64"},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                409,
                json!({"message": "the branch moved"}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("the branch moved")),
        "{error}"
    );
    script.finished();
}

#[test]
fn no_identity_sends_no_author_keys() {
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(Method::Get, &format!("/repository/files/new.txt?ref={head}")),
                404,
                json!({}),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "create", "file_path": "new.txt", "content": cidf::url::base64(b"fresh"), "encoding": "base64"},
                    ]),
                    json!({}),
                ),
                201,
                json!({"id": "commit-4"}),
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
            commit: "commit-4".into()
        }
    );
    script.finished();
}

#[test]
fn a_committer_differing_from_the_author_is_refused_before_any_request() {
    for (author, committer) in [
        (Some(who("Ada")), Some(who("Carl"))),
        (None, Some(who("Carl"))),
    ] {
        let script = Arc::new(Script::default());
        let mut commit = new_commit(vec![Change::Write {
            path: "new.txt".into(),
            content: b"fresh".to_vec(),
            expected: None,
        }]);
        commit.author = author;
        commit.committer = committer;
        let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
        assert!(
            matches!(&error, Error::Invalid(m) if m.contains("committer")),
            "{error}"
        );
        assert_eq!(script.requests(), 0);
        script.finished();
    }
}

#[test]
fn an_update_sends_the_files_own_last_commit_id_not_the_head() {
    let head = COMMIT;
    let file_last = BASE_HEAD;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(Method::Get, &format!("/repository/files/old.txt?ref={head}")),
                200,
                held_meta_at("blob-old", b"before", file_last),
            )
            .then(
                root_listing(head),
                200,
                json!([
                    {"id": "blob-old", "name": "old.txt", "type": "blob", "path": "old.txt", "mode": "100644"},
                ]),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "update", "file_path": "old.txt", "content": cidf::url::base64(b"after"), "encoding": "base64", "last_commit_id": file_last, "execute_filemode": false},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                201,
                json!({"id": "commit-per-file"}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-per-file".into()
        }
    );
    script.finished();
}

#[test]
fn a_files_answer_without_a_last_commit_id_sends_the_head_never_no_guard() {
    // Without the file's own id, the head the path was read at goes: GitLab resolves both to the last commit
    // touching the path, so the check still runs; a missing key would skip it.
    let head = COMMIT;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(Method::Get, &format!("/repository/files/old.txt?ref={head}")),
                200,
                json!({"file_path": "old.txt", "blob_id": "blob-old", "content": cidf::url::base64(b"before"), "encoding": "base64"}),
            )
            .then(
                root_listing(head),
                200,
                json!([
                    {"id": "blob-old", "name": "old.txt", "type": "blob", "path": "old.txt", "mode": "100644"},
                ]),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "update", "file_path": "old.txt", "content": cidf::url::base64(b"after"), "encoding": "base64", "last_commit_id": head, "execute_filemode": false},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                201,
                json!({"id": "commit-per-file"}),
            ),
    );
    let commit = new_commit(vec![Change::Write {
        path: "old.txt".into(),
        content: b"after".to_vec(),
        expected: None,
    }]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-per-file".into()
        }
    );
    script.finished();
}

#[test]
fn a_delete_sends_the_files_own_last_commit_id_not_the_head() {
    let head = COMMIT;
    let file_last = BASE_HEAD;
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", head),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/gone.txt?ref={head}"),
                ),
                200,
                held_meta_at("blob-gone", b"remove me", file_last),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "delete", "file_path": "gone.txt", "last_commit_id": file_last},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                201,
                json!({"id": "commit-delete"}),
            ),
    );
    let commit = new_commit(vec![Change::Delete {
        path: "gone.txt".into(),
        expected: None,
    }]);
    let outcome = api(&script).commit_files(&tap(), &commit).unwrap();
    assert_eq!(
        outcome,
        CommitWrite::Committed {
            commit: "commit-delete".into()
        }
    );
    script.finished();
}

#[test]
fn link_next_reads_the_page_pair_not_the_per_page_pair() {
    // `?id=1&per_page=100&page=2`: the page is 2, never 100.
    let script = Arc::new(Script::default().then_headers(
        request(
            Method::Get,
            "/projects?membership=true&simple=true&page=1&per_page=2",
        ),
        200,
        vec![(
            "link".into(),
            format!("<{API}/projects?id=1&per_page=100&page=2>; rel=\"next\""),
        )],
        json!([project_json("team/first", "private")]),
    ));
    let page = api(&script)
        .repositories(PageRequest {
            page: 1,
            per_page: 2,
        })
        .unwrap();
    // The old `find("page=")` read `per_page=100` inside the same URL and said 100.
    assert_eq!(
        page.next,
        Some(PageRequest {
            page: 2,
            per_page: 2
        })
    );
    // And the page so named is the one asked for next.
    let script = Arc::new(Script::default().then_headers(
        request(
            Method::Get,
            "/projects?membership=true&simple=true&page=2&per_page=2",
        ),
        200,
        vec![("x-next-page".into(), String::new())],
        json!([project_json("team/second", "public")]),
    ));
    let rest = api(&script).repositories(page.next.unwrap()).unwrap();
    assert_eq!(rest.next, None);
    assert_eq!(rest.items.len(), 1);
    script.finished();
}

#[test]
fn a_link_next_off_the_api_origin_gives_only_its_page_number_and_is_never_requested() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                request(
                    Method::Get,
                    "/projects?membership=true&simple=true&page=1&per_page=2",
                ),
                200,
                vec![(
                    "link".into(),
                    "<https://evil.example/api/v4/projects?page=2&per_page=2>; rel=\"next\"".into(),
                )],
                json!([project_json("team/first", "private")]),
            )
            .then_headers(
                request(
                    Method::Get,
                    "/projects?membership=true&simple=true&page=2&per_page=2",
                ),
                200,
                vec![("x-next-page".into(), String::new())],
                json!([project_json("team/second", "public")]),
            ),
    );
    let first = api(&script)
        .repositories(PageRequest {
            page: 1,
            per_page: 2,
        })
        .unwrap();
    let rest = api(&script).repositories(first.next.unwrap()).unwrap();
    assert_eq!(rest.next, None);
    // The script checks each request against the one it expects, so the second went to the API base.
    assert_eq!(script.requests(), 2);
    script.finished();
}

#[test]
fn an_update_of_a_symlink_or_submodule_mode_is_refused_as_file_mode_before_the_post() {
    for mode in ["120000", "160000"] {
        let head = COMMIT;
        let script = Arc::new(
            Script::default()
                .then(
                    proj(Method::Get, "/repository/branches/main"),
                    200,
                    branch_json("main", head),
                )
                .then(
                    proj(Method::Get, &format!("/repository/files/link?ref={head}")),
                    200,
                    held_meta_at("blob-link", b"target", BASE_HEAD),
                )
                .then(
                    root_listing(head),
                    200,
                    json!([
                        {"id": "blob-link", "name": "link", "type": "blob", "path": "link", "mode": mode},
                    ]),
                ),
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
                mode: mode.into()
            },
            "{mode}"
        );
        assert_eq!(script.requests(), 3, "{mode}: no POST, {error}");
        script.finished();
    }
}

#[test]
fn unsafe_branch_and_base_names_send_no_request() {
    for bad in ["..", "a b", "a/../b", "-x"] {
        // `commit.branch`
        let script = Arc::new(Script::default());
        let mut commit = new_commit(vec![Change::Write {
            path: "new.txt".into(),
            content: b"fresh".to_vec(),
            expected: None,
        }]);
        commit.branch = bad.into();
        let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
        assert!(
            matches!(error, Error::Invalid(_)),
            "branch {bad:?}: {error}"
        );
        assert_eq!(script.requests(), 0, "branch {bad:?}");
        script.finished();
        // `base_if_absent`
        let script = Arc::new(Script::default());
        let mut commit = new_commit(vec![Change::Write {
            path: "new.txt".into(),
            content: b"fresh".to_vec(),
            expected: None,
        }]);
        commit.branch = "topic".into();
        commit.base_if_absent = Some(bad.into());
        let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "base {bad:?}: {error}");
        assert_eq!(script.requests(), 0, "base {bad:?}");
        script.finished();
        // `history` rev
        let script = Arc::new(Script::default());
        let error = api(&script)
            .history(&tap(), bad, "old.txt", None)
            .unwrap_err();
        assert!(
            matches!(error, Error::Invalid(_)),
            "history {bad:?}: {error}"
        );
        assert_eq!(script.requests(), 0, "history {bad:?}");
        script.finished();
        // `resolve` (already covered for some names; `..` and a space here too)
        let script = Arc::new(Script::default());
        let error = api(&script).resolve(&tap(), bad).unwrap_err();
        assert!(
            matches!(error, Error::Invalid(_)),
            "resolve {bad:?}: {error}"
        );
        assert_eq!(script.requests(), 0, "resolve {bad:?}");
        script.finished();
    }
}

// ----- tags -----

fn tag_json(name: &str, commit: &str, message: &str) -> Value {
    json!({
        "name": name, "message": message,
        "commit": {"id": commit},
    })
}

#[test]
fn a_tag_reads_with_its_message_and_commit_and_an_absent_one_is_none() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/tags/v1"),
                200,
                tag_json("v1", COMMIT, "for the lock"),
            )
            .then(proj(Method::Get, "/repository/tags/nope"), 404, json!({})),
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
fn creating_a_tag_posts_name_ref_and_message() {
    let script = Arc::new(Script::default().then(
        proj(Method::Post, "/repository/tags").json(&json!({
            "tag_name": "v1", "ref": "main", "message": "held",
        })),
        201,
        tag_json("v1", COMMIT, "held"),
    ));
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
fn creating_an_existing_tag_is_the_one_conflict() {
    let script = Arc::new(Script::default().then(
        proj(Method::Post, "/repository/tags").json(&json!({
            "tag_name": "v1", "ref": COMMIT, "message": "held",
        })),
        400,
        json!({"message": {"base": ["Tag v1 already exists"]}}),
    ));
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
fn a_400_that_does_not_say_already_exists_is_not_a_conflict_on_gitlab() {
    let script = Arc::new(Script::default().then(
        proj(Method::Post, "/repository/tags").json(&json!({
            "tag_name": "v1", "ref": COMMIT, "message": "held",
        })),
        400,
        json!({"message": {"base": ["Name has already been taken"]}}),
    ));
    let error = api(&script)
        .create_tag(&tap(), "v1", COMMIT, "held")
        .unwrap_err();
    assert!(!matches!(error, Error::Conflict(_)), "{error}");
    assert!(
        matches!(&error, Error::Status { status: 400, .. }),
        "{error}"
    );
    script.finished();
}

#[test]
fn deleting_a_tag_is_true_on_204_and_false_when_absent() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Delete, "/repository/tags/v1"),
                204,
                json!(null),
            )
            .then(
                proj(Method::Delete, "/repository/tags/nope"),
                404,
                json!({}),
            ),
    );
    assert!(api(&script).delete_tag(&tap(), "v1").unwrap());
    assert!(!api(&script).delete_tag(&tap(), "nope").unwrap());
    script.finished();
}

#[test]
fn listing_tags_pages_by_the_headers_and_carries_messages() {
    let script = Arc::new(
        Script::default()
            .then_headers(
                proj(Method::Get, "/repository/tags?page=1&per_page=2"),
                200,
                vec![("x-next-page".into(), "2".into())],
                json!([tag_json("v1", COMMIT, "one"), tag_json("v2", BASE_HEAD, "")]),
            )
            .then_headers(
                proj(Method::Get, "/repository/tags?page=2&per_page=2"),
                200,
                vec![("x-next-page".into(), String::new())],
                json!([tag_json("v3", COMMIT, "three")]),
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
fn a_bad_tag_name_or_target_sends_nothing_on_gitlab() {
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

// ----- RepoLock on the scripted GitLab -----

fn project_main() -> Value {
    let mut v = project_json("o/tap", "private");
    v["default_branch"] = json!("main");
    v
}

/// The lock message a POST carried (`<holder> <unix seconds>`), read from the request the driver sent.
fn posted_lock_message(request: &Request) -> String {
    let body: Value = serde_json::from_slice(request.body.as_deref().unwrap_or(&[])).unwrap();
    body["message"].as_str().unwrap().to_owned()
}

#[test]
fn the_suite_lock_on_gitlab_takes_a_free_repository_and_releases_on_drop() {
    let held_message = Arc::new(Mutex::new(String::new()));
    let held_for_check = held_message.clone();
    // The read-back and the release read must carry the message the create sent.
    let read_back = {
        let held = held_message.clone();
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
            .then(proj(Method::Get, ""), 200, project_main())
            .then_any_check(
                201,
                vec![],
                json!({"name": "suite-lock", "message": "held", "commit": {"id": COMMIT}}),
                move |request| {
                    assert_eq!(request.method, Method::Post);
                    assert_eq!(request.url, format!("{API}{PROJECT}/repository/tags"));
                    let message = posted_lock_message(request);
                    assert!(message.starts_with("cidf "), "{message}");
                    *held_for_check.lock().unwrap() = message;
                },
            )
            .then_dynamic(read_back)
            .then_dynamic(release_read)
            .then(
                proj(Method::Delete, "/repository/tags/suite-lock"),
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
    assert!(held_message.lock().unwrap().starts_with("cidf "));
    drop(lock);
    assert_eq!(
        script.requests(),
        5,
        "repository, create, read-back, release read, delete"
    );
    script.finished();
}

#[test]
fn the_suite_lock_on_gitlab_is_locked_while_held_and_taken_over_when_stale() {
    // Held: create refused 400, the tag read back is fresh, so the take is Locked by its holder.
    let script = Arc::new(
        Script::default()
            .then(proj(Method::Get, ""), 200, project_main())
            .then_any(
                400,
                json!({"message": {"base": ["Tag suite-lock already exists"]}}),
            )
            .then(
                proj(Method::Get, "/repository/tags/suite-lock"),
                200,
                tag_json("suite-lock", COMMIT, "kit 9999999999"),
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

    // Stale: create refused, the held tag is old, so it is deleted and recreated; the read-back and the
    // release read carry the message the second create sent.
    let held_message = Arc::new(Mutex::new(String::new()));
    let held_for_check = held_message.clone();
    let read_back = {
        let held = held_message.clone();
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
            .then(proj(Method::Get, ""), 200, project_main())
            .then_any(
                400,
                json!({"message": {"base": ["Tag suite-lock already exists"]}}),
            )
            .then(
                proj(Method::Get, "/repository/tags/suite-lock"),
                200,
                tag_json("suite-lock", COMMIT, "kit 1000"),
            )
            .then(
                proj(Method::Delete, "/repository/tags/suite-lock"),
                204,
                json!(null),
            )
            .then_any_check(
                201,
                vec![],
                json!({"name": "suite-lock", "message": "held", "commit": {"id": COMMIT}}),
                move |request| {
                    let message = posted_lock_message(request);
                    *held_for_check.lock().unwrap() = message;
                },
            )
            .then_dynamic(read_back)
            .then_dynamic(release_read)
            .then(
                proj(Method::Delete, "/repository/tags/suite-lock"),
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
    drop(lock);
    script.finished();
}

#[test]
fn an_expected_head_equal_to_the_head_commits_after_the_recheck() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", COMMIT),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/new.txt?ref={COMMIT}"),
                ),
                404,
                json!({}),
            )
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", COMMIT),
            )
            .then(
                post_commit(
                    json!([
                        {"action": "create", "file_path": "new.txt", "content": cidf::url::base64(b"fresh"), "encoding": "base64"},
                    ]),
                    json!({"author_name": "Ada", "author_email": "Ada@example.org"}),
                ),
                201,
                json!({"id": "commit-1"}),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(COMMIT.into());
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
        proj(Method::Get, "/repository/branches/main"),
        200,
        branch_json("main", COMMIT),
    ));
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(BASE_HEAD.into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains(BASE_HEAD) && m.contains(COMMIT)),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn an_expected_head_that_differs_at_the_recheck_conflicts_with_no_post() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", COMMIT),
            )
            .then(
                proj(
                    Method::Get,
                    &format!("/repository/files/new.txt?ref={COMMIT}"),
                ),
                404,
                json!({}),
            )
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", BASE_HEAD),
            ),
    );
    let mut commit = new_commit(vec![Change::Write {
        path: "new.txt".into(),
        content: b"fresh".to_vec(),
        expected: None,
    }]);
    commit.expected_head = Some(COMMIT.into());
    let error = api(&script).commit_files(&tap(), &commit).unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains(COMMIT) && m.contains(BASE_HEAD)),
        "{error}"
    );
    assert_eq!(script.requests(), 3);
    script.finished();
}

/// GitLab's "List commit statuses" answer, after its public documentation.
fn status_json(id: u64, name: &str, word: &str) -> Value {
    json!({"id": id, "name": name, "status": word, "description": null, "allow_failure": false,
           "created_at": "2016-01-19T08:40:25.934Z", "ref": "main", "sha": COMMIT,
           "target_url": "https://gitlab.example/o/tap/builds/91"})
}

#[test]
fn commit_statuses_carry_the_id_and_every_page_newest_first() {
    let path = |page: u32| {
        format!("/repository/commits/{COMMIT}/statuses?all=true&order_by=id&sort=desc&page={page}&per_page=100")
    };
    let script = Arc::new(
        Script::default()
            .then_headers(
                proj(Method::Get, &path(1)),
                200,
                vec![
                    ("x-next-page".into(), "2".into()),
                    ("x-total".into(), "3".into()),
                ],
                json!([
                    status_json(91, "test", "success"),
                    status_json(90, "test", "failed")
                ]),
            )
            .then_headers(
                proj(Method::Get, &path(2)),
                200,
                vec![("x-next-page".into(), String::new())],
                json!([status_json(89, "lint", "canceled")]),
            ),
    );
    let listing = api(&script).statuses_listing(&tap(), COMMIT).unwrap();
    assert!(listing.is_complete());
    let read: Vec<_> = listing
        .items
        .iter()
        .map(|s| (s.id, s.context.as_str(), s.state))
        .collect();
    assert_eq!(
        read,
        [
            (Some(91), "test", StatusState::Success),
            (Some(90), "test", StatusState::Failure),
            (Some(89), "lint", StatusState::Error),
        ]
    );
    script.finished();
}

#[test]
fn commit_statuses_of_an_older_gitlab_are_sorted_and_an_unknown_word_is_an_error() {
    let path = format!(
        "/repository/commits/{COMMIT}/statuses?all=true&order_by=id&sort=desc&page=1&per_page=100"
    );
    // A forge that ignores `sort` answers oldest first.
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, &path),
                200,
                json!([
                    status_json(1, "a", "running"),
                    status_json(2, "a", "skipped")
                ]),
            )
            .then(
                proj(Method::Get, &path),
                200,
                json!([status_json(3, "a", "odd")]),
            ),
    );
    let api = api(&script);
    let got = api.statuses(&tap(), COMMIT).unwrap();
    assert_eq!(
        got.iter().map(|s| (s.id, s.state)).collect::<Vec<_>>(),
        [
            (Some(2), StatusState::Skipped),
            (Some(1), StatusState::Pending)
        ]
    );
    assert_eq!(
        api.statuses(&tap(), COMMIT),
        Err(Error::Answer(
            "unknown status state \"odd\" on context a".into()
        ))
    );
    script.finished();
}

// ----- Read operations; the answers follow GitLab's public API documentation -----

fn merge_request_json(iid: u64, state: &str, source_project: u64) -> Value {
    json!({
        "id": 1000 + iid, "iid": iid, "title": "A change", "description": null, "state": state, "draft": false,
        "author": {"id": 3, "username": "ada"}, "source_project_id": source_project, "target_project_id": 55,
        "source_branch": "topic", "target_branch": "main", "sha": "a".repeat(40),
        "web_url": format!("https://gitlab.example/o/tap/-/merge_requests/{iid}"),
    })
}

#[test]
fn merge_requests_name_the_fork_and_the_target_head_each_asked_once() {
    let head = "b".repeat(40);
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/merge_requests?state=all&page=1&per_page=50"),
                200,
                json!([
                    merge_request_json(1, "opened", 55),
                    merge_request_json(2, "merged", 77),
                    merge_request_json(3, "closed", 77),
                ]),
            )
            .then(
                request(Method::Get, "/projects/77"),
                200,
                project_json("ada/tap", "public"),
            )
            .then(
                proj(Method::Get, "/repository/branches/main"),
                200,
                branch_json("main", &head),
            ),
    );
    let page = api(&script)
        .pulls(&tap(), PullFilter::Closed, PageRequest::default())
        .unwrap();
    // The open one is left out of `Closed`.
    let read: Vec<_> = page
        .items
        .iter()
        .map(|p| (p.number, p.state, p.head.repo.clone(), p.base.sha.clone()))
        .collect();
    let fork = Some(RepoId::new("ada", "tap"));
    assert_eq!(
        read,
        [
            (2, PullState::Merged, fork.clone(), head.clone()),
            (3, PullState::Closed, fork, head),
        ]
    );
    assert_eq!(page.next, None);
    script.finished();
}

#[test]
fn one_merge_request_with_a_hidden_fork_and_a_gone_branch_and_a_missing_one() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/merge_requests/4"),
                200,
                merge_request_json(4, "locked", 78),
            )
            .then(request(Method::Get, "/projects/78"), 404, json!({}))
            .then(
                proj(Method::Get, "/repository/branches/main"),
                404,
                json!({}),
            )
            .then(proj(Method::Get, "/merge_requests/5"), 404, json!({})),
    );
    let api = api(&script);
    let pull = api.pull(&tap(), 4).unwrap().unwrap();
    assert_eq!(
        (pull.state, pull.author.as_str(), pull.body.as_str()),
        (PullState::Open, "ada", "")
    );
    assert_eq!((pull.head.repo, pull.base.sha.as_str()), (None, ""));
    assert_eq!(pull.base.repo, Some(tap()));
    assert_eq!(api.pull(&tap(), 5).unwrap(), None);
    script.finished();
}

#[test]
fn an_issue_and_its_comments_without_the_system_notes() {
    let notes = |page: u32| {
        format!("/issues/7/notes?sort=asc&order_by=created_at&activity_filter=only_comments&page={page}&per_page=100")
    };
    let note = |id: u64, system: bool| {
        json!({"id": id, "body": "hello", "system": system, "author": {"username": "ada"},
               "created_at": "2013-10-02T09:22:45Z"})
    };
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/issues/7"),
                200,
                json!({"iid": 7, "title": "t", "description": "d", "state": "closed",
                       "author": {"username": "root"}, "labels": ["bug"],
                       "web_url": "https://gitlab.example/o/tap/-/issues/7"}),
            )
            .then_headers(
                proj(Method::Get, &notes(1)),
                200,
                vec![("x-next-page".into(), "2".into())],
                json!([note(301, false), note(302, true)]),
            )
            .then(proj(Method::Get, &notes(2)), 200, json!([note(303, false)]))
            .then(proj(Method::Get, "/issues/8"), 404, json!({}))
            .then(
                proj(Method::Get, &notes(1).replace("/7/", "/8/")),
                404,
                json!({"message": "404 Not found"}),
            ),
    );
    let api = api(&script);
    let issue = api.issue(&tap(), 7).unwrap().unwrap();
    assert_eq!(
        (issue.state, issue.labels, issue.is_pull),
        (IssueState::Closed, vec!["bug".to_owned()], false)
    );
    let comments = api.issue_comments(&tap(), 7).unwrap();
    assert_eq!(
        comments.iter().map(|c| c.id).collect::<Vec<_>>(),
        [301, 303]
    );
    assert_eq!(
        comments[0].web_url,
        "https://gitlab.example/o/tap/-/issues/7#note_301"
    );
    assert_eq!(api.issue(&tap(), 8).unwrap(), None);
    assert!(matches!(
        api.issue_comments(&tap(), 8),
        Err(Error::Status { status: 404, .. })
    ));
    script.finished();
}

#[test]
fn ancestry_is_the_merge_base_and_a_missing_commit_is_an_error() {
    let at = format!("/repository/merge_base?refs%5B%5D={COMMIT}&refs%5B%5D={BASE_HEAD}");
    let script = Arc::new(
        Script::default()
            .then(proj(Method::Get, &at), 200, json!({"id": COMMIT}))
            .then(proj(Method::Get, &at), 200, json!({"id": "c".repeat(40)}))
            .then(
                proj(Method::Get, &at),
                404,
                json!({"message": "404 Commit Not Found"}),
            ),
    );
    let api = api(&script);
    assert!(api.is_ancestor(&tap(), COMMIT, BASE_HEAD).unwrap());
    assert!(!api.is_ancestor(&tap(), COMMIT, BASE_HEAD).unwrap());
    assert!(api.is_ancestor(&tap(), COMMIT, BASE_HEAD).is_err());
    assert!(api.is_ancestor(&tap(), COMMIT, COMMIT).unwrap());
    assert!(api.is_ancestor(&tap(), "main", COMMIT).is_err());
    script.finished();
}

#[test]
fn a_branch_head_and_whether_there_is_a_wiki() {
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, "/repository/branches/a%2Fb"),
                200,
                branch_json("a/b", COMMIT),
            )
            .then(
                proj(Method::Get, "/repository/branches/none"),
                404,
                json!({}),
            )
            .then(proj(Method::Get, "/wikis"), 200, json!([{"slug": "home"}]))
            .then(proj(Method::Get, "/wikis"), 200, json!([]))
            .then(proj(Method::Get, "/wikis"), 404, json!({})),
    );
    let api = api(&script);
    assert_eq!(
        api.branch_head(&tap(), "a/b").unwrap().as_deref(),
        Some(COMMIT)
    );
    assert_eq!(api.branch_head(&tap(), "none").unwrap(), None);
    assert!(api.wiki_exists(&tap()).unwrap());
    assert!(!api.wiki_exists(&tap()).unwrap());
    assert!(!api.wiki_exists(&tap()).unwrap());
    script.finished();
}

#[test]
fn a_commit_signature_and_an_unsigned_or_absent_commit() {
    let commit = format!("/repository/commits/{COMMIT}");
    let signature = format!("{commit}/signature");
    let script = Arc::new(
        Script::default()
            .then(
                proj(Method::Get, &signature),
                200,
                json!({"signature_type": "PGP", "verification_status": "verified"}),
            )
            .then(
                proj(Method::Get, &signature),
                200,
                json!({"signature_type": "SSH", "verification_status": "unknown_key"}),
            )
            .then(proj(Method::Get, &signature), 404, json!({}))
            .then(proj(Method::Get, &commit), 200, json!({"id": COMMIT}))
            .then(proj(Method::Get, &signature), 404, json!({}))
            .then(proj(Method::Get, &commit), 404, json!({})),
    );
    let api = api(&script);
    let mut read = || api.commit_verification(&tap(), COMMIT).unwrap();
    assert_eq!(
        read(),
        Some(Verification {
            verified: true,
            reason: "PGP signature: verified".into()
        })
    );
    assert!(!read().unwrap().verified);
    assert!(!read().unwrap().verified);
    assert_eq!(read(), None);
    script.finished();
}

#[test]
fn a_tag_signature_is_read_for_annotated_tags_only() {
    let tag = |target: &str| json!({"name": "v1", "target": target, "commit": {"id": COMMIT}});
    let at = "/repository/tags/v1";
    let signature = "/repository/tags/v1/signature";
    let object = "d".repeat(40);
    let script = Arc::new(
        Script::default()
            .then(proj(Method::Get, at), 200, tag(COMMIT))
            .then(proj(Method::Get, at), 404, json!({}))
            .then(proj(Method::Get, at), 200, tag(&object))
            .then(
                proj(Method::Get, signature),
                200,
                json!({"signature_type": "X509", "verification_status": "unverified"}),
            )
            .then(proj(Method::Get, at), 200, tag(&object))
            .then(proj(Method::Get, signature), 404, json!({})),
    );
    let api = api(&script);
    let read = || api.tag_verification(&tap(), "v1").unwrap();
    assert_eq!(read(), None);
    assert_eq!(read(), None);
    assert_eq!(
        read(),
        Some(Verification {
            verified: false,
            reason: "X509 signature: unverified".into()
        })
    );
    assert!(!read().unwrap().verified);
    script.finished();
}

#[test]
fn the_jobs_of_a_pipeline_and_a_job_log() {
    let jobs = |page: u32| format!("/pipelines/6/jobs?page={page}&per_page=100");
    let job = |id: u64, word: &str| json!({"id": id, "name": "rubocop", "status": word});
    let script = Arc::new(
        Script::default()
            .then_headers(
                proj(Method::Get, &jobs(1)),
                200,
                vec![("x-next-page".into(), "2".into())],
                json!([job(1, "failed"), job(2, "manual")]),
            )
            .then(proj(Method::Get, &jobs(2)), 200, json!([job(3, "created")]))
            .then(proj(Method::Get, &jobs(1)), 404, json!({}))
            .then_bytes(proj(Method::Get, "/jobs/1/trace"), 200, b"line one\n")
            .then(proj(Method::Get, "/jobs/2/trace"), 404, json!({})),
    );
    let api = api(&script);
    let read = api.run_jobs(&tap(), 6).unwrap().unwrap();
    assert_eq!(
        read.iter()
            .map(|j| (j.id, j.run, j.status.clone()))
            .collect::<Vec<_>>(),
        [
            (1, 6, RunStatus::Failure),
            (2, 6, RunStatus::Blocked),
            (3, 6, RunStatus::Waiting)
        ]
    );
    assert_eq!(api.run_jobs(&tap(), 6).unwrap(), None);
    assert_eq!(api.job_log(&tap(), 1).unwrap().unwrap(), b"line one\n");
    assert_eq!(api.job_log(&tap(), 2).unwrap(), None);
    script.finished();
}
