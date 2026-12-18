//! Writing a file into a repository: the requests the Forgejo driver sends and how it reads the answers.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const API: &str = "https://f.example/api/v1/repos/o/tap";

#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<(Request, u16, Vec<u8>)>>,
    seen: Mutex<usize>,
}

impl Script {
    fn then(self, request: Request, status: u16, body: Value) -> Self {
        self.expected
            .lock()
            .unwrap()
            .push_back((request, status, body.to_string().into_bytes()));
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
        let (expected, status, body) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected request: {request:?}"));
        assert_eq!(request, &expected, "the request");
        Ok(Response {
            status,
            headers: vec![],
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

fn file(path: &str, content: &[u8]) -> NewFile {
    NewFile {
        path: path.into(),
        content: content.to_vec(),
        message: "Add the formula".into(),
        branch: None,
        author: None,
    }
}

fn held(sha: &str, bytes: &[u8]) -> Value {
    // The forge wraps its base64 at 60 columns.
    let text = cidf::url::base64(bytes);
    let wrapped: Vec<&str> = text
        .as_bytes()
        .chunks(8)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    json!({"type": "file", "name": "x", "sha": sha, "content": wrapped.join("\n"), "encoding": "base64"})
}

#[test]
fn a_new_file_is_created_with_one_post() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/contents/Formula/cdct.rb"),
                404,
                json!({}),
            )
            .then(
                request(Method::Post, "/contents/Formula/cdct.rb").json(&json!({
                    "content": cidf::url::base64(b"class Cdct < Formula\nend\n"),
                    "message": "Add the formula"
                })),
                201,
                json!({"content": {"name": "cdct.rb"}}),
            ),
    );
    let outcome = api(&script)
        .write_file(
            &tap(),
            &file("Formula/cdct.rb", b"class Cdct < Formula\nend\n"),
        )
        .unwrap();
    assert_eq!(outcome, FileWrite::Created);
    script.finished();
}

#[test]
fn a_file_with_other_bytes_is_replaced_by_its_blob_and_branch_and_author_are_sent() {
    let script = Arc::new(
        Script::default()
            .then(
                request(Method::Get, "/contents/bucket/cdct.json?ref=main"),
                200,
                held("blob-1", b"old bytes, long enough to wrap the base64"),
            )
            .then(
                request(Method::Put, "/contents/bucket/cdct.json").json(&json!({
                    "content": cidf::url::base64(b"new"),
                    "message": "Update cdct to 1.2.0",
                    "branch": "main",
                    "sha": "blob-1",
                    "author": {"name": "A B", "email": "ab@example.org"},
                    "committer": {"name": "A B", "email": "ab@example.org"}
                })),
                200,
                json!({}),
            ),
    );
    let outcome = api(&script)
        .write_file(
            &tap(),
            &NewFile {
                path: "bucket/cdct.json".into(),
                content: b"new".to_vec(),
                message: "Update cdct to 1.2.0".into(),
                branch: Some("main".into()),
                author: Some(("A B".into(), "ab@example.org".into())),
            },
        )
        .unwrap();
    assert_eq!(outcome, FileWrite::Updated);
    script.finished();
}

#[test]
fn identical_bytes_make_no_commit() {
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/contents/Formula/cdct.rb"),
        200,
        held("blob-1", b"same bytes"),
    ));
    let outcome = api(&script)
        .write_file(&tap(), &file("Formula/cdct.rb", b"same bytes"))
        .unwrap();
    assert_eq!(outcome, FileWrite::Unchanged);
    assert_eq!(script.requests(), 1);
    script.finished();
}

#[test]
fn a_directory_a_stale_blob_and_a_refusal_are_errors_and_nothing_else_is_written() {
    // A directory where the file should be.
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/contents/Formula"),
        200,
        json!([{"type": "file", "name": "a"}]),
    ));
    let error = api(&script)
        .write_file(&tap(), &file("Formula", b"x"))
        .unwrap_err();
    assert!(
        matches!(error, Error::Status { status: 409, .. }),
        "{error}"
    );
    assert_eq!(script.requests(), 1);
    // The file changed between the read and the write: the forge refuses the blob.
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/contents/f"), 200, held("blob-1", b"a"))
            .then(
                request(Method::Put, "/contents/f").json(&json!({
                    "content": cidf::url::base64(b"b"), "message": "Add the formula", "sha": "blob-1"
                })),
                409,
                json!({"message": "sha does not match"}),
            ),
    );
    let error = api(&script)
        .write_file(&tap(), &file("f", b"b"))
        .unwrap_err();
    assert!(
        matches!(&error, Error::Status { status: 409, body } if body.contains("sha")),
        "{error}"
    );
    // The credential may not write.
    let script = Arc::new(
        Script::default()
            .then(request(Method::Get, "/contents/f"), 404, json!({}))
            .then(
                request(Method::Post, "/contents/f").json(&json!({
                    "content": cidf::url::base64(b"b"), "message": "Add the formula"
                })),
                403,
                json!({"message": "read only"}),
            ),
    );
    assert!(matches!(
        api(&script)
            .write_file(&tap(), &file("f", b"b"))
            .unwrap_err(),
        Error::Forbidden(_)
    ));
}

#[test]
fn a_path_that_leaves_the_repository_is_refused_before_any_request() {
    for path in [
        "", "/abs", "a/../b", "../b", "a//b", "a/./b", "dir/", "a\\b", "a\nb",
    ] {
        let script = Arc::new(Script::default());
        let error = api(&script)
            .write_file(&tap(), &file(path, b"x"))
            .unwrap_err();
        assert!(matches!(error, Error::Address(_)), "{path:?}: {error}");
        assert_eq!(script.requests(), 0, "{path:?}");
    }
}

#[test]
fn other_forges_answer_not_supported() {
    let script = Arc::new(Script::default());
    let github = connect(
        Forge::new(Kind::Github, "https://github.com").unwrap(),
        script,
        None,
    );
    let error = github.write_file(&tap(), &file("f", b"x")).unwrap_err();
    assert!(matches!(error, Error::NotSupported { .. }), "{error}");
}

#[test]
fn the_first_write_into_an_empty_repository_reads_an_empty_listing_as_nothing_held() {
    // The real forge answers a read in an empty repository with 200 and [] (not 404).
    for read in ["/contents/Formula/x.rb", "/contents/Formula/x.rb?ref=main"] {
        let script = Arc::new(
            Script::default()
                .then(request(Method::Get, read), 200, json!([]))
                .then(
                    request(Method::Post, "/contents/Formula/x.rb").json(&{
                        let mut body = json!({
                            "content": cidf::url::base64(b"x"), "message": "Add the formula"
                        });
                        if read.contains("ref=") {
                            body["branch"] = json!("main");
                        }
                        body
                    }),
                    201,
                    json!({}),
                ),
        );
        let mut new = file("Formula/x.rb", b"x");
        if read.contains("ref=") {
            new.branch = Some("main".into());
        }
        assert_eq!(
            api(&script).write_file(&tap(), &new).unwrap(),
            FileWrite::Created
        );
        script.finished();
    }
    // A listing with entries is still a directory.
    let script = Arc::new(Script::default().then(
        request(Method::Get, "/contents/Formula"),
        200,
        json!([{"type": "file", "name": "a"}]),
    ));
    assert!(matches!(
        api(&script)
            .write_file(&tap(), &file("Formula", b"x"))
            .unwrap_err(),
        Error::Status { status: 409, .. }
    ));
}
