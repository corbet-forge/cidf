//! `FakeForgejo`: a Forgejo in memory, for the tests of this crate and of programs built on it (feature `testing`).
//! It is an [`Http`]: hand it to [`crate::connect`], [`crate::administer`] or [`crate::drive`] in place of the client.
//!
//! It answers what the administering reads ask (organizations, the repository search, one repository, the contents of a
//! path, a commit) and the few writes a declared state makes (create a repository in an organization, edit a
//! repository, edit an organization), and it records EVERY request: [`FakeForgejo::requests`] holds them all in order,
//! [`FakeForgejo::writes`] only those that are not a GET, each as method, path (below `/api/v1`, with its query) and JSON
//! body. A request it has no route for is answered with a transport error naming it, so a test never passes by accident.
//! For a program run as a separate process, [`server`] serves the same shapes over a real socket.

use crate::http::{Http, Method, Request, Response};
pub mod server;
use crate::url::decode;
use crate::{Error, Result, TransportKind};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

/// One request the fake saw.
#[derive(Clone, PartialEq)]
pub struct Logged {
    pub method: Method,
    /// Below `/api/v1`, with the query.
    pub path: String,
    /// The JSON body of the request, when it had one.
    pub body: Option<Value>,
}

impl std::fmt::Debug for Logged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A secret write (`{"data": …}`) is recorded, as the tests need, but its value is never printed.
        let body = self.body.as_ref().map(|body| {
            let mut shown = body.clone();
            if let Some(data) = shown.get_mut("data") {
                *data = json!("<hidden>");
            }
            shown
        });
        f.debug_struct("Logged")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("body", &body)
            .finish()
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) orgs: Vec<Value>,
    pub(crate) repos: Vec<Value>,
    /// (repository, path) of a file at the repository's default branch.
    pub(crate) files: BTreeSet<(String, String)>,
    /// (repository, path) to the text of a file whose content is read.
    pub(crate) texts: BTreeMap<(String, String), String>,
    /// (repository, rule as the forge writes it).
    pub(crate) protections: Vec<(String, Value)>,
    /// (repository, hook as the forge writes it).
    pub(crate) hooks: Vec<(String, Value)>,
    /// (repository, deploy key as the forge writes it).
    pub(crate) keys: Vec<(String, Value)>,
    /// (repository, commit id).
    pub(crate) commits: BTreeSet<(String, String)>,
    /// Old repository name to the `Location` a 301 answers with.
    pub(crate) moved: BTreeMap<String, String>,
    /// Path prefix to the status every request below it fails with.
    pub(crate) failing: Vec<(String, u16)>,
    /// Path prefix below which a write is answered as done and not applied (a forge that does not converge).
    pub(crate) ignoring: Vec<String>,
    pub(crate) log: Vec<Logged>,
    pub(crate) next_id: u64,
    /// (repository, run as the forge writes it).
    pub(crate) runs: Vec<(String, Value)>,
    /// (repository, job as the forge writes it).
    pub(crate) jobs: Vec<(String, Value)>,
    /// (repository, job id) to the job's log.
    pub(crate) logs: BTreeMap<(String, u64), String>,
    /// The system hooks of the forge, as stored (with their `_system` flag).
    pub(crate) system_hooks: Vec<Value>,
    /// The OAuth2 applications of the token's user, as stored.
    pub(crate) oauth2_applications: Vec<Value>,
    /// Event types a hook write silently drops (the forge bug the read-back catches).
    pub(crate) drop_event_types: Vec<String>,
    /// Teams by forge id: the team as the forge writes it, with `_org`, `_repos` and `_members` beside it.
    pub(crate) teams: BTreeMap<u64, Value>,
    /// Organization to secret name to value (returned only as names).
    pub(crate) org_secrets: BTreeMap<String, BTreeMap<String, String>>,
    /// Repository to branch name to (head commit id, its committer date as given).
    pub(crate) branches: BTreeMap<String, BTreeMap<String, (String, String)>>,
    /// Repository to branch name to path to the bytes at that branch (snapshotted from `files`/`texts` on first use).
    pub(crate) branch_files: BTreeMap<String, BTreeMap<String, BTreeMap<String, Vec<u8>>>>,
    /// Repository to branch name to path to the mode at that branch (default `100644`).
    pub(crate) branch_modes: BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>>,
    /// Repository to commit id to the commits that touched a path on it, newest first, as the forge writes them.
    pub(crate) histories: BTreeMap<String, Vec<Value>>,
}

/// The tree id the fake gives a snapshot at `dir` (`""` is the root, whose id is its head commit id): the first
/// 20 bytes of the SHA-256 of its `blob` marker, the directory and the sorted entries below it, as hex. A
/// directory's tree id names its listing, so a non-recursive `git/trees/{sha}` for it can be answered.
fn tree_sha(dir: &str, entries: &[(String, std::borrow::Cow<'_, [u8]>, &str)]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"tree");
    hash.update([0]);
    hash.update(dir.as_bytes());
    hash.update([0]);
    for (path, bytes, mode) in entries {
        hash.update(path.as_bytes());
        hash.update([0]);
        hash.update(bytes.as_ref());
        hash.update([0]);
        hash.update(mode.as_bytes());
        hash.update([0]);
    }
    hash.finalize()[..20]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The blob id the fake gives `bytes` (the first 20 bytes of their SHA-256, as hex).
fn blob_sha(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"blob");
    hash.update([0]);
    hash.update(bytes);
    hash.finalize()[..20]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A Forgejo in memory. Methods take `&self`: share it between the test and the client with an `Arc`.
pub struct FakeForgejo {
    state: Mutex<State>,
}

impl Default for FakeForgejo {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn answer(
    request: &Request,
    status: u16,
    headers: Vec<(String, String)>,
    body: Value,
) -> Response {
    Response {
        status,
        headers,
        body: body.to_string().into_bytes(),
        url: request.url.clone(),
    }
}

fn query_of(query: &str) -> BTreeMap<String, String> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

pub(crate) fn full_name(repo: &Value) -> &str {
    repo["full_name"].as_str().unwrap_or_default()
}

impl FakeForgejo {
    /// The address of the fake as a forge: `Forge::new(Kind::Forgejo, FakeForgejo::BASE)`.
    pub const BASE: &'static str = "https://forge.example";

    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                next_id: 100,
                ..State::default()
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// An organization.
    pub fn org(&self, name: &str, id: u64, visibility: &str) -> &Self {
        self.org_json(json!({"id": id, "name": name, "username": name, "visibility": visibility, "description": ""}))
    }

    /// An organization, as the forge writes it.
    pub fn org_json(&self, org: Value) -> &Self {
        self.state().orgs.push(org);
        self
    }

    /// A repository, as the forge writes it (it needs `full_name`; what it does not state, the fake does not state:
    /// the contents of a repository without a `default_branch` are read at `main`).
    pub fn repo(&self, repo: Value) -> &Self {
        self.state().repos.push(repo);
        self
    }

    /// A file at the default branch of `repo`.
    pub fn file(&self, repo: &str, path: &str) -> &Self {
        self.state()
            .files
            .insert((repo.to_owned(), path.trim_matches('/').to_owned()));
        self
    }

    /// A file at the default branch of `repo` with its text: reading it gives the content, base64 encoded as the forge
    /// does.
    pub fn file_text(&self, repo: &str, path: &str, text: &str) -> &Self {
        self.file(repo, path);
        self.state().texts.insert(
            (repo.to_owned(), path.trim_matches('/').to_owned()),
            text.to_owned(),
        );
        self
    }

    /// A branch of `repo` at `head`, whose committer date is `date` as the forge gives it; the files at the branch
    /// start as the repository's default-branch files.
    pub fn branch(&self, repo: &str, name: &str, head: &str, date: &str) -> &Self {
        self.state()
            .branches
            .entry(repo.to_owned())
            .or_default()
            .insert(name.to_owned(), (head.to_owned(), date.to_owned()));
        self
    }

    /// A file of `repo` at `branch` with its bytes (a `texts` file at the default branch, held at the branch too).
    pub fn branch_file(&self, repo: &str, branch: &str, path: &str, bytes: &[u8]) -> &Self {
        self.state()
            .branch_files
            .entry(repo.to_owned())
            .or_default()
            .entry(branch.to_owned())
            .or_default()
            .insert(path.trim_matches('/').to_owned(), bytes.to_vec());
        self
    }

    /// One commit of `repo`'s history, as the forge writes it (it needs `sha`): the newest first, unless its
    /// `files` field states the paths it touched, in which case a history read for a path holds only its commits.
    pub fn version(&self, repo: &str, commit: Value) -> &Self {
        self.state()
            .histories
            .entry(repo.to_owned())
            .or_default()
            .push(commit);
        self
    }

    /// The history of `repo` as the fake holds it now, in the order it was given (newest first).
    pub fn stored_versions(&self, repo: &str) -> Vec<Value> {
        self.state()
            .histories
            .get(repo)
            .cloned()
            .unwrap_or_default()
    }

    /// The mode of `path` in `repo` at `branch`, as the fake holds it now.
    pub fn branch_mode(&self, repo: &str, branch: &str, path: &str, mode: &str) -> &Self {
        self.state()
            .branch_modes
            .entry(repo.to_owned())
            .or_default()
            .entry(branch.to_owned())
            .or_default()
            .insert(path.trim_matches('/').to_owned(), mode.to_owned());
        self
    }

    /// The blob id the fake gives the bytes of `path` in `repo` at `branch` now (as a `contents` read gives it).
    pub fn stored_blob_sha(&self, repo: &str, branch: &str, path: &str) -> Option<String> {
        self.stored_branch_file(repo, branch, path)
            .map(|bytes| blob_sha(&bytes))
    }

    /// Replace the bytes of `path` in `repo` at `branch` now, as another writer would between a read and a save.
    pub fn edit_branch_file(&self, repo: &str, branch: &str, path: &str, bytes: &[u8]) -> &Self {
        self.state()
            .branch_files
            .entry(repo.to_owned())
            .or_default()
            .entry(branch.to_owned())
            .or_default()
            .insert(path.trim_matches('/').to_owned(), bytes.to_vec());
        self
    }

    /// The bytes of `path` in `repo` at `branch`, as the fake holds them now.
    pub fn stored_branch_file(&self, repo: &str, branch: &str, path: &str) -> Option<Vec<u8>> {
        let mut state = self.state();
        state.branch_snapshot(repo, branch);
        state
            .branch_files
            .get(repo)
            .and_then(|branches| branches.get(branch))
            .and_then(|files| files.get(path))
            .cloned()
    }

    /// A branch protection rule of `repo`, as the forge writes it (it needs `rule_name`).
    pub fn protection(&self, repo: &str, rule: Value) -> &Self {
        self.state().protections.push((repo.to_owned(), rule));
        self
    }

    /// A hook of `repo`, as the forge writes it (it needs `id` and `config.url`).
    pub fn hook(&self, repo: &str, hook: Value) -> &Self {
        self.state().hooks.push((repo.to_owned(), hook));
        self
    }

    /// The hooks of `repo` as the fake holds them now.
    pub fn stored_hooks(&self, repo: &str) -> Vec<Value> {
        self.state()
            .hooks
            .iter()
            .filter(|(r, _)| *r == repo)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// A deploy key of `repo`, as the forge writes it (it needs `id`, `title`, `key` and `read_only`).
    pub fn deploy_key(&self, repo: &str, key: Value) -> &Self {
        self.state().keys.push((repo.to_owned(), key));
        self
    }

    /// The deploy keys of `repo` as the fake holds them now.
    pub fn stored_deploy_keys(&self, repo: &str) -> Vec<Value> {
        self.state()
            .keys
            .iter()
            .filter(|(r, _)| *r == repo)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// The rules of `repo` as the fake holds them now.
    pub fn stored_protections(&self, repo: &str) -> Vec<Value> {
        self.state()
            .protections
            .iter()
            .filter(|(r, _)| r == repo)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// A commit of `repo`.
    pub fn commit(&self, repo: &str, oid: &str) -> &Self {
        self.state()
            .commits
            .insert((repo.to_owned(), oid.to_owned()));
        self
    }

    /// A workflow run of `repo`, as the forge writes it (it needs `id`, `workflow_id`, `status` and `commit_sha`; what it
    /// does not state, the fake does not state).
    pub fn run(&self, repo: &str, run: Value) -> &Self {
        self.state().runs.push((repo.to_owned(), run));
        self
    }

    /// A job of a run of `repo`, as the forge writes it.
    pub fn job(&self, repo: &str, job: Value) -> &Self {
        self.state().jobs.push((repo.to_owned(), job));
        self
    }

    /// The log of a job of `repo`.
    pub fn job_log(&self, repo: &str, job: u64, text: &str) -> &Self {
        self.state()
            .logs
            .insert((repo.to_owned(), job), text.to_owned());
        self
    }

    /// The status of a run as the fake holds it now.
    pub fn run_status(&self, repo: &str, id: u64) -> Option<String> {
        self.state()
            .runs
            .iter()
            .find(|(r, v)| r == repo && v["id"] == id)
            .and_then(|(_, v)| v["status"].as_str().map(str::to_owned))
    }

    /// `repo` was renamed: asking for it answers a redirect to `location`.
    pub fn moved(&self, repo: &str, location: &str) -> &Self {
        self.state()
            .moved
            .insert(repo.to_owned(), location.to_owned());
        self
    }

    /// Every request below `path_prefix` (below `/api/v1`) fails with `status`.
    pub fn failing(&self, path_prefix: &str, status: u16) -> &Self {
        self.state().failing.push((path_prefix.to_owned(), status));
        self
    }

    /// A write below `path_prefix` (below `/api/v1`) is answered as done and not applied: a forge that does not converge.
    pub fn ignoring(&self, path_prefix: &str) -> &Self {
        self.state().ignoring.push(path_prefix.to_owned());
        self
    }

    /// Every request seen, in order.
    pub fn requests(&self) -> Vec<Logged> {
        self.state().log.clone()
    }

    /// The requests that are not a GET, in order.
    pub fn writes(&self) -> Vec<Logged> {
        self.state()
            .log
            .iter()
            .filter(|r| r.method != Method::Get)
            .cloned()
            .collect()
    }

    /// The paths of the GET requests seen, in order.
    pub fn reads(&self) -> Vec<String> {
        self.state()
            .log
            .iter()
            .filter(|r| r.method == Method::Get)
            .map(|r| r.path.clone())
            .collect()
    }

    /// A system hook, as the forge writes it.
    pub fn system_hook(&self, hook: Value) -> &Self {
        self.state().system_hooks.push(hook);
        self
    }

    /// An OAuth2 application, as the forge writes it.
    pub fn oauth2_application(&self, app: Value) -> &Self {
        self.state().oauth2_applications.push(app);
        self
    }

    /// The stored system hooks (every one, system or default) as the fake holds them now.
    pub fn stored_system_hooks(&self) -> Vec<Value> {
        self.state().system_hooks.clone()
    }

    /// The stored OAuth2 applications as the fake holds them now.
    pub fn stored_oauth2_applications(&self) -> Vec<Value> {
        self.state().oauth2_applications.clone()
    }

    /// A forge that silently drops these event types from a system hook (the bug the read-back catches).
    pub fn dropping_events(&self, events: &[&str]) -> &Self {
        self.state()
            .drop_event_types
            .extend(events.iter().map(|e| e.to_string()));
        self
    }

    /// Forget the recorded requests (a test that has set the forge up with it).
    pub fn clear_log(&self) {
        self.state().log.clear();
    }

    /// A team of `org`, as the forge writes it (its repositories and members are read separately).
    pub fn team(&self, org: &str, name: &str) -> &Self {
        let mut state = self.state();
        state.next_id += 1;
        let id = state.next_id;
        state.teams.insert(
            id,
            json!({"id": id, "name": name, "description": "", "permission": "", "includes_all_repositories": false, "units_map": {}, "_org": org, "_repos": [], "_members": []}),
        );
        self
    }

    /// A team as the forge writes it, with `_org` is its organization, `_repos` its repository names and
    /// `_members` its member logins (all stripped from the view).
    pub fn team_json(&self, team: Value) -> &Self {
        let id = team["id"].as_u64().unwrap_or(0);
        self.state().teams.insert(id, team);
        self
    }

    /// The team `name` of `org` as the fake holds it now (with `_repos` and `_members`).
    pub fn stored_team(&self, org: &str, name: &str) -> Option<Value> {
        self.state()
            .teams
            .values()
            .find(|t| t.get("_org").and_then(Value::as_str) == Some(org) && t["name"] == name)
            .cloned()
    }

    /// An organization Actions secret of `org` (names only are ever listed).
    pub fn org_secret(&self, org: &str, name: &str, value: &str) -> &Self {
        self.state()
            .org_secrets
            .entry(org.to_owned())
            .or_default()
            .insert(name.to_owned(), value.to_owned());
        self
    }

    /// The value of the organization Actions secret `name` of `org`, as the fake holds it now.
    pub fn stored_org_secret(&self, org: &str, name: &str) -> Option<String> {
        self.state()
            .org_secrets
            .get(org)
            .and_then(|secrets| secrets.get(name))
            .cloned()
    }

    /// The repository `name` as the fake holds it now.
    pub fn stored_repo(&self, name: &str) -> Option<Value> {
        self.state()
            .repos
            .iter()
            .find(|r| full_name(r) == name)
            .cloned()
    }
}

/// The page of a listing the query asks for, and the `Link` header of a next page.
pub(crate) fn paged(
    items: Vec<Value>,
    query: &BTreeMap<String, String>,
    request: &Request,
) -> (Vec<Value>, Vec<(String, String)>) {
    let number = |key: &str, default: usize| {
        query
            .get(key)
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(default)
    };
    let (page, limit) = (number("page", 1), number("limit", 50));
    let total = items.len();
    let shown: Vec<Value> = items
        .into_iter()
        .skip((page - 1) * limit)
        .take(limit)
        .collect();
    let mut headers = Vec::new();
    if page * limit < total {
        let base = request.url.split('?').next().unwrap_or_default();
        headers.push((
            "link".to_owned(),
            format!("<{base}?page={}&limit={limit}>; rel=\"next\"", page + 1),
        ));
    }
    (shown, headers)
}

fn entry(path: &str, kind: &str) -> Value {
    json!({"name": path.rsplit('/').next().unwrap_or_default(), "path": path, "type": kind})
}

/// The head commit id the fake holds for `branch` of `full`, when it holds the branch.
fn branch_head(
    branches: &BTreeMap<String, BTreeMap<String, (String, String)>>,
    full: &str,
    branch: &str,
) -> String {
    branches
        .get(full)
        .and_then(|held| held.get(branch))
        .map(|(head, _)| head.clone())
        .unwrap_or_default()
}

/// The entries of the snapshot below `dir`, for the tree id of `dir`: every file below it, at its path relative
/// to `dir`'s parent (so a nested edit changes the ids of the directories above it).
fn directory_entries<'a>(
    snapshot: &'a BTreeMap<String, Vec<u8>>,
    modes: &'a BTreeMap<String, String>,
    dir: &str,
) -> Vec<(String, std::borrow::Cow<'a, [u8]>, &'a str)> {
    let below = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    snapshot
        .iter()
        .filter_map(|(path, bytes)| {
            path.strip_prefix(&below).map(|_| {
                (
                    path.clone(),
                    std::borrow::Cow::Borrowed(bytes.as_slice()),
                    modes.get(path).map(String::as_str).unwrap_or("100644"),
                )
            })
        })
        .collect()
}

impl State {
    /// The directories the snapshot holds files below (every ancestor directory of every file, root first).
    fn directory_names(&self, snapshot: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
        let mut dirs = BTreeSet::new();
        for path in snapshot.keys() {
            let mut dir = String::new();
            let mut parts = path.split('/').peekable();
            while parts.peek().is_some() {
                let part = parts.next().unwrap();
                if parts.peek().is_none() {
                    break;
                }
                if !dir.is_empty() {
                    dir.push('/');
                }
                dir.push_str(part);
                dirs.insert(dir.clone());
            }
        }
        dirs.into_iter().collect()
    }

    /// The files of `repo` at `branch`, snapshotting the default-branch files the first time the branch is touched.
    fn branch_snapshot(&mut self, repo: &str, branch: &str) -> &mut BTreeMap<String, Vec<u8>> {
        let default = self
            .repos
            .iter()
            .find(|r| full_name(r) == repo)
            .and_then(|r| r["default_branch"].as_str())
            .unwrap_or("main")
            .to_owned();
        let files = self
            .branch_files
            .entry(repo.to_owned())
            .or_default()
            .entry(branch.to_owned())
            .or_default();
        if files.is_empty() && branch != default {
            let from_texts: Vec<(String, Vec<u8>)> = self
                .texts
                .iter()
                .filter(|((r, _), _)| r == repo)
                .map(|((_, p), t)| (p.clone(), t.clone().into_bytes()))
                .collect();
            for (path, bytes) in from_texts {
                files.insert(path, bytes);
            }
            let declared: Vec<String> = self
                .files
                .iter()
                .filter(|(r, _)| r == repo)
                .map(|(_, p)| p.clone())
                .collect();
            for path in declared {
                files.entry(path).or_default();
            }
        }
        files
    }

    fn route(
        &mut self,
        request: &Request,
        path: &str,
        query: &BTreeMap<String, String>,
    ) -> Option<Response> {
        let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
        let said = |status: u16, body: Value| Some(answer(request, status, vec![], body));
        let none = |status: u16| {
            Some(answer(
                request,
                status,
                vec![],
                json!({"message": "not found", "url": "https://forge.example/api/swagger"}),
            ))
        };
        if let Some(done) = self.route_objects(request, path, &segments) {
            return Some(done);
        }
        if let Some(done) = self.route_repos(request, path, &segments) {
            return Some(done);
        }
        if let Some(done) = self.route_actions(request, &segments, query) {
            return Some(done);
        }
        if let Some(done) = self.route_global(request, path, query) {
            return Some(done);
        }

        if let Some(done) = self.route_org(request, path, &segments, query) {
            return Some(done);
        }
        match (request.method, segments.as_slice()) {
            (Method::Get, ["orgs"]) => {
                let (items, headers) = paged(self.orgs.clone(), query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Get, ["repos", "search"]) => {
                let (items, headers) = paged(self.repos.clone(), query, request);
                Some(answer(
                    request,
                    200,
                    headers,
                    json!({"ok": true, "data": items}),
                ))
            }
            (Method::Get, ["repos", owner, name]) => {
                let full = format!("{owner}/{name}");
                if let Some(location) = self.moved.get(&full) {
                    return Some(answer(
                        request,
                        301,
                        vec![("location".to_owned(), location.clone())],
                        json!({}),
                    ));
                }
                match self.repos.iter().find(|r| full_name(r) == full) {
                    Some(repo) => said(200, repo.clone()),
                    None => none(404),
                }
            }
            (Method::Get, ["repos", owner, name, "branches"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none(404);
                }
                // A repository the test never gave branches is read at its default branch, as `contents` reads it.
                if !self.branches.contains_key(&full) {
                    let default = self
                        .repos
                        .iter()
                        .find(|r| full_name(r) == full)
                        .and_then(|r| r["default_branch"].as_str())
                        .unwrap_or("main")
                        .to_owned();
                    self.branches.entry(full.clone()).or_default().insert(
                        default,
                        ("head".to_owned(), "2026-01-01T00:00:00Z".to_owned()),
                    );
                }
                let items: Vec<Value> = self
                    .branches
                    .get(&full)
                    .map(|branches| {
                        branches
                            .iter()
                            .map(|(name, (head, date))| {
                                json!({"name": name, "commit": {"id": head, "timestamp": date}})
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let (items, headers) = paged(items, query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Get, ["repos", owner, name, "branches", rest @ ..]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none(404);
                }
                // The default branch answers even when the test never named it, as `contents` reads it.
                if !self.branches.contains_key(&full) {
                    let default = self
                        .repos
                        .iter()
                        .find(|r| full_name(r) == full)
                        .and_then(|r| r["default_branch"].as_str())
                        .unwrap_or("main")
                        .to_owned();
                    self.branches.entry(full.clone()).or_default().insert(
                        default,
                        ("head".to_owned(), "2026-01-01T00:00:00Z".to_owned()),
                    );
                }
                let wanted = decode(&rest.join("/"));
                match self
                    .branches
                    .get(&full)
                    .and_then(|branches| branches.get(&wanted))
                {
                    Some((head, date)) => said(
                        200,
                        json!({"name": wanted, "commit": {"id": head, "timestamp": date}}),
                    ),
                    None => none(404),
                }
            }
            // One file created, as the forge does also in a repository without a commit.
            (Method::Post, ["repos", owner, name, "contents", rest @ ..]) if !rest.is_empty() => {
                let full = format!("{owner}/{name}");
                let body: Option<Value> = request
                    .body
                    .as_deref()
                    .and_then(|b| serde_json::from_slice(b).ok());
                let content = body
                    .as_ref()
                    .and_then(|b| crate::base64::decode(b["content"].as_str().unwrap_or_default()));
                let (Some(body), Some(content)) = (body, content) else {
                    return said(422, json!({"message": "not a file"}));
                };
                let branch = body["branch"].as_str().unwrap_or("main").to_owned();
                self.branch_files
                    .entry(full)
                    .or_default()
                    .entry(branch)
                    .or_default()
                    .insert(rest.join("/"), content);
                said(201, json!({"commit": {"sha": blob_sha(b"first")}}))
            }
            (Method::Post, ["repos", owner, name, "contents"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none(404);
                }
                let Some(body) = request
                    .body
                    .as_deref()
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                else {
                    return said(422, json!({"message": "the commit is not JSON"}));
                };
                let branch = body["branch"].as_str().unwrap_or("main").to_owned();
                let new_branch = body["new_branch"].as_str().map(str::to_owned);
                let target = new_branch.clone().unwrap_or_else(|| branch.clone());
                // The files a write is to, read (and held) as the branch they are read from.
                let current = {
                    let files = self.branch_snapshot(&full, &branch);
                    files.clone()
                };
                let mut changes: Vec<(String, Vec<u8>)> = Vec::new();
                let mut deletes: Vec<String> = Vec::new();
                for file in body["files"].as_array().into_iter().flatten() {
                    let path = file["path"].as_str().unwrap_or_default().to_owned();
                    let text = |key: &str| {
                        file.get(key)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned()
                    };
                    match file["operation"].as_str() {
                        Some("create") => {
                            let Some(bytes) =
                                crate::base64::decode(&text("content")).filter(|_| true)
                            else {
                                return said(
                                    422,
                                    json!({"message": format!("content is not base64 [path: {path}]")}),
                                );
                            };
                            changes.push((path, bytes));
                        }
                        Some("update") => {
                            let Some(old) = current.get(&path) else {
                                return said(
                                    404,
                                    json!({"message": format!("file does not exist [path: {path}]")}),
                                );
                            };
                            if text("sha") != blob_sha(old) {
                                return said(
                                    409,
                                    json!({"message": format!("sha does not match [path: {path}]")}),
                                );
                            }
                            let Some(bytes) = crate::base64::decode(&text("content")) else {
                                return said(
                                    422,
                                    json!({"message": format!("content is not base64 [path: {path}]")}),
                                );
                            };
                            changes.push((path, bytes));
                        }
                        Some("delete") => {
                            let Some(old) = current.get(&path) else {
                                return said(
                                    404,
                                    json!({"message": format!("file does not exist [path: {path}]")}),
                                );
                            };
                            if text("sha") != blob_sha(old) {
                                return said(
                                    409,
                                    json!({"message": format!("sha does not match [path: {path}]")}),
                                );
                            }
                            deletes.push(path);
                        }
                        _ => {
                            return said(422, json!({"message": "unknown operation"}));
                        }
                    }
                }
                self.next_id += 1;
                let commit = format!("commit-{}", self.next_id);
                // The branch the write lands on is created from the branch it was read from.
                if new_branch.is_some() {
                    let from = self.branch_snapshot(&full, &branch).clone();
                    self.branch_files
                        .entry(full.clone())
                        .or_default()
                        .insert(target.clone(), from);
                }
                {
                    let files = self.branch_snapshot(&full, &target);
                    for (path, bytes) in changes {
                        files.insert(path, bytes);
                    }
                    for path in deletes {
                        files.remove(&path);
                    }
                }
                self.branches
                    .entry(full)
                    .or_default()
                    .insert(target, (commit.clone(), "2026-01-01T00:00:00Z".to_owned()));
                said(201, json!({"commit": {"sha": commit}, "files": []}))
            }
            (Method::Get, ["repos", owner, name, "contents", rest @ ..]) => {
                let full = format!("{owner}/{name}");
                let Some(repo) = self.repos.iter().find(|r| full_name(r) == full) else {
                    return none(404);
                };
                let default_branch = repo["default_branch"].as_str().unwrap_or("main");
                let requested = query
                    .get("ref")
                    .map(String::as_str)
                    .unwrap_or(default_branch);
                // A branch the fake holds answers its own files; any other name reads the default branch, as before.
                let held_branch = self
                    .branches
                    .get(&full)
                    .is_some_and(|branches| branches.contains_key(requested));
                let branch = if held_branch {
                    requested.to_owned()
                } else {
                    default_branch.to_owned()
                };
                if held_branch {
                    let wanted_owned = rest.join("/");
                    let wanted = decode(&wanted_owned);
                    let snapshot = self.branch_snapshot(&full, &branch).clone();
                    if let Some(bytes) = snapshot.get(&wanted) {
                        return said(
                            200,
                            json!({"type": "file", "name": wanted.rsplit('/').next().unwrap_or_default(), "path": wanted, "sha": blob_sha(bytes), "content": crate::base64::encode(bytes), "encoding": "base64"}),
                        );
                    }
                    let below = if wanted.is_empty() {
                        String::new()
                    } else {
                        format!("{wanted}/")
                    };
                    let mut children: BTreeMap<String, &str> = BTreeMap::new();
                    for f in snapshot.keys().filter_map(|f| f.strip_prefix(&below)) {
                        match f.split_once('/') {
                            Some((dir, _)) => {
                                children.insert(format!("{below}{dir}"), "dir");
                            }
                            None => {
                                children.insert(format!("{below}{f}"), "file");
                            }
                        }
                    }
                    if children.is_empty() && !wanted.is_empty() {
                        return none(404);
                    }
                    return said(
                        200,
                        Value::Array(children.iter().map(|(p, k)| entry(p, k)).collect()),
                    );
                }
                if query.get("ref").map(String::as_str) != Some(default_branch) {
                    return none(404);
                }
                let wanted = rest.join("/");
                let held: Vec<&String> = self
                    .files
                    .iter()
                    .filter(|(r, _)| *r == full)
                    .map(|(_, f)| f)
                    .collect();
                if held.iter().any(|f| **f == wanted) {
                    let mut found = entry(&wanted, "file");
                    found["sha"] = json!(blob_sha(
                        self.texts
                            .get(&(full.clone(), wanted.clone()))
                            .map(|t| t.as_bytes())
                            .unwrap_or_default()
                    ));
                    if let Some(text) = self.texts.get(&(full.clone(), wanted.clone())) {
                        found["content"] = json!(crate::base64::encode(text.as_bytes()));
                        found["encoding"] = json!("base64");
                    }
                    return said(200, found);
                }
                let below = if wanted.is_empty() {
                    String::new()
                } else {
                    format!("{wanted}/")
                };
                let mut children: BTreeMap<String, &str> = BTreeMap::new();
                for f in held.iter().filter_map(|f| f.strip_prefix(&below)) {
                    match f.split_once('/') {
                        Some((dir, _)) => children.insert(format!("{below}{dir}"), "dir"),
                        None => children.insert(format!("{below}{f}"), "file"),
                    };
                }
                if children.is_empty() && !wanted.is_empty() {
                    return none(404);
                }
                said(
                    200,
                    Value::Array(children.iter().map(|(p, k)| entry(p, k)).collect()),
                )
            }
            (Method::Get, ["repos", owner, name, "topics"]) => {
                let full = format!("{owner}/{name}");
                match self.repos.iter().find(|r| full_name(r) == full) {
                    Some(repo) => said(
                        200,
                        json!({"topics": repo.get("topics").filter(|t| t.is_array()).cloned().unwrap_or(json!([]))}),
                    ),
                    None => none(404),
                }
            }
            (Method::Get, ["repos", owner, name, "branch_protections"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none(404);
                }
                said(
                    200,
                    Value::Array(
                        self.protections
                            .iter()
                            .filter(|(r, _)| *r == full)
                            .map(|(_, v)| v.clone())
                            .collect(),
                    ),
                )
            }
            (Method::Get, ["repos", owner, name, "git", "trees", commit]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none(404);
                }
                // The files of the branch whose head is `commit`, read at that branch (`contents` spells it out as
                // a snapshot per path); a commit the fake holds no branch for holds the default branch's files.
                let branch = self
                    .branches
                    .get(&full)
                    .and_then(|branches| {
                        branches
                            .iter()
                            .find(|(_, (head, _))| head.as_str() == *commit)
                            .map(|(name, _)| name.clone())
                    })
                    .unwrap_or_else(|| {
                        self.repos
                            .iter()
                            .find(|r| full_name(r) == full)
                            .and_then(|r| r["default_branch"].as_str())
                            .unwrap_or("main")
                            .to_owned()
                    });
                let snapshot = self.branch_snapshot(&full, &branch).clone();
                let modes = self
                    .branch_modes
                    .get(&full)
                    .and_then(|branches| branches.get(&branch))
                    .cloned()
                    .unwrap_or_default();
                let recursive = query
                    .get("recursive")
                    .is_some_and(|v| v == "true" || v == "1");
                // A non-recursive read answers the immediate entries of the tree `commit` names: the head
                // commit itself (the root) or a directory's tree sha, as a parent listing gave it. Each entry
                // is named by its own name (a blob), or by its name with the directory's tree sha (a folder).
                let dir = if *commit == branch_head(&self.branches, &full, &branch) {
                    Some(String::new())
                } else {
                    let mut found = None;
                    for dir in self.directory_names(&snapshot) {
                        let entries = directory_entries(&snapshot, &modes, &dir);
                        if tree_sha(&dir, &entries) == *commit {
                            found = Some(dir);
                            break;
                        }
                    }
                    found
                };
                let files: Vec<Value> = match (recursive, &dir) {
                    (true, _) => snapshot
                        .iter()
                        .map(|(path, bytes)| {
                            json!({"path": path, "mode": modes.get(path).map(String::as_str).unwrap_or("100644"), "type": "blob", "size": bytes.len(), "sha": blob_sha(bytes)})
                        })
                        .collect(),
                    (false, Some(dir)) => {
                        let below = if dir.is_empty() {
                            String::new()
                        } else {
                            format!("{dir}/")
                        };
                        snapshot
                            .iter()
                            .filter_map(|(path, bytes)| {
                                let rest = path.strip_prefix(&below)?;
                                match rest.split_once('/') {
                                    Some((name, _)) => {
                                        let sub = format!("{below}{name}");
                                        let entries = directory_entries(&snapshot, &modes, &sub);
                                        Some(json!({"path": name, "mode": "040000", "type": "tree", "sha": tree_sha(&sub, &entries)}))
                                    }
                                    None => Some(json!({"path": rest, "mode": modes.get(path).map(String::as_str).unwrap_or("100644"), "type": "blob", "size": bytes.len(), "sha": blob_sha(bytes)})),
                                }
                            })
                            .collect()
                    }
                    (false, None) => return none(404),
                };
                let (page, per_page) = (
                    query
                        .get("page")
                        .and_then(|v| v.parse::<u64>().ok())
                        .filter(|n| *n > 0)
                        .unwrap_or(1),
                    query
                        .get("per_page")
                        .and_then(|v| v.parse::<usize>().ok())
                        .filter(|n| *n > 0)
                        .unwrap_or(1000),
                );
                let total = files.len() as u64;
                let start = ((page - 1) as usize) * per_page;
                let shown: Vec<Value> = files.into_iter().skip(start).take(per_page).collect();
                let truncated = (start + shown.len()) < total as usize;
                said(
                    200,
                    json!({"sha": commit, "tree": shown, "truncated": truncated, "page": page, "total_count": total}),
                )
            }
            (Method::Get, ["repos", owner, name, "commits"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none(404);
                }
                let wanted_path = query.get("path").filter(|path| !path.is_empty());
                let items: Vec<Value> = self
                    .histories
                    .get(&full)
                    .map(|history| {
                        history
                            .iter()
                            .filter(|commit| {
                                wanted_path.is_none_or(|wanted| {
                                    commit.get("files").and_then(Value::as_array).is_none_or(
                                        |files| {
                                            files
                                                .iter()
                                                .filter_map(Value::as_str)
                                                .any(|file| file == wanted)
                                        },
                                    )
                                })
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                let page_no = query
                    .get("page")
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .unwrap_or(1);
                let total = items.len();
                let (items, mut headers) = paged(items, query, request);
                if page_no * 50 < total {
                    headers.retain(|(name, _)| name != "link");
                    headers.push(("x-hasmore".to_owned(), "true".to_owned()));
                } else {
                    headers.retain(|(name, _)| name != "link");
                }
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Get, ["repos", owner, name, "git", "commits", rest @ ..]) => {
                let full = format!("{owner}/{name}");
                let oid = rest.join("/");
                let oid = decode(&oid);
                // A commit given by `version` is read back as the forge writes it; one merely held as existing
                // reads as its id alone.
                if let Some(commit) = self
                    .histories
                    .get(&full)
                    .and_then(|history| history.iter().find(|c| c["sha"] == oid.as_str()))
                {
                    said(200, commit.clone())
                } else if self.commits.contains(&(full.clone(), oid.clone())) {
                    said(200, json!({"sha": oid}))
                } else {
                    let _ = full;
                    none(404)
                }
            }
            _ => None,
        }
    }
}

impl Http for FakeForgejo {
    fn send(&self, request: &Request) -> Result<Response> {
        let prefix = format!("{}/api/v1", Self::BASE);
        let below = request
            .url
            .strip_prefix(&prefix)
            .ok_or_else(|| Error::Transport {
                kind: TransportKind::Other,
                detail: format!("the fake forge has no route for {}", request.url),
            })?;
        let (path, query) = below.split_once('?').unwrap_or((below, ""));
        let mut state = self.state();
        state.log.push(Logged {
            method: request.method,
            path: below.to_owned(),
            body: request
                .body
                .as_deref()
                .and_then(|b| serde_json::from_slice(b).ok()),
        });
        if let Some((_, status)) = state
            .failing
            .iter()
            .find(|(p, _)| path.starts_with(p.as_str()))
        {
            return Ok(answer(
                request,
                *status,
                vec![],
                json!({"message": "failing on purpose"}),
            ));
        }
        let query = query_of(query);
        state
            .route(request, path, &query)
            .ok_or_else(|| Error::Transport {
                kind: TransportKind::Other,
                detail: format!(
                    "the fake forge has no route for {} {}",
                    request.method.as_str(),
                    below
                ),
            })
    }
}
