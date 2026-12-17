//! The driver for GitHub (github.com and GitHub Enterprise). The read side; opening pull requests and setting statuses
//! answer "not supported yet" until they have been run against GitHub.
use crate::api::{Api, Token};
use crate::face::Face;
use crate::forge::Forge;
use crate::forgejo::check_sha;
use crate::http::{Http, Method};
use crate::model::*;
use crate::rest::{self, repo_path, Rest};
use crate::step::Step;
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
    http: Option<Arc<dyn Http>>,
}

impl Github {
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
        if let Err(error) = check_sha(sha) {
            return Step::fail(error);
        }
        statuses_from(
            self.rest.clone(),
            repo.clone(),
            sha.to_owned(),
            PageRequest::first(100),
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
    mut all: Vec<CommitStatus>,
) -> Step<Vec<CommitStatus>> {
    if page.page > STATUS_PAGES {
        return Step::done(all);
    }
    let path = paged(
        &format!("/repos/{}/commits/{sha}/statuses", repo_path(&repo)),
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

impl Api for Github {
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

    fn statuses(&self, repo: &RepoId, sha: &str) -> Result<Vec<CommitStatus>> {
        self.drive(Face::statuses(self, repo, sha))
    }

    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Result<Option<Asset>> {
        self.drive(Face::release_asset(self, repo, release, name))
    }
}
