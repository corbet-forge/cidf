//! The release operations: the steps against a script of exchanges, the transport retry, and the draft against a small
//! forge that keeps releases in memory (and can break an upload half way, as a real one does).
use cidf::draft::{self, Draft, PutOutcome};
use cidf::http::{Http, Method, Request, Response, Retry};
use cidf::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BASE: &str = "https://f.example";
const API: &str = "https://f.example/api/v1/repos/o/r";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn repo() -> RepoId {
    RepoId::parse("o/r").unwrap()
}

fn forge() -> Forge {
    Forge::new(Kind::Forgejo, BASE).unwrap()
}

// ----- the steps against a script ------------------------------------------------------------------------------------

type Exchange = (Request, u16, Vec<u8>);

#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<Exchange>>,
}

impl Script {
    fn then(self, request: Request, status: u16, body: impl Into<Vec<u8>>) -> Self {
        self.expected
            .lock()
            .unwrap()
            .push_back((request, status, body.into()));
        self
    }

    fn json(self, request: Request, status: u16, body: Value) -> Self {
        self.then(request, status, body.to_string())
    }

    fn finished(&self) {
        assert!(self.expected.lock().unwrap().is_empty(), "unused exchanges");
    }
}

impl Http for Script {
    fn send(&self, request: &Request) -> Result<Response> {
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

fn api(script: Arc<Script>) -> Box<dyn Api> {
    connect(forge(), script, Some(Token::new("t0k")))
}

fn json_request(method: Method, path: &str) -> Request {
    Request::new(method, format!("{API}{path}"))
        .header("Accept", "application/json")
        .header("Authorization", "Bearer t0k")
}

fn release_json(id: u64, tag: &str, draft: bool, files: Value) -> Value {
    json!({"id": id, "tag_name": tag, "target_commitish": SHA, "draft": draft, "assets": files})
}

fn file_json(id: u64, name: &str, size: u64) -> Value {
    json!({"id": id, "name": name, "size": size,
           "browser_download_url": format!("{BASE}/o/r/releases/download/v1/{name}")})
}

#[test]
fn a_release_is_found_by_its_tag_over_the_pages_and_none_is_none() {
    let page1: Vec<Value> = (1..=50)
        .map(|n| release_json(n, &format!("v0.0.{n}"), false, json!([])))
        .collect();
    let script = Arc::new(
        Script::default()
            .json(
                json_request(Method::Get, "/releases?limit=50&page=1"),
                200,
                json!(page1),
            )
            .json(
                json_request(Method::Get, "/releases?limit=50&page=2"),
                200,
                json!([release_json(
                    77,
                    "build-x",
                    true,
                    json!([file_json(5, "a.bin", 3)])
                )]),
            )
            .json(
                json_request(Method::Get, "/releases?limit=50&page=1"),
                200,
                json!([]),
            ),
    );
    let api = api(script.clone());
    let release = api.release_by_tag(&repo(), "build-x").unwrap().unwrap();
    assert_eq!(
        (release.id, release.draft, release.target.as_str()),
        (77, true, SHA)
    );
    assert_eq!(release.file("a.bin").unwrap().size, 3);
    assert!(release.file("b.bin").is_none());
    assert!(api.release_by_tag(&repo(), "v9").unwrap().is_none());
    script.finished();
}

#[test]
fn two_releases_with_one_tag_and_a_release_without_an_id_are_errors() {
    let twice = Arc::new(Script::default().json(
        json_request(Method::Get, "/releases?limit=50&page=1"),
        200,
        json!([
            release_json(1, "v1", false, json!([])),
            release_json(2, "v1", false, json!([]))
        ]),
    ));
    let error = api(twice).release_by_tag(&repo(), "v1").unwrap_err();
    assert!(
        error.to_string().contains("more than one release"),
        "{error}"
    );
    let zero = Arc::new(Script::default().json(
        json_request(Method::Get, "/releases?limit=50&page=1"),
        200,
        json!([release_json(0, "v1", false, json!([]))]),
    ));
    assert!(api(zero).release_by_tag(&repo(), "v1").is_err());
}

#[test]
fn a_draft_is_created_published_and_deleted_with_the_requests_the_forge_expects() {
    let script = Arc::new(
        Script::default()
            .then(
                json_request(Method::Post, "/releases").json(&json!({
                    "tag_name": "build-x", "target_commitish": SHA, "name": "T", "body": "N",
                    "draft": true, "prerelease": false
                })),
                201,
                release_json(9, "build-x", true, json!([])).to_string(),
            )
            .then(
                json_request(Method::Patch, "/releases/9").json(&json!({
                    "tag_name": "v1.0.0", "name": "1.0.0", "body": "N", "draft": false, "prerelease": false
                })),
                200,
                release_json(9, "v1.0.0", false, json!([])).to_string(),
            )
            .then(json_request(Method::Delete, "/releases/9"), 204, "")
            .then(json_request(Method::Delete, "/releases/9"), 404, "{}"),
    );
    let api = api(script.clone());
    let draft = api
        .create_draft(
            &repo(),
            &NewRelease {
                tag: "build-x".into(),
                target: SHA.into(),
                title: "T".into(),
                notes: "N".into(),
            },
        )
        .unwrap();
    assert!(draft.draft && draft.id == 9);
    let public = api
        .publish_release(&repo(), 9, "v1.0.0", "1.0.0", "N")
        .unwrap();
    assert!(!public.draft && !public.prerelease && public.tag == "v1.0.0");
    assert!(api.delete_release(&repo(), 9).unwrap());
    assert!(!api.delete_release(&repo(), 9).unwrap());
    script.finished();
}

#[test]
fn a_draft_can_be_published_as_a_prerelease_and_the_flag_is_read_back() {
    let mut answer = release_json(9, "delivery-ui-x", false, json!([]));
    answer["prerelease"] = json!(true);
    let script = Arc::new(Script::default().then(
        json_request(Method::Patch, "/releases/9").json(&json!({
            "tag_name": "delivery-ui-x", "name": "T", "body": "N", "draft": false, "prerelease": true
        })),
        200,
        answer.to_string(),
    ));
    let api = api(script.clone());
    let public = api
        .publish_prerelease(&repo(), 9, "delivery-ui-x", "T", "N")
        .unwrap();
    assert!(!public.draft && public.prerelease);
    script.finished();
}

#[test]
fn a_file_is_uploaded_as_raw_bytes_under_an_encoded_name_and_deleted_by_id() {
    let script = Arc::new(
        Script::default()
            .then(
                json_request(Method::Post, "/releases/9/assets?name=a%20b.bin")
                    .bytes("application/octet-stream", b"abc".to_vec()),
                201,
                file_json(4, "a b.bin", 3).to_string(),
            )
            .then(
                json_request(Method::Delete, "/releases/9/assets/4"),
                204,
                "",
            )
            .then(
                json_request(Method::Delete, "/releases/9/assets/4"),
                404,
                "{}",
            ),
    );
    let api = api(script.clone());
    let file = api
        .upload_release_file(&repo(), 9, "a b.bin", b"abc")
        .unwrap();
    assert_eq!((file.id, file.size), (4, 3));
    assert!(api.delete_release_file(&repo(), 9, 4).unwrap());
    assert!(!api.delete_release_file(&repo(), 9, 4).unwrap());
    script.finished();
}

#[test]
fn a_download_keeps_the_path_on_the_forges_own_address_and_checks_the_size() {
    let file = ReleaseFile {
        id: 4,
        name: "a.bin".into(),
        size: 3,
        // The forge may know itself under another address than the one the program calls it by.
        download_url: "https://other.example/o/r/releases/download/v1/a.bin".into(),
    };
    let at = || {
        Request::new(
            Method::Get,
            "https://f.example/o/r/releases/download/v1/a.bin",
        )
        .header("Accept", "*/*")
        .header("Authorization", "Bearer t0k")
    };
    let script = Arc::new(
        Script::default()
            .then(at(), 200, "abc")
            .then(at(), 200, "ab")
            .then(at(), 404, "")
            .then(at(), 500, "boom"),
    );
    let api = api(script.clone());
    assert_eq!(
        api.download_release_file(&repo(), &file).unwrap(),
        Some(b"abc".to_vec())
    );
    let short = api.download_release_file(&repo(), &file).unwrap_err();
    assert!(short.to_string().contains("2 of 3 bytes"), "{short}");
    assert_eq!(api.download_release_file(&repo(), &file).unwrap(), None);
    assert!(api.download_release_file(&repo(), &file).is_err());
    script.finished();
}

#[test]
fn a_branch_head_a_tag_commit_and_a_status_context_are_read() {
    let sha2 = "f".repeat(40);
    let script = Arc::new(
        Script::default()
            .json(
                json_request(Method::Get, "/branches/main"),
                200,
                json!({"name": "main", "commit": {"id": SHA}}),
            )
            .json(json_request(Method::Get, "/branches/gone"), 404, json!({}))
            .json(
                json_request(Method::Get, "/tags/v1"),
                200,
                json!({"name": "v1", "message": "", "commit": {"sha": sha2}}),
            )
            .json(json_request(Method::Get, "/tags/v2"), 404, json!({}))
            .json(
                json_request(
                    Method::Get,
                    &format!("/commits/{SHA}/statuses?sort=newest&page=1&limit=50"),
                ),
                200,
                json!([
                    {"status": "failure", "context": "ci/verdict", "description": "", "created_at": "2"},
                    {"status": "success", "context": "ci/verdict", "description": "", "created_at": "1"},
                    {"status": "success", "context": "other", "description": "", "created_at": "1"}
                ]),
            )
            .json(
                json_request(
                    Method::Get,
                    &format!("/commits/{SHA}/statuses?sort=newest&page=1&limit=50"),
                ),
                200,
                json!([]),
            ),
    );
    let api = api(script.clone());
    assert_eq!(
        api.branch_head(&repo(), "main").unwrap().as_deref(),
        Some(SHA)
    );
    assert_eq!(api.branch_head(&repo(), "gone").unwrap(), None);
    assert_eq!(
        draft::tag_commit(&*api, &repo(), "v1").unwrap(),
        Some(sha2.clone())
    );
    assert_eq!(draft::tag_commit(&*api, &repo(), "v2").unwrap(), None);
    // The newest update of a context is the current one.
    assert_eq!(
        draft::context_status(&*api, &repo(), SHA, "ci/verdict").unwrap(),
        Some(StatusState::Failure)
    );
    assert_eq!(
        draft::context_status(&*api, &repo(), SHA, "x").unwrap(),
        None
    );
    script.finished();
}

#[test]
fn a_commit_status_is_written_with_the_state_context_and_description() {
    let script = Arc::new(Script::default().json(
        json_request(Method::Post, &format!("/statuses/{SHA}")).json(&json!({
            "state": "success", "context": "release", "description": "ok", "target_url": ""
        })),
        201,
        json!({"status": "success", "context": "release", "description": "ok", "created_at": "1"}),
    ));
    let written = api(script.clone())
        .set_status(
            &repo(),
            SHA,
            &NewStatus {
                state: StatusState::Success,
                context: "release".into(),
                description: "ok".into(),
                target_url: None,
            },
        )
        .unwrap();
    assert_eq!(written.state, StatusState::Success);
    script.finished();
}

#[test]
fn other_forges_answer_not_supported_for_every_release_operation() {
    let github = connect(
        Forge::new(Kind::Github, "https://github.com").unwrap(),
        Arc::new(Script::default()),
        None,
    );
    for error in [
        github.release_by_tag(&repo(), "v1").unwrap_err(),
        github.delete_release(&repo(), 1).unwrap_err(),
        github.branch_head(&repo(), "main").unwrap_err(),
        github.delete_release_file(&repo(), 1, 2).unwrap_err(),
    ] {
        assert!(matches!(error, Error::NotSupported { .. }), "{error}");
    }
}

// ----- the transport retry ---------------------------------------------------------------------------------------------

struct Flaky {
    failures: Mutex<VecDeque<TransportKind>>,
    calls: Mutex<u32>,
}

impl Flaky {
    fn new(failures: &[TransportKind]) -> Self {
        Self {
            failures: Mutex::new(failures.iter().copied().collect()),
            calls: Mutex::new(0),
        }
    }
    fn calls(&self) -> u32 {
        *self.calls.lock().unwrap()
    }
}

impl Http for Flaky {
    fn send(&self, request: &Request) -> Result<Response> {
        *self.calls.lock().unwrap() += 1;
        match self.failures.lock().unwrap().pop_front() {
            Some(kind) => Err(Error::Transport {
                kind,
                detail: "broken".into(),
            }),
            None => Ok(Response {
                status: 200,
                headers: vec![],
                body: vec![],
                url: request.url.clone(),
            }),
        }
    }
}

struct Shared(Arc<Flaky>);

impl Http for Shared {
    fn send(&self, request: &Request) -> Result<Response> {
        self.0.send(request)
    }
}

/// The retrying transport and the flaky one under it, to count the calls.
fn retrying(failures: &[TransportKind]) -> (Retry<Shared>, Arc<Flaky>) {
    let flaky = Arc::new(Flaky::new(failures));
    (Retry::new(Shared(flaky.clone()), Duration::ZERO), flaky)
}

fn send(retry: &Retry<Shared>, method: Method) -> Result<Response> {
    retry.send(&Request::new(method, "https://f.example/x"))
}

#[test]
fn a_get_repeats_on_a_timeout_a_refusal_and_a_reset_up_to_five_attempts() {
    let (retry, flaky) = retrying(&[
        TransportKind::Timeout,
        TransportKind::Connect,
        TransportKind::Reset,
    ]);
    assert_eq!(send(&retry, Method::Get).unwrap().status, 200);
    assert_eq!(flaky.calls(), 4);
    let (stuck, calls) = retrying(&[TransportKind::Reset; 9]);
    assert!(send(&stuck, Method::Get).is_err());
    assert_eq!(calls.calls(), 5);
}

#[test]
fn attempts_one_makes_exactly_one_attempt_on_a_broken_get() {
    // `attempts(1)`: what a caller with its own retry loop builds, so its loop is the only one.
    let flaky = Arc::new(Flaky::new(&[TransportKind::Reset; 9]));
    let once = Retry::new(Shared(flaky.clone()), Duration::ZERO).attempts(1);
    assert!(once
        .send(&Request::new(Method::Get, "https://f.example/x"))
        .is_err());
    assert_eq!(flaky.calls(), 1);
    // Zero is read as one: never "no attempt".
    let flaky = Arc::new(Flaky::new(&[TransportKind::Connect; 9]));
    let zero = Retry::new(Shared(flaky.clone()), Duration::ZERO).attempts(0);
    assert!(zero
        .send(&Request::new(Method::Head, "https://f.example/x"))
        .is_err());
    assert_eq!(flaky.calls(), 1);
    // The default's five on a broken GET is proven by `a_get_repeats_on_a_timeout_a_refusal_and_a_reset_up_to_five_attempts`.
}

#[test]
fn a_write_repeats_only_when_nothing_was_sent() {
    let (retry, flaky) = retrying(&[TransportKind::Connect, TransportKind::Connect]);
    assert!(send(&retry, Method::Post).is_ok());
    assert_eq!(flaky.calls(), 3);
    for kind in [TransportKind::Reset, TransportKind::Timeout] {
        let (retry, flaky) = retrying(&[kind]);
        assert!(send(&retry, Method::Delete).is_err(), "{kind:?}");
        assert_eq!(flaky.calls(), 1);
    }
}

#[test]
fn a_certificate_failure_a_limit_and_any_other_failure_end_the_exchange_at_once() {
    for kind in [
        TransportKind::Certificate,
        TransportKind::Limit,
        TransportKind::Other,
    ] {
        let (retry, flaky) = retrying(&[kind]);
        assert!(send(&retry, Method::Get).is_err());
        assert_eq!(flaky.calls(), 1, "{kind:?}");
    }
}

#[test]
fn an_answer_is_never_repeated_even_a_server_error() {
    struct Busy(Mutex<u32>);
    impl Http for Busy {
        fn send(&self, request: &Request) -> Result<Response> {
            *self.0.lock().unwrap() += 1;
            Ok(Response {
                status: 503,
                headers: vec![],
                body: vec![],
                url: request.url.clone(),
            })
        }
    }
    let retry = Retry::new(Busy(Mutex::new(0)), Duration::ZERO);
    assert_eq!(
        retry
            .send(&Request::new(Method::Get, "https://f.example/x"))
            .unwrap()
            .status,
        503
    );
}

// ----- the draft against a forge that keeps releases ------------------------------------------------------------------

struct StoredFile {
    id: u64,
    name: String,
    bytes: Vec<u8>,
}

struct StoredRelease {
    id: u64,
    tag: String,
    target: String,
    draft: bool,
    files: Vec<StoredFile>,
}

#[derive(Default)]
struct State {
    releases: Vec<StoredRelease>,
    tags: BTreeMap<String, String>,
    next: u64,
    /// The next uploads break off after storing this many bytes, and answer with a reset.
    break_uploads: VecDeque<usize>,
    /// Like `break_uploads`, but the part is listed only once the next upload has begun.
    late_uploads: VecDeque<usize>,
    late: Vec<StoredFile>,
    log: Vec<String>,
}

/// Forgejo's release interface, in memory. A draft's files are readable with the reading token only.
struct Fake {
    state: Mutex<State>,
}

const READ: &str = "Bearer rd";

impl Fake {
    fn new() -> Arc<Fake> {
        Arc::new(Fake {
            state: Mutex::new(State {
                next: 100,
                ..State::default()
            }),
        })
    }

    fn api(self: &Arc<Self>, token: &str) -> Box<dyn Api> {
        connect(forge(), self.clone(), Some(Token::new(token)))
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    fn log(&self) -> Vec<String> {
        self.with(|s| s.log.clone())
    }

    fn files(&self, tag: &str) -> Vec<(String, Vec<u8>)> {
        self.with(|s| {
            s.releases
                .iter()
                .find(|r| r.tag == tag)
                .map(|r| {
                    r.files
                        .iter()
                        .map(|f| (f.name.clone(), f.bytes.clone()))
                        .collect()
                })
                .unwrap_or_default()
        })
    }
}

fn release_view(r: &StoredRelease) -> Value {
    json!({
        "id": r.id, "tag_name": r.tag, "target_commitish": r.target, "draft": r.draft,
        "assets": r.files.iter().map(|f| json!({
            "id": f.id, "name": f.name, "size": f.bytes.len(),
            "browser_download_url": format!("{BASE}/o/r/releases/download/{}/{}", r.tag, f.name)
        })).collect::<Vec<_>>()
    })
}

fn reply(status: u16, body: Value) -> Result<Response> {
    Ok(Response {
        status,
        headers: vec![],
        body: body.to_string().into_bytes(),
        url: String::new(),
    })
}

fn raw(status: u16, body: Vec<u8>) -> Result<Response> {
    Ok(Response {
        status,
        headers: vec![],
        body,
        url: String::new(),
    })
}

impl Http for Fake {
    fn send(&self, request: &Request) -> Result<Response> {
        let auth = request
            .headers
            .iter()
            .find(|(k, _)| k == "Authorization")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        let mut state = self.state.lock().unwrap();
        let method = request.method.as_str();
        let url = request.url.as_str();
        state
            .log
            .push(format!("{method} {}", url.trim_start_matches(BASE)));
        let body: Value = request
            .body
            .as_deref()
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or(Value::Null);
        if let Some(rest) = url.strip_prefix(&format!("{BASE}/o/r/releases/download/")) {
            let (tag, name) = rest.split_once('/').unwrap();
            let release = state.releases.iter().find(|r| r.tag == tag);
            let file =
                release.and_then(|r| r.files.iter().find(|f| f.name == name).map(|f| (r, f)));
            return match file {
                // A credential that writes may not read the files of a draft.
                Some((r, _)) if r.draft && auth != READ => raw(404, vec![]),
                Some((_, f)) => raw(200, f.bytes.clone()),
                None => raw(404, vec![]),
            };
        }
        let Some(path) = url.strip_prefix(&format!("{API}/")) else {
            panic!("unexpected address {url}");
        };
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let parts: Vec<&str> = path.split('/').collect();
        match (method, parts.as_slice()) {
            ("GET", ["releases"]) => {
                let page = query
                    .split('&')
                    .find_map(|p| p.strip_prefix("page="))
                    .unwrap_or("1");
                if page == "1" {
                    let all: Vec<Value> = state.releases.iter().map(release_view).collect();
                    reply(200, json!(all))
                } else {
                    reply(200, json!([]))
                }
            }
            ("POST", ["releases"]) => {
                state.next += 1;
                let id = state.next;
                state.releases.push(StoredRelease {
                    id,
                    tag: body["tag_name"].as_str().unwrap().into(),
                    target: body["target_commitish"].as_str().unwrap().into(),
                    draft: body["draft"].as_bool().unwrap(),
                    files: vec![],
                });
                reply(201, release_view(state.releases.last().unwrap()))
            }
            ("PATCH", ["releases", id]) => {
                let id: u64 = id.parse().unwrap();
                let tag: String = body["tag_name"].as_str().unwrap().into();
                let draft = body["draft"].as_bool().unwrap();
                let release = state.releases.iter_mut().find(|r| r.id == id).unwrap();
                release.tag = tag.clone();
                release.draft = draft;
                let target = release.target.clone();
                let view = release_view(release);
                if !draft {
                    state.tags.insert(tag, target);
                }
                reply(200, view)
            }
            ("DELETE", ["releases", id]) => {
                let id: u64 = id.parse().unwrap();
                let before = state.releases.len();
                state.releases.retain(|r| r.id != id);
                reply(
                    if state.releases.len() < before {
                        204
                    } else {
                        404
                    },
                    json!({}),
                )
            }
            ("POST", ["releases", id, "assets"]) => {
                let id: u64 = id.parse().unwrap();
                let name = cidf::url::decode(query.strip_prefix("name=").unwrap());
                let bytes = request.body.clone().unwrap_or_default();
                state.next += 1;
                let file_id = state.next;
                let late = std::mem::take(&mut state.late);
                if let Some(n) = state.late_uploads.pop_front() {
                    state.late.push(StoredFile {
                        id: file_id,
                        name,
                        bytes: bytes[..n.min(bytes.len())].to_vec(),
                    });
                    return Err(Error::Transport {
                        kind: TransportKind::Reset,
                        detail: "reset".into(),
                    });
                }
                let cut = state.break_uploads.pop_front();
                let release = state.releases.iter_mut().find(|r| r.id == id).unwrap();
                release.files.extend(late);
                let kept = cut.map_or(bytes.clone(), |n| bytes[..n.min(bytes.len())].to_vec());
                release.files.push(StoredFile {
                    id: file_id,
                    name: name.clone(),
                    bytes: kept.clone(),
                });
                if cut.is_some() {
                    return Err(Error::Transport {
                        kind: TransportKind::Reset,
                        detail: "reset".into(),
                    });
                }
                reply(
                    201,
                    json!({"id": file_id, "name": name, "size": kept.len(), "browser_download_url": ""}),
                )
            }
            ("DELETE", ["releases", id, "assets", file]) => {
                let (id, file): (u64, u64) = (id.parse().unwrap(), file.parse().unwrap());
                let release = state.releases.iter_mut().find(|r| r.id == id).unwrap();
                let before = release.files.len();
                release.files.retain(|f| f.id != file);
                reply(
                    if release.files.len() < before {
                        204
                    } else {
                        404
                    },
                    json!({}),
                )
            }
            ("GET", ["tags", tag]) => match state.tags.get(*tag) {
                Some(sha) => reply(
                    200,
                    json!({"name": tag, "message": "", "commit": {"sha": sha}}),
                ),
                None => reply(404, json!({})),
            },
            other => panic!("unexpected request {other:?}"),
        }
    }
}

fn files_in(
    dir: &std::path::Path,
    files: &[(&str, &[u8])],
) -> BTreeMap<String, std::path::PathBuf> {
    files
        .iter()
        .map(|(name, bytes)| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            ((*name).to_owned(), path)
        })
        .collect()
}

fn ensure<'a>(api: &'a dyn Api) -> Draft<'a> {
    let mut draft = Draft::ensure(api, &repo(), "build-", SHA, "title", "notes").unwrap();
    draft.retry_delay = Duration::ZERO;
    draft
}

#[test]
fn a_draft_is_created_once_and_found_again() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let first = ensure(&*api);
    assert!(first.is_draft());
    assert_eq!(first.tag(), format!("build-{SHA}"));
    let again = ensure(&*api);
    assert_eq!(again.release().id, first.release().id);
    assert_eq!(fake.with(|s| s.releases.len()), 1);
}

#[test]
fn a_draft_whose_tag_names_another_commit_is_refused() {
    let fake = Fake::new();
    fake.with(|s| {
        s.tags.insert(format!("build-{SHA}"), "f".repeat(40));
    });
    let api = fake.api("wr");
    let error = Draft::ensure(&*api, &repo(), "build-", SHA, "t", "n")
        .err()
        .unwrap();
    assert!(error.to_string().contains("another commit"), "{error}");
    // A release that names another target than its tag's commit is refused when found.
    let other = Fake::new();
    other.with(|s| {
        s.releases.push(StoredRelease {
            id: 1,
            tag: format!("build-{SHA}"),
            target: "e".repeat(40),
            draft: true,
            files: vec![],
        })
    });
    assert!(Draft::find(&*other.api("wr"), &repo(), "build-", SHA).is_err());
}

#[test]
fn files_are_added_then_the_repeat_changes_nothing() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa"), ("b.bin", b"bbbb")]);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    assert_eq!(draft.release().files.len(), 2);
    let uploads = fake
        .log()
        .iter()
        .filter(|l| l.starts_with("POST /api/v1/repos/o/r/releases/1"))
        .count();
    draft.upload_missing(&files).unwrap();
    let after = fake
        .log()
        .iter()
        .filter(|l| l.starts_with("POST /api/v1/repos/o/r/releases/1"))
        .count();
    assert_eq!(uploads, after, "a held file is never uploaded again");
    assert_eq!(fake.files(&format!("build-{SHA}")).len(), 2);
}

#[test]
fn an_upload_that_broke_off_leaves_a_part_that_is_removed_and_uploaded_again() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"0123456789")]);
    fake.with(|s| s.break_uploads.push_back(4));
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    assert_eq!(
        fake.files(&format!("build-{SHA}")),
        vec![("a.bin".to_owned(), b"0123456789".to_vec())]
    );
    let log = fake.log();
    assert!(
        log.iter()
            .any(|l| l.contains("/assets/") && l.starts_with("DELETE")),
        "the part was removed: {log:?}"
    );
}

/// The draft after one upload of ten bytes to a forge that `prepare` has set up.
fn after_one_upload(prepare: impl FnOnce(&mut State)) -> (Arc<Fake>, Vec<(String, Vec<u8>)>) {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"0123456789")]);
    fake.with(prepare);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    let held = fake.files(&format!("build-{SHA}"));
    (fake, held)
}

#[test]
fn what_a_broken_attempt_left_goes_also_when_the_forge_lists_it_only_during_the_next() {
    let whole = vec![("a.bin".to_owned(), b"0123456789".to_vec())];
    // A part, and a whole file whose answer was lost: either stands beside the second attempt's.
    for kept in [4, 10] {
        let (fake, held) = after_one_upload(|s| s.late_uploads.push_back(kept));
        assert_eq!(held, whole, "{kept}");
        let log = fake.log();
        let posts = log
            .iter()
            .filter(|l| l.starts_with("POST") && l.contains("/assets"));
        assert_eq!(posts.count(), 2, "{kept}: {log:?}");
    }
    // The second attempt breaks too: two parts stand there at once, and none is the file.
    let (_, held) = after_one_upload(|s| {
        s.late_uploads.push_back(4);
        s.break_uploads.push_back(6);
    });
    assert_eq!(held, whole);
}

#[test]
fn a_part_listed_after_the_upload_went_well_is_removed_at_the_next_look() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"0123456789")]);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    let part = |id, bytes: &[u8]| StoredFile {
        id,
        name: "a.bin".into(),
        bytes: bytes.to_vec(),
    };
    fake.with(|s| s.releases[0].files.insert(0, part(4242, b"0123")));
    draft.reload().unwrap();
    assert_eq!(
        fake.files(&format!("build-{SHA}")),
        vec![("a.bin".to_owned(), b"0123456789".to_vec())]
    );
    // Two files of one name, and neither has the size of ours: nothing says which is a part.
    fake.with(|s| s.releases[0].files = vec![part(4243, b"0123"), part(4244, b"012345")]);
    let error = draft.reload().unwrap_err();
    assert!(error.to_string().contains("twice"), "{error}");
    assert_eq!(fake.files(&format!("build-{SHA}")).len(), 2);
    // A single file of another size may be another job's own: it stays.
    fake.with(|s| s.releases[0].files = vec![part(4245, b"0123")]);
    draft.reload().unwrap();
    assert_eq!(fake.files(&format!("build-{SHA}")).len(), 1);
}

#[test]
fn an_upload_that_always_breaks_gives_up_after_four_attempts() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"0123456789")]);
    fake.with(|s| s.break_uploads.extend([1, 2, 3, 4, 5]));
    let mut draft = ensure(&*api);
    let error = draft.upload_missing(&files).unwrap_err();
    assert!(
        error.to_string().contains("could not upload a.bin"),
        "{error}"
    );
    let posts = fake
        .log()
        .iter()
        .filter(|l| l.starts_with("POST") && l.contains("/assets"))
        .count();
    assert_eq!(posts, 4);
}

#[test]
fn put_adds_replaces_and_leaves_identical_bytes_alone() {
    let fake = Fake::new();
    let writer = fake.api("wr");
    let reader = fake.api("rd");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.json");
    let mut draft = ensure(&*writer).read_with(&*reader);
    std::fs::write(&path, b"one").unwrap();
    assert_eq!(draft.put(&path).unwrap(), PutOutcome::Added);
    assert_eq!(draft.put(&path).unwrap(), PutOutcome::Unchanged);
    std::fs::write(&path, b"two").unwrap();
    assert_eq!(draft.put(&path).unwrap(), PutOutcome::Replaced);
    std::fs::write(&path, b"three").unwrap();
    assert_eq!(draft.put(&path).unwrap(), PutOutcome::Replaced);
    assert_eq!(
        fake.files(&format!("build-{SHA}")),
        vec![("m.json".to_owned(), b"three".to_vec())]
    );
    assert!(draft.put(&dir.path().join(".hidden")).is_err());
}

#[test]
fn a_draft_is_read_with_the_reading_credential_and_the_writer_alone_is_told_why_not() {
    let fake = Fake::new();
    let writer = fake.api("wr");
    let reader = fake.api("rd");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa")]);
    let mut draft = ensure(&*writer);
    draft.upload_missing(&files).unwrap();
    let error = draft.fetch_all(dir.path()).unwrap_err();
    assert!(error.to_string().contains("reading one"), "{error}");
    let draft = Draft::find(&*writer, &repo(), "build-", SHA)
        .unwrap()
        .unwrap()
        .read_with(&*reader);
    let out = tempfile::tempdir().unwrap();
    assert_eq!(
        draft.fetch_all(out.path()).unwrap(),
        vec!["a.bin".to_owned()]
    );
    assert_eq!(std::fs::read(out.path().join("a.bin")).unwrap(), b"aaa");
    assert!(draft.fetch("missing.bin", &out.path().join("x")).is_err());
}

#[test]
fn a_file_name_that_leaves_the_folder_is_never_fetched() {
    let fake = Fake::new();
    let writer = fake.api("wr");
    let reader = fake.api("rd");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa"), ("b.bin", b"bbb")]);
    let mut draft = ensure(&*writer);
    draft.upload_missing(&files).unwrap();
    for bad in ["../escaped", "/escaped", "..", ""] {
        fake.with(|s| s.releases[0].files[1].name = bad.to_owned());
        let draft = Draft::find(&*writer, &repo(), "build-", SHA)
            .unwrap()
            .unwrap()
            .read_with(&*reader);
        let out = tempfile::tempdir().unwrap();
        let into = out.path().join("in");
        std::fs::create_dir(&into).unwrap();
        assert!(draft.fetch_all(&into).is_err(), "{bad:?}");
        assert_eq!(std::fs::read_dir(&into).unwrap().count(), 0, "{bad:?}");
        assert!(!out.path().join("escaped").exists(), "{bad:?}");
    }
}

#[test]
fn a_file_can_be_deleted_and_an_absent_one_is_a_no_op() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa")]);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    draft.delete_file("a.bin").unwrap();
    draft.delete_file("a.bin").unwrap();
    assert!(draft.release().files.is_empty());
}

#[test]
fn publishing_renames_the_draft_to_its_tag_and_a_public_release_is_final() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa")]);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    let public = draft.publish("v1.2.3", "1.2.3", "notes").unwrap();
    assert!(!public.draft && public.tag == "v1.2.3" && public.files.len() == 1);
    // The forge made the tag on the draft's commit.
    assert_eq!(
        draft::tag_commit(&*api, &repo(), "v1.2.3")
            .unwrap()
            .as_deref(),
        Some(SHA)
    );
    // The draft's own tag is gone; the release is public under the new one.
    assert!(api
        .release_by_tag(&repo(), &format!("build-{SHA}"))
        .unwrap()
        .is_none());
    assert!(
        !api.release_by_tag(&repo(), "v1.2.3")
            .unwrap()
            .unwrap()
            .draft
    );
}

#[test]
fn a_public_release_refuses_put_delete_and_discard() {
    let fake = Fake::new();
    let api = fake.api("wr");
    fake.with(|s| {
        s.releases.push(StoredRelease {
            id: 1,
            tag: format!("build-{SHA}"),
            target: SHA.into(),
            draft: false,
            files: vec![StoredFile {
                id: 2,
                name: "a.bin".into(),
                bytes: b"x".to_vec(),
            }],
        })
    });
    let mut release = Draft::find(&*api, &repo(), "build-", SHA).unwrap().unwrap();
    assert!(!release.is_draft());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.bin");
    std::fs::write(&path, b"y").unwrap();
    for error in [
        release.put(&path).unwrap_err(),
        release.delete_file("a.bin").unwrap_err(),
        release.publish("v1.0.0", "t", "n").unwrap_err(),
        release.drop_wrong_size("a.bin", 9).unwrap_err(),
    ] {
        assert!(error.to_string().contains("is public"), "{error}");
    }
    assert!(Draft::ensure(&*api, &repo(), "build-", SHA, "t", "n").is_err());
    assert!(release.discard().is_err());
    assert_eq!(fake.with(|s| s.releases.len()), 1);
}

#[test]
fn discard_deletes_the_draft_with_its_files() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa")]);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    draft.discard().unwrap();
    assert!(Draft::find(&*api, &repo(), "build-", SHA)
        .unwrap()
        .is_none());
    assert_eq!(fake.with(|s| s.releases.len()), 0);
}

#[test]
fn a_wrong_size_file_is_dropped_and_a_right_size_one_is_kept() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa")]);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    assert!(!draft.drop_wrong_size("a.bin", 3).unwrap());
    assert!(draft.drop_wrong_size("a.bin", 9).unwrap());
    assert!(!draft.drop_wrong_size("a.bin", 9).unwrap());
    assert!(draft.release().files.is_empty());
}

#[test]
fn a_draft_with_two_files_of_one_name_is_refused_when_found_and_when_reloaded() {
    let fake = Fake::new();
    let api = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let files = files_in(dir.path(), &[("a.bin", b"aaa")]);
    let mut draft = ensure(&*api);
    draft.upload_missing(&files).unwrap();
    // A timed-out upload the forge finished late: a second file of the same name appears.
    fake.with(|s| {
        s.releases[0].files.push(StoredFile {
            id: 4242,
            name: "a.bin".into(),
            bytes: b"aaa".to_vec(),
        })
    });
    let error = draft.reload().unwrap_err();
    assert!(error.to_string().contains("twice"), "{error}");
    let error = Draft::find(&*api, &repo(), "build-", SHA).err().unwrap();
    assert!(error.to_string().contains("a.bin"), "{error}");
}

#[test]
fn put_never_rewrites_a_draft_it_cannot_read_back() {
    let fake = Fake::new();
    let writer = fake.api("wr");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.json");
    std::fs::write(&path, b"one").unwrap();
    let mut draft = ensure(&*writer);
    assert_eq!(draft.put(&path).unwrap(), PutOutcome::Added);
    // The writing credential alone cannot read a draft's files on this forge: the same bytes are not guessed different.
    let error = draft.put(&path).unwrap_err();
    assert!(error.to_string().contains("reading one"), "{error}");
    assert_eq!(fake.files(&format!("build-{SHA}")).len(), 1);
    assert_eq!(
        fake.log()
            .iter()
            .filter(|l| l.starts_with("DELETE"))
            .count(),
        0
    );
}

#[test]
fn a_page_past_the_end_that_repeats_the_last_page_ends_the_scan() {
    // 50 releases on page 1, then page 2 is the same page again (the forge answers the last page for any page past it).
    let page: Vec<Value> = (1..=50)
        .map(|n| release_json(n, &format!("v0.0.{n}"), false, json!([])))
        .collect();
    let script = Arc::new(
        Script::default()
            .json(
                json_request(Method::Get, "/releases?limit=50&page=1"),
                200,
                json!(page),
            )
            .json(
                json_request(Method::Get, "/releases?limit=50&page=2"),
                200,
                json!(page),
            ),
    );
    assert!(api(script.clone())
        .release_by_tag(&repo(), "v9")
        .unwrap()
        .is_none());
    script.finished();
    // A short page ends the scan without asking for another.
    let script = Arc::new(Script::default().json(
        json_request(Method::Get, "/releases?limit=50&page=1"),
        200,
        json!([release_json(1, "v1", false, json!([]))]),
    ));
    assert!(api(script.clone())
        .release_by_tag(&repo(), "v9")
        .unwrap()
        .is_none());
    script.finished();
}
