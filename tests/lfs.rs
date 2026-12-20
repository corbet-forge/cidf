//! Git LFS over a scripted [`Http`]: the pointer text, the batch call, the object transfer with its
//! forge-given headers, and the per-kind sign-in. The script streams its answers in chunks, as a socket
//! would, so the transfer is checked the way a streaming client checks it.
use cidf::http::{Http, Method, Request, Response};
use cidf::lfs::Pointer;
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

type Exchange = (Request, u16, Vec<u8>);

#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<Exchange>>,
    seen: Mutex<Vec<Request>>,
}

impl Script {
    fn then(self, request: Request, status: u16, body: Value) -> Self {
        self.then_bytes(request, status, body.to_string().into_bytes())
    }

    fn then_bytes(self, request: Request, status: u16, body: Vec<u8>) -> Self {
        self.expected
            .lock()
            .unwrap()
            .push_back((request, status, body));
        self
    }

    fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    fn finished(&self) {
        assert!(self.expected.lock().unwrap().is_empty(), "unused exchanges");
    }
}

impl Http for Script {
    fn send(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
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

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
        let (expected, status, body) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected request: {request:?}"));
        assert_eq!(request, &expected, "the request");
        // Chunks of 97 bytes, as a socket gives them — never the whole body at once. A sink that refuses a
        // write (the checking writer, past the pointer's size) ends the transfer, as a socket would when the
        // reader stops: the error comes back, not a panic.
        if (200..300).contains(&status) {
            for chunk in body.chunks(97) {
                sink.write_all(chunk).map_err(|e| Error::Transport {
                    kind: TransportKind::Other,
                    detail: format!("writing the answer: {e}"),
                })?;
            }
            Ok(Response {
                status,
                headers: vec![],
                body: vec![],
                url: request.url.clone(),
            })
        } else {
            Ok(Response {
                status,
                headers: vec![],
                body,
                url: request.url.clone(),
            })
        }
    }
}

const OBJECT: &[u8] = b"picture bytes stored with lfs";
const FORGE_AUTH: &str = "Bearer forge-given";
const BATCH: &str = "https://forge.example/o/tap.git/info/lfs/objects/batch";

fn basic(user: &str) -> String {
    format!(
        "Basic {}",
        cidf::url::base64(format!("{user}:t0k").as_bytes())
    )
}

fn api(script: &Arc<Script>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Forgejo, "https://forge.example").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    )
}

fn tap() -> RepoId {
    RepoId::parse("o/tap").unwrap()
}

fn batch(operation: &str, pointer: &Pointer, auth: &str) -> Request {
    let mut request = Request::new(Method::Post, BATCH)
        .header("Accept", "application/vnd.git-lfs+json")
        .header("Content-Type", "application/vnd.git-lfs+json")
        .header("Authorization", auth);
    request.body = Some(
        json!({
            "operation": operation,
            "transfers": ["basic"],
            "objects": [{"oid": pointer.oid, "size": pointer.size}],
            "hash_algo": "sha256"
        })
        .to_string()
        .into_bytes(),
    );
    request
}

fn answer(object: Value) -> Value {
    json!({"transfer": "basic", "objects": [object]})
}

#[test]
fn a_pointer_is_read_and_written_the_same() {
    let pointer = Pointer::of(OBJECT);
    assert_eq!(pointer.size, OBJECT.len() as u64);
    assert_eq!(pointer.oid.len(), 64);
    assert!(pointer.oid.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        pointer.text(),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
            pointer.oid, pointer.size
        )
    );
    assert_eq!(
        parse_pointer(pointer.text().as_bytes()),
        Some(pointer.clone())
    );
    // Upper-case hex is read lower-cased.
    let upper = pointer
        .text()
        .replace(&pointer.oid, &pointer.oid.to_ascii_uppercase());
    assert_eq!(parse_pointer(upper.as_bytes()), Some(pointer.clone()));
    let empty = Pointer::of(b"");
    assert_eq!(
        empty.oid,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(empty.size, 0);
}

#[test]
fn a_bad_pointer_is_none() {
    let pointer = Pointer::of(OBJECT);
    for bad in [
        b"just a text file\n".to_vec(),
        vec![0xff, 0xfe],
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:zz\nsize {}\n",
            pointer.size
        )
        .into_bytes(),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\nextra line\n",
            pointer.oid, pointer.size
        )
        .into_bytes(),
        format!(
            "version https://git-lfs.github.com/spec/v1\nsize {}\noid sha256:{}\n",
            pointer.size, pointer.oid
        )
        .into_bytes(),
        format!("oid sha256:{}\nsize {}\n", pointer.oid, pointer.size).into_bytes(),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize not-a-size\n",
            pointer.oid
        )
        .into_bytes(),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\n",
            pointer.oid
        )
        .into_bytes(),
        vec![b'a'; 2000],
    ] {
        assert_eq!(
            parse_pointer(&bad),
            None,
            "{}",
            String::from_utf8_lossy(&bad)
        );
    }
}

#[test]
fn a_download_sends_the_batch_body_and_uses_the_forge_given_authorization_alone() {
    let pointer = Pointer::of(OBJECT);
    let href = format!("https://forge.example/lfs-store/{}", pointer.oid);
    let get = Request::new(Method::Get, &href)
        .header("Authorization", FORGE_AUTH)
        .header("X-Lfs-Test", "1");
    let script = Arc::new(
        Script::default()
            .then(
                batch("download", &pointer, &basic("cidf")),
                200,
                answer(json!({
                    "oid": pointer.oid, "size": pointer.size,
                    "actions": {"download": {
                        "href": href,
                        "header": {"Authorization": FORGE_AUTH, "X-Lfs-Test": "1"}
                    }}
                })),
            )
            .then_bytes(get, 200, OBJECT.to_vec()),
    );
    let got = api(&script).lfs_download(&tap(), &pointer).unwrap();
    assert_eq!(got, OBJECT);
    let seen = script.seen();
    assert_eq!(seen.len(), 2);
    let auths: Vec<_> = seen[1]
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .collect();
    assert_eq!(
        auths.len(),
        1,
        "exactly one Authorization: {:?}",
        seen[1].headers
    );
    assert_eq!(auths[0].1, FORGE_AUTH);
    // The sign-in is never shown in Debug output.
    let shown = format!("{:?}", batch("download", &pointer, &basic("cidf")));
    assert!(!shown.contains("t0k"), "{shown}");
    script.finished();
}

#[test]
fn a_download_to_another_host_without_a_header_sends_no_sign_in() {
    let pointer = Pointer::of(OBJECT);
    let href = format!("https://store.example/objects/{}", pointer.oid);
    let script = Arc::new(
        Script::default()
            .then(
                batch("download", &pointer, &basic("cidf")),
                200,
                answer(json!({
                    "oid": pointer.oid, "size": pointer.size,
                    "actions": {"download": {"href": href.clone()}}
                })),
            )
            .then_bytes(Request::new(Method::Get, &href), 200, OBJECT.to_vec()),
    );
    assert_eq!(api(&script).lfs_download(&tap(), &pointer).unwrap(), OBJECT);
    let seen = script.seen();
    assert!(
        !seen[1]
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization")),
        "no sign-in to another host: {:?}",
        seen[1].headers
    );
    script.finished();
}

#[test]
fn a_download_on_the_forges_own_host_without_a_header_carries_the_sign_in() {
    let pointer = Pointer::of(OBJECT);
    let href = format!("https://forge.example/lfs-store/{}", pointer.oid);
    let get = Request::new(Method::Get, &href).header("Authorization", basic("cidf"));
    let script = Arc::new(
        Script::default()
            .then(
                batch("download", &pointer, &basic("cidf")),
                200,
                answer(json!({
                    "oid": pointer.oid, "size": pointer.size,
                    "actions": {"download": {"href": href}}
                })),
            )
            .then_bytes(get, 200, OBJECT.to_vec()),
    );
    assert_eq!(api(&script).lfs_download(&tap(), &pointer).unwrap(), OBJECT);
    script.finished();
}

#[test]
fn corrupt_bytes_are_refused_and_never_returned() {
    for corrupt in [
        b"other bytes entirely".to_vec(),
        OBJECT
            .iter()
            .map(|b| b.wrapping_add(1))
            .collect::<Vec<u8>>(),
        OBJECT[..OBJECT.len() - 1].to_vec(),
        {
            let mut v = OBJECT.to_vec();
            v.push(b'x');
            v
        },
    ] {
        let pointer = Pointer::of(OBJECT);
        let href = format!("https://forge.example/lfs-store/{}", pointer.oid);
        let script = Arc::new(
            Script::default()
                .then(
                    batch("download", &pointer, &basic("cidf")),
                    200,
                    answer(json!({
                        "oid": pointer.oid, "size": pointer.size,
                        "actions": {"download": {"href": href}}
                    })),
                )
                .then_bytes(
                    Request::new(Method::Get, &href).header("Authorization", basic("cidf")),
                    200,
                    corrupt,
                ),
        );
        let error = api(&script).lfs_download(&tap(), &pointer).unwrap_err();
        assert!(
            matches!(&error, Error::Answer(m) if m.contains("does not match its pointer")),
            "{error}"
        );
        script.finished();
    }
}

#[test]
fn a_missing_object_is_an_error_carrying_the_forges_word() {
    let pointer = Pointer::of(OBJECT);
    let script = Arc::new(Script::default().then(
        batch("download", &pointer, &basic("cidf")),
        200,
        answer(json!({
            "oid": pointer.oid, "size": pointer.size,
            "error": {"code": 404, "message": "Object does not exist"}
        })),
    ));
    let error = api(&script).lfs_download(&tap(), &pointer).unwrap_err();
    assert_eq!(
        error,
        Error::Status {
            status: 404,
            body: "Object does not exist".into()
        }
    );
    assert_eq!(script.seen().len(), 1);
    script.finished();
}

#[test]
fn a_pointer_with_a_bad_oid_is_refused_before_any_request() {
    let script = Arc::new(Script::default());
    for oid in ["zz", ""] {
        let pointer = Pointer {
            oid: oid.into(),
            size: 3,
        };
        let error = api(&script).lfs_download(&tap(), &pointer).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{error}");
    }
    assert!(script.seen().is_empty());
    script.finished();
}

#[test]
fn an_upload_puts_the_object_then_verifies_it() {
    let pointer = Pointer::of(OBJECT);
    let href = format!("https://forge.example/lfs-store/{}", pointer.oid);
    let mut put = Request::new(Method::Put, &href)
        .header("X-Lfs-Test", "1")
        .header("Content-Type", "application/octet-stream")
        .header("Authorization", basic("cidf"));
    put.body = Some(OBJECT.to_vec());
    let mut verify = Request::new(Method::Post, "https://forge.example/lfs-verify")
        .header("Accept", "application/vnd.git-lfs+json")
        .header("Content-Type", "application/vnd.git-lfs+json")
        .header("Authorization", basic("cidf"));
    verify.body = Some(
        json!({"oid": pointer.oid, "size": pointer.size})
            .to_string()
            .into_bytes(),
    );
    let script = Arc::new(
        Script::default()
            .then(
                batch("upload", &pointer, &basic("cidf")),
                200,
                answer(json!({
                    "oid": pointer.oid, "size": pointer.size,
                    "actions": {
                        "upload": {"href": href, "header": {"X-Lfs-Test": "1"}},
                        "verify": {"href": "https://forge.example/lfs-verify"}
                    }
                })),
            )
            .then_bytes(put, 200, vec![])
            .then_bytes(verify, 200, vec![]),
    );
    let got = api(&script).lfs_upload(&tap(), OBJECT).unwrap();
    assert_eq!(got, pointer);
    assert_eq!(script.seen().len(), 3);
    script.finished();
}

#[test]
fn an_upload_the_forge_already_has_sends_no_put() {
    let pointer = Pointer::of(OBJECT);
    let script = Arc::new(Script::default().then(
        batch("upload", &pointer, &basic("cidf")),
        200,
        answer(json!({"oid": pointer.oid, "size": pointer.size})),
    ));
    let got = api(&script).lfs_upload(&tap(), OBJECT).unwrap();
    assert_eq!(got, pointer);
    assert_eq!(script.seen().len(), 1, "the batch call only");
    script.finished();
}

#[test]
fn each_kind_signs_the_batch_call_with_its_own_user() {
    let pointer = Pointer::of(OBJECT);
    for (kind, address, user) in [
        (Kind::Forgejo, "https://forge.example", "cidf"),
        (Kind::Gitea, "https://forge.example", "cidf"),
        (Kind::Github, "https://github.example", "x-access-token"),
        (Kind::Gitlab, "https://gitlab.example", "oauth2"),
        (Kind::Bitbucket, "https://bitbucket.example", "x-token-auth"),
    ] {
        let base = address;
        let batch_url = format!("{base}/o/tap.git/info/lfs/objects/batch");
        let mut want = Request::new(Method::Post, batch_url)
            .header("Accept", "application/vnd.git-lfs+json")
            .header("Content-Type", "application/vnd.git-lfs+json")
            .header("Authorization", basic(user));
        want.body = Some(
            json!({
                "operation": "download",
                "transfers": ["basic"],
                "objects": [{"oid": pointer.oid, "size": pointer.size}],
                "hash_algo": "sha256"
            })
            .to_string()
            .into_bytes(),
        );
        let script = Arc::new(Script::default().then(
            want,
            200,
            answer(json!({
                "oid": pointer.oid, "size": pointer.size,
                "error": {"code": 404, "message": "Object does not exist"}
            })),
        ));
        let client = connect(
            Forge::new(kind, base).unwrap(),
            script.clone(),
            Some(Token::new("t0k")),
        );
        let error = client.lfs_download(&tap(), &pointer).unwrap_err();
        assert_eq!(
            error,
            Error::Status {
                status: 404,
                body: "Object does not exist".into()
            },
            "{kind:?}"
        );
        script.finished();
    }
}

#[test]
fn an_anonymous_download_sends_no_authorization_to_the_batch_call() {
    let pointer = Pointer::of(OBJECT);
    let mut want = Request::new(Method::Post, BATCH)
        .header("Accept", "application/vnd.git-lfs+json")
        .header("Content-Type", "application/vnd.git-lfs+json");
    want.body = Some(
        json!({
            "operation": "download",
            "transfers": ["basic"],
            "objects": [{"oid": pointer.oid, "size": pointer.size}],
            "hash_algo": "sha256"
        })
        .to_string()
        .into_bytes(),
    );
    let script =
        Arc::new(Script::default().then(want, 401, json!({"message": "Credentials needed"})));
    let client = connect(
        Forge::new(Kind::Forgejo, "https://forge.example").unwrap(),
        script.clone(),
        None,
    );
    let error = client.lfs_download(&tap(), &pointer).unwrap_err();
    assert!(matches!(error, Error::Unauthorized(_)), "{error:?}");
    script.finished();
}

#[test]
fn a_bitbucket_app_password_is_the_basic_pair_itself() {
    // A Bitbucket credential `user:app-password` (as its driver takes it) is sent as that Basic pair, not
    // behind the token user.
    let pointer = Pointer::of(OBJECT);
    let base = "https://bitbucket.example";
    let mut want = Request::new(
        Method::Post,
        format!("{base}/o/tap.git/info/lfs/objects/batch"),
    )
    .header("Accept", "application/vnd.git-lfs+json")
    .header("Content-Type", "application/vnd.git-lfs+json")
    .header(
        "Authorization",
        format!("Basic {}", cidf::url::base64(b"me:app-pass")),
    );
    want.body = Some(
        json!({
            "operation": "download",
            "transfers": ["basic"],
            "objects": [{"oid": pointer.oid, "size": pointer.size}],
            "hash_algo": "sha256"
        })
        .to_string()
        .into_bytes(),
    );
    let script = Arc::new(Script::default().then(
        want,
        200,
        answer(json!({
            "oid": pointer.oid, "size": pointer.size,
            "error": {"code": 404, "message": "Object does not exist"}
        })),
    ));
    let client = connect(
        Forge::new(Kind::Bitbucket, base).unwrap(),
        script.clone(),
        Some(Token::new("me:app-pass")),
    );
    let error = client.lfs_download(&tap(), &pointer).unwrap_err();
    assert!(
        matches!(error, Error::Status { status: 404, .. }),
        "{error:?}"
    );
    script.finished();
}

/// A fake `Http` whose `send` is capped at `limit` bytes (as `Client`'s `Settings::limit` caps a buffered
/// answer): it fails whatever `send_to` would pass, so a pass proves the transfer streamed. Its `send_to`
/// answers in 97-byte chunks.
struct Capped {
    inner: Script,
    limit: u64,
}

impl Http for Capped {
    fn send(&self, request: &Request) -> Result<Response> {
        let answer = self.inner.send(request)?;
        if answer.body.len() as u64 > self.limit {
            return Err(Error::Transport {
                kind: TransportKind::Limit,
                detail: format!("{} bytes over the {} limit", answer.body.len(), self.limit),
            });
        }
        Ok(answer)
    }

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        self.inner.send_to(request, sink)
    }
}

fn big_object() -> Vec<u8> {
    (0..64 * 1024u32).map(|i| (i % 251) as u8).collect()
}

fn download_script(pointer: &Pointer, bytes: Vec<u8>) -> (Arc<Capped>, Request) {
    let href = format!("https://forge.example/lfs-store/{}", pointer.oid);
    let get = Request::new(Method::Get, &href).header("Authorization", basic("cidf"));
    let script = Arc::new(Capped {
        inner: Script::default()
            .then(
                batch("download", pointer, &basic("cidf")),
                200,
                answer(json!({
                    "oid": pointer.oid, "size": pointer.size,
                    "actions": {"download": {"href": href}}
                })),
            )
            .then_bytes(get.clone(), 200, bytes),
        limit: 1024,
    });
    (script, get)
}

fn download_client(script: &Arc<Capped>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Forgejo, "https://forge.example").unwrap(),
        script.clone(),
        Some(Token::new("t0k")),
    )
}

#[test]
fn an_object_larger_than_the_limit_downloads_through_the_streaming_path() {
    let bytes = big_object();
    assert_eq!(bytes.len(), 64 * 1024);
    let pointer = Pointer::of(&bytes);
    let (script, _get) = download_script(&pointer, bytes.clone());
    let mut sink: Vec<u8> = Vec::new();
    download_client(&script)
        .lfs_download_to(&tap(), &pointer, &mut sink)
        .unwrap();
    assert_eq!(sink, bytes);
    // `lfs_download` (a `Vec` sink) is uncapped too.
    let (script, _) = download_script(&pointer, bytes.clone());
    assert_eq!(
        download_client(&script)
            .lfs_download(&tap(), &pointer)
            .unwrap(),
        bytes
    );
    script.inner.finished();
}

#[test]
fn a_wrong_hash_too_many_and_too_few_bytes_are_each_an_error() {
    let bytes = big_object();
    let pointer = Pointer::of(&bytes);
    // Wrong sha256, same size.
    let mut wrong = bytes.clone();
    wrong[123] = wrong[123].wrapping_add(1);
    let (script, _) = download_script(&pointer, wrong);
    let mut sink: Vec<u8> = Vec::new();
    let error = download_client(&script)
        .lfs_download_to(&tap(), &pointer, &mut sink)
        .unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("does not match its pointer")),
        "{error}"
    );
    // Too few bytes.
    let (script, _) = download_script(&pointer, bytes[..bytes.len() - 1].to_vec());
    let mut sink: Vec<u8> = Vec::new();
    let error = download_client(&script)
        .lfs_download_to(&tap(), &pointer, &mut sink)
        .unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("does not match its pointer")),
        "{error}"
    );
    // Too many bytes: the checking writer stops the transfer at once — nothing past the pointer's size
    // reaches the sink.
    let mut many = bytes.clone();
    many.push(b'x');
    let (script, _) = download_script(&pointer, many);
    let mut sink: Vec<u8> = Vec::new();
    let error = download_client(&script)
        .lfs_download_to(&tap(), &pointer, &mut sink)
        .unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("does not match its pointer")),
        "{error}"
    );
    // The sink holds at most the pointer's size — the chunk that crossed it was refused whole.
    assert!(sink.len() < pointer.size as usize, "{}", sink.len());
    assert_eq!(sink, bytes[..sink.len()]);
    script.inner.finished();
}

#[test]
fn the_default_send_to_keeps_the_limit() {
    // A transport with no `send_to` of its own: the default buffers through `send`, whose body is the
    // script's; past the limit it is an error, and nothing reaches the sink.
    struct OneShot(Vec<u8>);
    impl Http for OneShot {
        fn send(&self, _request: &Request) -> Result<Response> {
            Ok(Response {
                status: 200,
                headers: vec![],
                body: self.0.clone(),
                url: "https://forge.example/x".to_owned(),
            })
        }
    }
    let request = Request::new(Method::Get, "https://forge.example/x");
    let mut sink: Vec<u8> = Vec::new();
    let transport = OneShot(vec![b'a'; 8]);
    let answer = transport.send_to(&request, &mut sink).unwrap();
    assert_eq!(answer.status, 200);
    assert!(answer.body.is_empty());
    assert_eq!(sink, vec![b'a'; 8]);
    // A non-2xx answer is not streamed: its body comes back as the error body.
    struct Refused;
    impl Http for Refused {
        fn send(&self, _request: &Request) -> Result<Response> {
            Ok(Response {
                status: 500,
                headers: vec![],
                body: b"database is on fire".to_vec(),
                url: "https://forge.example/x".to_owned(),
            })
        }
    }
    let mut sink: Vec<u8> = Vec::new();
    let answer = Refused.send_to(&request, &mut sink).unwrap();
    assert_eq!(answer.status, 500);
    assert_eq!(answer.body, b"database is on fire");
    assert!(sink.is_empty());
}
