//! Git LFS as pure steps: the batch call, then the object transfer and its verify, with no transport in it.
//!
//! The endpoint is derived from the forge and the repository — `{forge}/{owner}/{name}.git/info/lfs` below
//! [`Forge::base`](crate::Forge), the address git would clone from with `.git/info/lfs` appended — never from a
//! [`Repository`](crate::model::Repository)'s `clone_url`, so no repository read is needed first. The batch call
//! (`POST .../objects/batch`, operation `download` or `upload`, transfer `basic`) carries the sign-in as `Basic`
//! with the per-kind user the forges take for tokens; the object and verify calls carry the headers the batch
//! answer gave in its `header` map, and a forge-given `Authorization` there is used alone — never a second one
//! beside it. Without one, the sign-in is added only when the address is on the forge's own origin. Downloaded
//! bytes are checked against their pointer (sha256 and size): a mismatch is an error, never returned.
use crate::api::Token;
use crate::forge::{Forge, Kind};
use crate::http::{Method, Request, Response};
use crate::model::RepoId;
use crate::rest;
use crate::step::Step;
use crate::url::{base64, encode, encode_path, origin};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;

const VERSION: &str = "https://git-lfs.github.com/spec/v1";
const MEDIA: &str = "application/vnd.git-lfs+json";

/// A Git LFS pointer: the object's sha256 as 64 lower-case hex digits, and its size in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub oid: String,
    pub size: u64,
}

impl Pointer {
    /// The pointer for `bytes`: their sha256 and their length.
    pub fn of(bytes: &[u8]) -> Pointer {
        Pointer {
            oid: Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            size: bytes.len() as u64,
        }
    }

    /// The text of the pointer file.
    pub fn text(&self) -> String {
        format!(
            "version {VERSION}\noid sha256:{}\nsize {}\n",
            self.oid, self.size
        )
    }
}

/// The pointer a file's bytes are, if they are one: exactly the version line, an `oid sha256:` line with 64 hex
/// digits and a `size` line, in that order, and nothing else (a text over 1024 bytes is never a pointer).
pub fn parse_pointer(bytes: &[u8]) -> Option<Pointer> {
    if bytes.len() > 1024 {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    if lines.next()? != format!("version {VERSION}") {
        return None;
    }
    let oid = lines.next()?.strip_prefix("oid sha256:")?;
    if oid.len() != 64 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let size = lines.next()?.strip_prefix("size ")?;
    if size.is_empty() || !size.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if lines.next().is_some() {
        return None;
    }
    Some(Pointer {
        oid: oid.to_ascii_lowercase(),
        size: size.parse().ok()?,
    })
}

/// The LFS interface of a repository: its clone address with `.git/info/lfs` appended.
pub(crate) fn endpoint(forge: &Forge, repo: &RepoId) -> String {
    format!(
        "{}/{}/{}.git/info/lfs",
        forge.base,
        encode_path(&repo.owner),
        encode(&repo.name)
    )
}

/// The sign-in as a `Basic` credential for the LFS interface: the token as password, under the user name each
/// kind of forge takes for tokens (GitHub `x-access-token`, GitLab `oauth2`, Bitbucket `x-token-auth`; Forgejo
/// and Gitea take any name, so this crate's own).
fn basic_auth(kind: Kind, token: &Token) -> String {
    // A Bitbucket credential holding a `:` is `user:app-password` (as its driver reads it): it is the Basic pair.
    if kind == Kind::Bitbucket && token.expose().contains(':') {
        return format!("Basic {}", base64(token.expose().as_bytes()));
    }
    let user = match kind {
        Kind::Github => "x-access-token",
        Kind::Gitlab => "oauth2",
        Kind::Bitbucket => "x-token-auth",
        Kind::Forgejo | Kind::Gitea => "cidf",
    };
    format!(
        "Basic {}",
        base64(format!("{user}:{}", token.expose()).as_bytes())
    )
}

fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
}

/// The headers of an object or verify call: the ones the batch answer gave (a forge-given `Authorization` among
/// them is the whole sign-in, used alone), plus this forge's sign-in only when the answer gave none and the
/// address is on the forge's own origin.
fn transfer_headers(
    forge: &Forge,
    token: &Option<Token>,
    href: &str,
    mut given: Vec<(String, String)>,
) -> Vec<(String, String)> {
    if !has_header(&given, "authorization") {
        if let Some(token) = token {
            if origin(href) == origin(&forge.base) {
                given.push(("Authorization".into(), basic_auth(forge.kind, token)));
            }
        }
    }
    given
}

fn with_headers(method: Method, url: String, headers: Vec<(String, String)>) -> Request {
    let mut request = Request::new(method, url);
    for (name, value) in headers {
        request = request.header(&name, value);
    }
    request
}

/// The batch call for one object: `POST {endpoint}/objects/batch`.
fn batch_request(
    forge: &Forge,
    token: &Option<Token>,
    repo: &RepoId,
    operation: &str,
    pointer: &Pointer,
) -> Request {
    let mut headers = vec![
        ("Accept".to_owned(), MEDIA.to_owned()),
        ("Content-Type".to_owned(), MEDIA.to_owned()),
    ];
    if let Some(token) = token {
        headers.push(("Authorization".into(), basic_auth(forge.kind, token)));
    }
    let mut request = with_headers(
        Method::Post,
        format!("{}/objects/batch", endpoint(forge, repo)),
        headers,
    );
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

/// The one object a batch answer lists, or the error it carries for it.
fn batch_object(answer: Response, oid: &str) -> Result<Value> {
    if answer.status != 200 {
        return Err(rest::failure(&answer));
    }
    let value = answer.json()?;
    let object = value
        .get("objects")
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .cloned()
        .ok_or_else(|| Error::Answer("the LFS answer lists no object".into()))?;
    if let Some(error) = object.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_u64)
            .and_then(|code| u16::try_from(code).ok())
            .unwrap_or(404);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the object is not available");
        return Err(Error::Status {
            status: code,
            body: message.to_owned(),
        });
    }
    if let Some(got) = object.get("oid").and_then(Value::as_str) {
        if !got.eq_ignore_ascii_case(oid) {
            return Err(Error::Answer(format!(
                "the LFS answer is for object {got}, not {oid}"
            )));
        }
    }
    Ok(object)
}

/// One action of a batch answer: its `href` and its `header` map (string values only).
fn action(object: &Value, name: &str) -> Option<(String, Vec<(String, String)>)> {
    let action = object.get("actions")?.get(name)?;
    let href = action.get("href")?.as_str()?.to_owned();
    let headers = action
        .get("header")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    Some((href, headers))
}

fn succeeded(answer: &Response) -> Result<()> {
    if (200..300).contains(&answer.status) {
        Ok(())
    } else {
        Err(rest::failure(answer))
    }
}

fn valid_oid(oid: &str) -> bool {
    oid.len() == 64 && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A sink in front of the caller's sink: it hashes and counts the bytes as they pass, and refuses more than
/// the pointer's size at once, so an oversized answer is stopped before the extra bytes reach the sink.
pub(crate) struct Checking<'a> {
    sink: &'a mut dyn Write,
    hasher: Sha256,
    seen: u64,
    want: &'a Pointer,
    /// Set when a write was refused for holding more than the pointer: the transfer then ends with the
    /// pointer-mismatch error, not the sink's.
    too_much: bool,
}

impl<'a> Checking<'a> {
    pub(crate) fn new(sink: &'a mut dyn Write, want: &'a Pointer) -> Self {
        Self {
            sink,
            hasher: Sha256::new(),
            seen: 0,
            want,
            too_much: false,
        }
    }

    /// The object a finished transfer must be: exactly the pointer's size, with its sha256. The mismatch wording
    /// is the one the whole-object step gave.
    pub(crate) fn finish(self) -> Result<()> {
        let got = self
            .hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if self.seen != self.want.size || got != self.want.oid.to_ascii_lowercase() {
            return Err(Error::Answer(format!(
                "the LFS object does not match its pointer (expected {} bytes, sha256 {}); it was not used",
                self.want.size, self.want.oid
            )));
        }
        Ok(())
    }
}

impl Write for Checking<'_> {
    fn flush(&mut self) -> std::io::Result<()> {
        self.sink.flush()
    }

    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let room = self.want.size.saturating_sub(self.seen);
        if buf.len() as u64 > room {
            // More than the pointer holds: refuse the whole write, so nothing past the size is ever passed on.
            self.too_much = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "more bytes than its pointer",
            ));
        }
        let written = self.sink.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.seen += written as u64;
        Ok(written)
    }
}

/// The batch call of a download, as a pure step: it ends with the object request and the pointer it must match,
/// and the host that drives it streams that request into its sink (see `download_to`). A host driving steps by
/// hand does the same, so no size cap of this crate's sits on an object.
pub fn download(
    forge: &Forge,
    token: Option<Token>,
    repo: &RepoId,
    pointer: &Pointer,
) -> Step<(Request, Pointer)> {
    if !valid_oid(&pointer.oid) {
        return Step::fail(Error::Invalid(format!(
            "{} is not a sha256 hash",
            pointer.oid
        )));
    }
    let forge = forge.clone();
    let want = pointer.clone();
    let request = batch_request(&forge, &token, repo, "download", &want);
    Step::send(request, move |answer| {
        let object = batch_object(answer, &want.oid)?;
        let (href, given) = action(&object, "download").ok_or_else(|| Error::Status {
            status: 404,
            body: "the forge offers no download of the object".to_owned(),
        })?;
        let headers = transfer_headers(&forge, &token, &href, given);
        Ok(Step::done((
            with_headers(Method::Get, href, headers),
            want.clone(),
        )))
    })
}

/// Stream the object `request` (from [`download`]) into `sink`, checking its bytes against `want` as they
/// arrive: too many bytes stops at once, too few or a wrong sha256 at the end is an error, and bytes already
/// written stay written — a caller that needs all-or-nothing writes to a temporary file and renames on
/// success. No size cap of this crate's applies: the transfer goes through
/// [`Http::send_to`](crate::http::Http::send_to), never `send`.
pub fn download_to(
    http: &dyn crate::http::Http,
    request: &Request,
    want: &Pointer,
    sink: &mut dyn Write,
) -> Result<()> {
    let mut checking = Checking::new(sink, want);
    let answer = match http.send_to(request, &mut checking) {
        Ok(answer) => answer,
        Err(error) => {
            if checking.too_much {
                return Err(Error::Answer(format!(
                    "the LFS object does not match its pointer (expected {} bytes, sha256 {}); it was not used",
                    want.size, want.oid
                )));
            }
            return Err(error);
        }
    };
    if !(200..300).contains(&answer.status) {
        return Err(rest::failure(&answer));
    }
    checking.finish()
}

/// Store `bytes` with the forge and give the pointer to commit in their place. An object the forge already has
/// (a batch answer with no `upload` action) sends nothing; after a PUT, a `verify` action in the answer is
/// answered with the object's oid and size.
pub fn upload(forge: &Forge, token: Option<Token>, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
    let pointer = Pointer::of(bytes);
    let forge = forge.clone();
    let request = batch_request(&forge, &token, repo, "upload", &pointer);
    let bytes = bytes.to_vec();
    Step::send(request, move |answer| {
        let object = batch_object(answer, &pointer.oid)?;
        // No upload action: the forge has the object already, and nothing is sent.
        let Some((href, mut given)) = action(&object, "upload") else {
            return Ok(Step::done(pointer));
        };
        if !has_header(&given, "content-type") {
            given.push(("Content-Type".into(), "application/octet-stream".to_owned()));
        }
        let headers = transfer_headers(&forge, &token, &href, given);
        let mut put = with_headers(Method::Put, href, headers);
        put.body = Some(bytes);
        let verify = action(&object, "verify");
        let forge = forge.clone();
        let token = token.clone();
        let pointer = pointer.clone();
        Ok(Step::send(put, move |answer| {
            succeeded(&answer)?;
            let Some((href, mut given)) = verify else {
                return Ok(Step::done(pointer));
            };
            if !has_header(&given, "accept") {
                given.push(("Accept".into(), MEDIA.to_owned()));
            }
            if !has_header(&given, "content-type") {
                given.push(("Content-Type".into(), MEDIA.to_owned()));
            }
            let headers = transfer_headers(&forge, &token, &href, given);
            let mut verify = with_headers(Method::Post, href, headers);
            verify.body = Some(
                json!({"oid": pointer.oid, "size": pointer.size})
                    .to_string()
                    .into_bytes(),
            );
            Ok(Step::send(verify, move |answer| {
                succeeded(&answer)?;
                Ok(Step::done(pointer))
            }))
        }))
    })
}
