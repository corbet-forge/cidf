//! The driver for Forgejo and Gitea (`/api/v1`).
use crate::api::{Api, Token};
use crate::face::Face;
use crate::forge::Forge;
use crate::http::{Http, Method};
use crate::model::*;
use crate::rest::{self, repo_path, Rest};
use crate::step::Step;
use crate::url::{encode, encode_path};
use crate::{Error, Result};
use serde_json::{json, Value};
use std::sync::Arc;

const HEADERS: &[(&str, &str)] = &[("Accept", "application/json")];

/// The most pages of a commit's statuses read (Forgejo answers 50 a page).
const STATUS_PAGES: u32 = 20;

pub(crate) struct Forgejo {
    rest: Rest,
    http: Option<Arc<dyn Http>>,
}

impl Forgejo {
    pub fn new(forge: Forge, token: Option<Token>) -> Self {
        Self {
            rest: Rest::new(forge, token, HEADERS),
            http: None,
        }
    }

    pub fn connected(forge: Forge, http: Arc<dyn Http>, token: Option<Token>) -> Self {
        Self {
            rest: Rest::new(forge, token, HEADERS),
            http: Some(http),
        }
    }

    fn drive<T>(&self, step: Step<T>) -> Result<T> {
        crate::step::drive(self.http.as_deref().expect("a connected driver"), step)
    }
}

fn paged(path: &str, page: PageRequest) -> String {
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

impl Api for Forgejo {
    fn forge(&self) -> &Forge {
        Face::forge(self)
    }

    fn whoami(&self) -> Result<User> {
        self.drive(Face::whoami(self))
    }

    fn repositories(&self, page: PageRequest) -> Result<Page<Repository>> {
        self.drive(Face::repositories(self, page))
    }

    fn repository(&self, repo: &RepoId) -> Result<Option<Repository>> {
        self.drive(Face::repository(self, repo))
    }

    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Result<bool> {
        self.drive(Face::file_exists(self, repo, path, rev))
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<Vec<u8>>> {
        self.drive(Face::file(self, repo, path, rev))
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Result<Page<PullRequest>> {
        self.drive(Face::pulls(self, repo, filter, page))
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Result<Option<PullRequest>> {
        self.drive(Face::pull(self, repo, number))
    }

    fn open_pull(&self, repo: &RepoId, pull: &NewPull) -> Result<PullRequest> {
        self.drive(Face::open_pull(self, repo, pull))
    }

    fn merge_pull(&self, repo: &RepoId, number: u64, style: MergeStyle) -> Result<()> {
        self.drive(Face::merge_pull(self, repo, number, style))
    }

    fn close_pull(&self, repo: &RepoId, number: u64) -> Result<PullRequest> {
        self.drive(Face::close_pull(self, repo, number))
    }

    fn tag(&self, repo: &RepoId, name: &str) -> Result<Option<Tag>> {
        self.drive(Face::tag(self, repo, name))
    }

    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Result<Tag> {
        self.drive(Face::create_tag(self, repo, name, target, message))
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Result<bool> {
        self.drive(Face::delete_tag(self, repo, name))
    }

    fn set_status(&self, repo: &RepoId, sha: &str, status: &NewStatus) -> Result<CommitStatus> {
        self.drive(Face::set_status(self, repo, sha, status))
    }

    fn statuses(&self, repo: &RepoId, sha: &str) -> Result<Vec<CommitStatus>> {
        self.drive(Face::statuses(self, repo, sha))
    }

    fn wiki_exists(&self, repo: &RepoId) -> Result<bool> {
        self.drive(Face::wiki_exists(self, repo))
    }

    fn open_wiki(&self, repo: &RepoId, title: &str, content: &[u8], message: &str) -> Result<()> {
        self.drive(Face::open_wiki(self, repo, title, content, message))
    }

    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Result<Option<Asset>> {
        self.drive(Face::release_asset(self, repo, release, name))
    }
}

/// A commit's full name (40 or 64 hexadecimal characters): statuses are set on commits, never on names that move.
pub(crate) fn check_sha(sha: &str) -> Result<()> {
    if matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(Error::Address(format!("{sha} is not a full commit id")))
    }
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
