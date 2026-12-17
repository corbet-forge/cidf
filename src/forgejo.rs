//! The driver for Forgejo and Gitea (`/api/v1`).
use crate::api::Token;
use crate::face::Face;
use crate::forge::Forge;
use crate::http::Method;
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

pub(crate) struct Forgejo {
    pub(crate) rest: Rest,
}

impl Forgejo {
    pub fn new(forge: Forge, token: Option<Token>) -> Self {
        Self {
            rest: Rest::new(forge, token, HEADERS),
        }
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
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/tags", repo_path(repo)),
            Some(&json!({"tag_name": name, "target": target, "message": message})),
            None,
        );
        Step::send(request, |answer| {
            tag(&rest::json(answer, &[201])?).map(Step::done)
        })
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Step<bool> {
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
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        statuses_from(
            self.rest.clone(),
            repo.clone(),
            sha.to_owned(),
            PageRequest::first(50),
            Vec::new(),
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

fn statuses_from(
    rest: Rest,
    repo: RepoId,
    sha: String,
    page: PageRequest,
    mut all: Vec<CommitStatus>,
) -> Step<Vec<CommitStatus>> {
    if page.page > STATUS_PAGES {
        return Step::done(all);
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
        rest::page(answer, page, rest::status).map(Step::done)
    })
    .and_then(move |got| {
        all.extend(got.items);
        match got.next {
            Some(next) => statuses_from(rest, repo, sha, next, all),
            None => Step::done(all),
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

/// A commit's full name (40 or 64 hexadecimal characters): statuses are set on commits, never on names that move.
pub(crate) fn check_sha(sha: &str) -> Result<()> {
    if matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(Error::Address(format!("{sha} is not a full commit id")))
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
