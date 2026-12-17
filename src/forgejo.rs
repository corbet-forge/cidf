//! The driver for Forgejo and Gitea (`/api/v1`).
use crate::api::{Api, Token};
use crate::forge::Forge;
use crate::http::{Http, Method, Response};
use crate::model::*;
use crate::rest::{self, repo_path, Rest};
use crate::url::{encode, encode_path};
use crate::{Error, Result};
use serde_json::{json, Value};
use std::sync::Arc;

const HEADERS: &[(&str, &str)] = &[("Accept", "application/json")];

/// The most pages of a commit's statuses read (Forgejo answers 50 a page).
const STATUS_PAGES: u32 = 20;

pub(crate) struct Forgejo {
    rest: Rest,
    http: Arc<dyn Http>,
}

impl Forgejo {
    pub fn new(forge: Forge, http: Arc<dyn Http>, token: Option<Token>) -> Self {
        Self {
            rest: Rest::new(forge, token, HEADERS),
            http,
        }
    }

    fn get(&self, path: &str) -> Result<Response> {
        self.http.send(&self.rest.get(path))
    }

    fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        accept: Option<&str>,
    ) -> Result<Response> {
        self.http.send(&self.rest.send(method, path, body, accept))
    }
}

fn paged(path: &str, page: PageRequest) -> String {
    let join = if path.contains('?') { '&' } else { '?' };
    format!("{path}{join}page={}&limit={}", page.page, page.per_page)
}

impl Api for Forgejo {
    fn forge(&self) -> &Forge {
        &self.rest.forge
    }

    fn whoami(&self) -> Result<User> {
        rest::user(&rest::json(self.get("/user")?, &[200])?, "full_name")
    }

    fn repositories(&self, page: PageRequest) -> Result<Page<Repository>> {
        rest::page(
            self.get(&paged("/user/repos", page))?,
            page,
            rest::repository,
        )
    }

    fn repository(&self, repo: &RepoId) -> Result<Option<Repository>> {
        rest::optional(self.get(&format!("/repos/{}", repo_path(repo)))?)?
            .map(|v| rest::repository(&v))
            .transpose()
    }

    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Result<bool> {
        let at = format!(
            "/repos/{}/contents/{}?ref={}",
            repo_path(repo),
            encode_path(path.trim_start_matches('/')),
            encode(rev)
        );
        Ok(match rest::optional(self.get(&at)?)? {
            // A directory answers a list; a file, a symbolic link or a submodule an object with its type.
            Some(Value::Object(o)) => o.get("type").and_then(Value::as_str) == Some("file"),
            _ => false,
        })
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<Vec<u8>>> {
        if !self.file_exists(repo, path, rev)? {
            return Ok(None);
        }
        let at = format!(
            "/repos/{}/raw/{}?ref={}",
            repo_path(repo),
            encode_path(path.trim_start_matches('/')),
            encode(rev)
        );
        let answer = self.send(Method::Get, &at, None, Some("*/*"))?;
        match answer.status {
            200 => Ok(Some(answer.body)),
            404 => Ok(None),
            _ => Err(rest::failure(&answer)),
        }
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Result<Page<PullRequest>> {
        let state = match filter {
            PullFilter::Open => "open",
            PullFilter::Closed => "closed",
            PullFilter::All => "all",
        };
        let path = paged(
            &format!("/repos/{}/pulls?state={state}", repo_path(repo)),
            page,
        );
        rest::page(self.get(&path)?, page, rest::pull)
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Result<Option<PullRequest>> {
        rest::optional(self.get(&format!("/repos/{}/pulls/{number}", repo_path(repo)))?)?
            .map(|v| rest::pull(&v))
            .transpose()
    }

    fn open_pull(&self, repo: &RepoId, pull: &NewPull) -> Result<PullRequest> {
        let body =
            json!({"title": pull.title, "body": pull.body, "head": pull.head, "base": pull.base});
        let answer = self.send(
            Method::Post,
            &format!("/repos/{}/pulls", repo_path(repo)),
            Some(&body),
            None,
        )?;
        rest::pull(&rest::json(answer, &[201])?)
    }

    fn merge_pull(&self, repo: &RepoId, number: u64, style: MergeStyle) -> Result<()> {
        let answer = self.send(
            Method::Post,
            &format!("/repos/{}/pulls/{number}/merge", repo_path(repo)),
            Some(&json!({"Do": style.as_str()})),
            None,
        )?;
        match answer.status {
            200 => Ok(()),
            _ => Err(rest::failure(&answer)),
        }
    }

    fn close_pull(&self, repo: &RepoId, number: u64) -> Result<PullRequest> {
        let answer = self.send(
            Method::Patch,
            &format!("/repos/{}/pulls/{number}", repo_path(repo)),
            Some(&json!({"state": "closed"})),
            None,
        )?;
        rest::pull(&rest::json(answer, &[201, 200])?)
    }

    fn tag(&self, repo: &RepoId, name: &str) -> Result<Option<Tag>> {
        rest::optional(self.get(&format!(
            "/repos/{}/tags/{}",
            repo_path(repo),
            encode_path(name)
        ))?)?
        .map(|v| tag(&v))
        .transpose()
    }

    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Result<Tag> {
        let answer = self.send(
            Method::Post,
            &format!("/repos/{}/tags", repo_path(repo)),
            Some(&json!({"tag_name": name, "target": target, "message": message})),
            None,
        )?;
        tag(&rest::json(answer, &[201])?)
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Result<bool> {
        let answer = self.send(
            Method::Delete,
            &format!("/repos/{}/tags/{}", repo_path(repo), encode_path(name)),
            None,
            None,
        )?;
        match answer.status {
            204 => Ok(true),
            404 => Ok(false),
            _ => Err(rest::failure(&answer)),
        }
    }

    fn set_status(&self, repo: &RepoId, sha: &str, status: &NewStatus) -> Result<CommitStatus> {
        check_sha(sha)?;
        let body = json!({
            "state": status.state.as_str(),
            "context": status.context,
            "description": status.description,
            "target_url": status.target_url.clone().unwrap_or_default(),
        });
        let answer = self.send(
            Method::Post,
            &format!("/repos/{}/statuses/{sha}", repo_path(repo)),
            Some(&body),
            None,
        )?;
        rest::status(&rest::json(answer, &[200, 201])?)
    }

    fn statuses(&self, repo: &RepoId, sha: &str) -> Result<Vec<CommitStatus>> {
        check_sha(sha)?;
        let mut all = Vec::new();
        let mut page = Some(PageRequest::first(50));
        while let Some(p) = page.filter(|p| p.page <= STATUS_PAGES) {
            let path = paged(
                &format!(
                    "/repos/{}/commits/{sha}/statuses?sort=newest",
                    repo_path(repo)
                ),
                p,
            );
            let got = rest::page(self.get(&path)?, p, rest::status)?;
            all.extend(got.items);
            page = got.next;
        }
        Ok(all)
    }

    fn wiki_exists(&self, repo: &RepoId) -> Result<bool> {
        let answer = self.get(&format!("/repos/{}/wiki/pages?limit=1", repo_path(repo)))?;
        match answer.status {
            200 => Ok(answer
                .json()?
                .as_array()
                .is_some_and(|pages| !pages.is_empty())),
            404 => Ok(false),
            _ => Err(rest::failure(&answer)),
        }
    }

    fn open_wiki(&self, repo: &RepoId, title: &str, content: &[u8], message: &str) -> Result<()> {
        let body = json!({"title": title, "content_base64": crate::url::base64(content), "message": message});
        let answer = self.send(
            Method::Post,
            &format!("/repos/{}/wiki/new", repo_path(repo)),
            Some(&body),
            None,
        )?;
        rest::json(answer, &[201]).map(|_| ())
    }

    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Result<Option<Asset>> {
        let path = match release {
            Release::Latest => format!("/repos/{}/releases/latest", repo_path(repo)),
            Release::Tag(t) => format!("/repos/{}/releases/tags/{}", repo_path(repo), encode(t)),
        };
        match rest::optional(self.get(&path)?)? {
            Some(v) => rest::asset(&v, name),
            None => Ok(None),
        }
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
