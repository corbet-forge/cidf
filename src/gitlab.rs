//! The driver for GitLab (`/api/v4`).
//!
//! A project is named by its full path (`group/sub/project`), URL-encoded as one segment (`%2F` for the slashes):
//! that encoded path is the `:id` of every endpoint below. The credential goes as `Bearer` (see [`Rest`](crate::rest::Rest)).
//!
//! What GitLab cannot say, and how this driver refuses to pretend it can:
//! * `commit_files`: GitLab's create-commit endpoint takes only an author (`author_name`/`author_email`); it has no
//!   separate committer field. So a `committer` equal to the `author` is the one identity sent (as the author), a
//!   `committer` with no author or differing from it is refused with [`Error::Invalid`] before any request rather
//!   than silently dropped, and `None` for both sends no author keys (GitLab records the account behind the
//!   credential). One `Some` author sends its keys; the committer GitLab records is then not separately settable.
//! * Listing endpoints page by `Link` and by the `x-next-page` header; both are read, and every multi-page listing
//!   here is bounded: past the bound is an error, never a cut list. A repository's `simple=true` listing carries no
//!   permission levels, so its [`Permission`](crate::model::Permission) reads as none known (see `repository`).
//! * A file's mode is not on the file metadata endpoint, so an update's executable bit is read from the tree entry
//!   in its parent folder and sent back as `execute_filemode`.
use crate::actions::{Job, RunStatus};
use crate::api::Token;
use crate::face::Face;
use crate::forge::Forge;
use crate::forgejo::{check_changes, check_ref_name, check_sha, check_tag_target};
use crate::http::{Method, Request};
use crate::lfs::{self, Pointer};
use crate::model::*;
use crate::rest::{self, Rest};
use crate::step::Step;
use crate::url::{encode, encode_path};
use crate::{Error, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const HEADERS: &[(&str, &str)] = &[("Accept", "application/json")];

/// The most pages of a repository's branches read (100 a page): 1000 branches. More is an error, not a cut list.
const BRANCH_PAGES: u32 = 10;

/// The most pages of a commit's tree read (100 entries a page, GitLab's maximum): 2,000 entries. More is an error,
/// not a cut list.
const TREE_PAGES: u32 = 20;

/// The most pages of a path's history read (100 commits a page): 1000 commits. More is an error, not a cut list,
/// unless a `limit` was reached first.
const HISTORY_PAGES: u32 = 10;

const PER_PAGE: u32 = 100;

/// The most pages of a commit's statuses read (100 a page): 1000 statuses, then the listing says it is truncated.
const STATUS_PAGES: u32 = 10;

/// The most comments of one issue read. More is an error, not a cut list.
const COMMENTS: usize = 1000;

/// The most pages of a pipeline's jobs read (100 a page): 1000 jobs. More is an error, not a cut list.
const JOB_PAGES: u32 = 10;

pub(crate) struct Gitlab {
    rest: Rest,
}

impl Gitlab {
    pub fn new(forge: Forge, token: Option<Token>) -> Self {
        Self {
            rest: Rest::new(forge, token, HEADERS),
        }
    }
}

/// The project id every endpoint names: the full path (`owner/name`, owner holding any subgroups), one segment.
fn project_id(repo: &RepoId) -> String {
    encode(&format!("{}/{}", repo.owner, repo.name))
}

fn project_path(repo: &RepoId) -> String {
    format!("/projects/{}", project_id(repo))
}

fn paged(path: &str, page: PageRequest) -> String {
    let join = if path.contains('?') { '&' } else { '?' };
    format!("{path}{join}page={}&per_page={}", page.page, page.per_page)
}

/// The page number a `Link` next target names, when it names one. The query pairs are read by exact name, so
/// `per_page=` never matches as `page=`.
fn link_page(url: &str) -> Option<u32> {
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or(url);
    let query = query.split('#').next().unwrap_or(query);
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "page").then(|| v.parse::<u32>().ok()).flatten()
    })
}

/// Whether a listing has a next page, from what its answer carried: the `x-next-page` header when it is there
/// (empty means the last page), else the `Link` next, else a full page with no paging header at all.
fn decide_next(
    x_next: Option<String>,
    link: Option<String>,
    has_link: bool,
    asked: PageRequest,
    got: usize,
) -> Result<Option<PageRequest>> {
    if let Some(x) = x_next {
        return Ok(x
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .map(|page| PageRequest {
                page,
                per_page: asked.per_page,
            }));
    }
    // Only the page number is taken from a `Link` next; the next request is built on the API base, so the
    // target's origin does not matter and is never requested.
    if let Some(url) = link {
        return Ok(Some(PageRequest {
            page: link_page(&url).unwrap_or(asked.page + 1),
            per_page: asked.per_page,
        }));
    }
    if has_link {
        return Ok(None);
    }
    if asked.per_page > 0 && got >= asked.per_page as usize {
        return Ok(Some(PageRequest {
            page: asked.page + 1,
            per_page: asked.per_page,
        }));
    }
    Ok(None)
}

/// The paging headers of `answer`, taken before the answer is read as JSON.
fn paging_of(answer: &crate::http::Response) -> (Option<String>, Option<String>, bool) {
    (
        answer.header("x-next-page").map(str::to_owned),
        answer.next_link(),
        answer.header("link").is_some(),
    )
}

fn list_of<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| Error::Answer(format!("{what} is not a list")))
}

impl Face for Gitlab {
    fn forge(&self) -> &Forge {
        &self.rest.forge
    }

    fn whoami(&self) -> Step<User> {
        Step::send(self.rest.get("/user"), |answer| {
            let v = rest::json(answer, &[200])?;
            let login = v
                .get("username")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| Error::Answer("no username".into()))?;
            let opt = |k: &str| {
                v.get(k)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            Ok(Step::done(User {
                login,
                id: rest::number(&v, "id")?,
                name: opt("name"),
                email: opt("email"),
            }))
        })
    }

    fn repositories(&self, page: PageRequest) -> Step<Page<Repository>> {
        let base = self.rest.forge.base.clone();
        let path = paged("/projects?membership=true&simple=true", page);
        Step::send(self.rest.get(&path), move |answer| {
            let (x_next, link, has_link) = paging_of(&answer);
            let value = rest::json(answer, &[200])?;
            let list = list_of(&value, "a listing of projects")?;
            let items = list
                .iter()
                .map(|v| repository(v, &base))
                .collect::<Result<Vec<_>>>()?;
            let next = decide_next(x_next, link, has_link, page, items.len())?;
            Ok(Step::done(Page { items, next }))
        })
    }

    fn repository(&self, repo: &RepoId) -> Step<Option<Repository>> {
        let base = self.rest.forge.base.clone();
        Step::send(self.rest.get(&project_path(repo)), move |answer| {
            rest::optional(answer)?
                .map(|v| repository(&v, &base))
                .transpose()
                .map(Step::done)
        })
    }

    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Step<bool> {
        read_meta(
            self.rest.clone(),
            repo.clone(),
            path.trim_start_matches('/').to_owned(),
            rev.to_owned(),
        )
        .map(|held| held.is_some())
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Vec<u8>>> {
        let path = path.trim_start_matches('/');
        let at = format!(
            "{}/repository/files/{}/raw?ref={}",
            project_path(repo),
            encode(path),
            encode(rev)
        );
        Step::send(self.rest.get(&at), |answer| match answer.status {
            200 => Ok(Step::done(Some(answer.body))),
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn commit_files(&self, repo: &RepoId, commit: &NewCommit) -> Step<CommitWrite> {
        if let Some(want) = &commit.expected_head {
            if let Err(error) = check_sha(want) {
                return Step::fail(error);
            }
        }
        if let Err(error) = check_ref_name(&commit.branch) {
            return Step::fail(error);
        }
        if let Some(base) = &commit.base_if_absent {
            if let Err(error) = check_ref_name(base) {
                return Step::fail(error);
            }
        }
        if commit.changes.is_empty() {
            return Step::fail(Error::Invalid("a commit without changes".into()));
        }
        if let Err(error) = check_changes(&commit.changes) {
            return Step::fail(error);
        }
        // GitLab's commit endpoint has no committer field (see this module's doc): a committer that is not the
        // author cannot be sent, so it is refused here, before any request, never dropped silently.
        let mismatch = match (&commit.author, &commit.committer) {
            (Some(author), Some(committer)) => author != committer,
            (None, Some(_)) => true,
            _ => false,
        };
        if mismatch {
            return Step::fail(Error::Invalid(
                "GitLab records no separate committer: a committer differing from the author cannot be sent"
                    .into(),
            ));
        }
        let rest = self.rest.clone();
        let repo = repo.clone();
        let commit = commit.clone();
        branch_head_from(rest.clone(), repo.clone(), commit.branch.clone()).and_then(move |head| {
            match head {
                Some(head_sha) => {
                    // A caller's `expected_head` that the head just read is not already refuses here, before
                    // any path read or POST (the re-check right before the POST is in `commit_post`).
                    if let Err(error) =
                        check_expected_head(&commit.branch, &commit.expected_head, Some(&head_sha))
                    {
                        return Step::fail(error);
                    }
                    let target = CommitTarget {
                        rest,
                        repo,
                        commit: commit.clone(),
                        head: head_sha,
                        exists: true,
                    };
                    commit_reads(target, 0, Vec::new())
                }
                None => match &commit.base_if_absent {
                    None => {
                        // With an `expected_head`, a missing branch is a conflict ("expected head X, found no
                        // branch"), not "no base was given": a caller that retries on Conflict needs that answer.
                        if let Err(error) =
                            check_expected_head(&commit.branch, &commit.expected_head, None)
                        {
                            Step::fail(error)
                        } else {
                            Step::fail(Error::Invalid(format!(
                                "branch {} does not exist and no base was given",
                                commit.branch
                            )))
                        }
                    }
                    Some(base) => {
                        // A caller that checked a head on a branch that is gone now must not land anywhere: no branch is
                        // the head it expected, so with an `expected_head` this is a conflict before the base is read.
                        if let Err(error) =
                            check_expected_head(&commit.branch, &commit.expected_head, None)
                        {
                            return Step::fail(error);
                        }
                        let base = base.clone();
                        let rest2 = rest.clone();
                        let repo2 = repo.clone();
                        let commit2 = commit.clone();
                        branch_head_from(rest2, repo2, base).and_then(move |base_head| {
                            match base_head {
                                Some(head_sha) => {
                                    let target = CommitTarget {
                                        rest,
                                        repo,
                                        commit: commit2,
                                        head: head_sha,
                                        exists: false,
                                    };
                                    commit_reads(target, 0, Vec::new())
                                }
                                None => Step::fail(Error::Invalid(format!(
                                    "branch {} does not exist and base {} does not exist",
                                    commit.branch,
                                    commit.base_if_absent.as_deref().unwrap_or_default()
                                ))),
                            }
                        })
                    }
                },
            }
        })
    }

    fn tag(&self, repo: &RepoId, name: &str) -> Step<Option<Tag>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let at = format!("{}/repository/tags/{}", project_path(repo), encode(name));
        Step::send(self.rest.get(&at), |answer| match answer.status {
            200 => tag(&answer.json()?).map(|t| Step::done(Some(t))),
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
        // A message makes the tag annotated; an empty one is sent as none (a lightweight tag).
        let mut body = json!({"tag_name": name, "ref": target});
        if !message.is_empty() {
            body["message"] = json!(message);
        }
        let request = self.rest.send(
            Method::Post,
            &format!("{}/repository/tags", project_path(repo)),
            Some(&body),
            None,
        );
        Step::send(request, |answer| match answer.status {
            201 => tag(&answer.json()?).map(Step::done),
            // GitLab refuses an existing tag name with 400 "Tag ... already exists".
            400 if rest::says_already_exists(&answer) => {
                Err(Error::Conflict(tag_conflict(&answer)))
            }
            _ => Err(rest::failure(&answer)),
        })
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Step<bool> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let request = self.rest.send(
            Method::Delete,
            &format!("{}/repository/tags/{}", project_path(repo), encode(name)),
            None,
            None,
        );
        Step::send(request, |answer| match answer.status {
            204 => Ok(Step::done(true)),
            404 => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn list_tags(&self, repo: &RepoId, page: PageRequest) -> Step<Page<Tag>> {
        let path = paged(&format!("{}/repository/tags", project_path(repo)), page);
        Step::send(self.rest.get(&path), move |answer| {
            let (x_next, link, has_link) = paging_of(&answer);
            let value = rest::json(answer, &[200])?;
            let list = list_of(&value, "a listing of tags")?;
            let items = list.iter().map(tag).collect::<Result<Vec<_>>>()?;
            let next = decide_next(x_next, link, has_link, page, items.len())?;
            Ok(Step::done(Page { items, next }))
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
            PageRequest::first(PER_PAGE),
            StatusList {
                items: Vec::new(),
                truncated: false,
                total: None,
            },
        )
    }

    fn branch_head(&self, repo: &RepoId, branch: &str) -> Step<Option<String>> {
        branch_head_from(self.rest.clone(), repo.clone(), branch.to_owned())
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Step<Page<PullRequest>> {
        // GitLab has no state for "closed or merged", so `Closed` asks for all and keeps those that are not open:
        // such a page may hold fewer than asked while `next` still names a further one.
        let state = match filter {
            PullFilter::Open => "opened",
            PullFilter::Closed | PullFilter::All => "all",
        };
        let path = paged(
            &format!("{}/merge_requests?state={state}", project_path(repo)),
            page,
        );
        let rest = self.rest.clone();
        let repo = repo.clone();
        Step::send(self.rest.get(&path), move |answer| {
            let (x_next, link, has_link) = paging_of(&answer);
            let value = rest::json(answer, &[200])?;
            let mut list = list_of(&value, "a listing of merge requests")?.clone();
            let next = decide_next(x_next, link, has_link, page, list.len())?;
            if filter == PullFilter::Closed {
                list.retain(|v| !matches!(v["state"].as_str(), Some("opened" | "locked")));
            }
            Ok(
                merge_requests(rest, repo, list, Sides::default(), Vec::new())
                    .map(move |items| Page { items, next }),
            )
        })
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Step<Option<PullRequest>> {
        let at = format!("{}/merge_requests/{number}", project_path(repo));
        let rest = self.rest.clone();
        let repo = repo.clone();
        Step::send(self.rest.get(&at), move |answer| {
            Ok(match rest::optional(answer)? {
                Some(v) => merge_requests(rest, repo, vec![v], Sides::default(), Vec::new())
                    .map(|mut read| read.pop()),
                None => Step::done(None),
            })
        })
    }

    /// GitLab numbers issues apart from merge requests: `number` is an issue's `iid`, and `is_pull` is never set.
    fn issue(&self, repo: &RepoId, number: u64) -> Step<Option<Issue>> {
        let at = format!("{}/issues/{number}", project_path(repo));
        Step::send(self.rest.get(&at), |answer| {
            rest::optional(answer)?
                .map(|v| issue(&v))
                .transpose()
                .map(Step::done)
        })
    }

    fn issue_comments(&self, repo: &RepoId, number: u64) -> Step<Vec<IssueComment>> {
        // A note carries no address of its own: it is an anchor on the issue's page.
        let page_url = format!("{}/-/issues/{number}", self.rest.forge.repository_url(repo));
        notes_from(
            self.rest.clone(),
            format!(
                "{}/issues/{number}/notes?sort=asc&order_by=created_at&activity_filter=only_comments",
                project_path(repo)
            ),
            page_url,
            PageRequest::first(PER_PAGE),
            Vec::new(),
        )
    }

    fn is_ancestor(&self, repo: &RepoId, ancestor: &str, descendant: &str) -> Step<bool> {
        if let Err(error) = check_sha(ancestor).and_then(|()| check_sha(descendant)) {
            return Step::fail(error);
        }
        if ancestor.eq_ignore_ascii_case(descendant) {
            return Step::done(true);
        }
        let at = format!(
            "{}/repository/merge_base?refs%5B%5D={ancestor}&refs%5B%5D={descendant}",
            project_path(repo)
        );
        let ancestor = ancestor.to_owned();
        Step::send(self.rest.get(&at), move |answer| {
            // A commit the project does not hold is an error (404), never "no".
            let value = rest::json(answer, &[200])?;
            if value.is_null() {
                return Ok(Step::done(false));
            }
            Ok(Step::done(
                rest::text(&value, "id")?.eq_ignore_ascii_case(&ancestor),
            ))
        })
    }

    fn wiki_exists(&self, repo: &RepoId) -> Step<bool> {
        let at = format!("{}/wikis", project_path(repo));
        Step::send(self.rest.get(&at), |answer| {
            Ok(Step::done(match rest::optional(answer)? {
                Some(value) => !list_of(&value, "a listing of wiki pages")?.is_empty(),
                None => false,
            }))
        })
    }

    fn tag_verification(&self, repo: &RepoId, name: &str) -> Step<Option<Verification>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let at = format!("{}/repository/tags/{}", project_path(repo), encode(name));
        let signature = format!("{at}/signature");
        let rest = self.rest.clone();
        Step::send(self.rest.get(&at), move |answer| {
            let Some(value) = rest::optional(answer)? else {
                return Ok(Step::done(None));
            };
            // A lightweight tag is the commit itself: nothing was signed.
            let object = rest::text(&value, "target")?;
            if value.pointer("/commit/id").and_then(Value::as_str) == Some(object.as_str()) {
                return Ok(Step::done(None));
            }
            Ok(Step::send(rest.get(&signature), |answer| {
                Ok(Step::done(Some(match rest::optional(answer)? {
                    Some(value) => verification(&value)?,
                    // This endpoint reads X.509 signatures only: an OpenPGP or SSH signature answers 404 as well.
                    None => Verification {
                        verified: false,
                        reason: "GitLab reports no X.509 signature for this tag, and reads no other kind"
                            .into(),
                    },
                })))
            }))
        })
    }

    fn commit_verification(&self, repo: &RepoId, sha: &str) -> Step<Option<Verification>> {
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        let commit = format!("{}/repository/commits/{sha}", project_path(repo));
        let rest = self.rest.clone();
        let signature = format!("{commit}/signature");
        Step::send(self.rest.get(&signature), move |answer| {
            Ok(match rest::optional(answer)? {
                Some(value) => Step::done(Some(verification(&value)?)),
                // 404 is an unsigned commit or no commit at all: the commit itself tells which.
                None => Step::send(rest.get(&commit), |answer| {
                    Ok(Step::done(rest::optional(answer)?.map(|_| Verification {
                        verified: false,
                        reason: "GitLab reports no signature on this commit".into(),
                    })))
                }),
            })
        })
    }

    fn run_jobs(&self, repo: &RepoId, run: u64) -> Step<Option<Vec<Job>>> {
        jobs_from(
            self.rest.clone(),
            format!("{}/pipelines/{run}/jobs", project_path(repo)),
            run,
            PageRequest::first(PER_PAGE),
            Vec::new(),
        )
    }

    fn job_log(&self, repo: &RepoId, job: u64) -> Step<Option<Vec<u8>>> {
        let at = format!("{}/jobs/{job}/trace", project_path(repo));
        Step::send(self.rest.get(&at), |answer| match answer.status {
            200 => Ok(Step::done(Some(answer.body))),
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn branches(&self, repo: &RepoId) -> Step<Vec<Branch>> {
        branches_from(
            self.rest.clone(),
            repo.clone(),
            PageRequest::first(PER_PAGE),
            Vec::new(),
        )
    }

    fn commit(&self, repo: &RepoId, sha: &str) -> Step<Option<Version>> {
        // A full commit id only: a name would resolve to some other commit through this endpoint.
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        let at = format!("{}/repository/commits/{}", project_path(repo), encode(sha));
        Step::send(self.rest.get(&at), |answer| {
            rest::optional(answer)?
                .map(|v| version(&v))
                .transpose()
                .map(Step::done)
        })
    }

    fn resolve(&self, repo: &RepoId, name: &str) -> Step<Option<Resolved>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let rest = self.rest.clone();
        let repo = repo.clone();
        let name = name.to_owned();
        branch_head_from(rest.clone(), repo.clone(), name.clone()).and_then(
            move |head| match head {
                Some(commit) => Step::done(Some(Resolved {
                    commit,
                    branch: Some(name),
                })),
                None => {
                    let at = format!(
                        "{}/repository/commits/{}",
                        project_path(&repo),
                        encode(&name)
                    );
                    Step::send(rest.get(&at), |answer| match answer.status {
                        200 => {
                            let value = answer.json()?;
                            Ok(Step::done(Some(Resolved {
                                commit: rest::text(&value, "id")?,
                                branch: None,
                            })))
                        }
                        404 => Ok(Step::done(None)),
                        _ => Err(rest::failure(&answer)),
                    })
                }
            },
        )
    }

    fn tree(&self, repo: &RepoId, commit: &str) -> Step<Vec<TreeFile>> {
        if let Err(error) = check_sha(commit) {
            return Step::fail(error);
        }
        tree_from(
            self.rest.clone(),
            repo.clone(),
            commit.to_owned(),
            PageRequest::first(PER_PAGE),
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
        if let Err(error) = check_ref_name(rev) {
            return Step::fail(error);
        }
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
            PageRequest::first(PER_PAGE),
            Vec::new(),
        )
    }

    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Step<(Request, Pointer)> {
        lfs::download(&self.rest.forge, self.rest.token().cloned(), repo, pointer)
    }

    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
        lfs::upload(&self.rest.forge, self.rest.token().cloned(), repo, bytes)
    }
}

/// One project answer as [`Repository`]. `base` is the forge's web address, used only when the forge leaves a
/// link out (a `simple=true` listing may): the web page is then the project's own path below the base, and the
/// clone address the same path with `.git`. Permission is the best access level over the project and its group
/// (10 guest, 20 reporter, 30 developer, 40 maintainer, 50 owner): read from guest, write from developer,
/// administer from owner; no level sent reads as none known.
fn repository(v: &Value, base: &str) -> Result<Repository> {
    let full = rest::text(v, "path_with_namespace")?;
    let id = RepoId::parse(&full)?;
    let level = ["project_access", "group_access"]
        .iter()
        .filter_map(|slot| v.pointer(&format!("/permissions/{slot}/access_level")))
        .filter_map(Value::as_u64)
        .max()
        .unwrap_or(0);
    let pick = |keys: &[&str]| {
        keys.iter()
            .filter_map(|k| v.get(*k).and_then(Value::as_str))
            .find(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let web_url = pick(&["web_url"]).unwrap_or_else(|| format!("{base}/{}", encode_path(&full)));
    let clone_url = pick(&["http_url_to_repo", "clone_url", "ssh_url_to_repo"])
        .unwrap_or_else(|| format!("{web_url}.git"));
    Ok(Repository {
        id,
        private: v
            .get("visibility")
            .and_then(Value::as_str)
            .is_some_and(|s| s != "public"),
        archived: rest::flag(v, "archived"),
        empty: rest::flag(v, "empty_repo"),
        default_branch: rest::text_or_empty(v, "default_branch"),
        description: rest::text_or_empty(v, "description"),
        web_url,
        clone_url,
        permission: Permission {
            read: level >= 10,
            write: level >= 30,
            admin: level >= 50,
        },
    })
}

/// What the metadata of one path held: its blob id, and its bytes when the answer carried them.
#[derive(Clone)]
struct MetaHeld {
    blob_id: String,
    bytes: Option<Vec<u8>>,
    last_commit_id: Option<String>,
}

/// The file metadata of `path` at `rev` (`repository/files/:path?ref=`): its `blob_id` and base64 `content`.
/// `None` when the forge answers 404 (no such file).
fn read_meta(rest: Rest, repo: RepoId, path: String, rev: String) -> Step<Option<MetaHeld>> {
    let at = format!(
        "{}/repository/files/{}?ref={}",
        project_path(&repo),
        encode(&path),
        encode(&rev)
    );
    Step::send(rest.get(&at), |answer| match answer.status {
        404 => Ok(Step::done(None)),
        200 => {
            let value = answer.json()?;
            let blob_id = rest::text(&value, "blob_id")?;
            let bytes = match value.get("content").and_then(Value::as_str) {
                Some(content) => Some(
                    crate::url::base64_decode(content)
                        .ok_or_else(|| Error::Answer("a file's content is not base64".into()))?,
                ),
                None => None,
            };
            let last_commit_id = value
                .get("last_commit_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Ok(Step::done(Some(MetaHeld {
                blob_id,
                bytes,
                last_commit_id,
            })))
        }
        _ => Err(rest::failure(&answer)),
    })
}

/// The head commit of `branch`; `None` when there is no such branch.
fn branch_head_from(rest: Rest, repo: RepoId, branch: String) -> Step<Option<String>> {
    if let Err(error) = check_ref_name(&branch) {
        return Step::fail(error);
    }
    let at = format!(
        "{}/repository/branches/{}",
        project_path(&repo),
        encode(&branch)
    );
    Step::send(rest.get(&at), |answer| {
        let Some(value) = rest::optional(answer)? else {
            return Ok(Step::done(None));
        };
        value
            .pointer("/commit/id")
            .and_then(Value::as_str)
            .map(|id| Step::done(Some(id.to_owned())))
            .ok_or_else(|| Error::Answer("a branch without its commit".into()))
    })
}

fn branches_from(
    rest: Rest,
    repo: RepoId,
    page: PageRequest,
    mut all: Vec<Branch>,
) -> Step<Vec<Branch>> {
    if page.page > BRANCH_PAGES {
        return Step::fail(Error::Answer(format!(
            "a repository with more than {} branches",
            BRANCH_PAGES * PER_PAGE
        )));
    }
    let path = paged(
        &format!("{}/repository/branches", project_path(&repo)),
        page,
    );
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        let (x_next, link, has_link) = paging_of(&answer);
        let value = rest::json(answer, &[200])?;
        let list = list_of(&value, "a listing of branches")?;
        let got: Vec<Branch> = list.iter().map(branch).collect::<Result<_>>()?;
        let next = decide_next(x_next, link, has_link, page, got.len())?;
        Ok(Step::done((got, next)))
    })
    .and_then(move |(got, next)| {
        all.extend(got);
        match next {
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
        head: commit
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Answer("a branch without its commit id".into()))?
            .to_owned(),
    })
}

fn tree_from(
    rest: Rest,
    repo: RepoId,
    commit: String,
    page: PageRequest,
    mut all: Vec<TreeFile>,
) -> Step<Vec<TreeFile>> {
    if page.page > TREE_PAGES {
        return Step::fail(Error::Answer(format!(
            "a tree with more than {} entries",
            TREE_PAGES * PER_PAGE
        )));
    }
    let path = paged(
        &format!(
            "{}/repository/tree?ref={}&recursive=true",
            project_path(&repo),
            encode(&commit)
        ),
        page,
    );
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        let (x_next, link, has_link) = paging_of(&answer);
        let value = rest::json(answer, &[200])?;
        let list = list_of(&value, "a tree listing")?;
        let mut got = Vec::new();
        for entry in list {
            if entry.get("type").and_then(Value::as_str) == Some("blob") {
                got.push(TreeFile {
                    path: rest::text_or_empty(entry, "path"),
                    size: entry.get("size").and_then(Value::as_u64),
                    sha: entry.get("id").and_then(Value::as_str).map(str::to_owned),
                    mode: mode_of(entry),
                });
            }
        }
        let next = decide_next(x_next, link, has_link, page, list.len())?;
        all.extend(got);
        Ok(Step::done((all, next)))
    })
    .and_then(move |(all, next)| match next {
        Some(next) => tree_from(rest, repo, commit, next, all),
        None => Step::done(all),
    })
}

/// A tree entry's mode (`100644`, `100755`, ...), as a string whether the forge sends it as one or as a number.
fn mode_of(entry: &Value) -> Option<String> {
    entry
        .get("mode")
        .and_then(|m| {
            m.as_str()
                .map(str::to_owned)
                .or_else(|| m.as_u64().map(|n| n.to_string()))
        })
        .filter(|s| !s.is_empty())
}

fn history_from(
    rest: Rest,
    repo: RepoId,
    rev: String,
    path: String,
    limit: Option<usize>,
    page: PageRequest,
    mut all: Vec<Version>,
) -> Step<Vec<Version>> {
    if limit.is_some_and(|want| all.len() >= want) {
        if let Some(want) = limit {
            all.truncate(want);
        }
        return Step::done(all);
    }
    if page.page > HISTORY_PAGES {
        return Step::fail(Error::Answer(format!(
            "a history with more than {} commits",
            HISTORY_PAGES * PER_PAGE
        )));
    }
    let mut at = format!(
        "{}/repository/commits?ref_name={}",
        project_path(&repo),
        encode(&rev)
    );
    if !path.is_empty() {
        at = format!("{at}&path={}", encode(&path));
    }
    let at = paged(&at, page);
    let request = rest.get(&at);
    Step::send(request, move |answer| {
        let (x_next, link, has_link) = paging_of(&answer);
        let value = rest::json(answer, &[200])?;
        let list = list_of(&value, "a history that is not a list")?;
        let mut got = Vec::new();
        for item in list {
            got.push(version(item)?);
        }
        let next = decide_next(x_next, link, has_link, page, got.len())?;
        Ok(Step::done((got, next)))
    })
    .and_then(move |(got, next)| {
        all.extend(got);
        if limit.is_some_and(|want| all.len() >= want) {
            if let Some(want) = limit {
                all.truncate(want);
            }
            return Step::done(all);
        }
        match next {
            Some(next) => history_from(rest, repo, rev, path, limit, next, all),
            None => Step::done(all),
        }
    })
}

fn version(v: &Value) -> Result<Version> {
    let subject_of = |key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let mut subject = subject_of("title");
    if subject.is_empty() {
        subject = subject_of("message");
    }
    Ok(Version {
        commit: v
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Answer("a commit without its id".into()))?
            .to_owned(),
        // The author date: when the change was made, as `git log` shows it.
        date: ["authored_date", "committed_date"]
            .iter()
            .filter_map(|k| v.get(*k).and_then(Value::as_str))
            .find(|s| !s.is_empty())
            .unwrap_or_default()
            .to_owned(),
        subject,
        author: rest::text_or_empty(v, "author_name"),
    })
}

// ----- commit_files -----

/// Where a `commit_files` chain writes: the head commit the paths were read at (the branch's, or the base's for a
/// new branch) and whether the branch exists. `last_commit_id` on every update and delete is each file's own
/// last-touching commit (see `HeldChange`).
#[derive(Clone)]
struct CommitTarget {
    rest: Rest,
    repo: RepoId,
    commit: NewCommit,
    head: String,
    exists: bool,
}

/// One change and what the fresh read of its path at the head found.
#[derive(Clone)]
struct HeldChange {
    path: String,
    wanted: Option<Vec<u8>>,
    blob_id: Option<String>,
    held_bytes: Option<Vec<u8>>,
    last_commit_id: Option<String>,
}

fn commit_reads(target: CommitTarget, at: usize, mut helds: Vec<HeldChange>) -> Step<CommitWrite> {
    if at == target.commit.changes.len() {
        let pending: Vec<HeldChange> = helds
            .iter()
            .filter(
                |held| match (&held.wanted, &held.blob_id, &held.held_bytes) {
                    (Some(want), _, Some(got)) => want != got,
                    // Bytes not carried by the metadata answer cannot prove a write already true: it is sent.
                    (Some(_), _, None) => true,
                    (None, Some(_), _) => true,
                    (None, None, _) => false,
                },
            )
            .cloned()
            .collect();
        if pending.is_empty() {
            return Step::done(CommitWrite::Unchanged);
        }
        return commit_modes(target, pending);
    }
    let change = &target.commit.changes[at];
    let path = change.path().to_owned();
    let wanted = match change {
        Change::Write { content, .. } => Some(content.clone()),
        Change::Delete { .. } => None,
    };
    let expected = change.expected().clone();
    let next_target = target.clone();
    read_meta(
        target.rest.clone(),
        target.repo.clone(),
        path.clone(),
        target.head.clone(),
    )
    .and_then(move |held| {
        // The caller's expected version, when given, is checked against this fresh read before anything is
        // written and before the change is judged already true: a stale expectation conflicts even then, and no
        // POST is sent.
        if let Err(error) =
            check_expected(&path, &expected, held.as_ref().map(|h| h.blob_id.as_str()))
        {
            return Step::fail(error);
        }
        helds.push(HeldChange {
            path,
            wanted,
            blob_id: held.as_ref().map(|h| h.blob_id.clone()),
            held_bytes: held.as_ref().and_then(|h| h.bytes.clone()),
            last_commit_id: held.and_then(|h| h.last_commit_id),
        });
        commit_reads(next_target, at + 1, helds)
    })
}

/// The parent folder of `path` (`a/b` for `a/b/run.sh`, empty at the root).
fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(at) => path[..at].to_owned(),
        None => String::new(),
    }
}

/// Fill in the executable bit of each pending update from its tree entry (the file metadata carries no mode):
/// the parent folder of each updated path is listed once per call, and an update whose path the listing does
/// not hold is an error rather than a silently flattened mode. Creates and deletes need no mode.
fn commit_modes(target: CommitTarget, pending: Vec<HeldChange>) -> Step<CommitWrite> {
    let mut dirs: Vec<String> = Vec::new();
    for held in &pending {
        if held.wanted.is_some() && held.blob_id.is_some() {
            let dir = parent_of(&held.path);
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    mode_dirs(ModeDirs {
        target,
        pending,
        dirs,
        at: 0,
        modes: BTreeMap::new(),
    })
}

struct ModeDirs {
    target: CommitTarget,
    pending: Vec<HeldChange>,
    dirs: Vec<String>,
    at: usize,
    modes: BTreeMap<String, String>,
}

fn mode_dirs(mut state: ModeDirs) -> Step<CommitWrite> {
    if state.at == state.dirs.len() {
        let ModeDirs {
            target,
            pending,
            modes,
            ..
        } = state;
        // An update whose tree mode is neither `100644` nor `100755` (a symlink `120000`, a submodule
        // `160000`, ...) is refused before any POST, as Forgejo does: it cannot be kept by an update.
        // An entry without a mode never gets here: the listing step refuses an update whose entry carries none.
        for held in &pending {
            if held.wanted.is_some() && held.blob_id.is_some() {
                if let Some(mode) = modes.get(&held.path) {
                    if mode != "100644" && mode != "100755" {
                        return Step::fail(Error::FileMode {
                            path: held.path.clone(),
                            mode: mode.clone(),
                        });
                    }
                }
            }
        }
        return commit_post(target, pending, modes);
    }
    let dir = state.dirs[state.at].clone();
    let updates: Vec<String> = state
        .pending
        .iter()
        .filter(|held| {
            held.wanted.is_some() && held.blob_id.is_some() && parent_of(&held.path) == dir
        })
        .map(|held| held.path.clone())
        .collect();
    dir_entries(
        state.target.rest.clone(),
        state.target.repo.clone(),
        state.target.head.clone(),
        dir,
        PageRequest::first(PER_PAGE),
        Vec::new(),
    )
    .and_then(move |entries| {
        for path in &updates {
            match entries.iter().find(|(p, m)| p == path && m.is_some()) {
                Some((_, mode)) => {
                    state.modes.insert(path.clone(), mode.clone().unwrap());
                }
                None => {
                    return Step::fail(Error::Answer(format!(
                        "the tree listing of the parent folder does not hold {path}, whose mode an update needs"
                    )))
                }
            }
        }
        state.at += 1;
        mode_dirs(state)
    })
}

/// The (path, mode) entries of one folder at `head`, every page of it (bounded like `tree`).
fn dir_entries(
    rest: Rest,
    repo: RepoId,
    head: String,
    dir: String,
    page: PageRequest,
    mut all: Vec<(String, Option<String>)>,
) -> Step<Vec<(String, Option<String>)>> {
    if page.page > TREE_PAGES {
        return Step::fail(Error::Answer(format!(
            "a folder with more than {} entries",
            TREE_PAGES * PER_PAGE
        )));
    }
    let mut at = format!(
        "{}/repository/tree?ref={}",
        project_path(&repo),
        encode(&head)
    );
    if !dir.is_empty() {
        at = format!("{at}&path={}", encode(&dir));
    }
    let at = paged(&at, page);
    Step::send(rest.get(&at), move |answer| {
        let (x_next, link, has_link) = paging_of(&answer);
        let value = rest::json(answer, &[200])?;
        let list = list_of(&value, "a tree listing")?;
        let mut got = Vec::new();
        for entry in list {
            got.push((rest::text_or_empty(entry, "path"), mode_of(entry)));
        }
        let next = decide_next(x_next, link, has_link, page, got.len())?;
        all.extend(got);
        Ok(Step::done((all, next)))
    })
    .and_then(move |(all, next)| match next {
        Some(next) => dir_entries(rest, repo, head, dir, next, all),
        None => Step::done(all),
    })
}

/// The `last_commit_id` an update or delete sends: the file's own last commit, or, when the files answer
/// carried none, the head the path was read at (GitLab compares the last commit touching the path as of
/// either id, `app/services/files/base_service.rb` `file_has_changed?`), so the check is never skipped.
fn guard_id<'a>(held: &'a HeldChange, head: &'a str) -> &'a str {
    held.last_commit_id.as_deref().unwrap_or(head)
}

fn update_action(
    held: &HeldChange,
    head: &str,
    bytes: &[u8],
    modes: &BTreeMap<String, String>,
) -> Value {
    json!({
        "action": "update", "file_path": held.path,
        "content": crate::url::base64(bytes), "encoding": "base64",
        "execute_filemode": modes.get(&held.path).is_some_and(|m| m == "100755"),
        "last_commit_id": guard_id(held, head)
    })
}

fn delete_action(held: &HeldChange, head: &str) -> Value {
    json!({"action": "delete", "file_path": held.path, "last_commit_id": guard_id(held, head)})
}

/// Post the changes still to do as the one commit. Every update and delete carries its file's
/// `last_commit_id` (the last commit that touched that path, from the files answer), so GitLab refuses the
/// commit if that file changed in between; a create sends none. An update carries `execute_filemode` from
/// its tree entry; a create is not executable (no key, GitLab's default).
///
/// An `expected_head` on an existing branch cannot be sent to this endpoint as a precondition: GitLab does
/// have a `target_sha` race guard below the API (`lib/gitlab/git/repository.rb` passes it to Gitaly's
/// `user_commit_files`, "Used to prevent races in updates between different clients"), and
/// `app/services/files/multi_service.rb` forwards `target_sha: params[:target_sha]`; but the REST
/// endpoint never lets a caller set it. `lib/api/commits.rb` keeps only
/// `COMMIT_ATTRS = %i[branch commit_message actions start_branch start_sha start_project author_email author_name stats force]` and `filter_commits_attrs!` does `attrs.slice!(*COMMIT_ATTRS)`, so a
/// sent `target_sha` is dropped before `Files::MultiService` is built. So the driver re-reads the head
/// right before the POST and refuses on a difference (see the `expected_head` arm in this function); the
/// window that remains is between that re-read and the commit landing, in which a head that moves can
/// still be landed on. Each written file keeps its per-file `last_commit_id` guard regardless.
fn commit_post(
    target: CommitTarget,
    pending: Vec<HeldChange>,
    modes: BTreeMap<String, String>,
) -> Step<CommitWrite> {
    let CommitTarget {
        rest,
        repo,
        commit,
        head,
        exists,
    } = target;
    let mut actions = Vec::new();
    for held in &pending {
        let action = match (&held.wanted, &held.blob_id) {
            (Some(bytes), None) => json!({
                "action": "create", "file_path": held.path,
                "content": crate::url::base64(bytes), "encoding": "base64"
            }),
            (Some(bytes), Some(_)) => update_action(held, &head, bytes, &modes),
            (None, Some(_)) => delete_action(held, &head),
            (None, None) => continue,
        };
        actions.push(action);
    }
    let mut body = json!({
        "branch": commit.branch,
        "commit_message": commit.message,
        "actions": actions,
    });
    if !exists {
        // `base_if_absent` was taken above, so the branch is created from it.
        if let Some(base) = &commit.base_if_absent {
            body["start_branch"] = json!(base);
        }
    }
    // No author keys when `author` is `None`: GitLab then records the account behind the credential. A committer
    // equal to the author takes this same one identity (see this module's doc); a differing one was refused.
    if let Some(author) = &commit.author {
        body["author_name"] = json!(author.name);
        body["author_email"] = json!(author.email);
    }
    // With an `expected_head` on an existing branch, the head is re-read right before this POST and
    // compared (see `commit_post`); with none, or when creating the branch, the POST goes now.
    if exists && commit.expected_head.is_some() {
        let want = commit.expected_head.clone().unwrap();
        let branch = commit.branch.clone();
        return branch_head_from(rest.clone(), repo.clone(), commit.branch.clone()).and_then(
            move |now| {
                if now.as_deref() == Some(want.as_str()) {
                    commit_post_now(rest, repo, body)
                } else {
                    Step::fail(Error::Conflict(format!(
                        "{branch}: expected head {want}, found {}",
                        now.as_deref().unwrap_or("no branch")
                    )))
                }
            },
        );
    }
    commit_post_now(rest, repo, body)
}

/// POST one built commits body to `POST /repository/commits`: a 409 is [`Error::Conflict`], as is a 400
/// that says a file is gone or duplicated; the new commit is the answer's id.
fn commit_post_now(rest: Rest, repo: RepoId, body: Value) -> Step<CommitWrite> {
    let request = rest.send(
        Method::Post,
        &format!("{}/repository/commits", project_path(&repo)),
        Some(&body),
        None,
    );
    Step::send(request, move |answer| match answer.status {
        200 | 201 => {
            let value = answer.json()?;
            let id = rest::text(&value, "id")?;
            Ok(Step::done(CommitWrite::Committed { commit: id }))
        }
        409 => Err(Error::Conflict(commit_conflict(&answer))),
        400 if says_gone_or_duplicate(&answer) => Err(Error::Conflict(commit_conflict(&answer))),
        _ => Err(rest::failure(&answer)),
    })
}

/// One tag as GitLab writes it: its name, its commit's id, and its message (empty for a lightweight tag).
fn tag(v: &Value) -> Result<Tag> {
    Ok(Tag {
        name: rest::text(v, "name")?,
        sha: v
            .pointer("/commit/id")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Answer("a tag without its commit".into()))?
            .to_owned(),
        message: rest::text_or_empty(v, "message").trim_end().to_owned(),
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

/// Whether a 400 answer says, in the words GitLab uses, that a file already exists or does not exist.
fn says_gone_or_duplicate(answer: &crate::http::Response) -> bool {
    let text = String::from_utf8_lossy(&answer.body).to_lowercase();
    text.contains("already exists")
        || text.contains("doesn't exist")
        || text.contains("does not exist")
        || text.contains("file has changed since")
}

/// The forge's message for a refused commit, as [`rest::failure`] reads it.
fn commit_conflict(answer: &crate::http::Response) -> String {
    match rest::failure(answer) {
        Error::Forbidden(message) => message,
        Error::Status { body, .. } => body,
        other => other.to_string(),
    }
}

/// Every status of a commit (`all=true`: every update, not the latest of each name), newest first. Past the page bound
/// the list is marked truncated. The sort is asked of the forge (GitLab 17.9 on) and applied again here, because an
/// older GitLab ignores it.
fn statuses_from(
    rest: Rest,
    repo: RepoId,
    sha: String,
    page: PageRequest,
    mut list: StatusList,
) -> Step<StatusList> {
    if page.page > STATUS_PAGES {
        list.truncated = true;
        return Step::done(sorted_newest_first(list));
    }
    let path = paged(
        &format!(
            "{}/repository/commits/{sha}/statuses?all=true&order_by=id&sort=desc",
            project_path(&repo)
        ),
        page,
    );
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        let total = answer
            .header("x-total")
            .and_then(|value| value.trim().parse::<u64>().ok());
        let (x_next, link, has_link) = paging_of(&answer);
        let value = rest::json(answer, &[200])?;
        let got: Vec<CommitStatus> = list_of(&value, "a listing of commit statuses")?
            .iter()
            .map(status)
            .collect::<Result<_>>()?;
        let next = decide_next(x_next, link, has_link, page, got.len())?;
        Ok(Step::done((got, next, total)))
    })
    .and_then(move |(got, next, total)| {
        list.items.extend(got);
        list.total = list.total.or(total);
        match next {
            Some(next) => statuses_from(rest, repo, sha, next, list),
            None => Step::done(sorted_newest_first(list)),
        }
    })
}

fn sorted_newest_first(mut list: StatusList) -> StatusList {
    list.items.sort_by_key(|s| std::cmp::Reverse(s.id));
    list
}

/// One commit status as GitLab writes it: `name` is the context. A job still to run or running is `Pending`, a canceled
/// one is `Error` (it did not pass); a failure GitLab is told to allow (`allow_failure`) is still a `Failure` here.
fn status(v: &Value) -> Result<CommitStatus> {
    let context = rest::text(v, "name")?;
    let word = rest::text(v, "status")?;
    let state = match word.as_str() {
        "success" => StatusState::Success,
        "failed" => StatusState::Failure,
        "canceled" => StatusState::Error,
        "skipped" => StatusState::Skipped,
        "created"
        | "pending"
        | "running"
        | "manual"
        | "scheduled"
        | "preparing"
        | "canceling"
        | "waiting_for_resource"
        | "waiting_for_callback" => StatusState::Pending,
        other => {
            return Err(Error::Answer(format!(
                "unknown status state \"{other}\" on context {context}"
            )))
        }
    };
    Ok(CommitStatus {
        id: v.get("id").and_then(Value::as_i64),
        state,
        context,
        description: rest::text_or_empty(v, "description"),
        target_url: v
            .get("target_url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        created: rest::text_or_empty(v, "created_at"),
    })
}

/// What the merge requests of one call still need from the forge: the paths of the projects a source branch lives in,
/// and the commit each target branch is at (`None` in a map: the forge does not have it).
#[derive(Default)]
struct Sides {
    projects: BTreeMap<u64, Option<RepoId>>,
    heads: BTreeMap<String, Option<String>>,
}

/// Read `list` into pull requests in order, asking the forge once for each fork and each target branch named.
/// `base.sha` is the target branch's head as read now (a listing names none), empty when the branch is gone.
// The insert happens in a later step, when the answer has come: there is no entry to fill in place.
#[allow(clippy::map_entry)]
fn merge_requests(
    rest: Rest,
    repo: RepoId,
    list: Vec<Value>,
    mut sides: Sides,
    mut read: Vec<PullRequest>,
) -> Step<Vec<PullRequest>> {
    let Some(v) = list.get(read.len()) else {
        return Step::done(read);
    };
    let source = v["source_project_id"].as_u64();
    if let Some(id) = source.filter(|id| Some(*id) != v["target_project_id"].as_u64()) {
        if !sides.projects.contains_key(&id) {
            let request = rest.get(&format!("/projects/{id}"));
            return Step::send(request, move |answer| {
                // A fork the credential cannot see is a side whose repository is unknown.
                let path = rest::optional(answer)?
                    .map(|p| RepoId::parse(&rest::text(&p, "path_with_namespace")?))
                    .transpose()?;
                sides.projects.insert(id, path);
                Ok(merge_requests(rest, repo, list, sides, read))
            });
        }
    }
    let branch = match rest::text(v, "target_branch") {
        Ok(branch) => branch,
        Err(error) => return Step::fail(error),
    };
    if !sides.heads.contains_key(&branch) {
        return branch_head_from(rest.clone(), repo.clone(), branch.clone()).and_then(
            move |head| {
                sides.heads.insert(branch, head);
                merge_requests(rest, repo, list, sides, read)
            },
        );
    }
    let head_repo = source.and_then(|id| {
        if Some(id) == v["target_project_id"].as_u64() {
            Some(repo.clone())
        } else {
            sides.projects.get(&id).cloned().flatten()
        }
    });
    let base_sha = sides.heads.get(&branch).cloned().flatten();
    match merge_request(v, &repo, head_repo, base_sha.unwrap_or_default()) {
        Ok(pull) => read.push(pull),
        Err(error) => return Step::fail(error),
    }
    merge_requests(rest, repo, list, sides, read)
}

fn merge_request(
    v: &Value,
    repo: &RepoId,
    head_repo: Option<RepoId>,
    base_sha: String,
) -> Result<PullRequest> {
    let state = match rest::text(v, "state")?.as_str() {
        // `locked` is a merge request GitLab is merging right now.
        "opened" | "locked" => PullState::Open,
        "merged" => PullState::Merged,
        "closed" => PullState::Closed,
        other => {
            return Err(Error::Answer(format!(
                "unknown merge request state \"{other}\""
            )))
        }
    };
    Ok(PullRequest {
        number: rest::number(v, "iid")?,
        title: rest::text(v, "title")?,
        body: rest::text_or_empty(v, "description"),
        state,
        draft: rest::flag(v, "draft"),
        author: v["author"]["username"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        head: PullSide {
            branch: rest::text(v, "source_branch")?,
            sha: rest::text_or_empty(v, "sha"),
            repo: head_repo,
        },
        base: PullSide {
            branch: rest::text(v, "target_branch")?,
            sha: base_sha,
            repo: Some(repo.clone()),
        },
        web_url: rest::text(v, "web_url")?,
    })
}

fn issue(v: &Value) -> Result<Issue> {
    let state = match rest::text(v, "state")?.as_str() {
        "opened" => IssueState::Open,
        "closed" => IssueState::Closed,
        other => return Err(Error::Answer(format!("unknown issue state \"{other}\""))),
    };
    let labels = v
        .get("labels")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Answer("an issue without labels".into()))?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok(Issue {
        number: rest::number(v, "iid")?,
        title: rest::text(v, "title")?,
        body: rest::text_or_empty(v, "description"),
        state,
        author: v["author"]["username"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        labels,
        is_pull: false,
        web_url: rest::text(v, "web_url")?,
    })
}

/// Every comment of an issue, oldest first; the forge's own notes (`system`) are left out. More than
/// [`COMMENTS`] is an error, never a cut list.
fn notes_from(
    rest: Rest,
    path: String,
    page_url: String,
    page: PageRequest,
    mut all: Vec<IssueComment>,
) -> Step<Vec<IssueComment>> {
    let request = rest.get(&paged(&path, page));
    Step::send(request, move |answer| {
        let (x_next, link, has_link) = paging_of(&answer);
        let value = rest::json(answer, &[200])?;
        let list = list_of(&value, "a listing of notes")?;
        let next = decide_next(x_next, link, has_link, page, list.len())?;
        for note in list.iter().filter(|n| !rest::flag(n, "system")) {
            let id = rest::number(note, "id")?;
            all.push(IssueComment {
                id,
                author: note["author"]["username"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                body: rest::text_or_empty(note, "body"),
                created: rest::text_or_empty(note, "created_at"),
                web_url: format!("{page_url}#note_{id}"),
            });
        }
        // A full page with a further one past the bound is refused as well: it may hold more comments.
        if all.len() > COMMENTS || (next.is_some() && page.page > (COMMENTS as u32 / PER_PAGE)) {
            return Err(Error::Answer(format!(
                "an issue with more than {COMMENTS} comments"
            )));
        }
        Ok(match next {
            Some(next) => notes_from(rest, path, page_url, next, all),
            None => Step::done(all),
        })
    })
}

/// What GitLab says of a signature: verified only for its word `verified`.
fn verification(v: &Value) -> Result<Verification> {
    let status = rest::text(v, "verification_status")?;
    // The tag endpoint names `signature_type` too; a commit's answer always does.
    let kind = rest::text_or_empty(v, "signature_type");
    Ok(Verification {
        verified: status == "verified",
        reason: format!("{kind} signature: {status}")
            .trim_start()
            .to_owned(),
    })
}

/// The jobs of a pipeline, `None` when the forge does not find it.
fn jobs_from(
    rest: Rest,
    path: String,
    run: u64,
    page: PageRequest,
    mut all: Vec<Job>,
) -> Step<Option<Vec<Job>>> {
    if page.page > JOB_PAGES {
        return Step::fail(Error::Answer(format!(
            "a pipeline with more than {} jobs",
            JOB_PAGES * PER_PAGE
        )));
    }
    let request = rest.get(&paged(&path, page));
    Step::send(request, move |answer| {
        if answer.status == 404 && page.page == 1 {
            return Ok(Step::done(None));
        }
        let (x_next, link, has_link) = paging_of(&answer);
        let value = rest::json(answer, &[200])?;
        let list = list_of(&value, "a listing of jobs")?;
        let next = decide_next(x_next, link, has_link, page, list.len())?;
        for job in list {
            all.push(Job {
                id: rest::number(job, "id")?,
                run,
                name: rest::text(job, "name")?,
                status: job_status(&rest::text(job, "status")?),
                attempt: None,
                handle: String::new(),
                runs_on: job
                    .get("tag_list")
                    .and_then(serde_json::Value::as_array)
                    .map(|l| {
                        l.iter()
                            .filter_map(|t| t.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }
        Ok(match next {
            Some(next) => jobs_from(rest, path, run, next, all),
            None => Step::done(Some(all)),
        })
    })
}

/// GitLab's job words as this crate's; a word it does not know is kept.
fn job_status(word: &str) -> RunStatus {
    match word {
        "success" => RunStatus::Success,
        "failed" => RunStatus::Failure,
        "canceled" => RunStatus::Cancelled,
        "skipped" => RunStatus::Skipped,
        "running" | "canceling" => RunStatus::Running,
        "created"
        | "pending"
        | "preparing"
        | "scheduled"
        | "waiting_for_resource"
        | "waiting_for_callback" => RunStatus::Waiting,
        "manual" => RunStatus::Blocked,
        other => RunStatus::Other(other.to_owned()),
    }
}
