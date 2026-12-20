//! The driver for Bitbucket Cloud (`https://api.bitbucket.org/2.0`), in [`Face`] steps like the other drivers.
//!
//! What holds here is what holds for Forgejo and GitHub, with Bitbucket's own differences named where they bite.
//! Bitbucket gives no blob id, so an expected blob is checked against the git blob id of the bytes read at the head
//! inside the call ([`blob_id`](crate::model::blob_id)), as an expected absence is. It has no committer field,
//! so a committer that differs from the author is refused. Its multipart commit (`POST /src`) carries no
//! per-file mode, so updating a file whose tree mode is not `100644` is refused with [`Error::FileMode`] before
//! any write, as on Forgejo (deleting such a file is allowed). The commit goes out with `parents` set to the
//! head read inside the call, so a branch that moved refuses: 409/412 is [`Error::Conflict`].
//!
//! Authentication: Bitbucket takes an app password as `user:app-password` over Basic, or a bearer token. A
//! credential holding a `:` is sent as Basic ([`Rest::basic`]); anything else is Bearer. Either way the value
//! rides in the `Authorization` header, a secret header that is never printed.
use crate::api::Token;
use crate::face::Face;
use crate::forge::Forge;
use crate::forgejo::{check_changes, check_ref_name, check_sha};
use crate::http::Method;
use crate::lfs::{self, Pointer};
use crate::model::*;
use crate::rest::{self, repo_path, Rest};
use crate::step::Step;
use crate::url::{encode, encode_path};
use crate::{Error, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const HEADERS: &[(&str, &str)] = &[("Accept", "application/json")];

/// The page size every bounded listing here asks for.
const PAGE_SIZE: u32 = 100;

/// The most pages of a repository listing (`GET /repositories`) read past page 1. More is an error, never a cut list.
const REPO_PAGES: u32 = 20;

/// The most pages of a branch listing read (100 a page). More is an error, never a cut list.
const BRANCH_PAGES: usize = 10;

/// The most pages of one folder listing read during a tree walk (100 entries a page). More is an error,
/// never a cut list.
const TREE_PAGES: usize = 20;

/// The most pages of a path's history read (100 commits a page). More is an error, not a cut list, unless a
/// `limit` was reached first.
const HISTORY_PAGES: usize = 10;

/// The most folder listings one tree walk reads, counting every page of every folder. Bitbucket lists one
/// folder at a time (`/src/{commit}/{path}`), so a walk is one request per folder page; past this bound the
/// walk is an error, never a cut list.
const TREE_READS: usize = 1_000;

pub(crate) struct Bitbucket {
    rest: Rest,
}

impl Bitbucket {
    pub fn new(forge: Forge, token: Option<Token>) -> Self {
        // A credential holding a `:` is `user:app-password` and goes as Basic; anything else is a bearer token.
        // Decided once, here, from the credential itself.
        let basic = token.as_ref().is_some_and(|t| t.expose().contains(':'));
        let mut rest = Rest::new(forge, token, HEADERS);
        if basic {
            rest = rest.basic();
        }
        Self { rest }
    }
}

/// `/repositories/{owner}/{name}` below the API root.
fn repo_base(repo: &RepoId) -> String {
    format!("/repositories/{}", repo_path(repo))
}

/// One page of `values` with its whole-URL `next`, if it has one.
fn get_at(rest: &Rest, at: &str) -> crate::http::Request {
    if at.starts_with("http") {
        rest.to(Method::Get, at, None)
    } else {
        rest.get(at)
    }
}

fn values(answer: crate::http::Response) -> Result<(Vec<Value>, Option<String>)> {
    let value = rest::json(answer, &[200])?;
    let next = rest::page_next(&value);
    Ok((rest::paged_values(&value)?, next))
}

/// Whether a `/src` answer body is a folder listing (a JSON page) rather than a file's bytes.
fn is_listing(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .is_some_and(|v| v.get("values").is_some())
}

impl Face for Bitbucket {
    fn forge(&self) -> &Forge {
        &self.rest.forge
    }

    fn whoami(&self) -> Step<User> {
        Step::send(self.rest.get("/user"), |answer| {
            let value = rest::json(answer, &[200])?;
            let opt = |key: &str| {
                value
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            // Bitbucket's user: `nickname` (the login), `display_name`, `account_id` (not numeric: read as the
            // id when it parses, else 0), `email` when shown.
            let login = opt("nickname")
                .or_else(|| opt("display_name"))
                .ok_or_else(|| Error::Answer("a user without a nickname".into()))?;
            let id = value
                .get("account_id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| value.get("account_id").and_then(Value::as_u64))
                .unwrap_or(0);
            Ok(Step::done(User {
                login,
                id,
                name: opt("display_name"),
                email: opt("email"),
            }))
        })
    }

    fn repositories(&self, page: PageRequest) -> Step<Page<Repository>> {
        let asked = page;
        let path = format!(
            "/repositories?role=member&page={}&pagelen={}",
            asked.page, asked.per_page
        );
        Step::send(self.rest.get(&path), move |answer| {
            let (rows, next) = values(answer)?;
            if next.is_some() && asked.page > REPO_PAGES {
                return Err(Error::Answer(format!(
                    "a repository listing with more than {} pages",
                    REPO_PAGES * asked.per_page
                )));
            }
            let items = rows.iter().map(repository).collect::<Result<Vec<_>>>()?;
            let next = next.map(|_| PageRequest {
                page: asked.page + 1,
                per_page: asked.per_page,
            });
            Ok(Step::done(Page { items, next }))
        })
    }

    fn repository(&self, repo: &RepoId) -> Step<Option<Repository>> {
        Step::send(self.rest.get(&repo_base(repo)), |answer| {
            rest::optional(answer)?
                .map(|v| repository(&v))
                .transpose()
                .map(Step::done)
        })
    }

    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Step<bool> {
        let rest = self.rest.clone();
        let at = format!(
            "{}/src/{}/{}",
            repo_base(repo),
            encode(rev),
            encode_path(path.trim_start_matches('/'))
        );
        Step::send(rest.get(&at), |answer| match answer.status {
            // A file answers its bytes; a directory answers a listing. A directory is not a file.
            200 => Ok(Step::done(!is_listing(&answer.body))),
            404 => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Vec<u8>>> {
        let at = format!(
            "{}/src/{}/{}",
            repo_base(repo),
            encode(rev),
            encode_path(path.trim_start_matches('/'))
        );
        Step::send(self.rest.get(&at), |answer| match answer.status {
            200 if is_listing(&answer.body) => Ok(Step::done(None)),
            200 => Ok(Step::done(Some(answer.body))),
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn commit_files(&self, repo: &RepoId, commit: &NewCommit) -> Step<CommitWrite> {
        if commit.changes.is_empty() {
            return Step::fail(Error::Invalid("a commit without changes".into()));
        }
        if let Err(error) = check_changes(&commit.changes) {
            return Step::fail(error);
        }
        // Bitbucket has no committer field: a committer that is not the author cannot be recorded truthfully,
        // so refuse it before any request.
        if commit.committer.is_some() && commit.committer != commit.author {
            return Step::fail(Error::Invalid(
                "Bitbucket has no committer: the committer must be the author or absent".into(),
            ));
        }
        let rest = self.rest.clone();
        let repo = repo.clone();
        let commit = commit.clone();
        let at = format!(
            "{}/refs/branches/{}",
            repo_base(&repo),
            encode_path(&commit.branch)
        );
        Step::send(rest.clone().get(&at), move |answer| match answer.status {
            200 => {
                let value = answer.json()?;
                let head = rest::text(value.pointer("/target").unwrap_or(&Value::Null), "hash")?;
                Ok(commit_reads(
                    CommitState {
                        rest: rest.clone(),
                        repo: repo.clone(),
                        commit: commit.clone(),
                        head,
                    },
                    0,
                    Vec::new(),
                ))
            }
            404 => match &commit.base_if_absent {
                None => Err(Error::Invalid(format!(
                    "branch {} does not exist and no base was given",
                    commit.branch
                ))),
                Some(base) => {
                    let base = base.clone();
                    let at = format!("{}/refs/branches/{}", repo_base(&repo), encode_path(&base));
                    Ok(Step::send(
                        rest.clone().get(&at),
                        move |answer| match answer.status {
                            200 => {
                                let value = answer.json()?;
                                let head = rest::text(
                                    value.pointer("/target").unwrap_or(&Value::Null),
                                    "hash",
                                )?;
                                Ok(commit_reads(
                                    CommitState {
                                        rest: rest.clone(),
                                        repo: repo.clone(),
                                        commit: commit.clone(),
                                        head,
                                    },
                                    0,
                                    Vec::new(),
                                ))
                            }
                            404 => Err(Error::Invalid(format!(
                                "branch {} does not exist and base {base} does not exist",
                                commit.branch
                            ))),
                            _ => Err(rest::failure(&answer)),
                        },
                    ))
                }
            },
            _ => Err(rest::failure(&answer)),
        })
    }

    fn branches(&self, repo: &RepoId) -> Step<Vec<Branch>> {
        let at = format!("{}/refs/branches?pagelen={PAGE_SIZE}", repo_base(repo));
        branches_from(self.rest.clone(), at, 0, Vec::new())
    }

    fn commit(&self, repo: &RepoId, sha: &str) -> Step<Option<Version>> {
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        let at = format!("{}/commit/{}", repo_base(repo), encode(sha));
        Step::send(self.rest.get(&at), |answer| match answer.status {
            200 => {
                let value = answer.json()?;
                version(&value).map(|v| Step::done(Some(v)))
            }
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn resolve(&self, repo: &RepoId, name: &str) -> Step<Option<Resolved>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let rest = self.rest.clone();
        let repo = repo.clone();
        let name_owned = name.to_owned();
        let at = format!(
            "{}/refs/branches/{}",
            repo_base(&repo),
            encode_path(&name_owned)
        );
        Step::send(self.rest.get(&at), move |answer| match answer.status {
            200 => {
                let value = answer.json()?;
                let commit = rest::text(value.pointer("/target").unwrap_or(&Value::Null), "hash")?;
                Ok(Step::done(Some(Resolved {
                    commit,
                    branch: Some(name_owned),
                })))
            }
            404 => {
                let at = format!("{}/commit/{}", repo_base(&repo), encode(&name_owned));
                Ok(Step::send(rest.get(&at), move |answer| {
                    match answer.status {
                        200 => {
                            let value = answer.json()?;
                            let commit = rest::text(&value, "hash")
                                .or_else(|_| rest::text(&value, "sha"))?;
                            Ok(Step::done(Some(Resolved {
                                commit,
                                branch: None,
                            })))
                        }
                        404 => Ok(Step::done(None)),
                        _ => Err(rest::failure(&answer)),
                    }
                }))
            }
            _ => Err(rest::failure(&answer)),
        })
    }

    fn tree(&self, repo: &RepoId, commit: &str) -> Step<Vec<TreeFile>> {
        if let Err(error) = check_sha(commit) {
            return Step::fail(error);
        }
        tree_folder(
            self.rest.clone(),
            repo.clone(),
            commit.to_owned(),
            String::new(),
            Vec::new(),
            0,
            Vec::new(),
        )
    }

    fn history(
        &self,
        repo: &RepoId,
        rev: &str,
        path: &str,
        limit: Option<usize>,
    ) -> Step<Vec<Version>> {
        if let Some(limit) = limit {
            if limit == 0 {
                return Step::done(Vec::new());
            }
        }
        let mut at = format!(
            "{}/commits/{}?pagelen={PAGE_SIZE}",
            repo_base(repo),
            encode(rev)
        );
        if !path.is_empty() {
            at = format!("{at}&path={}", encode(path));
        }
        history_from(self.rest.clone(), at, limit, 0, Vec::new())
    }

    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Step<Vec<u8>> {
        lfs::download(&self.rest.forge, self.rest.token().cloned(), repo, pointer)
    }

    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
        lfs::upload(&self.rest.forge, self.rest.token().cloned(), repo, bytes)
    }
}

/// A Bitbucket repository page entry, in the shared model. Empty when `size` is 0 or there is no main branch.
fn repository(v: &Value) -> Result<Repository> {
    let full = rest::text(v, "full_name")?;
    let mainbranch = v.get("mainbranch").filter(|m| !m.is_null());
    let default_branch = mainbranch
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let empty = v.get("size").and_then(Value::as_u64) == Some(0) || mainbranch.is_none();
    let web_url = v
        .pointer("/links/html/href")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let clone_url = v
        .get("links")
        .and_then(|l| l.get("clone"))
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|c| c.get("name").and_then(Value::as_str) == Some("https"))
                .and_then(|c| c.get("href"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    Ok(Repository {
        id: RepoId::parse(&full)?,
        private: v
            .get("is_private")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        archived: v
            .get("is_archived")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        empty,
        default_branch,
        description: v
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        web_url,
        clone_url,
        permission: Permission::default(),
    })
}

/// One commit, `Version` shaped: the author date (`date`), the first line of the message, the author.
fn version(v: &Value) -> Result<Version> {
    let commit = v
        .get("hash")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::Answer("a commit without its id".into()))?;
    let message = v.get("message").and_then(Value::as_str).unwrap_or_default();
    let subject = message.lines().next().unwrap_or_default().trim().to_owned();
    let author = v
        .pointer("/author/raw")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let date = v
        .get("date")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(Version {
        commit,
        date,
        subject,
        author,
    })
}

fn history_from(
    rest: Rest,
    at: String,
    limit: Option<usize>,
    pages: usize,
    mut all: Vec<Version>,
) -> Step<Vec<Version>> {
    if limit.is_some_and(|want| all.len() >= want) {
        if let Some(want) = limit {
            all.truncate(want);
        }
        return Step::done(all);
    }
    if pages >= HISTORY_PAGES {
        return Step::fail(Error::Answer(format!(
            "a history with more than {} commits",
            HISTORY_PAGES * PAGE_SIZE as usize
        )));
    }
    Step::send(get_at(&rest, &at), move |answer| {
        let (rows, next) = values(answer)?;
        for row in &rows {
            all.push(version(row)?);
        }
        if limit.is_some_and(|want| all.len() >= want) {
            if let Some(want) = limit {
                all.truncate(want);
            }
            return Ok(Step::done(all));
        }
        match next {
            Some(next) => Ok(history_from(rest, next, limit, pages + 1, all)),
            None => Ok(Step::done(all)),
        }
    })
}

fn branches_from(rest: Rest, at: String, pages: usize, mut all: Vec<Branch>) -> Step<Vec<Branch>> {
    if pages >= BRANCH_PAGES {
        return Step::fail(Error::Answer(format!(
            "a repository with more than {} branches",
            BRANCH_PAGES * PAGE_SIZE as usize
        )));
    }
    Step::send(get_at(&rest, &at), move |answer| {
        let (rows, next) = values(answer)?;
        for row in &rows {
            let name = rest::text(row, "name")?;
            let head = rest::text(row.pointer("/target").unwrap_or(&Value::Null), "hash")?;
            all.push(Branch { name, head });
        }
        match next {
            Some(next) => Ok(branches_from(rest, next, pages + 1, all)),
            None => Ok(Step::done(all)),
        }
    })
}

/// What one change still has to do after its read: its path, the bytes to write (nothing for a delete), and the
/// bytes it already held (nothing when the path was absent).
struct Held {
    path: String,
    wanted: Option<Vec<u8>>,
    held: Option<Vec<u8>>,
}

/// The state of a `commit_files` chain.
struct CommitState {
    rest: Rest,
    repo: RepoId,
    commit: NewCommit,
    head: String,
}

/// Read every path at the head before anything is written, checking each `Expected::Absent` against the read and
/// dropping the changes already true (bytes compared); then refuse an update whose mode the multipart commit
/// cannot keep; then POST the one multipart commit.
fn commit_reads(state: CommitState, at: usize, mut helds: Vec<Held>) -> Step<CommitWrite> {
    if at == state.commit.changes.len() {
        let pending: Vec<Held> = helds
            .iter()
            .filter(|held| match (&held.wanted, &held.held) {
                (Some(want), Some(got)) => want != got,
                (Some(_), None) => true,
                (None, Some(_)) => true,
                (None, None) => false,
            })
            .map(|held| Held {
                path: held.path.clone(),
                wanted: held.wanted.clone(),
                held: held.held.clone(),
            })
            .collect();
        if pending.is_empty() {
            return Step::done(CommitWrite::Unchanged);
        }
        // An update keeps the file's mode in git, but Bitbucket's multipart commit carries no per-file mode: a
        // written path whose tree entry at the head was not `100644` would lose its mode, so refuse it with
        // `Error::FileMode` before any write (as Forgejo does). Only paths that are writes onto an existing
        // file need their mode read; creates and deletes need none.
        let needs_mode: Vec<String> = pending
            .iter()
            .filter(|held| held.wanted.is_some() && held.held.is_some())
            .map(|held| held.path.clone())
            .collect();
        if needs_mode.is_empty() {
            return commit_post(state, pending);
        }
        let rest = state.rest.clone();
        let repo = state.repo.clone();
        let head = state.head.clone();
        return modes_of(rest, repo, head, needs_mode, 0, BTreeMap::new()).and_then(move |modes| {
            for held in &pending {
                if held.wanted.is_some() && held.held.is_some() {
                    if let Some(mode) = modes.get(&held.path) {
                        if mode != "100644" {
                            return Step::fail(Error::FileMode {
                                path: held.path.clone(),
                                mode: mode.clone(),
                            });
                        }
                    }
                }
            }
            commit_post(state, pending)
        });
    }
    let change = &state.commit.changes[at];
    let path = change.path().to_owned();
    let wanted = match change {
        Change::Write { content, .. } => Some(content.clone()),
        Change::Delete { .. } => None,
    };
    let expected = change.expected().clone();
    let at_path = format!(
        "{}/src/{}/{}",
        repo_base(&state.repo),
        encode(&state.head),
        encode_path(&path)
    );
    let rest = state.rest.clone();
    let repo = state.repo.clone();
    let commit = state.commit.clone();
    let head = state.head.clone();
    Step::send(rest.get(&at_path), move |answer| {
        // What the path holds: nothing (404), a file (its bytes), or a directory (a listing: not a file).
        let held = match answer.status {
            404 => None,
            200 if is_listing(&answer.body) => None,
            200 => Some(answer.body.clone()),
            _ => return Err(rest::failure(&answer)),
        };
        // The expectation is checked against this read before the change is judged already true. Bitbucket
        // gives no blob id, so the one compared is the git blob id of the bytes it holds at the head.
        let found = held.as_deref().map(crate::model::blob_id);
        crate::model::check_expected(&path, &expected, found.as_deref())?;
        helds.push(Held {
            path: path.clone(),
            wanted,
            held,
        });
        Ok(commit_reads(
            CommitState {
                rest,
                repo,
                commit,
                head,
            },
            at + 1,
            helds,
        ))
    })
}

/// The mode of each path in `need` at `head`: the listing of the folder holding the path is read (following
/// the whole-URL `next` pages of that folder), and the entry for the path's own name gives its mode through its
/// `attributes`. One lookup at a time; `at` is the index into `need` still to look up.
fn modes_of(
    rest: Rest,
    repo: RepoId,
    head: String,
    need: Vec<String>,
    at: usize,
    found: BTreeMap<String, String>,
) -> Step<BTreeMap<String, String>> {
    if at == need.len() {
        return Step::done(found);
    }
    let path = need[at].clone();
    let dir = parent_of(&path);
    let at_path = if dir.is_empty() {
        format!(
            "{}/src/{}?pagelen={PAGE_SIZE}",
            repo_base(&repo),
            encode(&head)
        )
    } else {
        format!(
            "{}/src/{}/{}?pagelen={PAGE_SIZE}",
            repo_base(&repo),
            encode(&head),
            encode_path(&dir)
        )
    };
    let name = path.rsplit('/').next().unwrap_or_default().to_owned();
    mode_pages(ModePage {
        rest,
        repo,
        head,
        need,
        at,
        name,
        path,
        at_path,
        pages: 0,
        acc: Vec::new(),
        found,
    })
}

struct ModePage {
    rest: Rest,
    repo: RepoId,
    head: String,
    need: Vec<String>,
    at: usize,
    name: String,
    path: String,
    at_path: String,
    pages: usize,
    acc: Vec<Value>,
    found: BTreeMap<String, String>,
}

fn mode_pages(page: ModePage) -> Step<BTreeMap<String, String>> {
    let ModePage {
        rest,
        repo,
        head,
        need,
        at,
        name,
        path,
        at_path,
        pages,
        mut acc,
        mut found,
    } = page;
    if pages >= TREE_READS {
        return Step::fail(Error::Answer(format!(
            "a folder listing needs more than {TREE_READS} pages: the mode of {path} cannot be read, nothing was written"
        )));
    }
    Step::send(get_at(&rest, &at_path), move |answer| {
        let (rows, next) = values(answer)?;
        acc.extend(rows);
        match next {
            Some(next) => Ok(mode_pages(ModePage {
                rest,
                repo,
                head,
                need,
                at,
                name,
                path,
                at_path: next,
                pages: pages + 1,
                acc,
                found,
            })),
            None => {
                if let Some(entry) = acc.iter().find(|e| {
                    matches!(
                        e.get("path").and_then(Value::as_str),
                        Some(p) if p == path.as_str() || p == name.as_str()
                    ) && e.get("type").and_then(Value::as_str) == Some("commit_file")
                }) {
                    if let Some(mode) = mode_of(entry) {
                        found.insert(path.clone(), mode);
                    }
                }
                Ok(modes_of(rest, repo, head, need, at + 1, found))
            }
        }
    })
}

/// The folder holding `path` (`a/b` for `a/b/run.sh`, empty at the root).
fn parent_of(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(dir, _)| dir.to_owned())
        .unwrap_or_default()
}

/// The tree mode a Bitbucket listing entry carries through its `attributes`: `link` is `120000`, `executable`
/// is `100755`, anything else a file is `100644`.
fn mode_of(entry: &Value) -> Option<String> {
    let attrs: Vec<&str> = entry
        .get("attributes")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if attrs.contains(&"link") {
        Some("120000".into())
    } else if attrs.contains(&"executable") {
        Some("100755".into())
    } else {
        Some("100644".into())
    }
}

/// POST the one multipart commit. `parents` is the head read above, so a branch that moved refuses: 409/412 is
/// [`Error::Conflict`]. The new commit is the last segment of the `Location` header of the 201.
fn commit_post(state: CommitState, pending: Vec<Held>) -> Step<CommitWrite> {
    let CommitState {
        rest,
        repo,
        commit,
        head,
    } = state;
    let author_field = commit
        .author
        .as_ref()
        .map(|a| format!("{} <{}>", a.name, a.email));
    // A boundary the content cannot collide with: derived from the message and every written path's bytes.
    let mut seed = Vec::new();
    seed.extend_from_slice(commit.message.as_bytes());
    for held in &pending {
        seed.extend_from_slice(held.path.as_bytes());
        if let Some(bytes) = &held.wanted {
            seed.extend_from_slice(bytes);
        }
    }
    let boundary = format!("cidf-{}", hex(&Sha256::digest(&seed)));
    let mut fields: Vec<(&str, &str)> = Vec::new();
    fields.push(("message", commit.message.as_str()));
    fields.push(("branch", commit.branch.as_str()));
    fields.push(("parents", head.as_str()));
    if let Some(author) = &author_field {
        fields.push(("author", author.as_str()));
    }
    let mut files: Vec<(&str, &[u8])> = Vec::new();
    let mut deletes: Vec<(&str, &str)> = Vec::new();
    for held in &pending {
        match &held.wanted {
            Some(bytes) => files.push((held.path.as_str(), bytes.as_slice())),
            None => deletes.push(("files", held.path.as_str())),
        }
    }
    let body = multipart(&boundary, &fields, &files, &deletes);
    let at = format!("{}/src", repo_base(&repo));
    let request = rest
        .to(Method::Post, &format!("{}{at}", rest.api), None)
        .bytes(&format!("multipart/form-data; boundary={boundary}"), body);
    Step::send(request, |answer| match answer.status {
        201 => {
            let made = answer
                .header("location")
                .and_then(|loc| loc.trim_end_matches('/').rsplit('/').next())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::Answer("a commit without its id in Location".into()))?;
            Ok(Step::done(CommitWrite::Committed {
                commit: made.to_owned(),
            }))
        }
        409 | 412 => Err(Error::Conflict(rest::message(&answer))),
        _ => Err(rest::failure(&answer)),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A multipart body: text fields, then one part per written path (named by the path), then one `files=<path>`
/// field per deleted path.
fn multipart(
    boundary: &str,
    fields: &[(&str, &str)],
    files: &[(&str, &[u8])],
    deletes: &[(&str, &str)],
) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        out.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .into_bytes(),
        );
    }
    for (name, bytes) in files {
        let base = name.rsplit('/').next().unwrap_or(name);
        out.extend(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{base}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .into_bytes(),
        );
        out.extend_from_slice(bytes);
        out.extend(b"\r\n");
    }
    for (name, value) in deletes {
        out.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .into_bytes(),
        );
    }
    out.extend(format!("--{boundary}--\r\n").into_bytes());
    out
}

/// Walk the tree of `commit` folder by folder: `dir` is the folder being listed, `todo` the folders still to
/// walk, `reads` every folder page read so far. A folder's pages are followed by their whole-URL `next` before
/// the walk moves on; past the read bound the walk is an error, never a cut list.
fn tree_folder(
    rest: Rest,
    repo: RepoId,
    commit: String,
    dir: String,
    mut todo: Vec<String>,
    reads: usize,
    mut all: Vec<TreeFile>,
) -> Step<Vec<TreeFile>> {
    if reads >= TREE_READS {
        return Step::fail(Error::Answer(format!(
            "a tree whose folder walk needs more than {TREE_READS} folder reads"
        )));
    }
    let at = if dir.is_empty() {
        format!(
            "{}/src/{}?pagelen={PAGE_SIZE}",
            repo_base(&repo),
            encode(&commit)
        )
    } else {
        format!(
            "{}/src/{}/{}?pagelen={PAGE_SIZE}",
            repo_base(&repo),
            encode(&commit),
            encode_path(&dir)
        )
    };
    Step::send(rest.get(&at), move |answer| {
        let (rows, next) = values(answer)?;
        let reads = reads + 1;
        for entry in &rows {
            let path = rest::text_or_empty(entry, "path");
            match entry.get("type").and_then(Value::as_str) {
                Some("commit_file") => all.push(TreeFile {
                    path: path.clone(),
                    size: entry.get("size").and_then(Value::as_u64),
                    sha: None,
                    mode: mode_of(entry),
                }),
                Some("commit_directory") if !todo.contains(&path) => {
                    todo.push(path);
                }
                _ => {}
            }
        }
        match next {
            Some(next) => Ok(tree_page(TreePage {
                rest,
                repo,
                commit,
                at: next,
                todo,
                reads,
                all,
                pages: 1,
            })),
            None => Ok(tree_next(rest, repo, commit, todo, reads, all)),
        }
    })
}

/// Further pages of the folder being walked, by whole-URL `next`; `pages` bounds one folder's paging.
struct TreePage {
    rest: Rest,
    repo: RepoId,
    commit: String,
    at: String,
    todo: Vec<String>,
    reads: usize,
    all: Vec<TreeFile>,
    pages: usize,
}

fn tree_page(page: TreePage) -> Step<Vec<TreeFile>> {
    let TreePage {
        rest,
        repo,
        commit,
        at,
        mut todo,
        reads,
        mut all,
        pages,
    } = page;
    if reads >= TREE_READS {
        return Step::fail(Error::Answer(format!(
            "a tree whose folder walk needs more than {TREE_READS} folder reads"
        )));
    }
    if pages > TREE_PAGES {
        return Step::fail(Error::Answer(format!(
            "a folder with more than {} pages",
            TREE_PAGES * PAGE_SIZE as usize
        )));
    }
    Step::send(rest.to(Method::Get, &at, None), move |answer| {
        let (rows, next) = values(answer)?;
        let reads = reads + 1;
        for entry in &rows {
            let path = rest::text_or_empty(entry, "path");
            match entry.get("type").and_then(Value::as_str) {
                Some("commit_file") => all.push(TreeFile {
                    path: path.clone(),
                    size: entry.get("size").and_then(Value::as_u64),
                    sha: None,
                    mode: mode_of(entry),
                }),
                Some("commit_directory") if !todo.contains(&path) => {
                    todo.push(path);
                }
                _ => {}
            }
        }
        match next {
            Some(next) => Ok(tree_page(TreePage {
                rest,
                repo,
                commit,
                at: next,
                todo,
                reads,
                all,
                pages: pages + 1,
            })),
            None => Ok(tree_next(rest, repo, commit, todo, reads, all)),
        }
    })
}

fn tree_next(
    rest: Rest,
    repo: RepoId,
    commit: String,
    mut todo: Vec<String>,
    reads: usize,
    all: Vec<TreeFile>,
) -> Step<Vec<TreeFile>> {
    if todo.is_empty() {
        return Step::done(all);
    }
    let dir = todo.remove(0);
    tree_folder(rest, repo, commit, dir, todo, reads, all)
}
