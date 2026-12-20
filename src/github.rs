//! The driver for GitHub (github.com and GitHub Enterprise). The read side, `commit_files` (blobs, tree, commit and
//! ref, as steps), `branches`, `resolve`, `tree` and `history`; opening pull requests and setting statuses answer
//! "not supported yet" until they have been run against GitHub.
use crate::api::Token;
use crate::face::Face;
use crate::forge::Forge;
use crate::forgejo::{check_file_path, check_ref_name, check_sha};
use crate::http::Method;
use crate::model::*;
use crate::rest::{self, repo_path, Rest};
use crate::step::Step;
use crate::url::{encode, encode_path};
use crate::{Error, Result};
use serde_json::{json, Value};

const HEADERS: &[(&str, &str)] = &[
    ("Accept", "application/vnd.github+json"),
    ("X-GitHub-Api-Version", "2022-11-28"),
];

/// The most pages of a commit's statuses read (100 a page).
const STATUS_PAGES: u32 = 10;

/// The most pages of a repository's branches read (100 a page): 1000 branches. More is an error, not a cut list.
const BRANCH_PAGES: u32 = 10;

/// The most pages of a path's history read (100 commits a page): 1000 commits. More is an error, not a cut list,
/// unless a `limit` was reached first.
const HISTORY_PAGES: u32 = 10;

pub(crate) struct Github {
    rest: Rest,
}

impl Github {
    pub fn new(forge: Forge, token: Option<Token>) -> Self {
        Self {
            rest: Rest::new(forge, token, HEADERS),
        }
    }
}

fn paged(path: &str, page: PageRequest) -> String {
    let join = if path.contains('?') { '&' } else { '?' };
    format!("{path}{join}page={}&per_page={}", page.page, page.per_page)
}

impl Face for Github {
    fn forge(&self) -> &Forge {
        &self.rest.forge
    }

    fn whoami(&self) -> Step<User> {
        Step::send(self.rest.get("/user"), |answer| {
            rest::user(&rest::json(answer, &[200])?, "name").map(Step::done)
        })
    }

    fn repositories(&self, page: PageRequest) -> Step<Page<Repository>> {
        let path = paged(
            "/user/repos?affiliation=owner,collaborator,organization_member&sort=full_name",
            page,
        );
        Step::send(self.rest.get(&path), move |answer| {
            rest::page(answer, page, rest::repository).map(Step::done)
        })
    }

    fn repository(&self, repo: &RepoId) -> Step<Option<Repository>> {
        Step::send(
            self.rest.get(&format!("/repos/{}", repo_path(repo))),
            |answer| {
                rest::optional(answer)?
                    .map(|v| rest::repository(&v))
                    .transpose()
                    .map(Step::done)
            },
        )
    }

    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Step<bool> {
        let at = format!(
            "/repos/{}/contents/{}?ref={}",
            repo_path(repo),
            encode_path(path.trim_start_matches('/')),
            encode(rev)
        );
        Step::send(self.rest.get(&at), |answer| {
            Ok(Step::done(match rest::optional(answer)? {
                Some(Value::Object(o)) => o.get("type").and_then(Value::as_str) == Some("file"),
                _ => false,
            }))
        })
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Vec<u8>>> {
        let rest = self.rest.clone();
        let at = format!(
            "/repos/{}/contents/{}?ref={}",
            repo_path(repo),
            encode_path(path.trim_start_matches('/')),
            encode(rev)
        );
        Face::file_exists(self, repo, path, rev).and_then(move |exists| {
            if !exists {
                return Step::done(None);
            }
            Step::send(
                rest.send(
                    Method::Get,
                    &at,
                    None,
                    Some("application/vnd.github.raw+json"),
                ),
                |answer| match answer.status {
                    200 => Ok(Step::done(Some(answer.body))),
                    404 => Ok(Step::done(None)),
                    _ => Err(rest::failure(&answer)),
                },
            )
        })
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Step<Page<PullRequest>> {
        let state = match filter {
            PullFilter::Open => "open",
            PullFilter::Closed => "closed",
            PullFilter::All => "all",
        };
        let path = paged(
            &format!("/repos/{}/pulls?state={state}", repo_path(repo)),
            page,
        );
        Step::send(self.rest.get(&path), move |answer| {
            rest::page(answer, page, rest::pull).map(Step::done)
        })
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Step<Option<PullRequest>> {
        Step::send(
            self.rest
                .get(&format!("/repos/{}/pulls/{number}", repo_path(repo))),
            |answer| {
                rest::optional(answer)?
                    .map(|v| rest::pull(&v))
                    .transpose()
                    .map(Step::done)
            },
        )
    }

    fn statuses(&self, repo: &RepoId, sha: &str) -> Step<Vec<CommitStatus>> {
        self.statuses_listing(repo, sha).map(|list| list.items)
    }

    fn statuses_listing(&self, repo: &RepoId, sha: &str) -> Step<StatusList> {
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        statuses_from(
            self.rest.clone(),
            repo.clone(),
            sha.to_owned(),
            PageRequest::first(100),
            StatusList {
                items: Vec::new(),
                truncated: false,
                total: None,
            },
        )
    }

    fn commit_files(&self, repo: &RepoId, commit: &NewCommit) -> Step<CommitWrite> {
        if commit.changes.is_empty() {
            return Step::fail(Error::Invalid("a commit without changes".into()));
        }
        for change in &commit.changes {
            if let Err(error) = check_file_path(change.path()) {
                return Step::fail(error);
            }
        }
        // Nothing is reported done before the last request of the chain below succeeded: a failure between two
        // requests ends the chain with that error, and only the final ref update answers Committed.
        let rest = self.rest.clone();
        let repo = repo.clone();
        let commit = commit.clone();
        let at = format!(
            "/repos/{}/git/ref/heads/{}",
            repo_path(&repo),
            encode_path(&commit.branch)
        );
        Step::send(rest.clone().get(&at), move |answer| match answer.status {
            200 => {
                let value = answer.json()?;
                let head = rest::text(&value["object"], "sha")?;
                Ok(commit_reads(
                    CommitState {
                        rest: rest.clone(),
                        repo: repo.clone(),
                        commit: commit.clone(),
                        head,
                        exists: true,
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
                    let rest = rest.clone();
                    let repo = repo.clone();
                    let commit = commit.clone();
                    let base = base.clone();
                    let at = format!(
                        "/repos/{}/git/ref/heads/{}",
                        repo_path(&repo),
                        encode_path(&base)
                    );
                    Ok(Step::send(rest.get(&at), move |answer| {
                        match answer.status {
                            200 => {
                                let value = answer.json()?;
                                let head = rest::text(&value["object"], "sha")?;
                                Ok(commit_reads(
                                    CommitState {
                                        rest: rest.clone(),
                                        repo: repo.clone(),
                                        commit: commit.clone(),
                                        head,
                                        exists: false,
                                    },
                                    0,
                                    Vec::new(),
                                ))
                            }
                            404 => Err(Error::Invalid(format!(
                                "branch {} does not exist and no base was given",
                                commit.branch
                            ))),
                            _ => Err(rest::failure(&answer)),
                        }
                    }))
                }
            },
            _ => Err(rest::failure(&answer)),
        })
    }

    fn branches(&self, repo: &RepoId) -> Step<Vec<Branch>> {
        branches_from(
            self.rest.clone(),
            repo.clone(),
            PageRequest::first(100),
            Vec::new(),
        )
    }

    fn resolve(&self, repo: &RepoId, name: &str) -> Step<Option<Resolved>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let rest = self.rest.clone();
        let repo = repo.clone();
        let name = name.to_owned();
        let at = format!(
            "/repos/{}/branches/{}",
            repo_path(&repo),
            encode_path(&name)
        );
        Step::send(self.rest.get(&at), move |answer| match answer.status {
            200 => {
                let value = answer.json()?;
                let commit = rest::text(&value["commit"], "sha")?;
                Ok(Step::done(Some(Resolved {
                    commit,
                    branch: Some(name),
                })))
            }
            404 => {
                // Not a branch: a tag or a commit id names a commit too. GitHub answers 422 for a name that is
                // no commit: that is "none", like a 404.
                let at = format!("/repos/{}/commits/{}", repo_path(&repo), encode(&name));
                Ok(Step::send(rest.get(&at), move |answer| {
                    match answer.status {
                        200 => {
                            let value = answer.json()?;
                            Ok(Step::done(Some(Resolved {
                                commit: rest::text(&value, "sha")?,
                                branch: None,
                            })))
                        }
                        404 | 422 => Ok(Step::done(None)),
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
        let rest = self.rest.clone();
        let repo = repo.clone();
        let commit = commit.to_owned();
        let at_commit = format!(
            "/repos/{}/git/commits/{}",
            repo_path(&repo),
            encode(&commit)
        );
        Step::send(self.rest.get(&at_commit), move |answer| {
            let value = rest::json(answer, &[200])?;
            let tree = rest::text(&value["tree"], "sha")?;
            let at_tree = format!(
                "/repos/{}/git/trees/{}?recursive=1",
                repo_path(&repo),
                encode(&tree)
            );
            Ok(Step::send(rest.get(&at_tree), |answer| {
                let value = rest::json(answer, &[200])?;
                if rest::flag(&value, "truncated") {
                    return Err(Error::Answer(
                        "the tree is larger than GitHub lists in one answer".into(),
                    ));
                }
                let list = value
                    .get("tree")
                    .and_then(Value::as_array)
                    .ok_or_else(|| Error::Answer("a tree without its entries".into()))?;
                let mut all = Vec::new();
                for entry in list {
                    if entry.get("type").and_then(Value::as_str) == Some("blob") {
                        all.push(TreeFile {
                            path: rest::text_or_empty(entry, "path"),
                            size: entry.get("size").and_then(Value::as_u64),
                            sha: entry.get("sha").and_then(Value::as_str).map(str::to_owned),
                        });
                    }
                }
                Ok(Step::done(all))
            }))
        })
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
        history_from(
            self.rest.clone(),
            repo.clone(),
            rev.to_owned(),
            path.to_owned(),
            limit,
            1,
            Vec::new(),
        )
    }

    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Step<Option<Asset>> {
        let path = match release {
            Release::Latest => format!("/repos/{}/releases/latest", repo_path(repo)),
            Release::Tag(t) => format!("/repos/{}/releases/tags/{}", repo_path(repo), encode(t)),
        };
        let name = name.to_owned();
        Step::send(self.rest.get(&path), move |answer| {
            match rest::optional(answer)? {
                Some(v) => rest::asset(&v, &name),
                None => Ok(None),
            }
            .map(Step::done)
        })
    }
}

fn statuses_from(
    rest: Rest,
    repo: RepoId,
    sha: String,
    page: PageRequest,
    mut list: StatusList,
) -> Step<StatusList> {
    if page.page > STATUS_PAGES {
        // Only reached when the page before had a next one: the listing is cut here.
        list.truncated = true;
        return Step::done(list);
    }
    let path = paged(
        &format!("/repos/{}/commits/{sha}/statuses", repo_path(&repo)),
        page,
    );
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        let total = answer
            .header("x-total-count")
            .and_then(|value| value.trim().parse::<u64>().ok());
        rest::page(answer, page, rest::status).map(|got| Step::done((got, total)))
    })
    .and_then(move |(got, total)| {
        list.items.extend(got.items);
        list.total = list.total.or(total);
        match got.next {
            Some(next) => statuses_from(rest, repo, sha, next, list),
            None => Step::done(list),
        }
    })
}

/// What has to be written for one remaining change of a commit: its path, and the bytes for a write (nothing for a
/// delete).
struct Pending {
    path: String,
    content: Option<Vec<u8>>,
    /// The blob a write's bytes made, filled in as the blobs are posted.
    sha: Option<String>,
}

/// The state of a `commit_files` chain: where it writes, at which head it read or creates, and whether the branch
/// exists. The chain's steps carry it along, so no step is reported done before the last request succeeded.
struct CommitState {
    rest: Rest,
    repo: RepoId,
    commit: NewCommit,
    head: String,
    exists: bool,
}

/// Read every path at `head` (the branch, or the base for a new branch) before anything is written, dropping the
/// changes already true; then write blobs, tree, commit and ref in order. Nothing is answered done before the ref.
fn commit_reads(state: CommitState, at: usize, mut pending: Vec<Pending>) -> Step<CommitWrite> {
    if at == state.commit.changes.len() {
        if pending.is_empty() {
            return Step::done(CommitWrite::Unchanged);
        }
        let at_commit = format!(
            "/repos/{}/git/commits/{}",
            repo_path(&state.repo),
            encode(&state.head)
        );
        return Step::send(state.rest.get(&at_commit), move |answer| {
            let value = rest::json(answer, &[200])?;
            let base_tree = rest::text(&value["tree"], "sha")?;
            Ok(commit_blobs(state, base_tree, pending, 0))
        });
    }
    let change = &state.commit.changes[at];
    let path = change.path().to_owned();
    let wanted = match change {
        Change::Write { content, .. } => Some(content.clone()),
        Change::Delete { .. } => None,
    };
    let at_path = format!(
        "/repos/{}/contents/{}?ref={}",
        repo_path(&state.repo),
        encode_path(&path),
        encode(&state.head)
    );
    Step::send(state.rest.get(&at_path), move |answer| {
        // What the path holds: nothing, a file (its bytes), or something that is not a file (409, as Forgejo does).
        let held = match answer.status {
            404 => None,
            200 => {
                let value = answer.json()?;
                match &value {
                    Value::Object(object)
                        if object.get("type").and_then(Value::as_str) == Some("file") =>
                    {
                        let bytes = crate::url::base64_decode(&rest::text(&value, "content")?)
                            .ok_or_else(|| {
                                Error::Answer("a file's content is not base64".into())
                            })?;
                        Some(bytes)
                    }
                    _ => {
                        return Err(Error::Status {
                            status: 409,
                            body: format!("{path} is not a file in the repository"),
                        })
                    }
                }
            }
            _ => return Err(rest::failure(&answer)),
        };
        // A change already true is dropped: written bytes already there, or a deleted path already absent.
        let already = match (&wanted, &held) {
            (Some(want), Some(held)) => want == held,
            (None, None) => true,
            _ => false,
        };
        if !already {
            pending.push(Pending {
                path: path.clone(),
                content: wanted.clone(),
                sha: None,
            });
        }
        Ok(commit_reads(state, at + 1, pending))
    })
}

/// POST one blob per remaining write, in order, then the tree and the commit. A delete needs no blob; it joins the
/// tree in the order the changes were given, carrying `sha: null`.
fn commit_blobs(
    state: CommitState,
    base_tree: String,
    pending: Vec<Pending>,
    at: usize,
) -> Step<CommitWrite> {
    if at == pending.len() {
        let mut tree_entries = Vec::new();
        for change in &pending {
            match &change.content {
                Some(_) => tree_entries.push(json!({
                    "path": change.path, "mode": "100644", "type": "blob",
                    "sha": change.sha.as_deref()
                })),
                None => tree_entries.push(json!({
                    "path": change.path, "mode": "100644", "type": "blob", "sha": null
                })),
            }
        }
        let body = json!({"base_tree": base_tree, "tree": tree_entries});
        let request = state.rest.send(
            Method::Post,
            &format!("/repos/{}/git/trees", repo_path(&state.repo)),
            Some(&body),
            None,
        );
        return Step::send(request, move |answer| {
            let value = rest::json(answer, &[201])?;
            let tree = rest::text(&value, "sha")?;
            Ok(commit_commit(state, tree))
        });
    }
    match &pending[at].content {
        Some(bytes) => {
            let body = json!({"content": crate::url::base64(bytes), "encoding": "base64"});
            let request = state.rest.send(
                Method::Post,
                &format!("/repos/{}/git/blobs", repo_path(&state.repo)),
                Some(&body),
                None,
            );
            let mut pending = pending;
            Step::send(request, move |answer| {
                let value = rest::json(answer, &[201])?;
                let sha = rest::text(&value, "sha")?;
                pending[at].sha = Some(sha);
                Ok(commit_blobs(state, base_tree, pending, at + 1))
            })
        }
        None => commit_blobs(state, base_tree, pending, at + 1),
    }
}

/// POST the commit (author and committer exactly as given), then move or create the branch ref. Only the ref's
/// success answers `Committed`; a 422 there is the branch having moved (or, for a new branch, having appeared): a
/// typed conflict, never a forced write.
fn commit_commit(state: CommitState, tree: String) -> Step<CommitWrite> {
    let body = json!({
        "message": state.commit.message,
        "tree": tree,
        "parents": [state.head],
        "author": {"name": state.commit.author.name, "email": state.commit.author.email},
        "committer": {"name": state.commit.committer.name, "email": state.commit.committer.email},
    });
    let request = state.rest.send(
        Method::Post,
        &format!("/repos/{}/git/commits", repo_path(&state.repo)),
        Some(&body),
        None,
    );
    Step::send(request, move |answer| {
        let value = rest::json(answer, &[201])?;
        let made = rest::text(&value, "sha")?;
        let (method, at, body) = if state.exists {
            (
                Method::Patch,
                format!(
                    "/repos/{}/git/refs/heads/{}",
                    repo_path(&state.repo),
                    encode_path(&state.commit.branch)
                ),
                json!({"sha": made, "force": false}),
            )
        } else {
            (
                Method::Post,
                format!("/repos/{}/git/refs", repo_path(&state.repo)),
                json!({"ref": format!("refs/heads/{}", state.commit.branch), "sha": made}),
            )
        };
        let request = state.rest.send(method, &at, Some(&body), None);
        Ok(Step::send(request, move |answer| match answer.status {
            200 | 201 => Ok(Step::done(CommitWrite::Committed { commit: made })),
            422 => Err(Error::Conflict(commit_conflict(&answer))),
            _ => Err(rest::failure(&answer)),
        }))
    })
}

/// The forge's message for a refused write, as [`rest::failure`] reads it.
fn commit_conflict(answer: &crate::http::Response) -> String {
    match rest::failure(answer) {
        Error::Forbidden(message) => message,
        Error::Status { body, .. } => body,
        other => other.to_string(),
    }
}

fn branches_from(
    rest: Rest,
    repo: RepoId,
    page: PageRequest,
    mut all: Vec<BranchHead>,
) -> Step<Vec<Branch>> {
    // Past the last page read, one more page is asked only to tell "exactly the bound" from "more": it must be empty.
    let probe = page.page > BRANCH_PAGES;
    let path = paged(&format!("/repos/{}/branches", repo_path(&repo)), page);
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        rest::page(answer, page, branch_head).map(Step::done)
    })
    .and_then(move |got| {
        if probe {
            return if got.items.is_empty() {
                branch_dates(rest, repo, all)
            } else {
                Step::fail(Error::Answer(format!(
                    "a repository with more than {} branches",
                    BRANCH_PAGES * page.per_page
                )))
            };
        }
        all.extend(got.items);
        match got.next {
            Some(next) => branches_from(rest, repo, next, all),
            None => branch_dates(rest, repo, all),
        }
    })
}

/// One branch as the listing gives it: its name and its head's commit. The date is read per head afterwards.
struct BranchHead {
    name: String,
    head: String,
}

fn branch_head(v: &Value) -> Result<BranchHead> {
    let commit = v
        .get("commit")
        .ok_or_else(|| Error::Answer("a branch without its commit".into()))?;
    Ok(BranchHead {
        name: rest::text(v, "name")?,
        head: rest::text(commit, "sha")?,
    })
}

/// Read each distinct head's committer date once (`GET /commits/{sha}`), however many branches share it, then name
/// every branch with its date.
fn branch_dates(rest: Rest, repo: RepoId, heads: Vec<BranchHead>) -> Step<Vec<Branch>> {
    let mut distinct: Vec<String> = Vec::new();
    for head in &heads {
        if !distinct.contains(&head.head) {
            distinct.push(head.head.clone());
        }
    }
    branch_date_from(rest, repo, heads, distinct, 0, Vec::new())
}

fn branch_date_from(
    rest: Rest,
    repo: RepoId,
    heads: Vec<BranchHead>,
    distinct: Vec<String>,
    at: usize,
    mut dates: Vec<(String, String)>,
) -> Step<Vec<Branch>> {
    if at == distinct.len() {
        let dated = heads
            .into_iter()
            .map(|head| {
                let date = dates
                    .iter()
                    .find(|(sha, _)| *sha == head.head)
                    .map(|(_, date)| date.clone())
                    .unwrap_or_default();
                Branch {
                    name: head.name,
                    head: head.head,
                    date,
                }
            })
            .collect();
        return Step::done(dated);
    }
    let sha = distinct[at].clone();
    let rest_for_read = rest.clone();
    let repo_for_read = repo.clone();
    let distinct_for_read = distinct.clone();
    let sha_for_read = sha.clone();
    let at_commit = format!("/repos/{}/commits/{}", repo_path(&repo), encode(&sha));
    Step::send(rest.get(&at_commit), move |answer| {
        let value = rest::json(answer, &[200])?;
        let date = rest::text_or_empty(&value["commit"]["committer"], "date");
        dates.push((sha_for_read, date));
        Ok(branch_date_from(
            rest_for_read,
            repo_for_read,
            heads,
            distinct_for_read,
            at + 1,
            dates,
        ))
    })
}

fn history_from(
    rest: Rest,
    repo: RepoId,
    rev: String,
    path: String,
    limit: Option<usize>,
    page: u32,
    mut all: Vec<Version>,
) -> Step<Vec<Version>> {
    if limit.is_some_and(|want| all.len() >= want) {
        if let Some(want) = limit {
            all.truncate(want);
        }
        return Step::done(all);
    }
    if page > HISTORY_PAGES {
        return Step::fail(Error::Answer(format!(
            "a history with more than {} commits",
            HISTORY_PAGES * 100
        )));
    }
    let mut at = format!("/repos/{}/commits?sha={}", repo_path(&repo), encode(&rev));
    if !path.is_empty() {
        at = format!("{at}&path={}", encode(&path));
    }
    at = format!("{at}&per_page=100&page={page}");
    let request = rest.get(&at);
    Step::send(request, move |answer| {
        let more = answer.next_link().is_some();
        let value = rest::json(answer, &[200])?;
        let list = value
            .as_array()
            .ok_or_else(|| Error::Answer("a history that is not a list".into()))?;
        for item in list {
            all.push(version(item)?);
        }
        if limit.is_some_and(|want| all.len() >= want) {
            if let Some(want) = limit {
                all.truncate(want);
            }
            return Ok(Step::done(all));
        }
        if !more {
            return Ok(Step::done(all));
        }
        Ok(history_from(rest, repo, rev, path, limit, page + 1, all))
    })
}

fn version(v: &Value) -> Result<Version> {
    let message = v["commit"]["message"].as_str().unwrap_or_default();
    Ok(Version {
        commit: v
            .get("sha")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Answer("a commit without its id".into()))?
            .to_owned(),
        date: v["commit"]["committer"]["date"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        subject: message.lines().next().unwrap_or_default().trim().to_owned(),
        author: v["commit"]["author"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    })
}
