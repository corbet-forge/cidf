//! The driver for Bitbucket Cloud (`https://api.bitbucket.org/2.0`), in [`Face`] steps like the other drivers. A
//! Bitbucket forge made with [`Forge::new`](crate::Forge::new) whose base is not `https://bitbucket.org` is
//! Bitbucket Server (self-hosted), which this driver does not speak: every call refuses it with
//! [`Error::NotSupported`] before any request; the one exception is Git LFS, whose batch endpoint is derived
//! from the forge's base and is the same on Server. A forge made with
//! [`Forge::bitbucket_cloud`](crate::Forge::bitbucket_cloud) names its Cloud API base explicitly and is Cloud
//! whatever its host.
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
use crate::actions::{Job, NewDispatch, Run, RunFilter};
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
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const HEADERS: &[(&str, &str)] = &[("Accept", "application/json")];

/// The page size every bounded listing here asks for.
const PAGE_SIZE: u32 = 100;

/// The most pages of a commit's statuses read (100 a page), then the listing says it is truncated.
const STATUS_PAGES: usize = 10;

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

/// Whether `forge` is Bitbucket Server's: a Bitbucket forge with no explicit Cloud API base whose base is not
/// `https://bitbucket.org` (whose `api_base` is its `/rest/api/1.0`). A forge made with
/// [`Forge::bitbucket_cloud`](crate::Forge::bitbucket_cloud) carries its API base explicitly and is never
/// Server, whatever its host.
fn is_server(forge: &Forge) -> bool {
    forge.kind == crate::forge::Kind::Bitbucket
        && forge.bitbucket_api_base.is_none()
        && forge.host() != "bitbucket.org"
}

impl Bitbucket {
    /// The face for `forge`: the Cloud driver, or the refusal when `forge` is Bitbucket Server's. Called from
    /// `crate::face::face`, once, so every call on a Server forge refuses before any request.
    pub fn face(forge: Forge, token: Option<Token>) -> Box<dyn Face> {
        if is_server(&forge) {
            Box::new(ServerFace(forge, token))
        } else {
            Box::new(Self::new(forge, token))
        }
    }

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

/// The request for `at`, a path below the API root or a whole-URL `next` taken from an answer. A whole URL is
/// sent the credential only on the forge's API origin: off that origin it is refused before anything is sent.
fn get_at(rest: &Rest, at: &str) -> Result<crate::http::Request> {
    if let Some(_scheme) = at.split_once("://").map(|(scheme, _)| scheme) {
        rest::same_origin(at, &rest.api)?;
        Ok(rest.to(Method::Get, at, None))
    } else {
        Ok(rest.get(at))
    }
}

/// The request for a whole-URL `next` taken from an answer, checked against the forge's API origin before the
/// credential is put on it.
fn next_at(rest: &Rest, at: &str) -> Result<crate::http::Request> {
    rest::same_origin(at, &rest.api)?;
    Ok(rest.to(Method::Get, at, None))
}

fn values(answer: crate::http::Response) -> Result<(Vec<Value>, Option<String>)> {
    let value = rest::json(answer, &[200])?;
    let next = rest::page_next(&value);
    Ok((rest::paged_values(&value)?, next))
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
        if let Err(error) = check_ref_name(rev) {
            return Step::fail(error);
        }
        let rest = self.rest.clone();
        let at = format!(
            "{}/src/{}/{}?format=meta",
            repo_base(repo),
            encode(rev),
            encode_path(path.trim_start_matches('/'))
        );
        Step::send(rest.get(&at), |answer| match answer.status {
            // The meta answer names the path `commit_file` or `commit_directory`; only a file exists as a file.
            200 => {
                let value = answer.json()?;
                Ok(Step::done(meta_kind(&value)? == Meta::File))
            }
            404 => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Vec<u8>>> {
        if let Err(error) = check_ref_name(rev) {
            return Step::fail(error);
        }
        // The meta read and the bytes read must see one commit: at a branch name a push between them would
        // split the pair, so a rev that is not already a full commit id is resolved once (as `resolve` does: a
        // branch, else any revision Bitbucket names a commit by, a tag included) and both reads go to that id. A
        // rev that does not resolve is absent, as a missing file is.
        if !is_full_commit_id(rev) {
            let rest = self.rest.clone();
            let repo_owned = repo.clone();
            let path = path.to_owned();
            return self
                .resolve(repo, rev)
                .and_then(move |resolved| match resolved {
                    Some(resolved) => file_at(rest, &repo_owned, &path, &resolved.commit),
                    None => Step::done(None),
                });
        }
        file_at(self.rest.clone(), repo, path, rev)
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
        // The multipart commit puts each path raw into a `name="..."` part header, and Bitbucket's form parser
        // documents no escape for it: a path holding a double quote, a carriage return, a line feed or any
        // other control character cannot be carried, so it is refused as `Invalid`, naming the path, before
        // any request (and before the plainer path checks below, which would name it less exactly).
        for change in &commit.changes {
            if let Err(error) = check_multipart_path(change.path()) {
                return Step::fail(error);
            }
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
                // A caller's `expected_head` that the head just read is not already refuses here, before any
                // read or POST.
                check_expected_head(&commit.branch, &commit.expected_head, Some(&head))?;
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

    fn tag(&self, repo: &RepoId, name: &str) -> Step<Option<Tag>> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let at = format!("{}/refs/tags/{}", repo_base(repo), encode_path(name));
        Step::send(self.rest.get(&at), |answer| match answer.status {
            200 => tag(&answer.json()?).map(|t| Step::done(Some(t))),
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    /// Create the annotated tag `name` on `target` (a branch, a tag or a commit) with `message`.
    ///
    /// Bitbucket Cloud's documentation for creating a tag (`POST /repositories/{workspace}/{repo_slug}/refs/tags`)
    /// lists `name`, `target.hash` and `message` as the request body, and the tag it returns carries the
    /// `message` (as a tag read back does). What the documentation does not say is that the message is stored
    /// as the tag's annotation in git: until that is verified against a real Bitbucket Cloud, a `RepoLock`
    /// message read back from a tag created here should be treated as the forge's word, not a verified
    /// annotation. A refusal is refused as [`Error::Conflict`] only when its message says the tag already
    /// exists; any other refusal is the ordinary failure.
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
        // Bitbucket wants a commit hash: a branch (or tag) target is resolved first.
        self.resolve(&repo, &target)
            .and_then(move |resolved| match resolved {
                Some(resolved) => create_tag_at(rest, repo, name, resolved.commit, message),
                None => Step::fail(Error::Invalid(format!(
                    "tag target {target:?} does not resolve to a commit"
                ))),
            })
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Step<bool> {
        if let Err(error) = check_ref_name(name) {
            return Step::fail(error);
        }
        let request = self.rest.send(
            Method::Delete,
            &format!("{}/refs/tags/{}", repo_base(repo), encode_path(name)),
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
        // One page, paged by the whole-URL `next` (checked on the API origin, like every `next` here): the
        // page's `next` request is the one after the asked page.
        let asked = page;
        let asked_api = self.rest.api.clone();
        let at = format!(
            "{}/refs/tags?page={}&pagelen={}",
            repo_base(repo),
            asked.page,
            asked.per_page
        );
        let request = match get_at(&self.rest, &at) {
            Ok(request) => request,
            Err(error) => return Step::fail(error),
        };
        Step::send(request, move |answer| {
            let (rows, next) = values(answer)?;
            let items = rows.iter().map(tag).collect::<Result<Vec<_>>>()?;
            if let Some(bad) = &next {
                // A whole-URL `next` off the API origin is refused before it is handed on: the credential
                // would go to it on the next page (see `next_at`).
                rest::same_origin(bad, &asked_api)?;
            }
            let next = next.map(|_| PageRequest {
                page: asked.page + 1,
                per_page: asked.per_page,
            });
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
        let at = format!(
            "{}/commit/{sha}/statuses?sort=-updated_on&pagelen={PAGE_SIZE}",
            repo_base(repo)
        );
        statuses_from(
            self.rest.clone(),
            at,
            0,
            StatusList {
                items: Vec::new(),
                truncated: false,
                total: None,
            },
        )
    }

    fn branch_head(&self, repo: &RepoId, branch: &str) -> Step<Option<String>> {
        if let Err(error) = check_ref_name(branch) {
            return Step::fail(error);
        }
        let at = format!("{}/refs/branches/{}", repo_base(repo), encode_path(branch));
        Step::send(self.rest.get(&at), |answer| {
            rest::optional(answer)?
                .map(|v| rest::text(v.pointer("/target").unwrap_or(&Value::Null), "hash"))
                .transpose()
                .map(Step::done)
        })
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Step<Page<PullRequest>> {
        let states = match filter {
            PullFilter::Open => "state=OPEN",
            PullFilter::Closed => "state=MERGED&state=DECLINED&state=SUPERSEDED",
            PullFilter::All => "state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED",
        };
        // This listing serves at most 50 a page.
        let asked = PageRequest {
            page: page.page,
            per_page: page.per_page.min(50),
        };
        let at = format!(
            "{}/pullrequests?{states}&page={}&pagelen={}",
            repo_base(repo),
            asked.page,
            asked.per_page
        );
        let rest = self.rest.clone();
        Step::send(self.rest.get(&at), move |answer| {
            let (rows, next) = values(answer)?;
            let next = next.map(|_| PageRequest {
                page: asked.page + 1,
                per_page: asked.per_page,
            });
            let read = rows.iter().map(pull_request).collect::<Result<Vec<_>>>()?;
            Ok(full_ids(rest, read, BTreeMap::new()).map(move |items| Page { items, next }))
        })
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Step<Option<PullRequest>> {
        let at = format!("{}/pullrequests/{number}", repo_base(repo));
        let rest = self.rest.clone();
        Step::send(self.rest.get(&at), move |answer| {
            Ok(match rest::optional(answer)? {
                Some(v) => full_ids(rest, vec![pull_request(&v)?], BTreeMap::new())
                    .map(|mut read| read.pop()),
                None => Step::done(None),
            })
        })
    }

    fn is_ancestor(&self, repo: &RepoId, ancestor: &str, descendant: &str) -> Step<bool> {
        if let Err(error) = check_sha(ancestor).and_then(|()| check_sha(descendant)) {
            return Step::fail(error);
        }
        if ancestor.eq_ignore_ascii_case(descendant) {
            return Step::done(true);
        }
        let at = format!("{}/merge-base/{ancestor}..{descendant}", repo_base(repo));
        let ancestor = ancestor.to_owned();
        Step::send(self.rest.get(&at), move |answer| {
            // A commit the repository does not hold is an error (404), never "no".
            let value = rest::json(answer, &[200])?;
            Ok(Step::done(
                rest::text(&value, "hash")?.eq_ignore_ascii_case(&ancestor),
            ))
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
        if let Err(error) = check_ref_name(rev) {
            return Step::fail(error);
        }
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

    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Step<(Request, Pointer)> {
        lfs::download(&self.rest.forge, self.rest.token().cloned(), repo, pointer)
    }

    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
        lfs::upload(&self.rest.forge, self.rest.token().cloned(), repo, bytes)
    }
}

/// One tag as Bitbucket writes it: its name, its target's hash, and its message (empty for a lightweight tag).
fn tag(v: &Value) -> Result<Tag> {
    Ok(Tag {
        name: rest::text(v, "name")?,
        sha: rest::text(v.pointer("/target").unwrap_or(&Value::Null), "hash")?,
        message: rest::text_or_empty(v, "message").trim_end().to_owned(),
    })
}

/// Create the tag `name` on the commit `commit` with `message`. A refusal is [`Error::Conflict`] only when
/// its error message says the tag already exists; any other refusal is the ordinary failure (Bitbucket
/// refuses a repeated tag with 400).
fn create_tag_at(
    rest: Rest,
    repo: RepoId,
    name: String,
    commit: String,
    message: String,
) -> Step<Tag> {
    let body = serde_json::json!({
        "name": name, "target": {"hash": commit}, "message": message
    });
    let request = rest.send(
        Method::Post,
        &format!("{}/refs/tags", repo_base(&repo)),
        Some(&body),
        None,
    );
    Step::send(request, |answer| match answer.status {
        200 | 201 => tag(&answer.json()?).map(Step::done),
        // Bitbucket refuses a repeated tag with 400 whose message says it already exists; any other
        // refusal (400 or another status) is the ordinary failure.
        _ if rest::says_already_exists(&answer) => Err(Error::Conflict(rest::message(&answer))),
        _ => Err(rest::failure(&answer)),
    })
}

/// Whether `rev` is already a full 40-hex commit id, so it names one commit and needs no resolve read.
fn is_full_commit_id(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Read a file at one commit id: the `?format=meta` read first (a directory or an absence is `None`), then
/// the bytes. Both reads name the same id, so they see the same commit.
fn file_at(rest: Rest, repo: &RepoId, path: &str, commit: &str) -> Step<Option<Vec<u8>>> {
    let meta_at = format!(
        "{}/src/{}/{}?format=meta",
        repo_base(repo),
        encode(commit),
        encode_path(path.trim_start_matches('/'))
    );
    let bytes_at = format!(
        "{}/src/{}/{}",
        repo_base(repo),
        encode(commit),
        encode_path(path.trim_start_matches('/'))
    );
    Step::send(rest.clone().get(&meta_at), move |answer| {
        match answer.status {
            200 => match meta_kind(&answer.json()?)? {
                // The bytes are read only for a file: a file whose bytes are themselves a listing shape
                // (`{"values": ...}`) is still that file, and a directory is still absent.
                Meta::File => Ok(Step::send(rest.get(&bytes_at), |answer| {
                    match answer.status {
                        200 => Ok(Step::done(Some(answer.body))),
                        404 => Ok(Step::done(None)),
                        _ => Err(rest::failure(&answer)),
                    }
                })),
                Meta::Directory => Ok(Step::done(None)),
            },
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        }
    })
}

/// Every call on a Bitbucket Server (self-hosted) forge refuses it (LFS excepted, below): this driver speaks
/// Bitbucket Cloud only, so no Cloud request is ever built for one. The operation named is
/// "Bitbucket Server (self-hosted)".
struct ServerFace(Forge, Option<Token>);

const SERVER_OP: &str = "Bitbucket Server (self-hosted)";

fn server_refusal<T: 'static>(forge: &Forge) -> Step<T> {
    let _ = forge;
    Step::fail(Error::NotSupported {
        kind: crate::forge::Kind::Bitbucket,
        operation: SERVER_OP,
    })
}

impl Face for ServerFace {
    fn forge(&self) -> &Forge {
        &self.0
    }

    fn whoami(&self) -> Step<User> {
        server_refusal(self.forge())
    }

    fn repositories(&self, _page: PageRequest) -> Step<Page<Repository>> {
        server_refusal(self.forge())
    }

    fn repository(&self, _repo: &RepoId) -> Step<Option<Repository>> {
        server_refusal(self.forge())
    }

    fn file_exists(&self, _repo: &RepoId, _path: &str, _rev: &str) -> Step<bool> {
        server_refusal(self.forge())
    }

    fn file(&self, _repo: &RepoId, _path: &str, _rev: &str) -> Step<Option<Vec<u8>>> {
        server_refusal(self.forge())
    }

    fn pulls(
        &self,
        _repo: &RepoId,
        _filter: PullFilter,
        _page: PageRequest,
    ) -> Step<Page<PullRequest>> {
        server_refusal(self.forge())
    }

    fn pull(&self, _repo: &RepoId, _number: u64) -> Step<Option<PullRequest>> {
        server_refusal(self.forge())
    }

    fn open_pull(&self, _repo: &RepoId, _pull: &NewPull) -> Step<PullRequest> {
        server_refusal(self.forge())
    }

    fn merge_pull(&self, _repo: &RepoId, _number: u64, _style: MergeStyle) -> Step<()> {
        server_refusal(self.forge())
    }

    fn close_pull(&self, _repo: &RepoId, _number: u64) -> Step<PullRequest> {
        server_refusal(self.forge())
    }

    fn tag(&self, _repo: &RepoId, _name: &str) -> Step<Option<Tag>> {
        server_refusal(self.forge())
    }

    fn create_tag(&self, _repo: &RepoId, _name: &str, _target: &str, _message: &str) -> Step<Tag> {
        server_refusal(self.forge())
    }

    fn delete_tag(&self, _repo: &RepoId, _name: &str) -> Step<bool> {
        server_refusal(self.forge())
    }

    fn list_tags(&self, _repo: &RepoId, _page: PageRequest) -> Step<Page<Tag>> {
        server_refusal(self.forge())
    }

    fn set_status(&self, _repo: &RepoId, _sha: &str, _status: &NewStatus) -> Step<CommitStatus> {
        server_refusal(self.forge())
    }

    fn statuses(&self, _repo: &RepoId, _sha: &str) -> Step<Vec<CommitStatus>> {
        server_refusal(self.forge())
    }

    fn statuses_listing(&self, _repo: &RepoId, _sha: &str) -> Step<StatusList> {
        server_refusal(self.forge())
    }

    fn wiki_exists(&self, _repo: &RepoId) -> Step<bool> {
        server_refusal(self.forge())
    }

    fn open_wiki(&self, _repo: &RepoId, _title: &str, _content: &[u8], _message: &str) -> Step<()> {
        server_refusal(self.forge())
    }

    fn release_asset(
        &self,
        _repo: &RepoId,
        _release: &Release,
        _name: &str,
    ) -> Step<Option<Asset>> {
        server_refusal(self.forge())
    }

    fn package_put(&self, _file: &PackageFile, _body: &[u8]) -> Step<Put> {
        server_refusal(self.forge())
    }

    fn package_get(&self, _file: &PackageFile) -> Step<Option<Vec<u8>>> {
        server_refusal(self.forge())
    }

    fn is_ancestor(&self, _repo: &RepoId, _ancestor: &str, _descendant: &str) -> Step<bool> {
        server_refusal(self.forge())
    }

    fn issue(&self, _repo: &RepoId, _number: u64) -> Step<Option<Issue>> {
        server_refusal(self.forge())
    }

    fn issue_comments(&self, _repo: &RepoId, _number: u64) -> Step<Vec<IssueComment>> {
        server_refusal(self.forge())
    }

    fn create_comment(&self, _repo: &RepoId, _number: u64, _body: &str) -> Step<IssueComment> {
        server_refusal(self.forge())
    }

    fn branch_head(&self, _repo: &RepoId, _branch: &str) -> Step<Option<String>> {
        server_refusal(self.forge())
    }

    fn release_by_tag(&self, _repo: &RepoId, _tag: &str) -> Step<Option<ReleaseInfo>> {
        server_refusal(self.forge())
    }

    fn create_draft(&self, _repo: &RepoId, _release: &NewRelease) -> Step<ReleaseInfo> {
        server_refusal(self.forge())
    }

    fn publish_release(
        &self,
        _repo: &RepoId,
        _id: u64,
        _tag: &str,
        _title: &str,
        _notes: &str,
    ) -> Step<ReleaseInfo> {
        server_refusal(self.forge())
    }

    fn publish_prerelease(
        &self,
        _repo: &RepoId,
        _id: u64,
        _tag: &str,
        _title: &str,
        _notes: &str,
    ) -> Step<ReleaseInfo> {
        server_refusal(self.forge())
    }

    fn delete_release(&self, _repo: &RepoId, _id: u64) -> Step<bool> {
        server_refusal(self.forge())
    }

    fn upload_release_file(
        &self,
        _repo: &RepoId,
        _release: u64,
        _name: &str,
        _body: &[u8],
    ) -> Step<ReleaseFile> {
        server_refusal(self.forge())
    }

    fn delete_release_file(&self, _repo: &RepoId, _release: u64, _file: u64) -> Step<bool> {
        server_refusal(self.forge())
    }

    fn download_release_file(&self, _repo: &RepoId, _file: &ReleaseFile) -> Step<Option<Vec<u8>>> {
        server_refusal(self.forge())
    }

    fn write_file(&self, _repo: &RepoId, _file: &NewFile) -> Step<FileWrite> {
        server_refusal(self.forge())
    }

    fn commit_files(&self, _repo: &RepoId, _commit: &NewCommit) -> Step<CommitWrite> {
        server_refusal(self.forge())
    }

    fn branches(&self, _repo: &RepoId) -> Step<Vec<Branch>> {
        server_refusal(self.forge())
    }

    fn commit(&self, _repo: &RepoId, _sha: &str) -> Step<Option<Version>> {
        server_refusal(self.forge())
    }

    fn resolve(&self, _repo: &RepoId, _name: &str) -> Step<Option<Resolved>> {
        server_refusal(self.forge())
    }

    fn tree(&self, _repo: &RepoId, _commit: &str) -> Step<Vec<TreeFile>> {
        server_refusal(self.forge())
    }

    fn history(
        &self,
        _repo: &RepoId,
        _rev: &str,
        _path: &str,
        _limit: Option<usize>,
    ) -> Step<Vec<Version>> {
        server_refusal(self.forge())
    }

    fn tag_verification(&self, _repo: &RepoId, _name: &str) -> Step<Option<Verification>> {
        server_refusal(self.forge())
    }

    fn commit_verification(&self, _repo: &RepoId, _sha: &str) -> Step<Option<Verification>> {
        server_refusal(self.forge())
    }

    fn commit_runs(&self, _repo: &RepoId, _sha: &str) -> Step<Vec<WorkflowRun>> {
        server_refusal(self.forge())
    }

    fn runs(&self, _repo: &RepoId, _filter: &RunFilter, _page: PageRequest) -> Step<Page<Run>> {
        server_refusal(self.forge())
    }

    fn all_runs(&self, _repo: &RepoId, _filter: &RunFilter) -> Step<Vec<Run>> {
        server_refusal(self.forge())
    }

    fn run(&self, _repo: &RepoId, _id: u64) -> Step<Option<Run>> {
        server_refusal(self.forge())
    }

    fn run_jobs(&self, _repo: &RepoId, _run: u64) -> Step<Option<Vec<Job>>> {
        server_refusal(self.forge())
    }

    fn job_log(&self, _repo: &RepoId, _job: u64) -> Step<Option<Vec<u8>>> {
        server_refusal(self.forge())
    }

    fn dispatch_workflow(&self, _repo: &RepoId, _dispatch: &NewDispatch) -> Step<()> {
        server_refusal(self.forge())
    }

    fn cancel_run(&self, _repo: &RepoId, _id: u64) -> Step<bool> {
        server_refusal(self.forge())
    }

    fn rerun_job(&self, _repo: &RepoId, _job: u64) -> Step<bool> {
        server_refusal(self.forge())
    }

    // Git LFS is the one call a Server forge still answers: its batch endpoint is derived from the forge's
    // base (`{base}/{owner}/{name}.git/info/lfs`), never from the Cloud API root, so it is the same there.
    fn lfs_download(
        &self,
        repo: &RepoId,
        pointer: &Pointer,
    ) -> Step<(crate::http::Request, Pointer)> {
        lfs::download(&self.0, self.1.clone(), repo, pointer)
    }

    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
        lfs::upload(&self.0, self.1.clone(), repo, bytes)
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
    let request = match get_at(&rest, &at) {
        Ok(request) => request,
        Err(error) => return Step::fail(error),
    };
    Step::send(request, move |answer| {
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
    let request = match get_at(&rest, &at) {
        Ok(request) => request,
        Err(error) => return Step::fail(error),
    };
    Step::send(request, move |answer| {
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

/// What one change still has to do after its read: its path, the bytes to write (nothing for a delete), the
/// bytes it already held (nothing when the path was absent), and the mode the meta answer carried for a file
/// held (`None` when absent or a directory).
struct Held {
    path: String,
    wanted: Option<Vec<u8>>,
    held: Option<Vec<u8>>,
    mode: Option<String>,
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
fn commit_reads(state: CommitState, at: usize, helds: Vec<Held>) -> Step<CommitWrite> {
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
                mode: held.mode.clone(),
            })
            .collect();
        if pending.is_empty() {
            return Step::done(CommitWrite::Unchanged);
        }
        // An update keeps the file's mode in git, but Bitbucket's multipart commit carries no per-file mode: a
        // written path whose mode at the head was not `100644` would lose its mode, so refuse it with
        // `Error::FileMode` before any write (as Forgejo does). Only paths that are writes onto an existing
        // file need their mode; the meta read above already carried it through `attributes`, so no folder
        // listing is read for it. Creates and deletes need none.
        for held in &pending {
            if held.wanted.is_some() && held.held.is_some() {
                if let Some(mode) = &held.mode {
                    if mode != "100644" {
                        return Step::fail(Error::FileMode {
                            path: held.path.clone(),
                            mode: mode.clone(),
                        });
                    }
                }
            }
        }
        return commit_post(state, pending);
    }
    let change = &state.commit.changes[at];
    let path = change.path().to_owned();
    let wanted = match change {
        Change::Write { content, .. } => Some(content.clone()),
        Change::Delete { .. } => None,
    };
    let expected = change.expected().clone();
    let head = state.head.clone();
    let repo = state.repo.clone();
    let rest = state.rest.clone();
    let commit = state.commit.clone();
    let one = ReadOne {
        path: path.clone(),
        wanted: wanted.clone(),
        expected: expected.clone(),
    };
    let meta_at = format!(
        "{}/src/{}/{}?format=meta",
        repo_base(&repo),
        encode(&head),
        encode_path(&path)
    );
    let bytes_at = format!(
        "{}/src/{}/{}",
        repo_base(&repo),
        encode(&head),
        encode_path(path.trim_start_matches('/'))
    );
    Step::send(rest.clone().get(&meta_at), move |answer| {
        // What the path is, asked of the meta answer rather than guessed from a body: nothing (404), a
        // directory (not a file: nothing held), or a file, whose bytes are then read.
        // `mode_of` is Some for every file entry, so a file held is told by it; a directory and an absent
        // path hold nothing.
        let (held_is_file, mode) = match answer.status {
            404 => (false, None),
            200 => {
                let value = answer.json()?;
                match meta_kind(&value)? {
                    Meta::Directory => (false, None),
                    Meta::File => (true, mode_of(&value)),
                }
            }
            _ => return Err(rest::failure(&answer)),
        };
        if held_is_file {
            let state = CommitState {
                rest: rest.clone(),
                repo: repo.clone(),
                commit: commit.clone(),
                head: head.clone(),
            };
            Ok(Step::send(rest.get(&bytes_at), move |answer| {
                let (held, held_mode) = match answer.status {
                    200 => (Some(answer.body.clone()), mode),
                    404 => (None, None),
                    _ => return Err(rest::failure(&answer)),
                };
                finish_read(state, one, held, held_mode, at, helds)
            }))
        } else {
            finish_read(
                CommitState {
                    rest,
                    repo,
                    commit,
                    head,
                },
                one,
                None,
                None,
                at,
                helds,
            )
        }
    })
}

/// One change being read at the head: its path, the bytes wanted (nothing for a delete), and the caller's
/// expected version, when one was given.
struct ReadOne {
    path: String,
    wanted: Option<Vec<u8>>,
    expected: Option<Expected>,
}

/// Check one change's `Expected` against what its meta and bytes reads held, record it, and read the next
/// change. The expectation is checked before the change is judged already true; Bitbucket gives no blob id, so
/// the one compared is the git blob id of the bytes held at the head.
fn finish_read(
    state: CommitState,
    one: ReadOne,
    held: Option<Vec<u8>>,
    mode: Option<String>,
    at: usize,
    mut helds: Vec<Held>,
) -> Result<Step<CommitWrite>> {
    let found = held.as_deref().map(crate::model::blob_id);
    crate::model::check_expected(&one.path, &one.expected, found.as_deref())?;
    helds.push(Held {
        path: one.path,
        wanted: one.wanted,
        held,
        mode,
    });
    Ok(commit_reads(state, at + 1, helds))
}

/// What a path at a revision is, as its `?format=meta` answer names it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Meta {
    File,
    Directory,
}

/// The kind a meta answer names: `commit_file` or `commit_directory`. Anything else is an answer that cannot be
/// read, never a guess from the body's shape.
fn meta_kind(value: &Value) -> Result<Meta> {
    match value.get("type").and_then(Value::as_str) {
        Some("commit_file") => Ok(Meta::File),
        Some("commit_directory") => Ok(Meta::Directory),
        other => Err(Error::Answer(format!(
            "a meta answer whose type is {other:?}, not commit_file or commit_directory"
        ))),
    }
}

/// A path the multipart commit can carry: the path goes raw into a `name="..."` part header, and Bitbucket's
/// form parser documents no escape, so a double quote, a carriage return, a line feed or any other control
/// character in it is refused (named) before any request.
fn check_multipart_path(path: &str) -> Result<()> {
    if path.chars().any(|c| c == '"' || c.is_control()) {
        Err(Error::Invalid(format!(
            "path {path:?} cannot be carried in a multipart commit: it holds a double quote or a control character"
        )))
    } else {
        Ok(())
    }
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

/// POST the one multipart commit. `parents` is the head read above (or the caller's `expected_head`, when
/// given), so a branch that moved refuses: Bitbucket documents a 409 when a given parent is not the branch
/// tip at request time, and 409/412 is [`Error::Conflict`]. The new commit is the last segment of the
/// `Location` header of the 201.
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
    // With an `expected_head`, `parents` is that head, never a re-read one: Bitbucket documents that when
    // the named branch exists and a parent is given, it asserts the parent is the branch tip at request
    // time and otherwise returns 409, which maps to `Error::Conflict` below.
    let want = commit.expected_head.as_deref();
    let mut fields: Vec<(&str, &str)> = Vec::new();
    fields.push(("message", commit.message.as_str()));
    fields.push(("branch", commit.branch.as_str()));
    fields.push(("parents", want.unwrap_or(head.as_str())));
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
    let request = match next_at(&rest, &at) {
        Ok(request) => request,
        Err(error) => return Step::fail(error),
    };
    Step::send(request, move |answer| {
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

/// The statuses of a commit, newest first. Bitbucket keeps one status per `key`, so there are no earlier updates to
/// list. Past the page bound the list is marked truncated.
fn statuses_from(rest: Rest, at: String, pages: usize, mut list: StatusList) -> Step<StatusList> {
    if pages >= STATUS_PAGES {
        list.truncated = true;
        return Step::done(list);
    }
    let request = match get_at(&rest, &at) {
        Ok(request) => request,
        Err(error) => return Step::fail(error),
    };
    Step::send(request, |answer| {
        let value = rest::json(answer, &[200])?;
        let total = value.get("size").and_then(Value::as_u64);
        let next = rest::page_next(&value);
        let got: Vec<CommitStatus> = rest::paged_values(&value)?
            .iter()
            .map(status)
            .collect::<Result<_>>()?;
        Ok(Step::done((got, next, total)))
    })
    .and_then(move |(got, next, total)| {
        list.items.extend(got);
        list.total = list.total.or(total);
        match next {
            Some(next) => statuses_from(rest, next, pages + 1, list),
            None => Step::done(list),
        }
    })
}

/// One commit status as Bitbucket writes it: its `key` is the context. It has no numeric id.
fn status(v: &Value) -> Result<CommitStatus> {
    let context = rest::text(v, "key")?;
    let word = rest::text(v, "state")?;
    let state = match word.as_str() {
        "SUCCESSFUL" => StatusState::Success,
        "FAILED" => StatusState::Failure,
        "INPROGRESS" => StatusState::Pending,
        "STOPPED" => StatusState::Error,
        other => {
            return Err(Error::Answer(format!(
                "unknown status state \"{other}\" on context {context}"
            )))
        }
    };
    let updated = rest::text_or_empty(v, "updated_on");
    Ok(CommitStatus {
        id: None,
        state,
        context,
        description: rest::text_or_empty(v, "description"),
        target_url: v
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        // When the state now shown was set.
        created: if updated.is_empty() {
            rest::text_or_empty(v, "created_on")
        } else {
            updated
        },
    })
}

fn pull_request(v: &Value) -> Result<PullRequest> {
    let state = match rest::text(v, "state")?.as_str() {
        "OPEN" => PullState::Open,
        "MERGED" => PullState::Merged,
        "DECLINED" | "SUPERSEDED" => PullState::Closed,
        other => {
            return Err(Error::Answer(format!(
                "unknown pull request state \"{other}\""
            )))
        }
    };
    let side = |key: &str| -> Result<PullSide> {
        let side = &v[key];
        let branch = side
            .pointer("/branch/name")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Answer(format!("a pull request without its {key} branch")))?;
        Ok(PullSide {
            branch: branch.to_owned(),
            // Abbreviated by Bitbucket; `full_ids` reads the whole id.
            sha: side
                .pointer("/commit/hash")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            repo: side
                .pointer("/repository/full_name")
                .and_then(Value::as_str)
                .map(RepoId::parse)
                .transpose()?,
        })
    };
    let author = v["author"]["nickname"]
        .as_str()
        .or_else(|| v["author"]["display_name"].as_str())
        .unwrap_or_default()
        .to_owned();
    Ok(PullRequest {
        number: rest::number(v, "id")?,
        title: rest::text(v, "title")?,
        body: v["summary"]["raw"]
            .as_str()
            .or_else(|| v["description"].as_str())
            .unwrap_or_default()
            .to_owned(),
        state,
        draft: rest::flag(v, "draft"),
        author,
        head: side("source")?,
        base: side("destination")?,
        web_url: v
            .pointer("/links/html/href")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Answer("a pull request without its page".into()))?
            .to_owned(),
    })
}

/// Replace every abbreviated commit id in `pulls` with the full one, asking once for each. A side whose repository
/// is gone, or whose commit the forge no longer finds, keeps no id at all (an empty text): a shortened id is never
/// passed on as a commit id.
fn full_ids(
    rest: Rest,
    mut pulls: Vec<PullRequest>,
    mut known: BTreeMap<(String, String), String>,
) -> Step<Vec<PullRequest>> {
    for index in 0..pulls.len() * 2 {
        let pull = &mut pulls[index / 2];
        let side = if index % 2 == 0 {
            &mut pull.head
        } else {
            &mut pull.base
        };
        if side.sha.is_empty() || is_full_commit_id(&side.sha) {
            continue;
        }
        let Some(repo) = &side.repo else {
            side.sha.clear();
            continue;
        };
        let key = (repo.to_string(), side.sha.clone());
        match known.get(&key) {
            Some(full) => side.sha.clone_from(full),
            None => {
                let at = format!("{}/commit/{}", repo_base(repo), encode(&side.sha));
                return Step::send(rest.get(&at), move |answer| {
                    let full = rest::optional(answer)?
                        .map(|v| rest::text(&v, "hash"))
                        .transpose()?
                        .unwrap_or_default();
                    known.insert(key, full);
                    Ok(full_ids(rest, pulls, known))
                });
            }
        }
    }
    Step::done(pulls)
}
