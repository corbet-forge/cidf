//! The driver for GitHub (github.com and GitHub Enterprise). The read side, `commit_files` (blobs, tree, commit and
//! ref, as steps), `branches`, `resolve`, `tree` and `history`; opening pull requests and setting statuses answer
//! "not supported yet" until they have been run against GitHub.
use crate::api::Token;
use crate::face::Face;
use crate::forge::Forge;
use crate::forgejo::{check_changes, check_ref_name, check_sha, check_tag_target, is_full_sha};
use crate::http::{Method, Request};
use crate::lfs::{self, Pointer};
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

/// The most folder listings one tree walk reads. GitHub cuts a recursive tree answer past 100,000 entries or 7 MB
/// (its REST docs, "Get a tree"), and only then does `tree` walk folder by folder, one request per folder, in
/// sequence. A walk is bounded against a runaway at one hour of GitHub's primary rate limit for a token (5,000
/// requests): a walk that needs more is an error, never a cut list. A complete recursive answer is never bounded.
const TREE_WALK_READS: usize = 5_000;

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

    fn tag(&self, repo: &RepoId, name: &str) -> Step<Option<Tag>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let rest = self.rest.clone();
        let repo = repo.clone();
        let name = name.to_owned();
        let at = format!(
            "/repos/{}/git/ref/tags/{}",
            repo_path(&repo),
            encode_path(&name)
        );
        Step::send(rest.get(&at), move |answer| match answer.status {
            200 => {
                let value = answer.json()?;
                let object = &value["object"];
                let sha = rest::text(object, "sha")?;
                let kind = rest::text_or_empty(object, "type");
                if kind != "tag" {
                    // A lightweight tag is the commit itself: it carries no message.
                    return Ok(Step::done(Some(Tag {
                        name,
                        sha,
                        message: String::new(),
                    })));
                }
                let at = format!("/repos/{}/git/tags/{}", repo_path(&repo), encode(&sha));
                Ok(Step::send(rest.get(&at), move |answer| {
                    match answer.status {
                        200 => {
                            let value = answer.json()?;
                            let commit = rest::text(&value["object"], "sha")?;
                            Ok(Step::done(Some(Tag {
                                name,
                                sha: commit,
                                message: rest::text_or_empty(&value, "message")
                                    .trim_end()
                                    .to_owned(),
                            })))
                        }
                        404 => Ok(Step::done(None)),
                        _ => Err(rest::failure(&answer)),
                    }
                }))
            }
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Step<Tag> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        if let Err(error) = check_tag_target(target) {
            return Step::fail(error);
        }
        let rest = self.rest.clone();
        let repo = repo.clone();
        let name = name.to_owned();
        let target = target.to_owned();
        let message = message.to_owned();
        if is_full_sha(&target) {
            return create_tag_at(rest, repo, name, target, message);
        }
        // A branch (or tag) target is resolved to its commit first: the tag object names a commit.
        tag_target_commit(rest.clone(), repo.clone(), target)
            .and_then(move |commit| create_tag_at(rest, repo, name, commit, message))
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Step<bool> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let request = self.rest.send(
            Method::Delete,
            &format!(
                "/repos/{}/git/refs/tags/{}",
                repo_path(repo),
                encode_path(name)
            ),
            None,
            None,
        );
        Step::send(request, |answer| match answer.status {
            204 => Ok(Step::done(true)),
            404 => Ok(Step::done(false)),
            // GitHub may answer a delete of a ref that is not there with 422 "Reference does not exist".
            422 if rest::says_does_not_exist(&answer) => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn list_tags(&self, repo: &RepoId, page: PageRequest) -> Step<Page<Tag>> {
        // `GET /tags` carries no messages (see `Face::list_tags`): each listed tag's message is empty, and
        // its `sha` is the commit the tag names where the listing says so (else the tag object's own id).
        let path = paged(&format!("/repos/{}/tags", repo_path(repo)), page);
        Step::send(self.rest.get(&path), move |answer| {
            rest::page(answer, page, listed_tag).map(Step::done)
        })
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
        if let Some(want) = &commit.expected_head {
            if let Err(error) = check_sha(want) {
                return Step::fail(error);
            }
        }
        if commit.changes.is_empty() {
            return Step::fail(Error::Invalid("a commit without changes".into()));
        }
        if let Err(error) = check_changes(&commit.changes) {
            return Step::fail(error);
        }
        // Nothing is reported done before the last request of the chain below succeeded: a failure between two
        // requests ends the chain with that error, and only the final ref update answers Committed. An update
        // keeps the file's current mode, read from the tree at the head below (a create is `100644`). A file
        // over GitHub's 1 MB contents limit reads back without content, so an unchanged large file is written
        // again rather than judged already true.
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
                // A caller's `expected_head` that the head just read is not already refuses here, before any
                // read or write: the commit would land on a head the caller did not check.
                check_expected_head(&commit.branch, &commit.expected_head, Some(&head))?;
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
                None => {
                    // With an `expected_head`, a missing branch is a conflict ("expected head X, found no
                    // branch"), not "no base was given": a caller that retries on Conflict needs that answer.
                    check_expected_head(&commit.branch, &commit.expected_head, None)?;
                    Err(Error::Invalid(format!(
                        "branch {} does not exist and no base was given",
                        commit.branch
                    )))
                }
                Some(base) => {
                    // A caller that checked a head on a branch that is gone now must not land anywhere: no branch is
                    // the head it expected, so with an `expected_head` this is a conflict before the base is read.
                    check_expected_head(&commit.branch, &commit.expected_head, None)?;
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
                                "branch {} does not exist and base {base} does not exist",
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

    fn commit(&self, repo: &RepoId, sha: &str) -> Step<Option<Version>> {
        // A full commit id only: `commits/{ref}` would also take a branch or tag name, and a path builds another
        // request.
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        let at = format!("/repos/{}/commits/{}", repo_path(repo), encode_path(sha));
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
                let at = format!("/repos/{}/commits/{}", repo_path(&repo), encode_path(&name));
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
        // GitHub accepts a commit sha where a tree sha is asked: one recursive read attempts the whole tree.
        let at_tree = format!(
            "/repos/{}/git/trees/{}?recursive=1",
            repo_path(repo),
            encode(commit)
        );
        let rest = self.rest.clone();
        let repo = repo.clone();
        let commit = commit.to_owned();
        Step::send(rest.get(&at_tree), move |answer| {
            let value = rest::json(answer, &[200])?;
            let list = value
                .get("tree")
                .and_then(Value::as_array)
                .ok_or_else(|| Error::Answer("a tree without its entries".into()))?;
            if rest::flag(&value, "truncated") {
                // A cut answer may miss entries: walk the folders one by one instead of trusting it.
                return Ok(tree_walk_from(
                    rest.clone(),
                    repo.clone(),
                    commit.clone(),
                    String::new(),
                    Vec::new(),
                    0,
                    Vec::new(),
                ));
            }
            let mut all = Vec::new();
            for entry in list {
                if entry.get("type").and_then(Value::as_str) == Some("blob") {
                    all.push(tree_file(entry, rest::text_or_empty(entry, "path")));
                }
            }
            Ok(Step::done(all))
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

    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Step<(Request, Pointer)> {
        lfs::download(&self.rest.forge, self.rest.token().cloned(), repo, pointer)
    }

    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
        lfs::upload(&self.rest.forge, self.rest.token().cloned(), repo, bytes)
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

/// One tag of a `GET /tags` listing: its name and the commit it names (`commit.sha` where the listing carries
/// it, else the object's own id), with no message (the listing carries none).
fn listed_tag(v: &Value) -> Result<Tag> {
    let sha = v
        .pointer("/commit/sha")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            v.get("object")
                .and_then(|o| o.get("sha"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| Error::Answer("a listed tag without its commit".into()))?;
    Ok(Tag {
        name: rest::text(v, "name")?,
        sha,
        message: String::new(),
    })
}

/// The commit `target` names, for a tag object: a branch head, else a commit by that name. `None` is an error
/// naming the target: nothing was written.
fn tag_target_commit(rest: Rest, repo: RepoId, target: String) -> Step<String> {
    let rest2 = rest.clone();
    let repo2 = repo.clone();
    let target2 = target.clone();
    let at = format!(
        "/repos/{}/git/ref/heads/{}",
        repo_path(&repo),
        encode_path(&target)
    );
    Step::send(rest.get(&at), move |answer| match answer.status {
        200 => {
            let value = answer.json()?;
            rest::text(&value["object"], "sha").map(Step::done)
        }
        404 => {
            let at = format!(
                "/repos/{}/commits/{}",
                repo_path(&repo2),
                encode_path(&target2)
            );
            Ok(Step::send(rest2.get(&at), move |answer| {
                match answer.status {
                    200 => {
                        let value = answer.json()?;
                        rest::text(&value, "sha").map(Step::done)
                    }
                    404 | 422 => Err(Error::Invalid(format!(
                        "tag target {target2:?} does not resolve to a commit"
                    ))),
                    _ => Err(rest::failure(&answer)),
                }
            }))
        }
        _ => Err(rest::failure(&answer)),
    })
}

/// Create the annotated tag object `name` on the commit `commit`, then its ref. A 422 at the object step is
/// the ordinary failure (that request never looks at the name); a 422 at the ref step is [`Error::Conflict`]
/// only when it says the reference already exists, and the ordinary failure otherwise (the tag object itself
/// is unused until the ref lands, so a raced second create is refused at the ref).
fn create_tag_at(
    rest: Rest,
    repo: RepoId,
    name: String,
    commit: String,
    message: String,
) -> Step<Tag> {
    let body = json!({
        "tag": name, "message": message, "object": commit, "type": "commit"
    });
    let request = rest.send(
        Method::Post,
        &format!("/repos/{}/git/tags", repo_path(&repo)),
        Some(&body),
        None,
    );
    let rest2 = rest.clone();
    let repo2 = repo.clone();
    let name2 = name.clone();
    let commit2 = commit.clone();
    let message2 = message.clone();
    Step::send(request, move |answer| match answer.status {
        201 => {
            let value = answer.json()?;
            let tag_sha = rest::text(&value, "sha")?;
            let body = json!({"ref": format!("refs/tags/{name2}"), "sha": tag_sha});
            let request = rest2.send(
                Method::Post,
                &format!("/repos/{}/git/refs", repo_path(&repo2)),
                Some(&body),
                None,
            );
            Ok(Step::send(request, move |answer| match answer.status {
                201 | 200 => Ok(Step::done(Tag {
                    name: name2,
                    sha: commit2,
                    message: message2.trim_end().to_owned(),
                })),
                // Only a ref refusal that says the reference already exists is a Conflict.
                422 if rest::says_already_exists(&answer) => {
                    Err(Error::Conflict(tag_conflict(&answer)))
                }
                _ => Err(rest::failure(&answer)),
            }))
        }
        // A 422 at the object step never looks at the name: it is the ordinary failure, never Conflict.
        _ => Err(rest::failure(&answer)),
    })
}

/// The forge's message for a refused tag create, as [`rest::failure`] reads it.
fn tag_conflict(answer: &crate::http::Response) -> String {
    match rest::failure(answer) {
        Error::Forbidden(message) => message,
        Error::Status { body, .. } => body,
        other => other.to_string(),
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
/// delete). `mode` is the mode to write back in the tree entry, filled in from the tree at the head for an update
/// of a file that already exists (a create is `100644`).
struct Pending {
    path: String,
    content: Option<Vec<u8>>,
    /// The blob a write's bytes made, filled in as the blobs are posted.
    sha: Option<String>,
    mode: Option<String>,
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
/// The tree at the head is read for the base tree and for the mode of each updated path; it is read parent by
/// parent only where an update needs its mode, which is at most one extra read per distinct parent directory of
/// updated paths beyond the head commit's tree already read (creates and deletes need none).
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
            Ok(commit_modes(state, base_tree, pending))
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
        "/repos/{}/contents/{}?ref={}",
        repo_path(&state.repo),
        encode_path(&path),
        encode(&state.head)
    );
    Step::send(state.rest.get(&at_path), move |answer| {
        // What the path holds: nothing, a file (its blob and bytes), or something that is not a file (409, as
        // Forgejo does). GitHub reads a file over its 1 MB contents limit back without content; such a read
        // holds no bytes, so an unchanged large file is written again rather than dropped as already true.
        let held = match answer.status {
            404 => None,
            200 => {
                let value = answer.json()?;
                match &value {
                    Value::Object(object)
                        if object.get("type").and_then(Value::as_str) == Some("file") =>
                    {
                        let sha = object.get("sha").and_then(Value::as_str).map(str::to_owned);
                        let bytes = match object.get("content").and_then(Value::as_str) {
                            Some(content) if !content.is_empty() => {
                                Some(crate::url::base64_decode(content).ok_or_else(|| {
                                    Error::Answer("a file's content is not base64".into())
                                })?)
                            }
                            _ => None,
                        };
                        Some((sha, bytes))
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
        // The caller's expected version, when given, is checked against this read before anything is written and
        // before the change is judged already true: a stale expectation conflicts even then, and no blob, tree,
        // commit or ref request is sent.
        check_expected(
            &path,
            &expected,
            held.as_ref().and_then(|(sha, _)| sha.as_deref()),
        )?;
        // A change already true is dropped: written bytes already there, or a deleted path already absent. A
        // large file read back without content cannot be judged already true.
        let already = match (&wanted, &held) {
            (Some(want), Some((_, Some(held)))) => want == held,
            (None, None) => true,
            _ => false,
        };
        if !already {
            pending.push(Pending {
                path: path.clone(),
                content: wanted.clone(),
                sha: None,
                mode: None,
            });
        }
        Ok(commit_reads(state, at + 1, pending))
    })
}

/// The directories on the way to `path`, root first (for example `a`, `a/b` for `a/b/run.sh`; none at the root).
fn dirs_of(path: &str) -> Vec<String> {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    let mut dirs = Vec::new();
    let mut dir = String::new();
    for part in parts {
        if !dir.is_empty() {
            dir.push('/');
        }
        dir.push_str(part);
        dirs.push(dir.clone());
    }
    dirs
}

/// Fill in the mode of each pending update from the tree entry of its path at the head. Only the directories on
/// the way to an updated path are read, each at most once per call: the root tree first (the base tree sha the
/// call already has), then each directory by the `sha` of its `tree` entry in its parent's listing. A directory
/// missing from its parent's listing means the path is a create: `100644`, no further read, no error. Deletes
/// need no mode read; if nothing is updated, no tree is read. Then the blobs are posted.
fn commit_modes(state: CommitState, base_tree: String, pending: Vec<Pending>) -> Step<CommitWrite> {
    let need: Vec<String> = pending
        .iter()
        .filter(|change| change.content.is_some())
        .map(|change| change.path.clone())
        .collect();
    if need.is_empty() {
        let mut pending = pending;
        for change in &mut pending {
            change.mode = Some("100644".to_owned());
        }
        return commit_blobs(state, base_tree, pending, 0);
    }
    mode_dir(ModeWalk {
        state,
        base_tree,
        pending,
        need,
        done: Vec::new(),
        found: Vec::new(),
        at: 0,
    })
}

type ModeEntries = Vec<(String, String, String, Option<String>)>;

/// The state of a mode lookup: the commit chain, the base tree, the pending changes, the paths still to look up,
/// the listings already read (so a directory is read at most once per call) and the modes found so far.
struct ModeWalk {
    state: CommitState,
    base_tree: String,
    pending: Vec<Pending>,
    need: Vec<String>,
    done: Vec<(String, ModeEntries)>,
    found: Vec<(String, String)>,
    at: usize,
}

/// Read the directories needed for the first `need` path still to look up, one directory at a time.
fn mode_dir(walk: ModeWalk) -> Step<CommitWrite> {
    let Some(path) = walk.need.get(walk.at).cloned() else {
        let ModeWalk {
            state,
            base_tree,
            mut pending,
            found,
            ..
        } = walk;
        for change in &mut pending {
            change.mode = Some(
                found
                    .iter()
                    .find(|(p, _)| *p == change.path)
                    .map(|(_, mode)| mode.clone())
                    .unwrap_or_else(|| "100644".to_owned()),
            );
        }
        return commit_blobs(state, base_tree, pending, 0);
    };
    mode_lookup(walk, path, 0)
}

/// Fill the mode of `path` from the listings already read (`done` holds (directory, entries) pairs, `""` the
/// root), reading a directory not yet read and following the `tree` entry's `sha`, until the file is found, a
/// directory along the way is missing (a create: nothing found, no further read, no error) or every directory
/// has been searched. `depth` is how many directories have been descended into.
fn mode_lookup(walk: ModeWalk, path: String, depth: usize) -> Step<CommitWrite> {
    let ModeWalk {
        state,
        base_tree,
        pending,
        need,
        done,
        found,
        at,
    } = walk;
    let dirs = dirs_of(&path);
    let dir = if depth == 0 {
        String::new()
    } else {
        dirs[depth - 1].clone()
    };
    // The listing of `dir`, from what was already read or by reading its tree now.
    let listing: Option<ModeEntries> = done
        .iter()
        .find(|(d, _)| *d == dir)
        .map(|(_, entries)| entries.clone());
    match listing {
        Some(entries) => mode_in(
            ModeWalk {
                state,
                base_tree,
                pending,
                need,
                done,
                found,
                at,
            },
            path,
            depth,
            entries,
        ),
        None => {
            let sha = if depth == 0 {
                base_tree.clone()
            } else {
                let name = dirs[depth - 1].rsplit('/').next().unwrap_or_default();
                let parent = done
                    .iter()
                    .find(|(d, _)| {
                        *d == if depth == 1 {
                            String::new()
                        } else {
                            dirs[depth - 2].clone()
                        }
                    })
                    .and_then(|(_, entries)| {
                        entries
                            .iter()
                            .find(|(n, kind, _, _)| n == name && kind == "tree")
                            .map(|(_, _, sha, _)| sha.clone())
                    });
                match parent {
                    Some(sha) => sha,
                    // Not in the parent's listing: the path is a create.
                    None => {
                        return mode_dir(ModeWalk {
                            state,
                            base_tree,
                            pending,
                            need,
                            done,
                            found,
                            at: at + 1,
                        })
                    }
                }
            };
            let at_tree = format!(
                "/repos/{}/git/trees/{}",
                repo_path(&state.repo),
                encode(&sha)
            );
            let dir_of_read = dir.clone();
            Step::send(state.rest.get(&at_tree), move |answer| {
                let value = rest::json(answer, &[200])?;
                // A cut listing may leave out the very file whose mode is asked: never read it as "absent" (that
                // would write 100644 over an executable). Nothing is written.
                if rest::flag(&value, "truncated") {
                    let folder = if dir_of_read.is_empty() {
                        "/"
                    } else {
                        dir_of_read.as_str()
                    };
                    return Err(Error::Answer(format!(
                        "GitHub cut the listing of the folder {folder}: the mode of {path} cannot be read, nothing was written"
                    )));
                }
                let list = value
                    .get("tree")
                    .and_then(Value::as_array)
                    .ok_or_else(|| Error::Answer("a tree without its entries".into()))?;
                let entries = list
                    .iter()
                    .map(|entry| {
                        (
                            rest::text_or_empty(entry, "path"),
                            rest::text_or_empty(entry, "type"),
                            entry
                                .get("sha")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_default(),
                            entry.get("mode").and_then(Value::as_str).map(str::to_owned),
                        )
                    })
                    .collect::<Vec<_>>();
                let mut done = done;
                done.push((dir_of_read, entries.clone()));
                Ok(mode_in(
                    ModeWalk {
                        state,
                        base_tree,
                        pending,
                        need,
                        done,
                        found,
                        at,
                    },
                    path,
                    depth,
                    entries,
                ))
            })
        }
    }
}

/// Look in `entries` (the listing of the directory `depth` down the way to `path`) for the next directory or,
/// at the last directory, for the file itself.
fn mode_in(
    mut walk: ModeWalk,
    path: String,
    depth: usize,
    entries: ModeEntries,
) -> Step<CommitWrite> {
    let dirs = dirs_of(&path);
    if depth < dirs.len() {
        let name = dirs[depth].rsplit('/').next().unwrap_or_default();
        if !entries
            .iter()
            .any(|(n, kind, _, _)| n == name && kind == "tree")
        {
            // A directory that is not in its parent's listing: the path is a create.
            walk.at += 1;
            return mode_dir(walk);
        }
        return mode_lookup(walk, path, depth + 1);
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    if let Some((_, _, _, Some(mode))) = entries
        .iter()
        .find(|(n, kind, _, _)| n == name && kind == "blob")
    {
        walk.found.push((path.clone(), mode.clone()));
    }
    walk.at += 1;
    mode_dir(walk)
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
            let mode = change.mode.as_deref().unwrap_or("100644");
            match &change.content {
                Some(_) => tree_entries.push(json!({
                    "path": change.path, "mode": mode, "type": "blob",
                    "sha": change.sha.as_deref()
                })),
                None => tree_entries.push(json!({
                    "path": change.path, "mode": mode, "type": "blob", "sha": null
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
/// typed conflict, never a forced write. The ref update stays `force: false`, so with an `expected_head` a
/// branch that moved after the read refuses atomically here as well.
fn commit_commit(state: CommitState, tree: String) -> Step<CommitWrite> {
    // With an `expected_head` the parent is that head, never a re-read one: even if the branch moved after
    // the read above, the commit is built on the head the caller checked, and the non-force ref update
    // below then refuses atomically (a 422 maps to `Error::Conflict`). Without one, the parent is the head
    // this call read.
    let parent = state
        .commit
        .expected_head
        .clone()
        .unwrap_or_else(|| state.head.clone());
    let mut body = json!({
        "message": state.commit.message.clone(),
        "tree": tree,
        "parents": [parent],
    });
    // `None` leaves the key out; what the forge records then is said on `NewCommit::author`.
    if let Some(author) = &state.commit.author {
        body["author"] = json!({"name": author.name, "email": author.email});
    }
    if let Some(committer) = &state.commit.committer {
        body["committer"] = json!({"name": committer.name, "email": committer.email});
    }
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

fn tree_too_large() -> String {
    format!("a tree whose folder-by-folder walk needs more than {TREE_WALK_READS} folder reads")
}

/// One blob of a tree listing, at the full `path` it was found under.
fn tree_file(entry: &Value, path: String) -> TreeFile {
    TreeFile {
        path,
        size: entry.get("size").and_then(Value::as_u64),
        sha: entry.get("sha").and_then(Value::as_str).map(str::to_owned),
        mode: entry.get("mode").and_then(Value::as_str).map(str::to_owned),
    }
}

/// Walk one tree (the tree at `sha`, or a folder's tree by its sha) depth first, collecting every blob with its
/// full path. `todo` is the folders still to walk, in the order to walk them (the folder ahead of the rest is
/// first); `reads` is the folder listings this walk has read so far: past [`TREE_WALK_READS`] the walk is an
/// error, never a cut list. A folder listing GitHub cuts (`truncated`) is an error too.
fn tree_walk_from(
    rest: Rest,
    repo: RepoId,
    sha: String,
    prefix: String,
    mut todo: Vec<(String, String)>,
    reads: usize,
    mut all: Vec<TreeFile>,
) -> Step<Vec<TreeFile>> {
    if reads >= TREE_WALK_READS {
        return Step::fail(Error::Answer(tree_too_large()));
    }
    let at_tree = format!("/repos/{}/git/trees/{}", repo_path(&repo), encode(&sha));
    Step::send(rest.get(&at_tree), move |answer| {
        let value = rest::json(answer, &[200])?;
        let list = value
            .get("tree")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Answer("a tree without its entries".into()))?;
        if rest::flag(&value, "truncated") {
            let folder = if prefix.is_empty() {
                "/"
            } else {
                prefix.as_str()
            };
            return Err(Error::Answer(format!(
                "GitHub cut the listing of the folder {folder}: the tree cannot be read whole"
            )));
        }
        let reads = reads + 1;
        // Depth first: this listing's folders are walked before the folders queued behind them, in listing order.
        let mut folders: Vec<(String, String)> = Vec::new();
        for entry in list {
            let name = rest::text_or_empty(entry, "path");
            let full = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            match entry.get("type").and_then(Value::as_str) {
                Some("blob") => all.push(tree_file(entry, full)),
                Some("tree") => {
                    let dir_sha = entry
                        .get("sha")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| Error::Answer("a folder without its id".into()))?;
                    folders.push((dir_sha, full));
                }
                _ => {}
            }
        }
        let mut queued = folders;
        queued.append(&mut todo);
        Ok(tree_walk_next(rest, repo, queued, reads, all))
    })
}

fn tree_walk_next(
    rest: Rest,
    repo: RepoId,
    mut todo: Vec<(String, String)>,
    reads: usize,
    all: Vec<TreeFile>,
) -> Step<Vec<TreeFile>> {
    if todo.is_empty() {
        return Step::done(all);
    }
    let (sha, prefix) = todo.remove(0);
    tree_walk_from(rest, repo, sha, prefix, todo, reads, all)
}

fn branches_from(
    rest: Rest,
    repo: RepoId,
    page: PageRequest,
    mut all: Vec<Branch>,
) -> Step<Vec<Branch>> {
    // Past the last page read, one more page is asked only to tell "exactly the bound" from "more": it must be empty.
    let probe = page.page > BRANCH_PAGES;
    let path = paged(&format!("/repos/{}/branches", repo_path(&repo)), page);
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        rest::page(answer, page, branch).map(Step::done)
    })
    .and_then(move |got| {
        if probe {
            return if got.items.is_empty() {
                Step::done(all)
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
            None => Step::done(all),
        }
    })
}

fn branch(v: &Value) -> Result<Branch> {
    let commit = v
        .get("commit")
        .ok_or_else(|| Error::Answer("a branch without its commit".into()))?;
    Ok(Branch {
        name: rest::text(v, "name")?,
        head: rest::text(commit, "sha")?,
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
        date: v["commit"]["author"]["date"]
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
