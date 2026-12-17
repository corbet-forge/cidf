//! The operations a person's program asks of a forge. Every kind of forge has a driver behind [`Api`]; an operation its
//! driver does not do yet answers [`Error::NotSupported`] (the trait's default), never another forge's shape.
use crate::forge::{Forge, Kind};
use crate::http::Http;
use crate::model::*;
use crate::{Error, Result};
use std::sync::Arc;

/// A credential the forge accepts: a sign-in's access token or a token the person made. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(<hidden>)")
    }
}

fn unsupported<T>(forge: &Forge, operation: &'static str) -> Result<T> {
    Err(Error::NotSupported {
        kind: forge.kind,
        operation,
    })
}

pub trait Api: Send + Sync {
    /// The forge this client speaks to (its kind and address; the web links are on it).
    fn forge(&self) -> &Forge;

    /// The person the credential belongs to.
    fn whoami(&self) -> Result<User> {
        unsupported(self.forge(), "who am I")
    }

    /// The repositories the person owns or was given access to (through an organisation, a team or as a collaborator),
    /// one page at a time. Public repositories of others are not listed.
    fn repositories(&self, page: PageRequest) -> Result<Page<Repository>> {
        let _ = page;
        unsupported(self.forge(), "listing repositories")
    }

    /// One repository; `None` when it does not exist or the credential cannot see it.
    fn repository(&self, repo: &RepoId) -> Result<Option<Repository>> {
        let _ = repo;
        unsupported(self.forge(), "reading a repository")
    }

    /// Whether `path` is a file at `rev` (a branch, tag or commit). A directory is not a file.
    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Result<bool> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "probing a file")
    }

    /// The bytes of the file `path` at `rev`; `None` when there is no such file.
    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<Vec<u8>>> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "reading a file")
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Result<Page<PullRequest>> {
        let _ = (repo, filter, page);
        unsupported(self.forge(), "listing pull requests")
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Result<Option<PullRequest>> {
        let _ = (repo, number);
        unsupported(self.forge(), "reading a pull request")
    }

    fn open_pull(&self, repo: &RepoId, pull: &NewPull) -> Result<PullRequest> {
        let _ = (repo, pull);
        unsupported(self.forge(), "opening a pull request")
    }

    /// Merge an open pull request. A pull request the forge will not merge (conflicts, a check, a protection) is
    /// an error carrying the forge's answer.
    fn merge_pull(&self, repo: &RepoId, number: u64, style: MergeStyle) -> Result<()> {
        let _ = (repo, number, style);
        unsupported(self.forge(), "merging a pull request")
    }

    /// Close a pull request without merging it.
    fn close_pull(&self, repo: &RepoId, number: u64) -> Result<PullRequest> {
        let _ = (repo, number);
        unsupported(self.forge(), "closing a pull request")
    }

    /// The tag `name`; `None` when there is none.
    fn tag(&self, repo: &RepoId, name: &str) -> Result<Option<Tag>> {
        let _ = (repo, name);
        unsupported(self.forge(), "reading a tag")
    }

    /// Create the annotated tag `name` on `target` (a branch, a tag or a commit). The forge refuses a tag that exists.
    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Result<Tag> {
        let _ = (repo, name, target, message);
        unsupported(self.forge(), "creating a tag")
    }

    /// Delete the tag `name`; `false` when there was none.
    fn delete_tag(&self, repo: &RepoId, name: &str) -> Result<bool> {
        let _ = (repo, name);
        unsupported(self.forge(), "deleting a tag")
    }

    /// Set a status on a commit (it replaces an earlier status of the same context).
    fn set_status(&self, repo: &RepoId, sha: &str, status: &NewStatus) -> Result<CommitStatus> {
        let _ = (repo, sha, status);
        unsupported(self.forge(), "setting a commit status")
    }

    /// The statuses of a commit, newest first, every context and every update of it.
    fn statuses(&self, repo: &RepoId, sha: &str) -> Result<Vec<CommitStatus>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "reading commit statuses")
    }

    /// Whether the repository's wiki has a page.
    fn wiki_exists(&self, repo: &RepoId) -> Result<bool> {
        let _ = repo;
        unsupported(self.forge(), "probing a wiki")
    }

    /// Open the repository's wiki with its first page.
    fn open_wiki(&self, repo: &RepoId, title: &str, content: &[u8], message: &str) -> Result<()> {
        let _ = (repo, title, content, message);
        unsupported(self.forge(), "opening a wiki")
    }

    /// The file `name` attached to a release; `None` when the release or the file does not exist.
    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Result<Option<Asset>> {
        let _ = (repo, release, name);
        unsupported(self.forge(), "finding a release file")
    }
}

/// A forge whose driver does not exist yet: every operation answers "not supported".
struct Unsupported(Forge);

impl Api for Unsupported {
    fn forge(&self) -> &Forge {
        &self.0
    }
}

/// The client for a forge. `token` is `None` for what anyone may read.
pub fn connect(forge: Forge, http: Arc<dyn Http>, token: Option<Token>) -> Box<dyn Api> {
    match forge.kind {
        Kind::Forgejo | Kind::Gitea => {
            Box::new(crate::forgejo::Forgejo::connected(forge, http, token))
        }
        Kind::Github => Box::new(crate::github::Github::connected(forge, http, token)),
        Kind::Gitlab | Kind::Bitbucket => Box::new(Unsupported(forge)),
    }
}
