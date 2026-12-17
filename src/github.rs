//! The driver for GitHub (github.com and GitHub Enterprise). The read side; opening pull requests and setting statuses
//! answer "not supported yet" until they have been run against GitHub.
use crate::api::{Api, Token};
use crate::forge::Forge;
use crate::forgejo::check_sha;
use crate::http::{Http, Method, Response};
use crate::model::*;
use crate::rest::{self, repo_path, Rest};
use crate::url::{encode, encode_path};
use crate::Result;
use serde_json::Value;
use std::sync::Arc;

const HEADERS: &[(&str, &str)] = &[
    ("Accept", "application/vnd.github+json"),
    ("X-GitHub-Api-Version", "2022-11-28"),
];

/// The most pages of a commit's statuses read (100 a page).
const STATUS_PAGES: u32 = 10;

pub(crate) struct Github {
    rest: Rest,
    http: Arc<dyn Http>,
}

impl Github {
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
    format!("{path}{join}page={}&per_page={}", page.page, page.per_page)
}

impl Api for Github {
    fn forge(&self) -> &Forge {
        &self.rest.forge
    }

    fn whoami(&self) -> Result<User> {
        rest::user(&rest::json(self.get("/user")?, &[200])?, "name")
    }

    fn repositories(&self, page: PageRequest) -> Result<Page<Repository>> {
        let path = paged(
            "/user/repos?affiliation=owner,collaborator,organization_member&sort=full_name",
            page,
        );
        rest::page(self.get(&path)?, page, rest::repository)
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
            Some(Value::Object(o)) => o.get("type").and_then(Value::as_str) == Some("file"),
            _ => false,
        })
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<Vec<u8>>> {
        if !self.file_exists(repo, path, rev)? {
            return Ok(None);
        }
        let at = format!(
            "/repos/{}/contents/{}?ref={}",
            repo_path(repo),
            encode_path(path.trim_start_matches('/')),
            encode(rev)
        );
        let answer = self.send(
            Method::Get,
            &at,
            None,
            Some("application/vnd.github.raw+json"),
        )?;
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

    fn statuses(&self, repo: &RepoId, sha: &str) -> Result<Vec<CommitStatus>> {
        check_sha(sha)?;
        let mut all = Vec::new();
        let mut page = Some(PageRequest::first(100));
        while let Some(p) = page.filter(|p| p.page <= STATUS_PAGES) {
            let path = paged(
                &format!("/repos/{}/commits/{sha}/statuses", repo_path(repo)),
                p,
            );
            let got = rest::page(self.get(&path)?, p, rest::status)?;
            all.extend(got.items);
            page = got.next;
        }
        Ok(all)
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
