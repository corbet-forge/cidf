//! The face driven by hand with a scripted host: the requests each operation makes and how it reads the answers.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Mutex;

enum Canned {
    Answer(Response),
    Failure(Error),
}

/// A host that checks each request against the script and answers from it.
#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<(Request, Canned)>>,
    seen: Mutex<Vec<Request>>,
}

fn answer(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Response {
    Response {
        status,
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        body: body.into(),
        url: String::new(),
    }
}

impl Script {
    fn expect(self, request: Request, response: Response) -> Self {
        self.expected
            .lock()
            .unwrap()
            .push_back((request, Canned::Answer(response)));
        self
    }

    fn expect_json(self, request: Request, status: u16, body: Value) -> Self {
        self.expect(request, answer(status, &[], body.to_string()))
    }

    fn expect_raw(
        self,
        request: Request,
        status: u16,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Self {
        self.expect(request, answer(status, headers, body.to_vec()))
    }

    fn expect_failure(self, request: Request, error: Error) -> Self {
        self.expected
            .lock()
            .unwrap()
            .push_back((request, Canned::Failure(error)));
        self
    }

    fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    fn assert_finished(&self) {
        assert!(
            self.expected.lock().unwrap().is_empty(),
            "the face left scripted exchanges unused"
        );
    }
}

impl Http for Script {
    fn send(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
        let (expected, canned) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| Error::Answer(format!("unexpected request: {request:?}")))?;
        assert_eq!(request, &expected, "the face's request");
        match canned {
            Canned::Answer(response) => Ok(response),
            Canned::Failure(error) => Err(error),
        }
    }
}

const TOKEN: &str = "t0k";

fn forgejo() -> Box<dyn Face> {
    face(
        Forge::new(Kind::Forgejo, "https://f.example").unwrap(),
        Some(Token::new(TOKEN)),
    )
}

fn forgejo_request(method: Method, url: &str) -> Request {
    Request::new(method, url)
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {TOKEN}"))
}

fn forgejo_raw(url: &str) -> Request {
    Request::new(Method::Get, url)
        .header("Accept", "*/*")
        .header("Authorization", format!("Bearer {TOKEN}"))
}

fn repo_json(full: &str) -> Value {
    json!({"full_name": full, "private": true, "archived": false, "empty": false, "default_branch": "main",
           "description": "d", "html_url": format!("https://f.example/{full}"), "clone_url": format!("https://f.example/{full}.git"),
           "permissions": {"admin": false, "push": true, "pull": true}})
}

#[test]
fn forgejo_face_reads_who_and_two_pages_of_repositories() {
    let script = Script::default()
        .expect_json(
            forgejo_request(Method::Get, "https://f.example/api/v1/user"),
            200,
            json!({"login": "reader", "id": 7, "full_name": "", "email": "r@x"}),
        )
        .expect_raw(
            forgejo_request(
                Method::Get,
                "https://f.example/api/v1/user/repos?page=1&limit=2",
            ),
            200,
            &[(
                "link",
                "<https://f.example/api/v1/user/repos?page=2&limit=2>; rel=\"next\"",
            )],
            json!([repo_json("team/tool"), repo_json("reader/notes")])
                .to_string()
                .as_bytes(),
        )
        .expect_raw(
            forgejo_request(
                Method::Get,
                "https://f.example/api/v1/user/repos?page=2&limit=2",
            ),
            200,
            &[(
                "link",
                "<https://f.example/api/v1/user/repos?page=1&limit=2>; rel=\"prev\"",
            )],
            json!([repo_json("team/other")]).to_string().as_bytes(),
        );
    let f = forgejo();
    let me = drive(&script, f.whoami()).unwrap();
    assert_eq!(
        (me.login.as_str(), me.id, me.name, me.email.as_deref()),
        ("reader", 7, None, Some("r@x"))
    );
    let p1 = drive(&script, f.repositories(PageRequest::first(2))).unwrap();
    assert_eq!(p1.items[0].id, RepoId::new("team", "tool"));
    assert!(p1.items[0].permission.write && !p1.items[0].permission.admin);
    let p2 = drive(&script, f.repositories(p1.next.unwrap())).unwrap();
    assert_eq!((p2.items.len(), p2.next), (1, None));
    script.assert_finished();
    let seen = script.seen();
    assert!(seen.iter().all(|r| r
        .headers
        .iter()
        .any(|(k, v)| k == "Authorization" && v.as_str() == format!("Bearer {TOKEN}"))));
    assert!(
        !format!("{:?}", seen[0]).contains(TOKEN),
        "the credential is never printed"
    );
}

#[test]
fn forgejo_face_probes_and_reads_files_and_a_directory_is_not_a_file() {
    let contents = forgejo_request(
        Method::Get,
        "https://f.example/api/v1/repos/team/tool/contents/docs/a%20b.md?ref=main",
    );
    let script = Script::default()
        .expect_json(contents.clone(), 200, json!({"type": "file"}))
        .expect_json(contents, 200, json!({"type": "file"}))
        .expect_raw(
            forgejo_raw("https://f.example/api/v1/repos/team/tool/raw/docs/a%20b.md?ref=main"),
            200,
            &[],
            b"hello",
        )
        .expect_json(
            forgejo_request(
                Method::Get,
                "https://f.example/api/v1/repos/team/tool/contents/docs?ref=main",
            ),
            200,
            json!([{"type": "file"}]),
        )
        .expect_json(
            forgejo_request(
                Method::Get,
                "https://f.example/api/v1/repos/team/tool/contents/none?ref=main",
            ),
            404,
            json!({"message": "not found"}),
        );
    let f = forgejo();
    let r = RepoId::new("team", "tool");
    assert!(drive(&script, f.file_exists(&r, "docs/a b.md", "main")).unwrap());
    assert_eq!(
        drive(&script, f.file(&r, "docs/a b.md", "main"))
            .unwrap()
            .as_deref(),
        Some(&b"hello"[..])
    );
    assert!(!drive(&script, f.file_exists(&r, "docs", "main")).unwrap());
    assert_eq!(drive(&script, f.file(&r, "none", "main")).unwrap(), None);
    script.assert_finished();
}

#[test]
fn forgejo_face_creates_a_tag_from_one_request() {
    let sha = "d".repeat(40);
    let script = Script::default().expect_json(
        forgejo_request(
            Method::Post,
            "https://f.example/api/v1/repos/team/tool/tags",
        )
        .json(&json!({
            "tag_name": "suite-lock",
            "target": "main",
            "message": "kit 5"
        })),
        201,
        json!({"name": "suite-lock", "message": "kit 5\n", "commit": {"sha": sha}}),
    );
    let f = forgejo();
    let r = RepoId::new("team", "tool");
    let made = drive(&script, f.create_tag(&r, "suite-lock", "main", "kit 5")).unwrap();
    assert_eq!(
        (made.name.as_str(), made.sha.len(), made.message.as_str()),
        ("suite-lock", 40, "kit 5")
    );
    script.assert_finished();
}

#[test]
fn forgejo_face_reads_an_issue_and_writes_a_comment_with_exact_requests() {
    let script = Script::default()
        .expect_json(
            forgejo_request(
                Method::Get,
                "https://f.example/api/v1/repos/team/tool/issues/4",
            ),
            200,
            json!({"number": 4, "title": "t", "body": "b", "state": "open", "user": {"login": "relay"},
                   "labels": [{"name": "contribution"}], "html_url": "https://f.example/team/tool/issues/4"}),
        )
        .expect_json(
            forgejo_request(
                Method::Get,
                "https://f.example/api/v1/repos/team/tool/issues/4/comments?page=1&limit=50",
            ),
            200,
            json!([{"id": 1, "body": "hello", "user": {"login": "relay"}, "created_at": "2026-12-18T10:00:00Z", "html_url": "u"}]),
        )
        .expect_json(
            forgejo_request(
                Method::Post,
                "https://f.example/api/v1/repos/team/tool/issues/4/comments",
            )
            .json(&json!({"body": "report"})),
            201,
            json!({"id": 2, "body": "report", "user": {"login": "reader"}, "created_at": "2026-12-18T10:01:00Z", "html_url": "u2"}),
        );
    let f = forgejo();
    let r = RepoId::new("team", "tool");
    let issue = drive(&script, f.issue(&r, 4)).unwrap().unwrap();
    assert_eq!(
        (issue.number, issue.labels),
        (4, vec!["contribution".to_owned()])
    );
    let comments = drive(&script, f.issue_comments(&r, 4)).unwrap();
    assert_eq!(comments.len(), 1);
    let made = drive(&script, f.create_comment(&r, 4, "report")).unwrap();
    assert_eq!((made.id, made.author.as_str()), (2, "reader"));
    script.assert_finished();
}

#[test]
fn a_transport_error_in_the_middle_of_a_two_request_call_ends_the_face_with_it() {
    let failure = Error::Transport {
        kind: TransportKind::Reset,
        detail: "connection reset by peer".into(),
    };
    let script = Script::default()
        .expect_json(
            forgejo_request(
                Method::Get,
                "https://f.example/api/v1/repos/team/tool/contents/docs/a%20b.md?ref=main",
            ),
            200,
            json!({"type": "file"}),
        )
        .expect_failure(
            forgejo_raw("https://f.example/api/v1/repos/team/tool/raw/docs/a%20b.md?ref=main"),
            failure.clone(),
        );
    let f = forgejo();
    let r = RepoId::new("team", "tool");
    assert_eq!(
        drive(&script, f.file(&r, "docs/a b.md", "main")),
        Err(failure)
    );
    script.assert_finished();
}

#[test]
fn github_and_unsupported_faces_refuse_before_asking_the_host() {
    let script = Script::default().expect_json(
        Request::new(Method::Get, "https://api.github.com/user")
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28"),
        200,
        json!({"login": "bob", "id": 1, "name": "Bob"}),
    );
    let gh = face(Forge::new(Kind::Github, "github.com").unwrap(), None);
    assert_eq!(
        drive(&script, gh.whoami()).unwrap().name.as_deref(),
        Some("Bob")
    );
    let repo = RepoId::new("bob", "notes");
    let new = NewPull {
        title: "t".into(),
        body: String::new(),
        head: "a".into(),
        base: "main".into(),
    };
    assert_eq!(
        drive(&script, gh.open_pull(&repo, &new)),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "opening a pull request"
        })
    );
    let gitlab = face(
        Forge::new(Kind::Gitlab, "https://gitlab.example").unwrap(),
        None,
    );
    assert_eq!(
        drive(&script, gitlab.open_pull(&repo, &new)),
        Err(Error::NotSupported {
            kind: Kind::Gitlab,
            operation: "opening a pull request"
        })
    );
    script.assert_finished();
}
