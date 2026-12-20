//! A forge on a real socket: a TCP server on 127.0.0.1 (one thread per connection) over one in-memory store,
//! answering in the shapes each forge documents. [`Server::start`] takes a [`Dialect`] and a [`Store`]; the
//! server's [`Server::origin`] is an `http://127.0.0.1:<port>` address a program can be pointed at, including a
//! program run as a separate process, which an in-process fake ([`super::FakeForgejo`]) cannot serve.
//!
//! Kept from the socket fake this was ported from, deliberately (a test double, not a forge): commit ids and blob
//! ids are the first 20 bytes of a SHA-256 (hex), not git's SHA-1 ids, so they are 40 hex characters and pass
//! this crate's full-commit-id check; the GitHub dialect requires a token on every read, where a real GitHub
//! reads public repositories without one; two `Authorization` headers on one request draw the front server's
//! 400 (that behaviour is the point of the check); and the LFS download action echoes the caller's
//! `Authorization` header back in its `header` object, so a client that also sends its own draws that 400.

use crate::url::{decode as dec, encode as enc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// The files of one commit: path to bytes.
pub type Files = BTreeMap<String, Vec<u8>>;

/// One commit of a seeded repository: its id, parent, message, author date and the files it holds.
#[derive(Clone, Debug)]
pub struct Commit {
    /// The commit's id (40 hex characters; see the module note).
    pub id: String,
    /// The parent commit's id, when there is one.
    pub parent: Option<String>,
    /// The commit message.
    pub message: String,
    /// The author date, as the forge writes it (RFC 3339).
    pub date: String,
    /// The files the commit holds.
    pub files: Files,
}

/// One seeded repository: its default branch, whether it is private, its branches and tags, and its commits.
#[derive(Clone, Debug, Default)]
pub struct RepoData {
    /// The name of the default branch.
    pub default_branch: String,
    /// Whether the repository is private (visible only with the store's token).
    pub private: bool,
    /// Branch name to its head commit id.
    pub branches: BTreeMap<String, String>,
    /// Tag name to the commit id it names.
    pub tags: BTreeMap<String, String>,
    /// Tag name to its annotation message (empty for a lightweight tag); kept beside `tags`.
    pub tag_messages: BTreeMap<String, String>,
    /// The repository's commits, oldest first.
    pub commits: Vec<Commit>,
}

/// The store behind a [`Server`]: the seeded repositories and the knobs a test turns, all in memory.
#[derive(Default)]
pub struct Store {
    /// Repository name (`owner/name`, or a longer GitLab path) to its data.
    pub repos: BTreeMap<String, RepoData>,
    /// The token the server wants; `None` means anyone may read public repositories.
    pub token: Option<String>,
    /// Items per page, small so that listings need several.
    pub page_size: usize,
    /// The next request is answered with this status and these headers, once.
    pub limit_once: Option<(u16, Vec<(String, String)>)>,
    /// The next request is answered with this status and body, once.
    pub fail_once: Option<(u16, String)>,
    /// GitHub says a recursive tree is truncated when it has more files than this.
    pub tree_limit: Option<usize>,
    /// Extra paths the tree listing shows, as a hostile forge might (path, blob content).
    pub extra_tree_paths: Vec<String>,
    /// This server is a front name for the origin: it answers as a real one was measured to (see `front_answer`).
    pub redirect_all_to: Option<String>,
    /// A second server that raw reads are redirected to (to see where a token goes).
    pub redirect_reads_to: Option<String>,
    /// Git LFS objects by their SHA-256.
    pub lfs_objects: HashMap<String, Vec<u8>>,
    /// The LFS store answers with other bytes than it was given.
    pub corrupt_lfs: bool,
    /// More requests than this at once are answered with "too many" (0: no limit).
    pub max_parallel: usize,
    /// Every request takes this long, so that requests overlap.
    pub delay_ms: u64,
    /// The most requests that were ever in flight together.
    pub peak: Arc<std::sync::atomic::AtomicUsize>,
    /// The requests in flight now.
    pub inflight: Arc<std::sync::atomic::AtomicUsize>,
    /// Every request seen, in order.
    pub log: Vec<Req>,
    blobs: HashMap<String, Vec<u8>>,
    pending_trees: HashMap<String, Files>,
    counter: u64,
}

/// The first 20 bytes of the SHA-256 of `parts`, each followed by a zero byte, as hex.
pub fn sha40(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
        h.update([0]);
    }
    h.finalize()
        .iter()
        .take(20)
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Store {
    /// An empty store with a page size of 2, so that listings need several pages.
    pub fn new() -> Store {
        Store {
            page_size: 2,
            ..Store::default()
        }
    }

    /// Seed a repository holding `files` in one start commit on branch `main` (a repository with no files has
    /// no commits and no branch).
    pub fn add_repo(&mut self, name: &str, private: bool, files: &[(&str, &[u8])]) {
        let files: Files = files
            .iter()
            .map(|(p, b)| (p.to_string(), b.to_vec()))
            .collect();
        let mut r = RepoData {
            default_branch: "main".into(),
            private,
            ..RepoData::default()
        };
        if !files.is_empty() {
            let c = self.new_commit(None, "Start", files);
            r.branches.insert("main".into(), c.id.clone());
            r.commits.push(c);
        }
        self.repos.insert(name.to_string(), r);
    }

    fn new_commit(&mut self, parent: Option<String>, message: &str, files: Files) -> Commit {
        self.counter += 1;
        let id = sha40(&[
            parent.clone().unwrap_or_default().as_bytes(),
            message.as_bytes(),
            self.counter.to_string().as_bytes(),
        ]);
        Commit {
            id,
            parent,
            message: message.into(),
            date: format!("2026-12-0{}T10:00:00Z", self.counter % 9 + 1),
            files,
        }
    }

    /// A commit made behind the client's back, on the default branch, editing its files with `edit`.
    pub fn push(&mut self, repo: &str, message: &str, edit: impl FnOnce(&mut Files)) -> String {
        let r = self.repos.get(repo).expect("repo");
        let head = r.branches[&r.default_branch].clone();
        let mut files = r
            .commits
            .iter()
            .find(|c| c.id == head)
            .expect("head")
            .files
            .clone();
        edit(&mut files);
        let c = self.new_commit(Some(head), message, files);
        let id = c.id.clone();
        let r = self.repos.get_mut(repo).unwrap();
        r.branches.insert("main".into(), id.clone());
        r.commits.push(c);
        id
    }

    /// Keep `bytes` as an LFS object and return the pointer file that stands for it in a commit.
    pub fn lfs_pointer(&mut self, bytes: &[u8]) -> Vec<u8> {
        let oid = sha256_hex(bytes);
        let size = bytes.len();
        self.lfs_objects.insert(oid.clone(), bytes.to_vec());
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
            .into_bytes()
    }

    /// The head commit id of `branch` in `repo`.
    pub fn head(&self, repo: &str, branch: &str) -> String {
        self.repos[repo].branches[branch].clone()
    }

    /// The commit `id` of `repo`, when the store holds it.
    pub fn commit(&self, repo: &str, id: &str) -> Option<&Commit> {
        self.repos.get(repo)?.commits.iter().find(|c| c.id == id)
    }

    /// The commit a name stands for in `repo`: a branch, a tag, or a commit id itself.
    pub fn resolve(&self, repo: &str, name: &str) -> Option<String> {
        let r = self.repos.get(repo)?;
        r.branches
            .get(name)
            .or_else(|| r.tags.get(name))
            .cloned()
            .or_else(|| {
                r.commits
                    .iter()
                    .find(|c| c.id == name)
                    .map(|c| c.id.clone())
            })
    }

    /// The blob id the fake gives `bytes` (see the module note).
    pub fn blob_sha(bytes: &[u8]) -> String {
        sha40(&[b"blob", bytes])
    }

    /// Record a commit on a branch on top of `base`; a branch that is not at `base` refuses.
    fn apply(
        &mut self,
        repo: &str,
        branch: &str,
        base: Option<&str>,
        message: &str,
        changes: Vec<(String, Option<Vec<u8>>)>,
    ) -> Result<String, String> {
        let head = self.repos[repo]
            .branches
            .get(branch)
            .cloned()
            .ok_or("no such branch")?;
        if base.is_some_and(|b| b != head) {
            return Err("the branch is not at the parent given".into());
        }
        let mut files = self.commit(repo, &head).unwrap().files.clone();
        for (p, c) in changes {
            match c {
                Some(b) => {
                    files.insert(p, b);
                }
                None => {
                    files.remove(&p);
                }
            }
        }
        let c = self.new_commit(Some(head), message, files);
        let id = c.id.clone();
        let r = self.repos.get_mut(repo).unwrap();
        r.branches.insert(branch.into(), id.clone());
        r.commits.push(c);
        Ok(id)
    }

    /// Commits newest first from `start`, those that touched `path`.
    fn history(&self, repo: &str, start: &str, path: &str) -> Vec<Commit> {
        let mut out = Vec::new();
        let mut cur = self.commit(repo, start).cloned();
        while let Some(c) = cur {
            let parent = c
                .parent
                .as_ref()
                .and_then(|p| self.commit(repo, p))
                .cloned();
            let inside = |p: &String| path.is_empty() || p.starts_with(&format!("{path}/"));
            let touched = match &parent {
                None => c.files.keys().any(inside),
                Some(p) => c
                    .files
                    .keys()
                    .chain(p.files.keys())
                    .filter(|k| inside(k))
                    .any(|k| c.files.get(k) != p.files.get(k)),
            };
            if touched {
                out.push(c.clone());
            }
            cur = parent;
        }
        out
    }

    /// The last commit that touched `path` as of `at` (newest first from `at`): GitLab's
    /// `last_for_path(ref:, path:)`, compared by `validate_file_status!` for update/move/delete/chmod.
    /// `None` when no commit on that chain touched the path (or `at` is unknown).
    fn last_for_path(&self, repo: &str, at: &str, path: &str) -> Option<String> {
        let mut cur = self.commit(repo, at).cloned();
        let mut seen = std::collections::HashSet::new();
        while let Some(c) = cur {
            if !seen.insert(c.id.clone()) {
                break;
            }
            let parent = c
                .parent
                .as_ref()
                .and_then(|par| self.commit(repo, par))
                .cloned();
            let touched = match &parent {
                None => c.files.contains_key(path),
                Some(par) => c.files.get(path) != par.files.get(path),
            };
            if touched {
                return Some(c.id.clone());
            }
            cur = parent;
        }
        None
    }

    fn tree_id(commit: &str, dir: &str) -> String {
        sha40(&[b"tree", commit.as_bytes(), dir.as_bytes()])
    }
}

/// The SHA-256 of `bytes` as hex (an LFS object's id).
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One request the server saw, as sent (the path still percent-encoded, header names in lower case).
#[derive(Clone, PartialEq, Eq)]
pub struct Req {
    /// The method, as sent (`GET`, `POST`, ...).
    pub method: String,
    /// The path as sent (still percent-encoded).
    pub path: String,
    /// The query pairs, decoded, in order.
    pub query: Vec<(String, String)>,
    /// The headers, with lower-case names, in order.
    pub headers: Vec<(String, String)>,
    /// The request body.
    pub body: Vec<u8>,
}

/// The values of the credential headers ([`crate::http::SECRET_HEADERS`]) are never printed, as
/// [`Request`](crate::http::Request)'s `Debug` hides them: a failing assert on a logged request must not
/// print an `Authorization` value.
impl std::fmt::Debug for Req {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let secret = crate::http::SECRET_HEADERS
                    .iter()
                    .any(|s| k.eq_ignore_ascii_case(s));
                let v = if secret { "<hidden>" } else { v.as_str() };
                (k.as_str(), v)
            })
            .collect();
        f.debug_struct("Req")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("query", &self.query)
            .field("headers", &headers)
            .field("body", &self.body.len())
            .finish()
    }
}

impl Req {
    /// The first value of the query pair `k`, when present.
    pub fn q(&self, k: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }
    /// The first value of the header `k` (header names are stored in lower case), when present.
    pub fn h(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    /// The path split into decoded segments.
    fn segs(&self) -> Vec<String> {
        self.path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(dec)
            .collect()
    }
}

/// One answer the server sends.
pub struct Resp {
    /// The HTTP status.
    pub status: u16,
    /// The response headers, in order.
    pub headers: Vec<(String, String)>,
    /// The response body.
    pub body: Vec<u8>,
}

impl Resp {
    /// A JSON answer with `status`.
    pub fn json(status: u16, v: Value) -> Resp {
        Resp {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: v.to_string().into_bytes(),
        }
    }
    /// A 200 answer with raw bytes.
    pub fn bytes(b: Vec<u8>) -> Resp {
        Resp {
            status: 200,
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            body: b,
        }
    }
    /// This answer with one more header.
    pub fn with(mut self, k: &str, v: &str) -> Resp {
        self.headers.push((k.into(), v.into()));
        self
    }
}

/// Which forge's shapes a [`Server`] answers in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dialect {
    /// Forgejo / Gitea (`/api/v1`).
    Forgejo,
    /// GitHub (`/api/v3`, or no prefix).
    GitHub,
    /// GitLab (`/api/v4`).
    GitLab,
    /// Bitbucket Cloud (`/2.0`).
    Bitbucket,
}

/// A running socket fake: its origin (`http://127.0.0.1:<port>`) and its store, which a test may lock to seed,
/// inspect or turn behind the client's back.
pub struct Server {
    /// The address the server listens on, `http://127.0.0.1:<port>`.
    pub origin: String,
    /// The store behind the server.
    pub store: Arc<Mutex<Store>>,
}

impl Server {
    /// Start a server answering in `dialect` over `store`, on a free port on 127.0.0.1.
    pub fn start(dialect: Dialect, store: Store) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let store = Arc::new(Mutex::new(store));
        let (st, o) = (store.clone(), origin.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let (st, o) = (st.clone(), o.clone());
                std::thread::spawn(move || serve_one(conn, dialect, &st, &o));
            }
        });
        Server { origin, store }
    }

    /// Every request seen so far, in order.
    pub fn requests(&self) -> Vec<Req> {
        self.store.lock().unwrap().log.clone()
    }
}

/// A second server that only records what it is asked for (the target of a redirect): its origin and the
/// requests it has seen.
pub fn start_sink() -> (String, Arc<Mutex<Vec<Req>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            match read_request(&mut conn) {
                Some(ReadOutcome::Req(req)) => {
                    s.lock().unwrap().push(req);
                    write_response(&mut conn, &Resp::bytes(b"from the sink".to_vec()));
                }
                Some(ReadOutcome::TooLarge) => write_response(&mut conn, &too_large()),
                None => {}
            }
        }
    });
    (origin, seen)
}

/// The most body this test double accepts on loopback, in bytes: above it the request is answered 413 and
/// nothing is allocated for the body. This holds for every body, a Git LFS upload included: a test of a larger
/// object goes through the scripted `Http`, not this server.
const MAX_BODY: usize = 64 * 1024 * 1024;

/// Why a request was not read as one: `TooLarge` is answered 413 by the caller.
enum ReadOutcome {
    Req(Req),
    TooLarge,
}

fn read_request(conn: &mut TcpStream) -> Option<ReadOutcome> {
    let mut r = BufReader::new(conn.try_clone().ok()?);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        r.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':')?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    let len: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    // `Content-Length` is the sender's word: cap it before it decides an allocation.
    if len > MAX_BODY {
        return Some(ReadOutcome::TooLarge);
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let query = query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            kv.split_once('=')
                .map_or((dec(kv), String::new()), |(k, v)| (dec(k), dec(v)))
        })
        .collect();
    Some(ReadOutcome::Req(Req {
        method,
        path: path.to_string(),
        query,
        headers,
        body,
    }))
}

fn write_response(conn: &mut TcpStream, r: &Resp) {
    let reason = match r.status {
        200 => "OK",
        201 => "Created",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        _ => "Status",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        r.status,
        r.body.len()
    );
    for (k, v) in &r.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = conn.write_all(head.as_bytes());
    let _ = conn.write_all(&r.body);
    let _ = conn.flush();
}

/// The 413 answer for a body over [`MAX_BODY`].
fn too_large() -> Resp {
    Resp::json(413, json!({"message": "the request body is too large"}))
}

fn serve_one(mut conn: TcpStream, dialect: Dialect, store: &Mutex<Store>, origin: &str) {
    let req = match read_request(&mut conn) {
        Some(ReadOutcome::Req(req)) => req,
        Some(ReadOutcome::TooLarge) => {
            write_response(&mut conn, &too_large());
            return;
        }
        None => return,
    };
    use std::sync::atomic::Ordering::SeqCst;
    // A web server in front refuses two sign-in headers on one request.
    if req
        .headers
        .iter()
        .filter(|(k, _)| k == "authorization")
        .count()
        > 1
    {
        store.lock().unwrap().log.push(req.clone());
        let r = Resp {
            status: 400,
            headers: vec![("Content-Type".into(), "text/html".into())],
            body: b"<html><body><h1>400 Bad Request</h1></body></html>".to_vec(),
        };
        write_response(&mut conn, &r);
        return;
    }
    let (inflight, peak, max, delay) = {
        let s = store.lock().unwrap();
        (
            s.inflight.clone(),
            s.peak.clone(),
            s.max_parallel,
            s.delay_ms,
        )
    };
    let now = inflight.fetch_add(1, SeqCst) + 1;
    peak.fetch_max(now, SeqCst);
    if delay > 0 {
        std::thread::sleep(std::time::Duration::from_millis(delay));
    }
    let too_many = max > 0 && now > max;
    let resp = if too_many {
        store.lock().unwrap().log.push(req.clone());
        Resp {
            status: 429,
            headers: vec![("Retry-After".into(), "1".into())],
            body: json!({"message": "too many requests"})
                .to_string()
                .into_bytes(),
        }
    } else {
        let mut s = store.lock().unwrap();
        s.log.push(req.clone());
        if let Some(to) = s.redirect_all_to.clone() {
            front_answer(&req, &to)
        } else if let Some((status, headers)) = s.limit_once.take() {
            Resp {
                status,
                headers,
                body: json!({"message": "slow down"}).to_string().into_bytes(),
            }
        } else if let Some((status, body)) = s.fail_once.take() {
            Resp {
                status,
                headers: vec![],
                body: body.into_bytes(),
            }
        } else if let Some(r) = lfs(&mut s, &req, origin) {
            r
        } else {
            match dialect {
                Dialect::Forgejo => forgejo(&mut s, &req, origin),
                Dialect::GitHub => github(&mut s, &req, origin),
                Dialect::GitLab => gitlab(&mut s, &req, origin),
                Dialect::Bitbucket => bitbucket(&mut s, &req, origin),
            }
        }
    };
    inflight.fetch_sub(1, SeqCst);
    write_response(&mut conn, &resp);
}

fn not_found(msg: &str) -> Resp {
    Resp::json(404, json!({"message": msg, "error": {"message": msg}}))
}

/// The token of a request, whatever the header.
fn presented(req: &Req) -> Option<String> {
    let a = req.h("authorization")?;
    if let Some(t) = a
        .strip_prefix("token ")
        .or_else(|| a.strip_prefix("Bearer "))
    {
        return Some(t.to_string());
    }
    if let Some(b) = a.strip_prefix("Basic ") {
        let raw = crate::url::base64_decode(b)?;
        let s = String::from_utf8(raw).ok()?;
        return s.split_once(':').map(|(_, p)| p.to_string());
    }
    None
}

/// Whether the request carries the token the store wants (always, when it wants none).
fn authorized(s: &Store, req: &Req) -> bool {
    match &s.token {
        None => true,
        Some(t) => presented(req).as_deref() == Some(t.as_str()),
    }
}

/// A page of `items`, by `page` (from 1) and the store's page size.
fn page_of<T: Clone>(items: &[T], page: usize, size: usize) -> (Vec<T>, bool) {
    let start = (page.max(1) - 1) * size;
    let slice: Vec<T> = items.iter().skip(start).take(size).cloned().collect();
    (slice, start + size < items.len())
}

fn page_no(req: &Req) -> usize {
    req.q("page").and_then(|p| p.parse().ok()).unwrap_or(1)
}

/// `{origin}{path}?{query with page replaced}` for a Link header.
fn page_url(req: &Req, origin: &str, page: usize) -> String {
    let mut q: Vec<String> = req
        .query
        .iter()
        .filter(|(k, _)| k != "page")
        .map(|(k, v)| format!("{k}={}", enc(v)))
        .collect();
    q.push(format!("page={page}"));
    format!("{origin}{}?{}", req.path, q.join("&"))
}

fn visible<'a>(s: &'a Store, req: &Req, name: &str) -> Option<&'a RepoData> {
    let r = s.repos.get(name)?;
    (!r.private || authorized(s, req)).then_some(r)
}

fn files_at(s: &Store, repo: &str, commit: &str) -> Files {
    s.commit(repo, commit)
        .map(|c| c.files.clone())
        .unwrap_or_default()
}

fn tree_entries(s: &Store, repo: &str, commit: &str) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = files_at(s, repo, commit).into_iter().collect();
    for p in &s.extra_tree_paths {
        v.push((p.clone(), b"hostile".to_vec()));
    }
    v
}

// ---- Forgejo and Gitea ----

/// The annotated-tag object id the fake gives a tag: a 40-hex id derived from its name and commit (see the
/// module note on ids), so `GET git/tags/{sha}` can be answered from the tag's own name.
fn tag_object_id(name: &str, commit: &str) -> String {
    sha40(&[b"tag", name.as_bytes(), commit.as_bytes()])
}

/// The message a tag carries in the store (empty for a lightweight or unseeded tag).
fn tag_message(s: &Store, repo: &str, name: &str) -> String {
    s.repos
        .get(repo)
        .and_then(|r| r.tag_messages.get(name))
        .cloned()
        .unwrap_or_default()
}

/// Resolve a create-tag `target` (a branch, a tag or a commit id) to its commit in `repo`.
fn resolve_target(s: &Store, repo: &str, target: &str) -> Option<String> {
    s.resolve(repo, target)
}

/// Insert a tag, refusing a name that exists (the caller sends its forge's refusal).
fn insert_tag(s: &mut Store, repo: &str, name: &str, commit: &str, message: &str) -> bool {
    let Some(r) = s.repos.get_mut(repo) else {
        return false;
    };
    if r.tags.contains_key(name) {
        return false;
    }
    r.tags.insert(name.to_owned(), commit.to_owned());
    r.tag_messages.insert(name.to_owned(), message.to_owned());
    true
}

fn forgejo(s: &mut Store, req: &Req, origin: &str) -> Resp {
    let segs = req.segs();
    let rest: Vec<&str> = segs.iter().map(String::as_str).collect();
    let page_size = s.page_size;
    match (req.method.as_str(), rest.as_slice()) {
        ("GET", ["api", "v1", "user", "repos"]) => {
            if !authorized(s, req) || s.token.is_some() && presented(req).is_none() {
                return Resp::json(401, json!({"message": "token is required"}));
            }
            let list: Vec<Value> = s
                .repos
                .iter()
                .map(|(n, r)| json!({"full_name": n, "default_branch": r.default_branch, "private": r.private, "empty": r.commits.is_empty(), "html_url": format!("{origin}/{n}"), "clone_url": format!("{origin}/{n}.git")}))
                .collect();
            let (items, more) = page_of(&list, page_no(req), page_size);
            let mut resp = Resp::json(200, Value::Array(items));
            if more {
                resp = resp.with(
                    "Link",
                    &format!(
                        "<{}>; rel=\"next\"",
                        page_url(req, origin, page_no(req) + 1)
                    ),
                );
            }
            resp
        }
        ("GET", ["api", "v1", "repos", o, r]) => match visible(s, req, &format!("{o}/{r}")) {
            Some(d) => Resp::json(
                200,
                json!({"full_name": format!("{o}/{r}"), "default_branch": d.default_branch, "private": d.private, "empty": d.commits.is_empty(), "html_url": format!("{origin}/{o}/{r}"), "clone_url": format!("{origin}/{o}/{r}.git")}),
            ),
            None => not_found("The target couldn't be found."),
        },
        ("GET", ["api", "v1", "repos", o, r, "branches"]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            let branches = &s.repos[&name].branches;
            let list: Vec<Value> = branches
                .iter()
                .map(|(b, c)| json!({"name": b, "commit": {"id": c}}))
                .collect();
            let (items, more) = page_of(&list, page_no(req), page_size);
            let mut resp = Resp::json(200, Value::Array(items));
            if more {
                resp = resp.with(
                    "Link",
                    &format!(
                        "<{}>; rel=\"next\"",
                        page_url(req, origin, page_no(req) + 1)
                    ),
                );
            }
            resp
        }
        ("GET", ["api", "v1", "repos", o, r, "tags"]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            let list: Vec<Value> = s.repos[&name]
                .tags
                .iter()
                .map(|(t, c)| json!({"name": t, "message": tag_message(s, &name, t), "commit": {"sha": c}}))
                .collect();
            let (items, more) = page_of(&list, page_no(req), page_size);
            let mut resp = Resp::json(200, Value::Array(items));
            if more {
                resp = resp.with(
                    "Link",
                    &format!(
                        "<{}>; rel=\"next\"",
                        page_url(req, origin, page_no(req) + 1)
                    ),
                );
            }
            resp
        }
        ("GET", ["api", "v1", "repos", o, r, "tags", t @ ..]) => {
            let name = format!("{o}/{r}");
            let t = t.join("/");
            match visible(s, req, &name).and_then(|d| {
                d.tags
                    .get(&t)
                    .map(|c| (c.clone(), tag_message(s, &name, &t)))
            }) {
                Some((c, m)) => {
                    Resp::json(200, json!({"name": t, "message": m, "commit": {"sha": c}}))
                }
                None => not_found("The target couldn't be found."),
            }
        }
        ("POST", ["api", "v1", "repos", o, r, "tags"]) => {
            let name = format!("{o}/{r}");
            if !authorized(s, req) || presented(req).is_none() && s.token.is_some() {
                return Resp::json(401, json!({"message": "token is required"}));
            }
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            let body = req.json();
            let tag = body["tag_name"].as_str().unwrap_or_default().to_string();
            let message = body["message"].as_str().unwrap_or_default().to_string();
            let Some(commit) = resolve_target(s, &name, body["target"].as_str().unwrap_or("main"))
            else {
                return not_found("The target couldn't be found.");
            };
            if !insert_tag(s, &name, &tag, &commit, &message) {
                return Resp::json(409, json!({"message": "tag already exists"}));
            }
            Resp::json(
                201,
                json!({"name": tag, "message": message, "commit": {"sha": commit}}),
            )
        }
        ("DELETE", ["api", "v1", "repos", o, r, "tags", t @ ..]) => {
            let name = format!("{o}/{r}");
            let t = t.join("/");
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            let r = s.repos.get_mut(&name).unwrap();
            if r.tags.remove(&t).is_some() {
                r.tag_messages.remove(&t);
                Resp {
                    status: 204,
                    headers: vec![],
                    body: vec![],
                }
            } else {
                not_found("The target couldn't be found.")
            }
        }
        ("GET", ["api", "v1", "repos", o, r, "branches", b @ ..]) => {
            let name = format!("{o}/{r}");
            let b = b.join("/");
            match visible(s, req, &name).and_then(|d| d.branches.get(&b)) {
                Some(c) => Resp::json(200, json!({"name": b, "commit": {"id": c}})),
                None => not_found("The target couldn't be found."),
            }
        }
        ("GET", ["api", "v1", "repos", o, r, "git", "commits", sha]) => {
            let name = format!("{o}/{r}");
            match visible(s, req, &name).and_then(|_| s.resolve(&name, sha)) {
                Some(c) => match s.commit(&name, &c) {
                    Some(commit) => Resp::json(200, version_json(commit)),
                    None => Resp::json(200, json!({"sha": c})),
                },
                None => not_found("The target couldn't be found."),
            }
        }
        ("GET", ["api", "v1", "repos", o, r, "git", "trees", sha]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            // A directory's tree id names its immediate entries (a blob by its own name, a folder by its name
            // with the folder's tree id); a commit id names the whole tree, as a recursive read asks.
            let all_entries = tree_entries(s, &name, sha);
            let recursive = req.q("recursive").is_some_and(|v| v == "true" || v == "1");
            let dir = if recursive {
                None
            } else if let Some((commit, dir)) = find_dir(s, &name, sha) {
                Some((commit, dir))
            } else if s.commit(&name, sha).is_some() {
                Some((sha.to_string(), String::new()))
            } else {
                return not_found("The target couldn't be found.");
            };
            let all: Vec<Value> = match dir {
                None => all_entries
                    .iter()
                    .map(|(p, b)| json!({"path": p, "type": "blob", "size": b.len(), "sha": Store::blob_sha(b), "mode": "100644"}))
                    .collect(),
                Some((commit, dir)) => {
                    let entries = tree_entries(s, &name, &commit);
                    let base = if dir.is_empty() { String::new() } else { format!("{dir}/") };
                    let mut seen = std::collections::BTreeSet::new();
                    let mut list = Vec::new();
                    for (p, b) in &entries {
                        let Some(rel) = p.strip_prefix(&base) else { continue };
                        match rel.split_once('/') {
                            None => list.push(json!({"path": rel, "type": "blob", "mode": "100644", "size": b.len(), "sha": Store::blob_sha(b)})),
                            Some((d, _)) => {
                                if seen.insert(d.to_string()) {
                                    list.push(json!({"path": d, "type": "tree", "mode": "040000", "sha": Store::tree_id(&commit, &format!("{base}{d}"))}));
                                }
                            }
                        }
                    }
                    list
                }
            };
            let size: usize = req
                .q("per_page")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1000)
                .min(page_size.max(3));
            let (items, more) = page_of(&all, page_no(req), size);
            Resp::json(
                200,
                json!({"sha": sha, "tree": items, "truncated": more, "page": page_no(req), "total_count": all.len()}),
            )
        }
        ("GET", ["api", "v1", "repos", o, r, "contents", path @ ..]) => {
            // cidf reads a file's metadata and base64 content here (probing in `file`,
            // reading fresh inside a commit); `raw` below still serves the bytes.
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            let c = s
                .resolve(&name, req.q("ref").unwrap_or(""))
                .unwrap_or_default();
            let path = path.join("/");
            match files_at(s, &name, &c).get(&path) {
                Some(b) => {
                    let rel = path.rsplit('/').next().unwrap_or(&path);
                    Resp::json(
                        200,
                        json!({"type": "file", "path": path, "name": rel, "sha": Store::blob_sha(b), "size": b.len(), "content": crate::url::base64(b), "encoding": "base64"}),
                    )
                }
                None => not_found("The target couldn't be found."),
            }
        }
        ("GET", ["api", "v1", "repos", o, r, "raw", path @ ..]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            if let Some(to) = &s.redirect_reads_to {
                return Resp {
                    status: 302,
                    headers: vec![("Location".into(), format!("{to}/blob"))],
                    body: vec![],
                };
            }
            let c = s
                .resolve(&name, req.q("ref").unwrap_or(""))
                .unwrap_or_default();
            match files_at(s, &name, &c).get(&path.join("/")) {
                Some(b) => Resp::bytes(b.clone()),
                None => not_found("The target couldn't be found."),
            }
        }
        ("POST", ["api", "v1", "repos", o, r, "contents"]) => {
            let name = format!("{o}/{r}");
            if !authorized(s, req) || presented(req).is_none() && s.token.is_some() {
                return Resp::json(401, json!({"message": "token is required"}));
            }
            let body = req.json();
            let branch = body["branch"].as_str().unwrap_or("main").to_string();
            // `new_branch` names the branch this commit creates from `branch` (cidf's `base_if_absent`).
            let target = body["new_branch"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| branch.clone());
            let head = match s.repos.get(&name).and_then(|d| d.branches.get(&branch)) {
                Some(h) => h.clone(),
                None => return not_found("branch does not exist"),
            };
            let current = files_at(s, &name, &head);
            let mut changes = Vec::new();
            for f in body["files"].as_array().into_iter().flatten() {
                let path = f["path"].as_str().unwrap_or_default().to_string();
                let sha = f["sha"].as_str();
                match f["operation"].as_str() {
                    Some("create") => {
                        if current.contains_key(&path) {
                            return Resp::json(
                                422,
                                json!({"message": format!("repository file already exists [path: {path}]")}),
                            );
                        }
                        let b = crate::url::base64_decode(f["content"].as_str().unwrap_or(""))
                            .unwrap_or_default();
                        changes.push((path, Some(b)));
                    }
                    Some("update") | Some("delete") => {
                        let Some(old) = current.get(&path) else {
                            return not_found("file does not exist");
                        };
                        if sha != Some(Store::blob_sha(old).as_str()) {
                            return Resp::json(
                                422,
                                json!({"message": format!("sha does not match [given: {}, expected: {}]", sha.unwrap_or(""), Store::blob_sha(old))}),
                            );
                        }
                        if f["operation"] == "delete" {
                            changes.push((path, None));
                        } else {
                            let b = crate::url::base64_decode(f["content"].as_str().unwrap_or(""))
                                .unwrap_or_default();
                            changes.push((path, Some(b)));
                        }
                    }
                    _ => return Resp::json(422, json!({"message": "unknown operation"})),
                }
            }
            if target != branch && !s.repos[&name].branches.contains_key(&target) {
                let head = head.clone();
                s.repos
                    .get_mut(&name)
                    .unwrap()
                    .branches
                    .insert(target.clone(), head);
            }
            match s.apply(
                &name,
                &target,
                None,
                body["message"].as_str().unwrap_or(""),
                changes,
            ) {
                Ok(id) => Resp::json(201, json!({"commit": {"sha": id}, "files": []})),
                Err(e) => Resp::json(409, json!({"message": e})),
            }
        }
        ("GET", ["api", "v1", "repos", o, r, "commits"]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("The target couldn't be found.");
            }
            let start = s
                .resolve(&name, req.q("sha").unwrap_or("main"))
                .unwrap_or_default();
            let all: Vec<Value> = s
                .history(&name, &start, req.q("path").unwrap_or(""))
                .iter()
                .map(version_json)
                .collect();
            let (items, more) = page_of(&all, page_no(req), page_size);
            Resp::json(200, Value::Array(items))
                .with("X-HasMore", if more { "true" } else { "false" })
        }
        _ => not_found("no such route"),
    }
}

/// A commit as Forgejo and GitHub both write it: id, message, and the author (name and date).
fn version_json(c: &Commit) -> Value {
    json!({"sha": c.id, "commit": {"message": c.message, "author": {"name": "Julian", "date": c.date}}})
}

/// The folder a tree id stands for in `repo`: the folder of any commit whose id for it matches, when there is one.
fn find_dir(s: &Store, repo: &str, tree: &str) -> Option<(String, String)> {
    let r = s.repos.get(repo)?;
    for c in &r.commits {
        let mut dirs = std::collections::BTreeSet::new();
        dirs.insert(String::new());
        for p in c.files.keys().chain(s.extra_tree_paths.iter()) {
            let mut parts: Vec<&str> = p.split('/').collect();
            parts.pop();
            for i in 1..=parts.len() {
                dirs.insert(parts[..i].join("/"));
            }
        }
        for d in dirs {
            if Store::tree_id(&c.id, &d) == tree {
                return Some((c.id.clone(), d));
            }
        }
    }
    None
}

// ---- GitHub ----

fn github(s: &mut Store, req: &Req, origin: &str) -> Resp {
    let segs = req.segs();
    let rest: Vec<&str> = segs.iter().map(String::as_str).collect();
    let page_size = s.page_size;
    let rest: &[&str] = match rest.as_slice() {
        ["api", "v3", tail @ ..] => tail,
        other => other,
    };
    match (req.method.as_str(), rest) {
        ("GET", ["user", "repos"]) => {
            if presented(req).is_none() {
                return Resp::json(401, json!({"message": "Requires authentication"}));
            }
            if !authorized(s, req) {
                return Resp::json(401, json!({"message": "Bad credentials"}));
            }
            let list: Vec<Value> = s
                .repos
                .iter()
                .map(|(n, r)| json!({"full_name": n, "default_branch": r.default_branch, "private": r.private, "size": if r.commits.is_empty() { 0 } else { 1 }, "html_url": format!("{origin}/{n}"), "clone_url": format!("{origin}/{n}.git")}))
                .collect();
            let (items, more) = page_of(&list, page_no(req), page_size);
            let mut resp = Resp::json(200, Value::Array(items));
            if more {
                resp = resp.with(
                    "Link",
                    &format!(
                        "<{}>; rel=\"next\"",
                        page_url(req, origin, page_no(req) + 1)
                    ),
                );
            }
            resp
        }
        ("GET", ["repos", o, r]) => match visible(s, req, &format!("{o}/{r}")) {
            Some(d) => Resp::json(
                200,
                json!({"full_name": format!("{o}/{r}"), "default_branch": d.default_branch, "private": d.private, "empty": d.commits.is_empty(), "size": if d.commits.is_empty() { 0 } else { 1 }, "html_url": format!("{origin}/{o}/{r}"), "clone_url": format!("{origin}/{o}/{r}.git")}),
            ),
            None => not_found("Not Found"),
        },
        ("GET", ["repos", o, r, "branches"]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("Not Found");
            }
            let list: Vec<Value> = s.repos[&name]
                .branches
                .iter()
                .map(|(b, c)| json!({"name": b, "commit": {"sha": c}}))
                .collect();
            let (items, more) = page_of(&list, page_no(req), page_size);
            let mut resp = Resp::json(200, Value::Array(items));
            if more {
                resp = resp.with(
                    "Link",
                    &format!(
                        "<{}>; rel=\"next\"",
                        page_url(req, origin, page_no(req) + 1)
                    ),
                );
            }
            resp
        }
        ("GET", ["repos", o, r, "branches", b @ ..]) => {
            let name = format!("{o}/{r}");
            let b = b.join("/");
            match visible(s, req, &name).and_then(|d| d.branches.get(&b)) {
                Some(c) => Resp::json(200, json!({"name": b, "commit": {"sha": c}})),
                None => not_found("Branch not found"),
            }
        }
        ("GET", ["repos", o, r, "commits", refname]) => {
            let name = format!("{o}/{r}");
            match visible(s, req, &name).and_then(|_| s.resolve(&name, refname)) {
                Some(c) => match s.commit(&name, &c) {
                    Some(commit) => Resp::json(200, version_json(commit)),
                    None => Resp::json(200, json!({"sha": c})),
                },
                None => Resp::json(422, json!({"message": "No commit found for SHA"})),
            }
        }
        ("GET", ["repos", o, r, "git", "commits", sha]) => {
            let name = format!("{o}/{r}");
            match visible(s, req, &name).and_then(|_| s.resolve(&name, sha)) {
                Some(c) => Resp::json(
                    200,
                    json!({"sha": c, "tree": {"sha": Store::tree_id(&c, "")}}),
                ),
                None => not_found("Not Found"),
            }
        }
        ("GET", ["repos", o, r, "git", "trees", tree]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("Not Found");
            }
            // A tree id names a folder of a commit; a commit id names its root tree
            // (GitHub accepts either where a tree is asked, and cidf asks with the commit).
            let found = find_dir(s, &name, tree)
                .or_else(|| s.commit(&name, tree).map(|c| (c.id.clone(), String::new())));
            let Some((commit, dir)) = found else {
                return not_found("Not Found");
            };
            let entries = tree_entries(s, &name, &commit);
            let recursive = req.q("recursive").is_some();
            if recursive {
                if s.tree_limit.is_some_and(|limit| entries.len() > limit) {
                    return Resp::json(200, json!({"sha": tree, "tree": [], "truncated": true}));
                }
                let list: Vec<Value> = entries
                    .iter()
                    .filter(|(p, _)| dir.is_empty() || p.starts_with(&format!("{dir}/")))
                    .map(|(p, b)| json!({"path": p, "type": "blob", "mode": "100644", "size": b.len(), "sha": Store::blob_sha(b)}))
                    .collect();
                return Resp::json(200, json!({"sha": tree, "tree": list, "truncated": false}));
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut list = Vec::new();
            let base = if dir.is_empty() {
                String::new()
            } else {
                format!("{dir}/")
            };
            for (p, b) in &entries {
                let Some(rel) = p.strip_prefix(&base) else {
                    continue;
                };
                match rel.split_once('/') {
                    None => list.push(json!({"path": rel, "type": "blob", "mode": "100644", "size": b.len(), "sha": Store::blob_sha(b)})),
                    Some((d, _)) => {
                        if seen.insert(d.to_string()) {
                            list.push(json!({"path": d, "type": "tree", "mode": "040000", "sha": Store::tree_id(&commit, &format!("{base}{d}"))}));
                        }
                    }
                }
            }
            Resp::json(200, json!({"sha": tree, "tree": list, "truncated": false}))
        }
        ("GET", ["repos", o, r, "git", "ref", "heads", b @ ..]) => {
            // cidf's commit path asks here (singular) for the branch head.
            let name = format!("{o}/{r}");
            let branch = b.join("/");
            match visible(s, req, &name).and_then(|d| d.branches.get(&branch)) {
                Some(c) => Resp::json(
                    200,
                    json!({"ref": format!("refs/heads/{branch}"), "object": {"sha": c, "type": "commit"}}),
                ),
                None => not_found("Not Found"),
            }
        }
        ("GET", ["repos", o, r, "contents", path @ ..]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("Not Found");
            }
            let path = path.join("/");
            let c = s
                .resolve(&name, req.q("ref").unwrap_or(""))
                .unwrap_or_default();
            match files_at(s, &name, &c).get(&path) {
                Some(b) => {
                    if req.h("accept") == Some("application/vnd.github.raw+json") {
                        Resp::bytes(b.clone())
                    } else {
                        let rel = path.rsplit('/').next().unwrap_or(&path);
                        Resp::json(
                            200,
                            json!({"type": "file", "path": path, "name": rel, "sha": Store::blob_sha(b), "size": b.len(), "content": crate::url::base64(b), "encoding": "base64"}),
                        )
                    }
                }
                None => not_found("Not Found"),
            }
        }
        ("POST", ["repos", o, r, "git", "blobs"]) => {
            if presented(req).is_none() || !authorized(s, req) {
                return Resp::json(401, json!({"message": "Requires authentication"}));
            }
            let _ = (o, r);
            let b = crate::url::base64_decode(req.json()["content"].as_str().unwrap_or(""))
                .unwrap_or_default();
            let sha = Store::blob_sha(&b);
            s.blobs.insert(sha.clone(), b);
            Resp::json(201, json!({"sha": sha}))
        }
        ("POST", ["repos", o, r, "git", "trees"]) => {
            let name = format!("{o}/{r}");
            let body = req.json();
            let Some((commit, _)) = find_dir(s, &name, body["base_tree"].as_str().unwrap_or(""))
            else {
                return not_found("base tree not found");
            };
            let mut files = files_at(s, &name, &commit);
            for e in body["tree"].as_array().into_iter().flatten() {
                let path = e["path"].as_str().unwrap_or_default().to_string();
                match e["sha"].as_str() {
                    Some(sha) => match s.blobs.get(sha) {
                        Some(b) => {
                            files.insert(path, b.clone());
                        }
                        None => {
                            return Resp::json(422, json!({"message": "tree.sha does not exist"}))
                        }
                    },
                    None => {
                        files.remove(&path);
                    }
                }
            }
            let id = sha40(&[
                b"newtree",
                &serde_json::to_vec(&files.keys().collect::<Vec<_>>()).unwrap(),
                &files.values().flatten().copied().collect::<Vec<u8>>(),
            ]);
            s.pending_trees.insert(id.clone(), files);
            Resp::json(201, json!({"sha": id}))
        }
        ("POST", ["repos", o, r, "git", "commits"]) => {
            let name = format!("{o}/{r}");
            let body = req.json();
            let parent = body["parents"][0].as_str().map(str::to_string);
            let Some(files) = s
                .pending_trees
                .get(body["tree"].as_str().unwrap_or(""))
                .cloned()
            else {
                return Resp::json(422, json!({"message": "Tree SHA does not exist"}));
            };
            let c = s.new_commit(parent, body["message"].as_str().unwrap_or(""), files);
            let id = c.id.clone();
            s.repos.get_mut(&name).unwrap().commits.push(c);
            Resp::json(201, json!({"sha": id}))
        }
        ("POST", ["repos", o, r, "git", "tags"]) => {
            let name = format!("{o}/{r}");
            if presented(req).is_none() || !authorized(s, req) {
                return Resp::json(401, json!({"message": "Requires authentication"}));
            }
            let body = req.json();
            let tag = body["tag"].as_str().unwrap_or_default().to_string();
            let message = body["message"].as_str().unwrap_or_default().to_string();
            let object = body["object"].as_str().unwrap_or_default().to_string();
            let Some(commit) = resolve_target(s, &name, &object) else {
                return Resp::json(422, json!({"message": "Object does not exist"}));
            };
            // Remember the annotation beside the (not yet ref'd) tag object, keyed by its derived id let the
            // ref create below finish it; a second create of the same name gets a fresh object id, and the
            // ref refusal is what the driver maps.
            s.pending_trees.insert(
                tag_object_id(&tag, &commit),
                BTreeMap::from([(tag.clone(), message.clone().into_bytes())]),
            );
            Resp::json(
                201,
                json!({"sha": tag_object_id(&tag, &commit), "tag": tag, "message": message, "object": {"sha": commit, "type": "commit"}}),
            )
        }
        ("GET", ["repos", o, r, "git", "tags", sha]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("Not Found");
            }
            let found = s.repos[&name]
                .tags
                .iter()
                .find(|(t, c)| tag_object_id(t, c) == *sha)
                .map(|(t, c)| (t.clone(), c.clone()));
            match found {
                Some((t, c)) => Resp::json(
                    200,
                    json!({"sha": sha, "tag": t, "message": tag_message(s, &name, &t), "object": {"sha": c, "type": "commit"}}),
                ),
                None => not_found("Not Found"),
            }
        }
        ("GET", ["repos", o, r, "git", "ref", "tags", t @ ..]) => {
            let name = format!("{o}/{r}");
            let t = t.join("/");
            match visible(s, req, &name).and_then(|d| d.tags.get(&t).cloned()) {
                Some(c) => {
                    let message = tag_message(s, &name, &t);
                    if message.is_empty() {
                        Resp::json(
                            200,
                            json!({"ref": format!("refs/tags/{t}"), "object": {"sha": c, "type": "commit"}}),
                        )
                    } else {
                        Resp::json(
                            200,
                            json!({"ref": format!("refs/tags/{t}"), "object": {"sha": tag_object_id(&t, &c), "type": "tag"}}),
                        )
                    }
                }
                None => not_found("Not Found"),
            }
        }
        ("GET", ["repos", o, r, "tags"]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("Not Found");
            }
            let list: Vec<Value> = s.repos[&name]
                .tags
                .iter()
                .map(|(t, c)| json!({"name": t, "commit": {"sha": c}, "zipball_url": "", "tarball_url": ""}))
                .collect();
            let (items, more) = page_of(&list, page_no(req), page_size);
            let mut resp = Resp::json(200, Value::Array(items));
            if more {
                resp = resp.with(
                    "Link",
                    &format!(
                        "<{}>; rel=\"next\"",
                        page_url(req, origin, page_no(req) + 1)
                    ),
                );
            }
            resp
        }
        ("DELETE", ["repos", o, r, "git", "refs", "tags", t @ ..]) => {
            let name = format!("{o}/{r}");
            let t = t.join("/");
            if visible(s, req, &name).is_none() {
                return not_found("Not Found");
            }
            let r = s.repos.get_mut(&name).unwrap();
            if r.tags.remove(&t).is_some() {
                r.tag_messages.remove(&t);
                Resp {
                    status: 204,
                    headers: vec![],
                    body: vec![],
                }
            } else {
                not_found("Not Found")
            }
        }
        ("POST", ["repos", o, r, "git", "refs"]) => {
            let name = format!("{o}/{r}");
            let body = req.json();
            let refname = body["ref"].as_str().unwrap_or_default().to_string();
            let new = body["sha"].as_str().unwrap_or_default().to_string();
            if let Some(tag) = refname.strip_prefix("refs/tags/") {
                // A tag ref points at the tag object made just before: recover its name/commit/message.
                let found = s
                    .pending_trees
                    .get(&new)
                    .and_then(|m| m.get(tag))
                    .map(|b| String::from_utf8_lossy(b).into_owned());
                let Some(message) = found else {
                    return Resp::json(422, json!({"message": "Object does not exist"}));
                };
                let Some(commit) = resolve_target(s, &name, &new).or_else(|| {
                    s.repos[&name]
                        .tags
                        .get(tag)
                        .cloned()
                        .or_else(|| s.repos[&name].branches.get("main").cloned())
                }) else {
                    return Resp::json(422, json!({"message": "Object does not exist"}));
                };
                // The commit is the tag object's target: recover it from the pending entry's key id by
                // matching a known commit of this repo (the driver sent a real commit id as `object`).
                let commit = s.repos[&name]
                    .commits
                    .iter()
                    .find(|c| tag_object_id(tag, &c.id) == new)
                    .map(|c| c.id.clone())
                    .unwrap_or(commit);
                if !insert_tag(s, &name, tag, &commit, &message) {
                    return Resp::json(422, json!({"message": "Reference already exists"}));
                }
                s.pending_trees.remove(&new);
                return Resp::json(
                    201,
                    json!({"ref": refname, "object": {"sha": new, "type": "tag"}}),
                );
            }
            let branch = refname
                .strip_prefix("refs/heads/")
                .unwrap_or_default()
                .to_string();
            if s.commit(&name, &new).is_none() {
                return Resp::json(422, json!({"message": "Object does not exist"}));
            }
            s.repos
                .get_mut(&name)
                .unwrap()
                .branches
                .insert(branch, new.clone());
            Resp::json(
                201,
                json!({"ref": body["ref"].clone(), "object": {"sha": new, "type": "commit"}}),
            )
        }
        ("PATCH", ["repos", o, r, "git", "refs", "heads", b @ ..]) => {
            let name = format!("{o}/{r}");
            let branch = b.join("/");
            let body = req.json();
            let new = body["sha"].as_str().unwrap_or_default().to_string();
            let Some(head) = s
                .repos
                .get(&name)
                .and_then(|d| d.branches.get(&branch))
                .cloned()
            else {
                return not_found("Reference does not exist");
            };
            let parent = s.commit(&name, &new).and_then(|c| c.parent.clone());
            if parent.as_deref() != Some(head.as_str()) {
                return Resp::json(422, json!({"message": "Update is not a fast forward"}));
            }
            s.repos
                .get_mut(&name)
                .unwrap()
                .branches
                .insert(branch.clone(), new.clone());
            Resp::json(
                200,
                json!({"ref": format!("refs/heads/{branch}"), "object": {"sha": new, "type": "commit"}}),
            )
        }
        ("GET", ["repos", o, r, "commits"]) => {
            let name = format!("{o}/{r}");
            if visible(s, req, &name).is_none() {
                return not_found("Not Found");
            }
            let start = s
                .resolve(&name, req.q("sha").unwrap_or("main"))
                .unwrap_or_default();
            let all: Vec<Value> = s
                .history(&name, &start, req.q("path").unwrap_or(""))
                .iter()
                .map(version_json)
                .collect();
            let (items, more) = page_of(&all, page_no(req), page_size);
            let mut resp = Resp::json(200, Value::Array(items));
            if more {
                resp = resp.with(
                    "Link",
                    &format!(
                        "<{}>; rel=\"next\"",
                        page_url(req, origin, page_no(req) + 1)
                    ),
                );
            }
            resp
        }
        _ => not_found("no such route"),
    }
}

// ---- GitLab ----

fn gitlab(s: &mut Store, req: &Req, _origin: &str) -> Resp {
    let segs = req.segs();
    let rest: Vec<&str> = segs.iter().map(String::as_str).collect();
    let page_size = s.page_size;
    let paged = |items: Vec<Value>, req: &Req| {
        let (items, more) = page_of(&items, page_no(req), page_size);
        let next = if more {
            (page_no(req) + 1).to_string()
        } else {
            String::new()
        };
        Resp::json(200, Value::Array(items)).with("x-next-page", &next)
    };
    let rest: &[&str] = match rest.as_slice() {
        ["api", "v4", tail @ ..] => tail,
        other => other,
    };
    match (req.method.as_str(), rest) {
        ("GET", ["projects"]) => {
            if presented(req).is_none() || !authorized(s, req) {
                return Resp::json(401, json!({"message": "401 Unauthorized"}));
            }
            let list = s
                .repos
                .iter()
                .map(|(n, r)| json!({"path_with_namespace": n, "default_branch": r.default_branch, "visibility": if r.private {"private"} else {"public"}, "empty_repo": r.commits.is_empty()}))
                .collect();
            paged(list, req)
        }
        ("GET", ["projects", id]) => match visible(s, req, id) {
            Some(d) => Resp::json(
                200,
                json!({"path_with_namespace": id, "default_branch": d.default_branch, "visibility": if d.private {"private"} else {"public"}, "empty_repo": d.commits.is_empty()}),
            ),
            None => not_found("404 Project Not Found"),
        },
        ("GET", ["projects", id, "repository", "branches"]) => match visible(s, req, id) {
            Some(d) => {
                let list: Vec<Value> = d
                    .branches
                    .iter()
                    .map(|(b, c)| json!({"name": b, "commit": {"id": c}}))
                    .collect();
                paged(list, req)
            }
            None => not_found("404 Project Not Found"),
        },
        ("GET", ["projects", id, "repository", "branches", b]) => {
            match visible(s, req, id).and_then(|d| d.branches.get(*b)) {
                Some(c) => Resp::json(200, json!({"name": b, "commit": {"id": c}})),
                None => not_found("404 Branch Not Found"),
            }
        }
        ("GET", ["projects", id, "repository", "tags"]) => match visible(s, req, id) {
            Some(d) => {
                let list: Vec<Value> = d
                    .tags
                    .iter()
                    .map(|(t, c)| json!({"name": t, "message": tag_message(s, id, t), "commit": {"id": c}}))
                    .collect();
                paged(list, req)
            }
            None => not_found("404 Project Not Found"),
        },
        ("GET", ["projects", id, "repository", "tags", t]) => {
            match visible(s, req, id)
                .and_then(|d| d.tags.get(*t).map(|c| (c.clone(), tag_message(s, id, t))))
            {
                Some((c, m)) => {
                    Resp::json(200, json!({"name": t, "message": m, "commit": {"id": c}}))
                }
                None => not_found("404 Tag Not Found"),
            }
        }
        ("POST", ["projects", id, "repository", "tags"]) => {
            if presented(req).is_none() || !authorized(s, req) {
                return Resp::json(401, json!({"message": "401 Unauthorized"}));
            }
            if visible(s, req, id).is_none() {
                return not_found("404 Project Not Found");
            }
            let body = req.json();
            let tag = body["tag_name"].as_str().unwrap_or_default().to_string();
            let message = body["message"].as_str().unwrap_or_default().to_string();
            let Some(commit) = resolve_target(s, id, body["ref"].as_str().unwrap_or("main")) else {
                return Resp::json(400, json!({"message": "ref does not exist"}));
            };
            if !insert_tag(s, id, &tag, &commit, &message) {
                return Resp::json(
                    400,
                    json!({"message": {"base": [format!("Tag {tag} already exists")]}}),
                );
            }
            Resp::json(
                201,
                json!({"name": tag, "message": message, "commit": {"id": commit}}),
            )
        }
        ("DELETE", ["projects", id, "repository", "tags", t]) => {
            if visible(s, req, id).is_none() {
                return not_found("404 Project Not Found");
            }
            let r = s.repos.get_mut(*id).unwrap();
            if r.tags.remove(*t).is_some() {
                r.tag_messages.remove(*t);
                Resp {
                    status: 204,
                    headers: vec![],
                    body: vec![],
                }
            } else {
                not_found("404 Tag Not Found")
            }
        }
        ("GET", ["projects", id, "repository", "commits", sha]) => {
            match visible(s, req, id).and_then(|_| s.resolve(id, sha)) {
                Some(c) => Resp::json(200, json!({"id": c})),
                None => not_found("404 Commit Not Found"),
            }
        }
        ("GET", ["projects", id, "repository", "tree"]) => {
            if visible(s, req, id).is_none() {
                return not_found("404 Project Not Found");
            }
            let c = s
                .resolve(id, req.q("ref").unwrap_or(""))
                .unwrap_or_default();
            let list = tree_entries(s, id, &c)
                .iter()
                .map(|(p, b)| json!({"id": Store::blob_sha(b), "name": p.rsplit('/').next(), "type": "blob", "path": p, "mode": "100644"}))
                .collect();
            paged(list, req)
        }
        ("GET", ["projects", id, "repository", "files", path]) => {
            if visible(s, req, id).is_none() {
                return not_found("404 Project Not Found");
            }
            let c = s
                .resolve(id, req.q("ref").unwrap_or(""))
                .unwrap_or_default();
            match files_at(s, id, &c).get(*path) {
                Some(b) => {
                    let last = s.last_for_path(id, &c, path).unwrap_or_default();
                    Resp::json(
                        200,
                        json!({"file_path": path, "blob_id": Store::blob_sha(b), "last_commit_id": last, "content": crate::url::base64(b), "encoding": "base64"}),
                    )
                }
                None => not_found("404 File Not Found"),
            }
        }
        ("GET", ["projects", id, "repository", "files", path, "raw"]) => {
            if visible(s, req, id).is_none() {
                return not_found("404 Project Not Found");
            }
            let c = s
                .resolve(id, req.q("ref").unwrap_or(""))
                .unwrap_or_default();
            match files_at(s, id, &c).get(*path) {
                Some(b) => Resp::bytes(b.clone()),
                None => not_found("404 File Not Found"),
            }
        }
        ("POST", ["projects", id, "repository", "commits"]) => {
            if presented(req).is_none() || !authorized(s, req) {
                return Resp::json(401, json!({"message": "401 Unauthorized"}));
            }
            let body = req.json();
            let branch = body["branch"].as_str().unwrap_or("main").to_string();
            // `start_branch` names the branch a new `branch` is created from (cidf's `base_if_absent`):
            // when it is given and `branch` does not exist, the branch is made at that head first.
            let start_branch = body["start_branch"].as_str().map(str::to_string);
            let head = match s.repos.get(*id).and_then(|d| d.branches.get(&branch)) {
                Some(h) => h.clone(),
                None => match (
                    &start_branch,
                    s.repos.get(*id).and_then(|d| {
                        start_branch
                            .as_deref()
                            .and_then(|b| d.branches.get(b))
                            .cloned()
                    }),
                ) {
                    (Some(_), Some(h)) => {
                        if let Some(r) = s.repos.get_mut(*id) {
                            r.branches.insert(branch.clone(), h.clone());
                        }
                        h
                    }
                    _ => return Resp::json(400, json!({"message": "branch does not exist"})),
                },
            };
            let current = files_at(s, id, &head);
            let mut changes = Vec::new();
            for a in body["actions"].as_array().into_iter().flatten() {
                let path = a["file_path"].as_str().unwrap_or_default().to_string();
                let check_path = path.clone();
                let exists = current.contains_key(&path);
                match a["action"].as_str() {
                    Some("create") if exists => {
                        return Resp::json(
                            400,
                            json!({"message": format!("A file with this name already exists: {path}")}),
                        )
                    }
                    Some("update") | Some("delete") | Some("move") | Some("chmod") if !exists => {
                        return Resp::json(
                            400,
                            json!({"message": format!("A file with this name doesn't exist: {path}")}),
                        )
                    }
                    Some("delete") => changes.push((path, None)),
                    Some(_) => {
                        let b = crate::url::base64_decode(a["content"].as_str().unwrap_or(""))
                            .unwrap_or_default();
                        changes.push((path, Some(b)));
                    }
                    None => return Resp::json(400, json!({"message": "action is missing"})),
                }
                // GitLab's `validate_file_status!` (files/multi_service.rb): for update/move/delete/chmod
                // with a `last_commit_id`, refuse (400) when the path's last change as of the branch head
                // differs from as of the given id. No given id, or either side finding no commit, passes.
                if matches!(
                    a["action"].as_str(),
                    Some("update" | "move" | "delete" | "chmod")
                ) {
                    if let Some(given) = a["last_commit_id"].as_str().filter(|v| !v.is_empty()) {
                        let at_branch = a["previous_path"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| check_path.clone());
                        let mine = s.last_for_path(id, &head, &at_branch);
                        let theirs = s.last_for_path(id, given, &at_branch);
                        if mine.is_some() && theirs.is_some() && mine != theirs {
                            return Resp::json(
                                400,
                                json!({"message": "The file has changed since you started editing it"}),
                            );
                        }
                    }
                }
            }
            match s.apply(
                id,
                &branch,
                None,
                body["commit_message"].as_str().unwrap_or(""),
                changes,
            ) {
                Ok(c) => Resp::json(201, json!({"id": c, "title": "saved"})),
                Err(e) => Resp::json(409, json!({"message": e})),
            }
        }
        ("GET", ["projects", id, "repository", "commits"]) => {
            if visible(s, req, id).is_none() {
                return not_found("404 Project Not Found");
            }
            let start = s
                .resolve(id, req.q("ref_name").unwrap_or("main"))
                .unwrap_or_default();
            let list = s
                .history(id, &start, req.q("path").unwrap_or(""))
                .iter()
                .map(|c| json!({"id": c.id, "title": c.message.lines().next(), "message": c.message, "authored_date": c.date, "author_name": "Julian"}))
                .collect();
            paged(list, req)
        }
        _ => not_found("404 Not Found"),
    }
}

// ---- Bitbucket Cloud ----

fn bitbucket(s: &mut Store, req: &Req, origin: &str) -> Resp {
    let segs = req.segs();
    let rest: Vec<&str> = segs.iter().map(String::as_str).collect();
    let page_size = s.page_size;
    let rest: &[&str] = match rest.as_slice() {
        ["2.0", tail @ ..] => tail,
        other => other,
    };
    let err = |status: u16, m: &str| {
        Resp::json(status, json!({"type": "error", "error": {"message": m}}))
    };
    let page = |values: Vec<Value>, req: &Req| {
        let (items, more) = page_of(&values, page_no(req), page_size);
        let mut v = json!({"pagelen": page_size, "page": page_no(req), "size": values.len(), "values": items});
        if more {
            v["next"] = Value::String(page_url(req, origin, page_no(req) + 1));
        }
        Resp::json(200, v)
    };
    match (req.method.as_str(), rest) {
        ("GET", ["repositories"]) => {
            if presented(req).is_none() || !authorized(s, req) {
                return err(401, "Authentication required");
            }
            let list = s
                .repos
                .iter()
                .map(|(n, r)| {
                    let mut v =
                        json!({"full_name": n, "is_private": r.private, "size": r.commits.len()});
                    if !r.commits.is_empty() {
                        v["mainbranch"] = json!({"name": r.default_branch});
                    }
                    v
                })
                .collect();
            page(list, req)
        }
        ("GET", ["repositories", ws, r]) => match visible(s, req, &format!("{ws}/{r}")) {
            Some(d) => Resp::json(
                200,
                json!({"full_name": format!("{ws}/{r}"), "is_private": d.private, "size": d.commits.len(), "mainbranch": {"name": d.default_branch}}),
            ),
            None => err(404, "Repository not found"),
        },
        ("GET", ["repositories", ws, r, "refs", "branches"]) => {
            let name = format!("{ws}/{r}");
            match visible(s, req, &name) {
                Some(d) => {
                    let list: Vec<Value> = d
                        .branches
                        .iter()
                        .map(|(b, c)| json!({"name": b, "target": {"hash": c}}))
                        .collect();
                    page(list, req)
                }
                None => err(404, "Repository not found"),
            }
        }
        ("GET", ["repositories", ws, r, "refs", "tags"]) => {
            let name = format!("{ws}/{r}");
            match visible(s, req, &name) {
                Some(d) => {
                    let list: Vec<Value> = d
                        .tags
                        .iter()
                        .map(|(t, c)| json!({"name": t, "message": tag_message(s, &name, t), "target": {"type": "commit", "hash": c}}))
                        .collect();
                    page(list, req)
                }
                None => err(404, "Repository not found"),
            }
        }
        ("GET", ["repositories", ws, r, "refs", "tags", t @ ..]) => {
            let name = format!("{ws}/{r}");
            let t = t.join("/");
            match visible(s, req, &name).and_then(|d| {
                d.tags
                    .get(&t)
                    .map(|c| (c.clone(), tag_message(s, &name, &t)))
            }) {
                Some((c, m)) => Resp::json(
                    200,
                    json!({"name": t, "message": m, "target": {"type": "commit", "hash": c}}),
                ),
                None => err(404, "Tag not found"),
            }
        }
        ("POST", ["repositories", ws, r, "refs", "tags"]) => {
            let name = format!("{ws}/{r}");
            if presented(req).is_none() || !authorized(s, req) {
                return err(401, "Authentication required");
            }
            if visible(s, req, &name).is_none() {
                return err(404, "Repository not found");
            }
            let body = req.json();
            let tag = body["name"].as_str().unwrap_or_default().to_string();
            let message = body["message"].as_str().unwrap_or_default().to_string();
            let hash = body
                .pointer("/target/hash")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let Some(commit) = resolve_target(s, &name, &hash) else {
                return err(400, "Invalid target hash");
            };
            if !insert_tag(s, &name, &tag, &commit, &message) {
                return err(400, "A tag with this name already exists");
            }
            Resp::json(
                201,
                json!({"name": tag, "message": message, "target": {"type": "commit", "hash": commit}}),
            )
        }
        ("DELETE", ["repositories", ws, r, "refs", "tags", t @ ..]) => {
            let name = format!("{ws}/{r}");
            let t = t.join("/");
            if visible(s, req, &name).is_none() {
                return err(404, "Repository not found");
            }
            let r = s.repos.get_mut(&name).unwrap();
            if r.tags.remove(&t).is_some() {
                r.tag_messages.remove(&t);
                Resp {
                    status: 204,
                    headers: vec![],
                    body: vec![],
                }
            } else {
                err(404, "Tag not found")
            }
        }
        ("GET", ["repositories", ws, r, "refs", "branches", b @ ..]) => {
            let name = format!("{ws}/{r}");
            match visible(s, req, &name).and_then(|d| d.branches.get(&b.join("/"))) {
                Some(c) => Resp::json(200, json!({"name": b.join("/"), "target": {"hash": c}})),
                None => err(404, "Branch not found"),
            }
        }
        ("GET", ["repositories", ws, r, "commit", c]) => {
            let name = format!("{ws}/{r}");
            match visible(s, req, &name).and_then(|_| s.resolve(&name, c)) {
                Some(c) => Resp::json(200, json!({"hash": c})),
                None => err(404, "Commit not found"),
            }
        }
        ("GET", ["repositories", ws, r, "src", commit]) => {
            let name = format!("{ws}/{r}");
            if visible(s, req, &name).is_none() {
                return err(404, "Repository not found");
            }
            let Some(c) = s.resolve(&name, commit) else {
                return err(404, "Commit not found");
            };
            let list = tree_entries(s, &name, &c)
                .iter()
                .map(|(p, b)| json!({"type": "commit_file", "path": p, "size": b.len()}))
                .collect();
            page(list, req)
        }
        ("GET", ["repositories", ws, r, "src", commit, path @ ..]) => {
            let name = format!("{ws}/{r}");
            if visible(s, req, &name).is_none() {
                return err(404, "Repository not found");
            }
            let Some(c) = s.resolve(&name, commit) else {
                return err(404, "Commit not found");
            };
            let p = path.join("/");
            // `?format=meta` names what the path is (a file or a directory), as Bitbucket does; without
            // it the bytes are read. A directory is a commit_directory, never a file's bytes.
            if req.q("format") == Some("meta") {
                let held = files_at(s, &name, &c);
                if let Some(b) = held.get(&p) {
                    return Resp::json(
                        200,
                        json!({"path": p, "type": "commit_file", "size": b.len(), "commit": {"hash": c}, "attributes": []}),
                    );
                }
                let prefix = format!("{p}/");
                if held.keys().any(|k| k.starts_with(&prefix)) {
                    return Resp::json(
                        200,
                        json!({"path": p, "type": "commit_directory", "commit": {"hash": c}, "attributes": []}),
                    );
                }
                return err(404, "No such file");
            }
            match files_at(s, &name, &c).get(&p) {
                Some(b) => Resp::bytes(b.clone()),
                None => err(404, "No such file"),
            }
        }
        ("POST", ["repositories", ws, r, "src"]) => {
            let name = format!("{ws}/{r}");
            if presented(req).is_none() || !authorized(s, req) {
                return err(401, "Authentication required");
            }
            let fields = multipart_fields(req);
            let get = |k: &str| {
                fields
                    .iter()
                    .find(|(n, _, _)| n == k)
                    .map(|(_, _, b)| String::from_utf8_lossy(b).into_owned())
            };
            let branch = get("branch").unwrap_or_else(|| "main".into());
            let mut changes: Vec<(String, Option<Vec<u8>>)> = Vec::new();
            for (n, file, body) in &fields {
                if *file {
                    changes.push((n.clone(), Some(body.clone())));
                } else if n == "files" {
                    changes.push((String::from_utf8_lossy(body).into_owned(), None));
                }
            }
            match s.apply(
                &name,
                &branch,
                get("parents").as_deref(),
                &get("message").unwrap_or_default(),
                changes,
            ) {
                Ok(id) => Resp {
                    status: 201,
                    headers: vec![(
                        "Location".into(),
                        format!("{origin}/2.0/repositories/{name}/commit/{id}"),
                    )],
                    body: vec![],
                },
                Err(e) => err(409, &e),
            }
        }
        ("GET", ["repositories", ws, r, "commits", refname @ ..]) => {
            let name = format!("{ws}/{r}");
            if visible(s, req, &name).is_none() {
                return err(404, "Repository not found");
            }
            let start = s.resolve(&name, &refname.join("/")).unwrap_or_default();
            let list = s
                .history(&name, &start, req.q("path").unwrap_or(""))
                .iter()
                .map(|c| json!({"hash": c.id, "date": c.date, "message": c.message, "author": {"raw": "Julian <j@example.org>"}}))
                .collect();
            page(list, req)
        }
        _ => err(404, "no such route"),
    }
}

/// The parts of a `multipart/form-data` body: name, whether it is a file, content.
fn multipart_fields(req: &Req) -> Vec<(String, bool, Vec<u8>)> {
    let Some(ct) = req.h("content-type") else {
        return vec![];
    };
    let Some(boundary) = ct.split("boundary=").nth(1) else {
        return vec![];
    };
    let delim = format!("--{boundary}").into_bytes();
    let body = &req.body;
    let mut parts = Vec::new();
    let mut at = 0;
    let find = |from: usize, needle: &[u8]| {
        body[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|i| i + from)
    };
    while let Some(start) = find(at, &delim) {
        let after = start + delim.len();
        let body_start = after;
        if body[body_start..].starts_with(b"--") {
            break;
        }
        let Some(head_end) = find(body_start, b"\r\n\r\n") else {
            break;
        };
        let head = String::from_utf8_lossy(&body[body_start..head_end]).into_owned();
        let Some(next) = find(head_end + 4, &delim) else {
            return parts;
        };
        if next < head_end + 6 || body[next - 2..next] != *b"\r\n" {
            return parts;
        }
        let content = body[head_end + 4..next - 2].to_vec();
        let name = head
            .split("name=\"")
            .nth(1)
            .and_then(|r| r.split('"').next())
            .unwrap_or_default()
            .to_string();
        parts.push((name, head.contains("filename="), content));
        at = next;
    }
    parts
}

// ---- Git LFS (the batch API and the basic transfer), the same on every forge ----

fn lfs(s: &mut Store, req: &Req, origin: &str) -> Option<Resp> {
    let batch = req.path.ends_with(".git/info/lfs/objects/batch");
    let store = req.path.starts_with("/lfs-store/");
    let verify = req.path == "/lfs-verify";
    if !(batch || store || verify) {
        return None;
    }
    if s.token.is_some() && presented(req) != s.token {
        return Some(Resp::json(401, json!({"message": "Credentials needed"})));
    }
    if batch {
        let body = req.json();
        let up = body["operation"] == "upload";
        let mut objects = Vec::new();
        for o in body["objects"].as_array().into_iter().flatten() {
            let oid = o["oid"].as_str().unwrap_or_default();
            let size = o["size"].clone();
            let have = s.lfs_objects.contains_key(oid);
            let mut obj = json!({"oid": oid, "size": size});
            if up && !have {
                obj["actions"] = json!({
                    "upload": {"href": format!("{origin}/lfs-store/{oid}"), "header": {"X-Lfs-Test": "1"}},
                    "verify": {"href": format!("{origin}/lfs-verify")},
                });
            } else if !up && have {
                let mut a = json!({"href": format!("{origin}/lfs-store/{oid}")});
                if let Some(auth) = req.h("authorization") {
                    a["header"] = json!({"Authorization": auth});
                }
                obj["actions"] = json!({"download": a});
            } else if !up {
                obj["error"] = json!({"code": 404, "message": "Object does not exist"});
            }
            objects.push(obj);
        }
        return Some(
            Resp::json(200, json!({"transfer": "basic", "objects": objects}))
                .with("Content-Type", "application/vnd.git-lfs+json"),
        );
    }
    if verify {
        let o = req.json();
        let ok = s
            .lfs_objects
            .get(o["oid"].as_str().unwrap_or_default())
            .is_some_and(|b| o["size"].as_u64() == Some(b.len() as u64));
        return Some(Resp {
            status: if ok { 200 } else { 404 },
            headers: vec![],
            body: vec![],
        });
    }
    let oid = req.path.trim_start_matches("/lfs-store/").to_string();
    Some(match req.method.as_str() {
        "PUT" => {
            if req.h("x-lfs-test") != Some("1") {
                return Some(Resp::json(
                    400,
                    json!({"message": "the headers of the batch answer were not sent"}),
                ));
            }
            s.lfs_objects.insert(oid, req.body.clone());
            Resp {
                status: 200,
                headers: vec![],
                body: vec![],
            }
        }
        _ => match s.lfs_objects.get(&oid) {
            Some(b) if s.corrupt_lfs => Resp::bytes(b.iter().map(|x| x.wrapping_add(1)).collect()),
            Some(b) => Resp::bytes(b.clone()),
            None => Resp::json(404, json!({"message": "no such object"})),
        },
    })
}

/// A name in front of a forge, as measured on a real one: the version page answers itself (it wants a
/// sign-in), every other path of the API is a redirect to the same path on the real host, the same
/// for a HEAD of any API path, and the web pages are not found. Some paths answered, some redirected.
fn front_answer(req: &Req, to: &str) -> Resp {
    let redirect = || {
        let q: Vec<String> = req
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
            .collect();
        let target = format!(
            "{to}{}{}",
            req.path,
            if q.is_empty() {
                String::new()
            } else {
                format!("?{}", q.join("&"))
            }
        );
        Resp {
            status: 302,
            headers: vec![("Location".into(), target)],
            body: vec![],
        }
    };
    // The paths that are about the whole forge, not a repository, are answered by the front itself.
    if (req.path == "/api/v1/version" || req.path == "/api/v1/user/repos") && req.method == "GET" {
        return Resp::json(401, json!({"message": "token is required"}));
    }
    if req.path.starts_with("/api/") {
        return redirect();
    }
    not_found("page not found")
}
