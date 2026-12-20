//! The driver for Forgejo and Gitea (`/api/v1`).
use crate::actions::{Job, NewDispatch, Run, RunFilter};
use crate::api::Token;
use crate::face::Face;
use crate::forge::Forge;
use crate::http::{Method, Request};
use crate::lfs::{self, Pointer};
use crate::model::*;
use crate::rest::{self, repo_path, Rest};
use crate::step::Step;
use crate::url::{encode, encode_path};
use crate::{Error, Result};
use serde_json::{json, Value};

const HEADERS: &[(&str, &str)] = &[("Accept", "application/json")];

/// The most pages of a commit's statuses read (Forgejo answers 50 a page).
const STATUS_PAGES: u32 = 20;

/// The most pages of an issue's comments read (50 a page): 1000 comments. More is an error, not a cut list.
const COMMENT_PAGES: u32 = 20;

/// The most pages of a repository's branches read (50 a page): 1000 branches. More is an error, not a cut list.
const BRANCH_PAGES: u32 = 20;

/// The most pages of a commit's tree read (1000 entries a page): 20,000 entries. More is an error, not a cut list.
const TREE_PAGES: u32 = 20;

/// The most pages of a path's history read (50 commits a page): 1000 commits. More is an error, not a cut list,
/// unless a `limit` was reached first.
const HISTORY_PAGES: u32 = 20;
/// The commits a history page holds when the caller wants all of them (the forge serves 50 at most).
const HISTORY_PAGE_SIZE: usize = 50;

pub(crate) struct Forgejo {
    pub(crate) rest: Rest,
}

impl Forgejo {
    pub fn new(forge: Forge, token: Option<Token>) -> Self {
        Self {
            rest: Rest::new(forge, token, HEADERS),
        }
    }

    /// Publish the draft `id` as the release `tag`, a prerelease or not.
    fn publish_as(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
        prerelease: bool,
    ) -> Step<ReleaseInfo> {
        let body = json!({
            "tag_name": tag, "name": title, "body": notes, "draft": false, "prerelease": prerelease
        });
        let request = self.rest.send(
            Method::Patch,
            &format!("/repos/{}/releases/{id}", repo_path(repo)),
            Some(&body),
            None,
        );
        Step::send(request, |answer| {
            release_info(&rest::json(answer, &[200])?).map(Step::done)
        })
    }
}

pub(crate) fn paged(path: &str, page: PageRequest) -> String {
    let join = if path.contains('?') { '&' } else { '?' };
    format!("{path}{join}page={}&limit={}", page.page, page.per_page)
}

impl Face for Forgejo {
    fn forge(&self) -> &Forge {
        &self.rest.forge
    }

    fn whoami(&self) -> Step<User> {
        Step::send(self.rest.get("/user"), |answer| {
            rest::user(&rest::json(answer, &[200])?, "full_name").map(Step::done)
        })
    }

    fn repositories(&self, page: PageRequest) -> Step<Page<Repository>> {
        Step::send(self.rest.get(&paged("/user/repos", page)), move |answer| {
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
                // A directory answers a list; a file, a symbolic link or a submodule an object with its type.
                Some(Value::Object(o)) => o.get("type").and_then(Value::as_str) == Some("file"),
                _ => false,
            }))
        })
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Vec<u8>>> {
        let rest = self.rest.clone();
        let raw = format!(
            "/repos/{}/raw/{}?ref={}",
            repo_path(repo),
            encode_path(path.trim_start_matches('/')),
            encode(rev)
        );
        Face::file_exists(self, repo, path, rev).and_then(move |exists| {
            if !exists {
                return Step::done(None);
            }
            Step::send(
                rest.send(Method::Get, &raw, None, Some("*/*")),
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

    fn open_pull(&self, repo: &RepoId, pull: &NewPull) -> Step<PullRequest> {
        let body =
            json!({"title": pull.title, "body": pull.body, "head": pull.head, "base": pull.base});
        Step::send(
            self.rest.send(
                Method::Post,
                &format!("/repos/{}/pulls", repo_path(repo)),
                Some(&body),
                None,
            ),
            |answer| rest::pull(&rest::json(answer, &[201])?).map(Step::done),
        )
    }

    fn merge_pull(&self, repo: &RepoId, number: u64, style: MergeStyle) -> Step<()> {
        Step::send(
            self.rest.send(
                Method::Post,
                &format!("/repos/{}/pulls/{number}/merge", repo_path(repo)),
                Some(&json!({"Do": style.as_str()})),
                None,
            ),
            |answer| match answer.status {
                200 => Ok(Step::done(())),
                _ => Err(rest::failure(&answer)),
            },
        )
    }

    fn close_pull(&self, repo: &RepoId, number: u64) -> Step<PullRequest> {
        Step::send(
            self.rest.send(
                Method::Patch,
                &format!("/repos/{}/pulls/{number}", repo_path(repo)),
                Some(&json!({"state": "closed"})),
                None,
            ),
            |answer| rest::pull(&rest::json(answer, &[201, 200])?).map(Step::done),
        )
    }

    fn tag(&self, repo: &RepoId, name: &str) -> Step<Option<Tag>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        Step::send(
            self.rest.get(&format!(
                "/repos/{}/tags/{}",
                repo_path(repo),
                encode_path(name)
            )),
            |answer| {
                rest::optional(answer)?
                    .map(|v| tag(&v))
                    .transpose()
                    .map(Step::done)
            },
        )
    }

    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Step<Tag> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        if let Err(error) = check_tag_target(target) {
            return Step::fail(error);
        }
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/tags", repo_path(repo)),
            Some(&json!({"tag_name": name, "target": target, "message": message})),
            None,
        );
        Step::send(request, |answer| match answer.status {
            201 => tag(&answer.json()?).map(Step::done),
            // The one answer every driver gives for a name that exists, so `RepoLock` can tell it apart.
            409 => Err(Error::Conflict(rest::message(&answer))),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Step<bool> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let request = self.rest.send(
            Method::Delete,
            &format!("/repos/{}/tags/{}", repo_path(repo), encode_path(name)),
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
        let path = paged(&format!("/repos/{}/tags", repo_path(repo)), page);
        Step::send(self.rest.get(&path), move |answer| {
            rest::page(answer, page, tag).map(Step::done)
        })
    }

    fn set_status(&self, repo: &RepoId, sha: &str, status: &NewStatus) -> Step<CommitStatus> {
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        let body = json!({
            "state": status.state.as_str(),
            "context": status.context,
            "description": status.description,
            "target_url": status.target_url.clone().unwrap_or_default(),
        });
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/statuses/{sha}", repo_path(repo)),
            Some(&body),
            None,
        );
        Step::send(request, |answer| {
            rest::status(&rest::json(answer, &[200, 201])?).map(Step::done)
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
            PageRequest::first(50),
            StatusList {
                items: Vec::new(),
                truncated: false,
                total: None,
            },
        )
    }

    fn wiki_exists(&self, repo: &RepoId) -> Step<bool> {
        Step::send(
            self.rest
                .get(&format!("/repos/{}/wiki/pages?limit=1", repo_path(repo))),
            |answer| match answer.status {
                200 => {
                    let pages = answer.json()?;
                    Ok(Step::done(
                        pages.as_array().is_some_and(|pages| !pages.is_empty()),
                    ))
                }
                404 => Ok(Step::done(false)),
                _ => Err(rest::failure(&answer)),
            },
        )
    }

    fn open_wiki(&self, repo: &RepoId, title: &str, content: &[u8], message: &str) -> Step<()> {
        let body = json!({"title": title, "content_base64": crate::url::base64(content), "message": message});
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/wiki/new", repo_path(repo)),
            Some(&body),
            None,
        );
        Step::send(request, |answer| {
            rest::json(answer, &[201]).map(|_| Step::done(()))
        })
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

    fn package_put(&self, file: &PackageFile, body: &[u8]) -> Step<Put> {
        let rest = self.rest.clone();
        let url = package_url(&self.rest, file);
        let name = package_name(file);
        let request = rest
            .to(Method::Put, &url, None)
            .bytes("application/octet-stream", body.to_vec());
        let wanted = body.to_vec();
        Step::send(request, move |answer| match answer.status {
            201 => Ok(Step::done(Put::Created)),
            409 => Ok(Step::send(
                rest.to(Method::Get, &url, None),
                move |answer| match answer.status {
                    200 if answer.body == wanted => Ok(Step::done(Put::Same)),
                    200 => Err(Error::Status {
                        status: 409,
                        body: format!("package file {name} exists with other content"),
                    }),
                    _ => Err(rest::failure(&answer)),
                },
            )),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn package_get(&self, file: &PackageFile) -> Step<Option<Vec<u8>>> {
        let url = package_url(&self.rest, file);
        Step::send(
            self.rest.to(Method::Get, &url, None),
            |answer| match answer.status {
                200 => Ok(Step::done(Some(answer.body))),
                404 => Ok(Step::done(None)),
                _ => Err(rest::failure(&answer)),
            },
        )
    }

    fn is_ancestor(&self, repo: &RepoId, ancestor: &str, descendant: &str) -> Step<bool> {
        if let Err(error) = check_sha(ancestor) {
            return Step::fail(error);
        }
        if let Err(error) = check_sha(descendant) {
            return Step::fail(error);
        }
        if ancestor.eq_ignore_ascii_case(descendant) {
            return Step::done(true);
        }
        let path = format!(
            "/repos/{}/compare/{}...{}",
            repo_path(repo),
            encode(descendant),
            encode(ancestor)
        );
        let ancestor = ancestor.to_owned();
        let descendant = descendant.to_owned();
        Step::send(self.rest.get(&path), move |answer| match answer.status {
            200 => {
                let body = answer.json()?;
                let total = body
                    .get("total_commits")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| Error::Answer("no total_commits".into()))?;
                Ok(Step::done(total == 0))
            }
            404 => Err(Error::Status {
                status: 404,
                body: format!("cannot compare {descendant} and {ancestor}: a commit was not found"),
            }),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn issue(&self, repo: &RepoId, number: u64) -> Step<Option<Issue>> {
        Step::send(
            self.rest
                .get(&format!("/repos/{}/issues/{number}", repo_path(repo))),
            |answer| {
                rest::optional(answer)?
                    .map(|v| issue(&v))
                    .transpose()
                    .map(Step::done)
            },
        )
    }

    fn issue_comments(&self, repo: &RepoId, number: u64) -> Step<Vec<IssueComment>> {
        comments_from(
            self.rest.clone(),
            repo.clone(),
            number,
            PageRequest::first(50),
            Vec::new(),
        )
    }

    fn create_comment(&self, repo: &RepoId, number: u64, body: &str) -> Step<IssueComment> {
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/issues/{number}/comments", repo_path(repo)),
            Some(&json!({"body": body})),
            None,
        );
        Step::send(request, |answer| {
            comment(&rest::json(answer, &[201])?).map(Step::done)
        })
    }

    fn branch_head(&self, repo: &RepoId, branch: &str) -> Step<Option<String>> {
        branch_head_from(self.rest.clone(), repo.clone(), branch.to_owned())
    }

    fn release_by_tag(&self, repo: &RepoId, tag: &str) -> Step<Option<ReleaseInfo>> {
        find_release(self.rest.clone(), repo.clone(), tag.to_owned(), 1, None)
    }

    fn create_draft(&self, repo: &RepoId, release: &NewRelease) -> Step<ReleaseInfo> {
        let body = json!({
            "tag_name": release.tag, "target_commitish": release.target, "name": release.title,
            "body": release.notes, "draft": true, "prerelease": false
        });
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/releases", repo_path(repo)),
            Some(&body),
            None,
        );
        Step::send(request, |answer| {
            release_info(&rest::json(answer, &[201])?).map(Step::done)
        })
    }

    fn publish_release(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Step<ReleaseInfo> {
        self.publish_as(repo, id, tag, title, notes, false)
    }

    fn publish_prerelease(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Step<ReleaseInfo> {
        self.publish_as(repo, id, tag, title, notes, true)
    }

    fn delete_release(&self, repo: &RepoId, id: u64) -> Step<bool> {
        let request = self.rest.send(
            Method::Delete,
            &format!("/repos/{}/releases/{id}", repo_path(repo)),
            None,
            None,
        );
        Step::send(request, |answer| match answer.status {
            204 | 200 => Ok(Step::done(true)),
            404 => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn upload_release_file(
        &self,
        repo: &RepoId,
        release: u64,
        name: &str,
        body: &[u8],
    ) -> Step<ReleaseFile> {
        let request = self
            .rest
            .send(
                Method::Post,
                &format!(
                    "/repos/{}/releases/{release}/assets?name={}",
                    repo_path(repo),
                    encode(name)
                ),
                None,
                None,
            )
            .bytes("application/octet-stream", body.to_vec());
        Step::send(request, |answer| {
            release_file(&rest::json(answer, &[201, 200])?).map(Step::done)
        })
    }

    fn delete_release_file(&self, repo: &RepoId, release: u64, file: u64) -> Step<bool> {
        let request = self.rest.send(
            Method::Delete,
            &format!(
                "/repos/{}/releases/{release}/assets/{file}",
                repo_path(repo)
            ),
            None,
            None,
        );
        Step::send(request, |answer| match answer.status {
            204 | 200 => Ok(Step::done(true)),
            404 => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn download_release_file(&self, repo: &RepoId, file: &ReleaseFile) -> Step<Option<Vec<u8>>> {
        let _ = repo;
        // The forge may know itself under another address than the one the credential is written for: keep the path.
        let Some(path) = file
            .download_url
            .split_once("://")
            .and_then(|(_, rest)| rest.find('/').map(|at| rest[at..].to_owned()))
        else {
            return Step::fail(Error::Answer(format!(
                "the release file {} has no download address",
                file.name
            )));
        };
        let url = format!("{}{path}", self.rest.forge.base);
        let (name, size) = (file.name.clone(), file.size);
        Step::send(
            self.rest.to(Method::Get, &url, Some("*/*")),
            move |answer| match answer.status {
                200 if answer.body.len() as u64 == size => Ok(Step::done(Some(answer.body))),
                200 => Err(Error::Answer(format!(
                    "the release file {name} arrived with {} of {size} bytes",
                    answer.body.len()
                ))),
                404 => Ok(Step::done(None)),
                _ => Err(rest::failure(&answer)),
            },
        )
    }

    fn write_file(&self, repo: &RepoId, file: &NewFile) -> Step<FileWrite> {
        if let Err(error) = check_file_path(&file.path) {
            return Step::fail(error);
        }
        let at = format!(
            "/repos/{}/contents/{}",
            repo_path(repo),
            encode_path(&file.path)
        );
        let read = match &file.branch {
            Some(branch) => format!("{at}?ref={}", encode(branch)),
            None => at.clone(),
        };
        let rest = self.rest.clone();
        let file = file.clone();
        Step::send(self.rest.get(&read), move |answer| {
            // What the path holds: nothing, a file (its blob and bytes), or something that is not a file.
            let held = match answer.status {
                404 => None,
                200 => {
                    let value = answer.json()?;
                    match &value {
                        // The forge answers a read in an EMPTY repository with an empty listing, not with 404: git
                        // has no empty directories, so an empty listing is nothing held.
                        Value::Array(entries) if entries.is_empty() => None,
                        Value::Object(object)
                            if object.get("type").and_then(Value::as_str) == Some("file") =>
                        {
                            let sha = rest::text(&value, "sha")?;
                            let bytes = crate::url::base64_decode(&rest::text(&value, "content")?)
                                .ok_or_else(|| {
                                    Error::Answer("a file's content is not base64".into())
                                })?;
                            Some((sha, bytes))
                        }
                        _ => {
                            return Err(Error::Status {
                                status: 409,
                                body: format!("{} is not a file in the repository", file.path),
                            })
                        }
                    }
                }
                _ => return Err(rest::failure(&answer)),
            };
            if let Some((_, bytes)) = &held {
                if *bytes == file.content {
                    return Ok(Step::done(FileWrite::Unchanged));
                }
            }
            let mut body = json!({
                "content": crate::url::base64(&file.content),
                "message": file.message,
            });
            if let Some(branch) = &file.branch {
                body["branch"] = json!(branch);
            }
            if let Some((name, email)) = &file.author {
                body["author"] = json!({"name": name, "email": email});
                body["committer"] = json!({"name": name, "email": email});
            }
            let (method, ok, outcome) = match &held {
                Some((sha, _)) => {
                    body["sha"] = json!(sha);
                    (Method::Put, [200, 200], FileWrite::Updated)
                }
                None => (Method::Post, [201, 201], FileWrite::Created),
            };
            let request = rest.send(method, &at, Some(&body), None);
            Ok(Step::send(request, move |answer| {
                rest::json(answer, &ok).map(|_| Step::done(outcome))
            }))
        })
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
        // Every path is read at the branch (or at the base, when this commit creates the branch) before anything is
        // written, so nothing half-written is ever reported as done. The batch `POST /contents` below carries no
        // mode, so an update of a file whose mode is not `100644` is refused before any write with
        // [`Error::FileMode`]: the forge cannot keep that mode on an update (deleting such a file is allowed).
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
                    commit_changes(
                        CommitTarget {
                            rest,
                            repo,
                            commit: commit.clone(),
                            read_at: commit.branch.clone(),
                            exists: true,
                            head: Some(head_sha),
                        },
                        0,
                        Vec::new(),
                    )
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
                        let rest = rest.clone();
                        let repo = repo.clone();
                        let commit = commit.clone();
                        branch_head_from(rest.clone(), repo.clone(), base.clone()).and_then(
                            move |base_head| match base_head {
                                Some(head_sha) => commit_changes(
                                    CommitTarget {
                                        rest,
                                        repo,
                                        commit: commit.clone(),
                                        read_at: base.clone(),
                                        exists: false,
                                        head: Some(head_sha),
                                    },
                                    0,
                                    Vec::new(),
                                ),
                                None => Step::fail(Error::Invalid(format!(
                                    "branch {} does not exist and base {base} does not exist",
                                    commit.branch
                                ))),
                            },
                        )
                    }
                },
            }
        })
    }

    fn commit(&self, repo: &RepoId, sha: &str) -> Step<Option<Version>> {
        // A full commit id only: a name or a path would build another request.
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        let at = format!(
            "/repos/{}/git/commits/{}",
            repo_path(repo),
            encode_path(sha)
        );
        Step::send(self.rest.get(&at), |answer| {
            rest::optional(answer)?
                .map(|v| version(&v))
                .transpose()
                .map(Step::done)
        })
    }

    fn branches(&self, repo: &RepoId) -> Step<Vec<Branch>> {
        branches_from(
            self.rest.clone(),
            repo.clone(),
            PageRequest::first(50),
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
                let commit = value
                    .pointer("/commit/id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Answer("a branch without its commit id".into()))?;
                Ok(Step::done(Some(Resolved {
                    commit: commit.to_owned(),
                    branch: Some(name),
                })))
            }
            404 => {
                // Not a branch: a tag or a commit id names a commit too.
                let at = format!(
                    "/repos/{}/git/commits/{}",
                    repo_path(&repo),
                    encode_path(&name)
                );
                Ok(Step::send(rest.get(&at), move |answer| {
                    rest::optional(answer)?
                        .map(|v| {
                            v.get("sha")
                                .and_then(Value::as_str)
                                .map(|sha| {
                                    Ok(Resolved {
                                        commit: sha.to_owned(),
                                        branch: None,
                                    })
                                })
                                .unwrap_or_else(|| {
                                    Err(Error::Answer("a commit without its id".into()))
                                })
                        })
                        .transpose()
                        .map(Step::done)
                }))
            }
            _ => Err(rest::failure(&answer)),
        })
    }

    fn tree(&self, repo: &RepoId, commit: &str) -> Step<Vec<TreeFile>> {
        if let Err(error) = check_sha(commit) {
            return Step::fail(error);
        }
        tree_from(
            self.rest.clone(),
            repo.clone(),
            commit.to_owned(),
            1,
            50_000usize,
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

    fn tag_verification(&self, repo: &RepoId, name: &str) -> Step<Option<Verification>> {
        let rest = self.rest.clone();
        let repo = repo.clone();
        let at = format!("/repos/{}/tags/{}", repo_path(&repo), encode_path(name));
        Step::send(self.rest.get(&at), move |answer| {
            let Some(tag) = rest::optional(answer)? else {
                return Ok(Step::done(None));
            };
            let object = rest::text(&tag, "id")?;
            let commit = tag["commit"]["sha"].as_str().unwrap_or_default();
            // A lightweight tag is the commit itself: nothing was signed.
            if object == commit {
                return Ok(Step::done(None));
            }
            check_sha(&object)?;
            let at = format!("/repos/{}/git/tags/{object}", repo_path(&repo));
            Ok(Step::send(rest.get(&at), |answer| {
                rest::optional(answer)?
                    .map(|v| {
                        // Only the signature of a tag that names a COMMIT is read: a tag of a tag is not followed (the
                        // signature of the outer object says nothing of what it names), so it never verifies.
                        match v["object"]["type"].as_str() {
                            Some("commit") => verification(&v["verification"]),
                            // An answer that does not say what the tag names verifies nothing either (fail closed).
                            None => Ok(Verification {
                                verified: false,
                                reason: "the answer does not say what the tag names, not a commit"
                                    .into(),
                            }),
                            Some(other) => Ok(Verification {
                                verified: false,
                                reason: format!("the tag names a {other}, not a commit"),
                            }),
                        }
                    })
                    .transpose()
                    .map(Step::done)
            }))
        })
    }

    fn commit_verification(&self, repo: &RepoId, sha: &str) -> Step<Option<Verification>> {
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        let at = format!("/repos/{}/git/commits/{sha}", repo_path(repo));
        Step::send(self.rest.get(&at), |answer| {
            rest::optional(answer)?
                .map(|v| verification(&v["commit"]["verification"]))
                .transpose()
                .map(Step::done)
        })
    }

    fn commit_runs(&self, repo: &RepoId, sha: &str) -> Step<Vec<WorkflowRun>> {
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        // Every page of the runs of the commit (the listing of `all_runs`, whose pages and bound are its own). A run the
        // forge lists without a commit id fails the whole call (fail closed), and a run that names another commit is left
        // out: another commit's green run must never pass.
        let filter = RunFilter {
            commit: Some(sha.to_owned()),
            ..RunFilter::default()
        };
        let sha = sha.to_owned();
        self.action_all_runs(repo, &filter).and_then(move |runs| {
            Step::done(
                runs.into_iter()
                    .filter(|run| run.commit == sha)
                    .map(|run| WorkflowRun {
                        id: run.id,
                        workflow: run.workflow,
                        status: run.status.as_str().to_owned(),
                    })
                    .collect(),
            )
        })
    }

    fn runs(&self, repo: &RepoId, filter: &RunFilter, page: PageRequest) -> Step<Page<Run>> {
        self.action_runs(repo, filter, page)
    }

    fn all_runs(&self, repo: &RepoId, filter: &RunFilter) -> Step<Vec<Run>> {
        self.action_all_runs(repo, filter)
    }

    fn run(&self, repo: &RepoId, id: u64) -> Step<Option<Run>> {
        self.action_run(repo, id)
    }

    fn run_jobs(&self, repo: &RepoId, run: u64) -> Step<Option<Vec<Job>>> {
        self.action_jobs(repo, run)
    }

    fn job_log(&self, repo: &RepoId, job: u64) -> Step<Option<Vec<u8>>> {
        self.action_job_log(repo, job)
    }

    fn dispatch_workflow(&self, repo: &RepoId, dispatch: &NewDispatch) -> Step<()> {
        self.action_dispatch(repo, dispatch)
    }

    fn cancel_run(&self, repo: &RepoId, id: u64) -> Step<bool> {
        self.action_cancel(repo, id)
    }

    fn rerun_job(&self, repo: &RepoId, job: u64) -> Step<bool> {
        self.action_rerun(repo, job)
    }

    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Step<(Request, Pointer)> {
        lfs::download(&self.rest.forge, self.rest.token().cloned(), repo, pointer)
    }

    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
        lfs::upload(&self.rest.forge, self.rest.token().cloned(), repo, bytes)
    }
}

/// One file of a generic package on the forge (below the web base, not `/api/v1`).
fn package_url(rest: &Rest, file: &PackageFile) -> String {
    format!(
        "{}/api/packages/{}/generic/{}/{}/{}",
        rest.forge.base, file.owner, file.package, file.version, file.file
    )
}

fn package_name(file: &PackageFile) -> String {
    format!(
        "{}/{}/{}/{}",
        file.owner, file.package, file.version, file.file
    )
}

/// The most pages of releases scanned for one tag (Forgejo answers 50 a page).
const RELEASE_PAGES: u32 = 20;

/// How many releases Forgejo answers a page.
const RELEASE_PAGE_SIZE: usize = 50;

fn find_release(
    rest: Rest,
    repo: RepoId,
    tag: String,
    page: u32,
    last_id: Option<u64>,
) -> Step<Option<ReleaseInfo>> {
    if page > RELEASE_PAGES {
        return Step::fail(Error::Answer(format!(
            "too many releases to scan for {tag}"
        )));
    }
    let request = rest.get(&format!(
        "/repos/{}/releases?limit=50&page={page}",
        repo_path(&repo)
    ));
    Step::send(request, move |answer| {
        let more = answer.next_link().is_some();
        let list = rest::json(answer, &[200])?;
        let list = list
            .as_array()
            .ok_or_else(|| Error::Answer("the release list is not a list".into()))?;
        // A page past the end may be answered with the last page again (the comments listing does): the end is an empty
        // page, a short page without a next link, or a page whose last id is the previous page's.
        let newest = list
            .last()
            .and_then(|item| item.get("id"))
            .and_then(Value::as_u64);
        let repeated = newest.is_some() && newest == last_id;
        let mut found = list
            .iter()
            .filter(|item| item.get("tag_name").and_then(Value::as_str) == Some(tag.as_str()));
        if repeated {
            return Ok(Step::done(None));
        }
        if let Some(item) = found.next() {
            if found.next().is_some() {
                return Err(Error::Answer(format!(
                    "more than one release carries the tag {tag}"
                )));
            }
            return release_info(item).map(|info| Step::done(Some(info)));
        }
        if list.is_empty() || (list.len() < RELEASE_PAGE_SIZE && !more) {
            return Ok(Step::done(None));
        }
        Ok(find_release(rest, repo, tag, page + 1, newest))
    })
}

fn release_info(v: &Value) -> Result<ReleaseInfo> {
    let id = rest::number(v, "id")?;
    if id == 0 {
        return Err(Error::Answer("a release without an id".into()));
    }
    let files = match v.get("assets").and_then(Value::as_array) {
        Some(list) => list.iter().map(release_file).collect::<Result<Vec<_>>>()?,
        None => Vec::new(),
    };
    Ok(ReleaseInfo {
        id,
        tag: rest::text(v, "tag_name")?,
        target: rest::text_or_empty(v, "target_commitish"),
        draft: rest::flag(v, "draft"),
        prerelease: rest::flag(v, "prerelease"),
        files,
    })
}

fn release_file(v: &Value) -> Result<ReleaseFile> {
    Ok(ReleaseFile {
        id: rest::number(v, "id")?,
        name: rest::text(v, "name")?,
        size: rest::number(v, "size")?,
        download_url: rest::text_or_empty(v, "browser_download_url"),
    })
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
        &format!(
            "/repos/{}/commits/{sha}/statuses?sort=newest",
            repo_path(&repo)
        ),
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

fn comments_from(
    rest: Rest,
    repo: RepoId,
    number: u64,
    page: PageRequest,
    mut all: Vec<IssueComment>,
) -> Step<Vec<IssueComment>> {
    // Past the last page read, one more page is asked only to tell "exactly the bound" from "more": it must be empty.
    let probe = page.page > COMMENT_PAGES;
    let path = paged(
        &format!("/repos/{}/issues/{number}/comments", repo_path(&repo)),
        page,
    );
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        rest::page(answer, page, comment).map(Step::done)
    })
    .and_then(move |got| {
        // Our forge answers a page past the end with the last page again: a page that ends on the id the list already ends
        // on is that repeat, and it is the end (nothing of it is added, and it is never "more than the bound").
        if got
            .items
            .last()
            .map(|c| c.id)
            .is_some_and(|id| all.last().map(|c| c.id) == Some(id))
        {
            return Step::done(all);
        }
        if probe {
            return if got.items.is_empty() {
                Step::done(all)
            } else {
                Step::fail(Error::Answer(format!(
                    "issue {number} has more than {} comments",
                    COMMENT_PAGES * page.per_page
                )))
            };
        }
        all.extend(got.items);
        match got.next {
            Some(next) => comments_from(rest, repo, number, next, all),
            None => Step::done(all),
        }
    })
}

/// The head commit of `branch`; `None` when there is no such branch.
fn branch_head_from(rest: Rest, repo: RepoId, branch: String) -> Step<Option<String>> {
    let path = format!(
        "/repos/{}/branches/{}",
        repo_path(&repo),
        encode_path(&branch)
    );
    Step::send(rest.get(&path), |answer| {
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

/// Where a `commit_files` chain writes: the branch it reads at (`read_at`, the branch or its base), the head
/// commit it read there, and whether the branch exists. Carried through the chain's steps.
#[derive(Clone)]
struct CommitTarget {
    rest: Rest,
    repo: RepoId,
    commit: NewCommit,
    read_at: String,
    exists: bool,
    head: Option<String>,
}

/// One change and what the fresh read of its path found at the head: the blob and bytes held, the bytes wanted
/// (nothing for a delete), and the caller's expected version, when one was given.
#[derive(Clone)]
struct HeldChange {
    path: String,
    wanted: Option<Vec<u8>>,
    sha: Option<String>,
    held_bytes: Option<Vec<u8>>,
    expected: Option<Expected>,
}

/// Post the changes still to do as the one batch commit. An update of a file whose tree mode at the head is not
/// `100644` is refused before the POST with [`Error::FileMode`], because the batch takes no mode; the mode map
/// holds the modes the caller read for the updated paths (creates and deletes need none).
///
/// An `expected_head` on an existing branch cannot be sent to this endpoint as a precondition: Forgejo's
/// `ChangeFilesOptions` (modules/structs/repo_file.go) is a `FileOptions` (message, branch, new_branch,
/// author, committer, dates, signoff, force_overwrite_new_branch) plus `files`, with no last-commit id, and
/// the batch handler (routers/api/v1/repo/file.go, `CreateOrUpdateFiles`) builds its
/// `ChangeRepoFilesOptions{Files, Message, OldBranch, NewBranch, ...}` without ever setting one, so the
/// service's `LastCommitID` (services/repository/files/update.go) stays empty and the commit is made on
/// whatever the branch head is when the service clones it. So the driver re-reads the head right before
/// the POST (see `commit_post`) and refuses on a difference; the window that remains is between that
/// re-read and the forge's own clone inside the POST, in which a head that moves can still be landed on.
/// Each written file keeps its per-file `sha` guard regardless.
fn commit_post(
    target: CommitTarget,
    pending: Vec<HeldChange>,
    modes: std::collections::BTreeMap<String, String>,
) -> Step<CommitWrite> {
    let CommitTarget {
        rest,
        repo,
        commit,
        read_at,
        exists,
        ..
    } = target;
    let mut files = Vec::new();
    for change in &pending {
        if change.wanted.is_some() && change.sha.is_some() {
            if let Some(mode) = modes.get(&change.path) {
                if mode != "100644" {
                    return Step::fail(Error::FileMode {
                        path: change.path.clone(),
                        mode: mode.clone(),
                    });
                }
            }
        }
        let file = match (&change.wanted, &change.sha) {
            (Some(bytes), Some(sha)) => Some(json!({
                "operation": "update", "path": change.path, "content": crate::url::base64(bytes), "sha": sha
            })),
            (Some(bytes), None) => Some(json!({
                "operation": "create", "path": change.path, "content": crate::url::base64(bytes)
            })),
            (None, Some(sha)) => Some(json!({
                "operation": "delete", "path": change.path, "sha": sha
            })),
            (None, None) => None,
        };
        if let Some(file) = file {
            files.push(file);
        }
    }
    let mut body = json!({
        "message": commit.message,
        "files": files,
    });
    // `None` leaves the key out; what the forge records then is said on `NewCommit::author`.
    if let Some(author) = &commit.author {
        body["author"] = json!({"name": author.name, "email": author.email});
    }
    if let Some(committer) = &commit.committer {
        body["committer"] = json!({"name": committer.name, "email": committer.email});
    }
    if exists {
        body["branch"] = json!(commit.branch);
    } else {
        // `base_if_absent` was taken above, so the base is what the branch is created from.
        body["branch"] = json!(read_at.clone());
        body["new_branch"] = json!(commit.branch);
    }
    // With an `expected_head` on an existing branch, the head is re-read right before this POST and
    // compared (see this function's doc); with none, or when creating the branch, the POST goes now.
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

/// POST one built batch body to `POST /contents`: a 409/422 is [`Error::Conflict`]; the new commit is the
/// answer's commit id.
fn commit_post_now(rest: Rest, repo: RepoId, body: Value) -> Step<CommitWrite> {
    let request = rest.send(
        Method::Post,
        &format!("/repos/{}/contents", repo_path(&repo)),
        Some(&body),
        None,
    );
    Step::send(request, move |answer| match answer.status {
        409 | 422 => Err(Error::Conflict(commit_conflict(&answer))),
        201 | 200 => {
            let value = answer.json()?;
            let sha = value
                .pointer("/commit/sha")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Answer("a commit without its id".into()))?;
            Ok(Step::done(CommitWrite::Committed {
                commit: sha.to_owned(),
            }))
        }
        _ => Err(rest::failure(&answer)),
    })
}

/// What `path` holds for one change of a commit: nothing, or its blob and bytes, read exactly as `write_file` reads
/// it (an empty listing in an empty repository is nothing; a non-file is a 409 [`Error::Status`]).
fn commit_changes(
    target: CommitTarget,
    at: usize,
    mut helds: Vec<HeldChange>,
) -> Step<CommitWrite> {
    let CommitTarget {
        rest,
        repo,
        commit,
        read_at,
        exists,
        head,
    } = target;
    if at == commit.changes.len() {
        // The changes still to do: a write whose bytes differ (or whose path is absent), a delete of a path held.
        let pending: Vec<HeldChange> = helds
            .iter()
            .filter(|held| match (&held.wanted, &held.held_bytes) {
                (Some(want), Some(got)) => want != got,
                (Some(_), None) => true,
                (None, Some(_)) => true,
                (None, None) => false,
            })
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .map(|held| HeldChange {
                path: held.path.clone(),
                wanted: held.wanted.clone(),
                sha: held.sha.clone(),
                held_bytes: held.held_bytes.clone(),
                expected: held.expected.clone(),
            })
            .collect();
        if pending.is_empty() {
            return Step::done(CommitWrite::Unchanged);
        }
        // An update keeps the file's mode, and this forge's batch cannot carry one: only the directories on the
        // way to an updated path are read, and only when a write updates a file that already exists (pure creates
        // and deletes need none).
        let needs_mode = pending
            .iter()
            .any(|held| held.wanted.is_some() && held.sha.is_some());
        let target = CommitTarget {
            rest: rest.clone(),
            repo: repo.clone(),
            commit: commit.clone(),
            read_at: read_at.clone(),
            exists,
            head: head.clone(),
        };
        return match (needs_mode, &head) {
            (true, Some(head_sha)) => {
                let pending_for_tree = pending;
                tree_modes(ModeWalk {
                    rest: rest.clone(),
                    repo: repo.clone(),
                    head: head_sha.clone(),
                    need: pending_for_tree
                        .iter()
                        .filter(|held| held.wanted.is_some() && held.sha.is_some())
                        .map(|held| held.path.clone())
                        .collect(),
                    done: Vec::new(),
                    found: std::collections::BTreeMap::new(),
                    at: 0,
                })
                .and_then(move |modes| commit_post(target, pending_for_tree, modes))
            }
            _ => commit_post(target, pending, std::collections::BTreeMap::new()),
        };
    }
    let change = &commit.changes[at];
    let path = change.path().to_owned();
    let wanted = match change {
        Change::Write { content, .. } => Some(content.clone()),
        Change::Delete { .. } => None,
    };
    let expected = change.expected().clone();
    let at_path = format!(
        "/repos/{}/contents/{}?ref={}",
        repo_path(&repo),
        encode_path(&path),
        encode(&read_at)
    );
    let target_read = CommitTarget {
        rest: rest.clone(),
        repo: repo.clone(),
        commit: commit.clone(),
        read_at: read_at.clone(),
        exists,
        head: head.clone(),
    };
    Step::send(rest.get(&at_path), move |answer| {
        // What the path holds: nothing, a file (its blob and bytes), or something that is not a file.
        let held = match answer.status {
            404 => None,
            200 => {
                let value = answer.json()?;
                match &value {
                    // The forge answers a read in an EMPTY repository with an empty listing, not with 404: git
                    // has no empty directories, so an empty listing is nothing held.
                    Value::Array(entries) if entries.is_empty() => None,
                    Value::Object(object)
                        if object.get("type").and_then(Value::as_str) == Some("file") =>
                    {
                        let sha = rest::text(&value, "sha")?;
                        let bytes = crate::url::base64_decode(&rest::text(&value, "content")?)
                            .ok_or_else(|| {
                                Error::Answer("a file's content is not base64".into())
                            })?;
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
        // before the change is judged already true: a stale expectation conflicts even then, and no POST is sent.
        check_expected(&path, &expected, held.as_ref().map(|(sha, _)| sha.as_str()))?;
        helds.push(HeldChange {
            path: path.clone(),
            wanted,
            sha: held.as_ref().map(|(sha, _)| sha.clone()),
            held_bytes: held.map(|(_, bytes)| bytes),
            expected,
        });
        Ok(commit_changes(target_read, at + 1, helds))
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

/// One listing of a tree read while looking up the modes of updated paths: (name, kind, sha, mode) entries.
type ModeEntries = Vec<(String, String, String, Option<String>)>;

/// The state of a mode lookup: the forge and repository, the head commit, the paths still to look up, the
/// listings already read (so a directory is read at most once per call) and the modes found so far.
struct ModeWalk {
    rest: Rest,
    repo: RepoId,
    head: String,
    need: Vec<String>,
    done: Vec<(String, ModeEntries)>,
    found: std::collections::BTreeMap<String, String>,
    at: usize,
}

/// The mode of each path in `need` at `head`, read only from the directories on the way to those paths: the root
/// tree of the head commit first (paged `per_page=1000`, as the recursive tree is), then each directory by the
/// `sha` of its `tree` entry in its parent's listing. Each directory is read at most once per call. A directory
/// that is not in its parent's listing means the path is a create: no mode is recorded for it, no further read,
/// no error. A refused (non-200) answer for any directory read fails the call.
fn tree_modes(walk: ModeWalk) -> Step<std::collections::BTreeMap<String, String>> {
    let Some(path) = walk.need.get(walk.at).cloned() else {
        return Step::done(walk.found);
    };
    tree_mode_path(walk, path, 0, 1, Vec::new())
}

/// Walk from the root to `path`, reading each directory not already read: `page` pages the listing being read
/// (Forgejo pages a tree at 1000 entries a page) and `pages` holds the entries of the pages read so far; a directory
/// enters `done` only when all its pages are read. A directory missing from its parent's listing ends the walk.
fn tree_mode_path(
    walk: ModeWalk,
    path: String,
    depth: usize,
    page: u32,
    mut pages: ModeEntries,
) -> Step<std::collections::BTreeMap<String, String>> {
    if page > TREE_PAGES {
        return Step::fail(Error::Answer(format!(
            "a directory with more than {} entries",
            TREE_PAGES * 1000
        )));
    }
    let ModeWalk {
        rest,
        repo,
        head,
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
    let cached: Option<ModeEntries> = done
        .iter()
        .find(|(d, _)| *d == dir)
        .map(|(_, entries)| entries.clone());
    if let Some(entries) = cached {
        return tree_mode_in(
            ModeWalk {
                rest,
                repo,
                head,
                need,
                done,
                found,
                at,
            },
            path,
            depth,
            entries,
        );
    }
    let sha = if depth == 0 {
        head.clone()
    } else {
        let parent_dir = if depth == 1 {
            String::new()
        } else {
            dirs[depth - 2].clone()
        };
        let name = dirs[depth - 1].rsplit('/').next().unwrap_or_default();
        let parent_sha = done
            .iter()
            .find(|(d, _)| *d == parent_dir)
            .and_then(|(_, entries)| {
                entries
                    .iter()
                    .find(|(n, kind, _, _)| n == name && kind == "tree")
                    .map(|(_, _, sha, _)| sha.clone())
            });
        match parent_sha {
            Some(sha) => sha,
            // Not in the parent's listing: the path is a create. No further read, no error.
            None => {
                return tree_modes(ModeWalk {
                    rest,
                    repo,
                    head,
                    need,
                    done,
                    found,
                    at: at + 1,
                })
            }
        }
    };
    let at_tree = format!(
        "/repos/{}/git/trees/{}?per_page=1000&page={page}",
        repo_path(&repo),
        encode(&sha)
    );
    let dir_of_read = dir.clone();
    Step::send(rest.get(&at_tree), move |answer| {
        let value = rest::json(answer, &[200])?;
        let list = value
            .get("tree")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Answer("a tree without its entries".into()))?;
        let entries: ModeEntries = list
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
            .collect();
        // Forgejo pages this listing `per_page=1000` at a time: a truncated page means the next page holds more
        // of the same directory, read before the walk goes on.
        if rest::flag(&value, "truncated") && !list.is_empty() {
            pages.extend(entries);
            return Ok(tree_mode_path(
                ModeWalk {
                    rest,
                    repo,
                    head,
                    need,
                    done,
                    found,
                    at,
                },
                path,
                depth,
                page + 1,
                pages,
            ));
        }
        pages.extend(entries);
        let entries = pages;
        let mut done = done;
        done.push((dir_of_read, entries.clone()));
        Ok(tree_mode_in(
            ModeWalk {
                rest,
                repo,
                head,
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

/// Look in `entries` (the listing of the directory `depth` down the way to `path`) for the next directory or, at
/// the last directory, for the file itself.
fn tree_mode_in(
    mut walk: ModeWalk,
    path: String,
    depth: usize,
    entries: ModeEntries,
) -> Step<std::collections::BTreeMap<String, String>> {
    let dirs = dirs_of(&path);
    if depth < dirs.len() {
        let name = dirs[depth].rsplit('/').next().unwrap_or_default();
        if !entries
            .iter()
            .any(|(n, kind, _, _)| n == name && kind == "tree")
        {
            // A directory that is not in its parent's listing: the path is a create.
            walk.at += 1;
            return tree_modes(walk);
        }
        return tree_mode_path(walk, path, depth + 1, 1, Vec::new());
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    if let Some((_, _, _, Some(mode))) = entries
        .iter()
        .find(|(n, kind, _, _)| n == name && kind == "blob")
    {
        walk.found.insert(path.clone(), mode.clone());
    }
    walk.at += 1;
    tree_modes(walk)
}

/// The forge's message for a refused commit, as [`rest::failure`] reads it.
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
        // A forge may answer a page past the end with the last page again: a page that ends on the branch the list
        // already ends on is that repeat, and it is the end (nothing of it is added).
        if got
            .items
            .last()
            .map(|b| b.name.as_str())
            .is_some_and(|name| all.last().map(|b| b.name.as_str()) == Some(name))
        {
            return Step::done(all);
        }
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

fn tree_from(
    rest: Rest,
    repo: RepoId,
    commit: String,
    page: u32,
    total: usize,
    seen: usize,
    mut all: Vec<TreeFile>,
) -> Step<Vec<TreeFile>> {
    if page > TREE_PAGES {
        return Step::fail(Error::Answer(format!(
            "a tree with more than {} entries",
            TREE_PAGES * 1000
        )));
    }
    let path = format!(
        "/repos/{}/git/trees/{}?recursive=true&per_page=1000&page={page}",
        repo_path(&repo),
        encode(&commit)
    );
    let request = rest.get(&path);
    Step::send(request, move |answer| {
        let value = rest::json(answer, &[200])?;
        let total = value
            .get("total_count")
            .and_then(Value::as_u64)
            .map(|t| t as usize)
            .unwrap_or(total);
        let truncated = rest::flag(&value, "truncated");
        let list = value
            .get("tree")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Answer("a tree without its entries".into()))?;
        let seen = seen + list.len();
        for entry in list {
            if entry.get("type").and_then(Value::as_str) == Some("blob") {
                all.push(TreeFile {
                    path: rest::text_or_empty(entry, "path"),
                    size: entry.get("size").and_then(Value::as_u64),
                    sha: entry.get("sha").and_then(Value::as_str).map(str::to_owned),
                    mode: entry.get("mode").and_then(Value::as_str).map(str::to_owned),
                });
            }
        }
        // Another page is there only while the listing says it is truncated and its own count has not been read.
        if truncated && seen < total {
            Ok(tree_from(rest, repo, commit, page + 1, total, seen, all))
        } else {
            Ok(Step::done(all))
        }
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
            HISTORY_PAGES as usize * HISTORY_PAGE_SIZE
        )));
    }
    // The page size is the same on every page (the forge counts pages in it): the most it serves, or less when the
    // caller wants fewer commits than that, so a `Some(1)` is one commit asked for, not fifty.
    let size = limit.map_or(HISTORY_PAGE_SIZE, |want| want.min(HISTORY_PAGE_SIZE));
    let mut at = format!(
        "/repos/{}/commits?sha={}&stat=false&verification=false&files=false&limit={size}&page={page}",
        repo_path(&repo),
        encode(&rev)
    );
    if !path.is_empty() {
        at = format!("{at}&path={}", encode(&path));
    }
    let request = rest.get(&at);
    Step::send(request, move |answer| {
        let more_link = answer.next_link();
        let has_more = answer.header("x-hasmore") == Some("true");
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
        // The next page is the `Link` next when there is one, else the page `X-HasMore` promises.
        if more_link.is_none() && !has_more {
            return Ok(Step::done(all));
        }
        Ok(history_from(rest, repo, rev, path, limit, page + 1, all))
    })
}

fn version(v: &Value) -> Result<Version> {
    let author = &v["commit"]["author"];
    let message = v["commit"]["message"].as_str().unwrap_or_default();
    Ok(Version {
        commit: v
            .get("sha")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Answer("a commit without its id".into()))?
            .to_owned(),
        date: author["date"]
            .as_str()
            .or_else(|| v.get("created").and_then(Value::as_str))
            .unwrap_or_default()
            .to_owned(),
        subject: message.lines().next().unwrap_or_default().trim().to_owned(),
        author: author["name"].as_str().unwrap_or_default().to_owned(),
    })
}

/// A name a person may give for a ref: not empty, no `..`, no space or control character, no leading `-` (an
/// option, never a name); nothing is sent for one that is not.
pub(crate) fn check_ref_name(name: &str) -> Result<()> {
    let plain = !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && !name.contains(char::is_whitespace)
        && !name.chars().any(char::is_control);
    if plain {
        Ok(())
    } else {
        Err(Error::Invalid(format!("{name:?} is not a ref name")))
    }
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

fn verification(v: &Value) -> Result<Verification> {
    Ok(Verification {
        verified: rest::flag(v, "verified"),
        reason: rest::text_or_empty(v, "reason"),
    })
}

/// A path inside a repository: relative, `/`-separated, no empty, `.` or `..` segment, no backslash or control character.
pub(crate) fn check_file_path(path: &str) -> Result<()> {
    let plain = !path.is_empty()
        && !path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains(['\\', '\0'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.eq_ignore_ascii_case(".git")
        });
    if plain {
        Ok(())
    } else {
        Err(Error::Address(format!(
            "{path:?} is not a path inside a repository"
        )))
    }
}

/// The checks `commit_files` makes before its first request, shared by both drivers: every change's path is a
/// path inside the repository, and no path is changed twice in one call.
pub(crate) fn check_changes(changes: &[Change]) -> Result<()> {
    let mut seen: Vec<&str> = Vec::new();
    for change in changes {
        check_file_path(change.path())?;
        if seen.contains(&change.path()) {
            return Err(Error::Invalid(format!(
                "path {:?} is changed more than once in one commit",
                change.path()
            )));
        }
        seen.push(change.path());
    }
    Ok(())
}

/// Whether `target` is already a full 40- or 64-hex commit id (so it needs no resolving to a commit).
pub(crate) fn is_full_sha(target: &str) -> bool {
    matches!(target.len(), 40 | 64) && target.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A tag's `target`: a full commit id, or a ref name (a branch, a tag). Checked before any request.
pub(crate) fn check_tag_target(target: &str) -> Result<()> {
    if is_full_sha(target) {
        Ok(())
    } else {
        check_ref_name(target)
    }
}

/// A commit's full name (40 or 64 hexadecimal characters): statuses are set on commits, never on names that move.
/// A short id is refused on purpose: it is ambiguous, and the statuses are keyed by the full id.
pub(crate) fn check_sha(sha: &str) -> Result<()> {
    if matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        // At most 12 characters of the value are quoted: a refused value may be anything the caller held.
        let shown: String = sha.chars().take(12).collect();
        Err(Error::Address(format!(
            "a commit id must be the full 40 hex characters (got {} characters: \"{shown}\")",
            sha.chars().count()
        )))
    }
}

fn issue(v: &Value) -> Result<Issue> {
    let state = match rest::text(v, "state")?.as_str() {
        "open" => IssueState::Open,
        "closed" => IssueState::Closed,
        other => return Err(Error::Answer(format!("unknown issue state {other}"))),
    };
    let labels = v
        .get("labels")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(Issue {
        number: rest::number(v, "number")?,
        title: rest::text(v, "title")?,
        body: rest::text_or_empty(v, "body"),
        state,
        author: v["user"]["login"].as_str().unwrap_or_default().to_owned(),
        labels,
        is_pull: v.get("pull_request").is_some_and(|p| !p.is_null()),
        web_url: rest::text_or_empty(v, "html_url"),
    })
}

fn comment(v: &Value) -> Result<IssueComment> {
    Ok(IssueComment {
        id: rest::number(v, "id")?,
        author: v["user"]["login"].as_str().unwrap_or_default().to_owned(),
        body: rest::text_or_empty(v, "body"),
        created: rest::text_or_empty(v, "created_at"),
        web_url: rest::text_or_empty(v, "html_url"),
    })
}

fn tag(v: &Value) -> Result<Tag> {
    Ok(Tag {
        name: rest::text(v, "name")?,
        sha: v["commit"]["sha"]
            .as_str()
            .ok_or_else(|| Error::Answer("a tag without its commit".into()))?
            .to_owned(),
        message: rest::text_or_empty(v, "message").trim_end().to_owned(),
    })
}
