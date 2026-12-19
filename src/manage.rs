//! Administering a forge: what a program that keeps a forge in a declared state reads (and, in later steps, writes).
//! It is a second face next to [`Face`](crate::Face), for the Forgejo and Gitea driver only: every other kind answers
//! [`Error::NotSupported`]. Every operation is a typed method; there is no raw escape for an endpoint the model does
//! not name.
//!
//! * The reading side: the organizations, the repositories an administrator's credential sees, one repository in full
//!   (settings, topics, fork and mirror flags), whether a repository moved, what is at a path of a repository, and
//!   whether a commit exists.
//! * Every method gives a [`Step`]; [`Admin`] drives them over an [`Http`] and returns results.
use crate::api::Token;
use crate::forge::{Forge, Kind};
use crate::http::Http;
use crate::model::{Page, PageRequest, RepoId};
use crate::step::{drive, Step};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// An organization of the forge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Organization {
    /// The forge's numeric id: stays when the organization is renamed.
    pub id: u64,
    pub name: String,
    /// `public`, `limited` or `private`, as the forge writes it.
    pub visibility: String,
    pub description: String,
    /// The display name, website and location: an edit of the organization sets them from the request whether it
    /// sends them or not, so an edit of the description sends the live values back.
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub location: String,
}

impl Organization {
    /// Read one entry of `/orgs`. The forge names the organization `name` (and `username`, the same value).
    pub(crate) fn read(v: &Value) -> Result<Self> {
        let text = |key: &str| v.get(key).and_then(Value::as_str);
        let name = text("name")
            .filter(|n| !n.is_empty())
            .or_else(|| text("username"))
            .ok_or_else(|| Error::Answer("an organization without a name".into()))?;
        Ok(Self {
            id: v
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| Error::Answer(format!("organization {name} has no id")))?,
            name: name.to_owned(),
            visibility: text("visibility")
                .ok_or_else(|| Error::Answer(format!("organization {name} has no visibility")))?
                .to_owned(),
            description: text("description").unwrap_or_default().to_owned(),
            full_name: text("full_name").unwrap_or_default().to_owned(),
            website: text("website").unwrap_or_default().to_owned(),
            location: text("location").unwrap_or_default().to_owned(),
        })
    }
}

/// A repository as the forge describes it in full. A setting the forge did not state is `None`: a program that compares
/// a declared value with it sees a difference, as with any other value.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RepositoryView {
    /// The forge's numeric id: stays when the repository is renamed or moved.
    #[serde(default)]
    pub id: Option<u64>,
    pub full_name: String,
    /// Required: a listing entry without it is an unreadable answer, never a public repository.
    pub private: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub fork: bool,
    /// A pull mirror (a copy kept up to date from another address).
    #[serde(default)]
    pub mirror: bool,
    /// No commit yet.
    #[serde(default)]
    pub empty: bool,
    /// Empty when the repository has none.
    #[serde(default)]
    pub default_branch: String,
    /// When the repository last changed (a push moves it); the forge's own text.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// The topics, when the answer lists them (a search does; so does a single repository).
    #[serde(default)]
    pub topics: Option<Vec<String>>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub has_wiki: Option<bool>,
    #[serde(default)]
    pub has_issues: Option<bool>,
    #[serde(default)]
    pub has_pull_requests: Option<bool>,
    #[serde(default)]
    pub has_projects: Option<bool>,
    #[serde(default)]
    pub has_releases: Option<bool>,
    #[serde(default)]
    pub has_packages: Option<bool>,
    #[serde(default)]
    pub has_actions: Option<bool>,
}

impl RepositoryView {
    pub(crate) fn read(v: &Value) -> Result<Self> {
        serde_json::from_value(v.clone())
            .map_err(|e| Error::Answer(format!("a repository that cannot be read: {e}")))
    }
}

/// What asking for a repository without following a redirect found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Found(Box<RepositoryView>),
    /// The forge answered with a redirect (the repository was renamed or moved): the `Location` it sent, when it sent
    /// one. Only a transport that does not follow redirects can see this.
    Moved(Option<String>),
    /// Nothing is at this name (or the credential cannot see it).
    Absent,
}

/// What kind of thing a path of a repository is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Submodule,
    /// A kind the forge names that this model does not.
    Other,
}

impl EntryKind {
    fn parse(name: &str) -> Self {
        match name {
            "file" => Self::File,
            "dir" => Self::Dir,
            "symlink" => Self::Symlink,
            "submodule" => Self::Submodule,
            _ => Self::Other,
        }
    }
}

/// One entry of a repository's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
}

/// A branch protection rule of a repository, as far as a program that corrects the required status checks reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchProtection {
    /// The rule's name: the branch (or pattern) it protects.
    pub rule_name: String,
    /// Whether pushing is allowed (the forge's default, when it states nothing, is that it is).
    pub enable_push: bool,
    pub enable_push_whitelist: bool,
    pub enable_merge_whitelist: bool,
    /// The protected file patterns; empty when there are none.
    pub protected_file_patterns: String,
    /// `None` when the forge does not state it.
    pub enable_status_check: Option<bool>,
    pub status_check_contexts: Vec<String>,
}

impl BranchProtection {
    pub(crate) fn read(v: &Value) -> Result<Self> {
        let flag =
            |key: &str, default: bool| v.get(key).and_then(Value::as_bool).unwrap_or(default);
        Ok(Self {
            rule_name: v
                .get("rule_name")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Answer("a branch protection without a rule name".into()))?
                .to_owned(),
            enable_push: flag("enable_push", true),
            enable_push_whitelist: flag("enable_push_whitelist", false),
            enable_merge_whitelist: flag("enable_merge_whitelist", false),
            protected_file_patterns: v
                .get("protected_file_patterns")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            enable_status_check: v.get("enable_status_check").and_then(Value::as_bool),
            status_check_contexts: v
                .get("status_check_contexts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|c| c.as_str().map(str::to_owned))
                .collect(),
        })
    }
}

/// What a path of a repository holds at a revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    /// The path is one thing (a file, a link, a submodule).
    One(Entry),
    /// The path is a directory: its entries, one level deep (a directory without any is an empty list).
    Dir(Vec<Entry>),
}

impl Contents {
    /// Whether the answer holds something: an entry, or a directory with at least one.
    pub fn is_empty(&self) -> bool {
        matches!(self, Contents::Dir(entries) if entries.is_empty())
    }

    pub(crate) fn read(v: &Value) -> Result<Self> {
        let entry = |v: &Value| Entry {
            name: v
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            // An entry the forge gives no type is a file (the way the forge's own listing reads).
            kind: EntryKind::parse(v.get("type").and_then(Value::as_str).unwrap_or("file")),
        };
        match v {
            Value::Array(list) => Ok(Contents::Dir(list.iter().map(entry).collect())),
            Value::Object(_) => Ok(Contents::One(entry(v))),
            Value::Null => Ok(Contents::Dir(Vec::new())),
            _ => Err(Error::Answer(
                "contents that are not a list or an entry".into(),
            )),
        }
    }
}

fn unsupported<T: 'static>(forge: &Forge, operation: &'static str) -> Step<T> {
    Step::fail(Error::NotSupported {
        kind: forge.kind,
        operation,
    })
}

/// The operations of administering a forge, as [`Step`]s. An operation a kind of forge does not do answers
/// [`Error::NotSupported`] (the trait's default).
///
/// The credential must be an administrator's to see every organization and repository; with a person's credential the
/// listings hold what that person sees.
pub trait Manage: Send + Sync {
    fn forge(&self) -> &Forge;

    /// The organizations, one page at a time.
    fn organizations(&self, page: PageRequest) -> Step<Page<Organization>> {
        let _ = page;
        unsupported(self.forge(), "listing organizations")
    }

    /// One organization (`name` as the forge spells it); `None` when there is none.
    fn organization(&self, name: &str) -> Step<Option<Organization>> {
        let _ = name;
        unsupported(self.forge(), "reading an organization")
    }

    /// The repositories the credential sees (every one, for an administrator), one page at a time, each as the search
    /// describes it.
    fn search_repositories(&self, page: PageRequest) -> Step<Page<RepositoryView>> {
        let _ = page;
        unsupported(self.forge(), "searching repositories")
    }

    /// One repository in full; `None` when it does not exist or the credential cannot see it. A redirect is an error
    /// here (it is a 3xx the operation does not expect): use [`Manage::probe_repository`] to see one.
    fn repository_view(&self, repo: &RepoId) -> Step<Option<RepositoryView>> {
        let _ = repo;
        unsupported(self.forge(), "reading a repository")
    }

    /// One repository, told apart from one that moved: found, moved (with where the forge sent the request), or absent.
    /// The [`Http`] must not follow redirects, or a moved repository is read at its new place.
    fn probe_repository(&self, repo: &RepoId) -> Step<Probe> {
        let _ = repo;
        unsupported(self.forge(), "probing a repository")
    }

    /// The topics of a repository, as the forge lists them (no order is promised).
    fn topics(&self, repo: &RepoId) -> Step<Vec<String>> {
        let _ = repo;
        unsupported(self.forge(), "reading topics")
    }

    /// What `path` holds at `rev` (a branch, tag or commit); `""` is the root. `None` when there is nothing there.
    fn contents(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Contents>> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "reading a path")
    }

    /// The text of the file at `path` at `rev` (invalid UTF-8 is replaced); `None` when there is no file there.
    fn file_text(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<String>> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "reading a file")
    }

    /// The branch protection rules of the repository (one request: a repository has few).
    fn branch_protections(&self, repo: &RepoId) -> Step<Vec<BranchProtection>> {
        let _ = repo;
        unsupported(self.forge(), "reading branch protections")
    }

    /// Whether the repository holds the commit (`oid`, a full commit id).
    fn commit_exists(&self, repo: &RepoId, oid: &str) -> Step<bool> {
        let _ = (repo, oid);
        unsupported(self.forge(), "probing a commit")
    }
}

/// A forge whose driver does not exist yet: every operation answers "not supported".
struct Unsupported(Forge);

impl Manage for Unsupported {
    fn forge(&self) -> &Forge {
        &self.0
    }
}

/// The administering face for a forge. `token` is `None` for what anyone may read.
pub fn manage(forge: Forge, token: Option<Token>) -> Box<dyn Manage> {
    match forge.kind {
        Kind::Forgejo | Kind::Gitea => Box::new(crate::forgejo::Forgejo::new(forge, token)),
        Kind::Github | Kind::Gitlab | Kind::Bitbucket => Box::new(Unsupported(forge)),
    }
}

/// The blocking host of a [`Manage`] face: drives its steps over `http`.
pub struct Admin {
    manage: Box<dyn Manage>,
    http: Arc<dyn Http>,
}

/// The administering client for a forge: [`manage`] driven over `http`.
pub fn administer(forge: Forge, http: Arc<dyn Http>, token: Option<Token>) -> Admin {
    Admin {
        manage: manage(forge, token),
        http,
    }
}

impl Admin {
    pub fn forge(&self) -> &Forge {
        self.manage.forge()
    }

    pub fn organizations(&self, page: PageRequest) -> Result<Page<Organization>> {
        drive(&*self.http, self.manage.organizations(page))
    }

    pub fn organization(&self, name: &str) -> Result<Option<Organization>> {
        drive(&*self.http, self.manage.organization(name))
    }

    pub fn search_repositories(&self, page: PageRequest) -> Result<Page<RepositoryView>> {
        drive(&*self.http, self.manage.search_repositories(page))
    }

    pub fn repository_view(&self, repo: &RepoId) -> Result<Option<RepositoryView>> {
        drive(&*self.http, self.manage.repository_view(repo))
    }

    pub fn probe_repository(&self, repo: &RepoId) -> Result<Probe> {
        drive(&*self.http, self.manage.probe_repository(repo))
    }

    pub fn topics(&self, repo: &RepoId) -> Result<Vec<String>> {
        drive(&*self.http, self.manage.topics(repo))
    }

    pub fn contents(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<Contents>> {
        drive(&*self.http, self.manage.contents(repo, path, rev))
    }

    pub fn file_text(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<String>> {
        drive(&*self.http, self.manage.file_text(repo, path, rev))
    }

    pub fn branch_protections(&self, repo: &RepoId) -> Result<Vec<BranchProtection>> {
        drive(&*self.http, self.manage.branch_protections(repo))
    }

    pub fn commit_exists(&self, repo: &RepoId, oid: &str) -> Result<bool> {
        drive(&*self.http, self.manage.commit_exists(repo, oid))
    }
}
