//! Changing a forge: the write side of administering, apart from the reads of [`Manage`](crate::Manage) on purpose.
//! A program that only looks builds a [`Manage`](crate::Manage) / [`Admin`](crate::Admin) (over a transport that refuses
//! writes, see [`http::ReadOnly`](crate::http::ReadOnly)); only a program that means to change a forge builds an
//! [`Edit`] / [`Editor`], so a write is never reachable from the reading side.
//!
//! The bodies are typed and have no field for what is public or not: only [`NewRepository`], which creates a
//! repository, carries `private`. Nothing here edits the visibility of an existing organization or repository.
//!
//! * [`NewRepository`] creates a repository in an organization.
//! * [`RepositoryEdit`] sets repository settings (an unknown name is refused, so `private` cannot be passed in).
//! * [`Edit::set_topics`] replaces the whole topic set.
//! * [`StatusChecksEdit`] corrects the required status checks of an existing branch protection (never creates one).
//! * [`OrganizationEdit`] sets the description of an organization and sends the live values of the fields an edit would
//!   otherwise clear.
use crate::api::Token;
use crate::forge::{Forge, Kind};
use crate::http::Http;
use crate::model::RepoId;
use crate::step::{drive, Step};
use crate::{Error, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

/// A repository to create in an organization. The one body that carries `private`: a repository starts with the
/// visibility it is created with and is never edited afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRepository {
    pub name: String,
    pub private: bool,
    pub description: String,
    /// The branch the first push creates.
    pub default_branch: String,
}

impl NewRepository {
    /// A private or public repository without a first commit (`auto_init` off), on `main`.
    pub fn new(name: impl Into<String>, private: bool, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            private,
            description: description.into(),
            default_branch: "main".into(),
        }
    }

    /// The JSON the forge receives.
    pub fn body(&self) -> Value {
        json!({"name": self.name, "private": self.private, "description": self.description,
               "auto_init": false, "default_branch": self.default_branch})
    }
}

/// Repository settings to set. A field left `None` is not sent. There is no field for visibility.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RepositoryEdit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_wiki: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_issues: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_pull_requests: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_projects: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_releases: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_packages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
}

impl RepositoryEdit {
    /// Set the setting `key` (`has_wiki`, `has_issues`, `has_pull_requests`, `has_projects`, `has_releases`,
    /// `has_packages`, `has_actions`, `archived` take a boolean; `default_branch`, `description`, `website` a string).
    /// Any other name, or a value of the wrong type, is [`Error::Invalid`]: this is how a visibility field is kept out.
    pub fn set(&mut self, key: &str, value: &Value) -> Result<()> {
        let flag = || {
            value
                .as_bool()
                .ok_or_else(|| Error::Invalid(format!("the setting {key} takes true or false")))
        };
        let text = || {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::Invalid(format!("the setting {key} takes a string")))
        };
        match key {
            "has_wiki" => self.has_wiki = Some(flag()?),
            "has_issues" => self.has_issues = Some(flag()?),
            "has_pull_requests" => self.has_pull_requests = Some(flag()?),
            "has_projects" => self.has_projects = Some(flag()?),
            "has_releases" => self.has_releases = Some(flag()?),
            "has_packages" => self.has_packages = Some(flag()?),
            "has_actions" => self.has_actions = Some(flag()?),
            "archived" => self.archived = Some(flag()?),
            "default_branch" => self.default_branch = Some(text()?),
            "description" => self.description = Some(text()?),
            "website" => self.website = Some(text()?),
            _ => return Err(Error::Invalid(format!("{key} is not a repository setting"))),
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The JSON the forge receives.
    pub fn body(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// What an edit of an organization sends: the forge sets the display name, website and location from the request
/// whether they are sent or not, so they carry the live values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganizationEdit {
    pub full_name: String,
    pub website: String,
    pub location: String,
    pub description: String,
}

/// What a correction of a branch protection's required status checks sends: the checks, and the push setting sent back as
/// it is (the forge ignores some fields of an edit that does not carry it). Nothing else about the rule is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusChecksEdit {
    /// The rule's live value, unchanged.
    pub enable_push: bool,
    pub enable_status_check: bool,
    pub status_check_contexts: Vec<String>,
}

/// The write operations on a forge, as [`Step`]s. Every operation not done for a kind of forge answers
/// [`Error::NotSupported`].
pub trait Edit: Send + Sync {
    fn forge(&self) -> &Forge;

    /// Create a repository in the organization `org`.
    fn create_repository(&self, org: &str, new: &NewRepository) -> Step<()> {
        let _ = (org, new);
        unsupported(self.forge(), "creating a repository")
    }

    /// Set repository settings.
    fn edit_repository(&self, repo: &RepoId, edit: &RepositoryEdit) -> Step<()> {
        let _ = (repo, edit);
        unsupported(self.forge(), "editing a repository")
    }

    /// Replace the repository's complete topic set (the forge replaces it as a whole).
    fn set_topics(&self, repo: &RepoId, topics: &[String]) -> Step<()> {
        let _ = (repo, topics);
        unsupported(self.forge(), "setting topics")
    }

    /// Correct the required status checks of the existing rule `rule` of the repository (never creates a rule).
    fn edit_status_checks(&self, repo: &RepoId, rule: &str, edit: &StatusChecksEdit) -> Step<()> {
        let _ = (repo, rule, edit);
        unsupported(self.forge(), "editing a branch protection")
    }

    /// Edit the description of the organization `org`.
    fn edit_organization(&self, org: &str, edit: &OrganizationEdit) -> Step<()> {
        let _ = (org, edit);
        unsupported(self.forge(), "editing an organization")
    }
}

fn unsupported<T: 'static>(forge: &Forge, operation: &'static str) -> Step<T> {
    Step::fail(Error::NotSupported {
        kind: forge.kind,
        operation,
    })
}

struct Unsupported(Forge);

impl Edit for Unsupported {
    fn forge(&self) -> &Forge {
        &self.0
    }
}

/// The writing face for a forge.
pub fn edit(forge: Forge, token: Option<Token>) -> Box<dyn Edit> {
    match forge.kind {
        Kind::Forgejo | Kind::Gitea => Box::new(crate::forgejo::Forgejo::new(forge, token)),
        Kind::Github | Kind::Gitlab | Kind::Bitbucket => Box::new(Unsupported(forge)),
    }
}

/// The blocking host of an [`Edit`] face. It is built on purpose, apart from [`Admin`](crate::Admin): a program that
/// only reads never holds one.
pub struct Editor {
    edit: Box<dyn Edit>,
    http: Arc<dyn Http>,
}

/// The writing client for a forge: [`edit`] driven over `http`.
pub fn editor(forge: Forge, http: Arc<dyn Http>, token: Option<Token>) -> Editor {
    Editor {
        edit: edit(forge, token),
        http,
    }
}

impl Editor {
    pub fn forge(&self) -> &Forge {
        self.edit.forge()
    }

    pub fn create_repository(&self, org: &str, new: &NewRepository) -> Result<()> {
        drive(&*self.http, self.edit.create_repository(org, new))
    }

    pub fn edit_repository(&self, repo: &RepoId, edit: &RepositoryEdit) -> Result<()> {
        drive(&*self.http, self.edit.edit_repository(repo, edit))
    }

    pub fn set_topics(&self, repo: &RepoId, topics: &[String]) -> Result<()> {
        drive(&*self.http, self.edit.set_topics(repo, topics))
    }

    pub fn edit_status_checks(
        &self,
        repo: &RepoId,
        rule: &str,
        edit: &StatusChecksEdit,
    ) -> Result<()> {
        drive(&*self.http, self.edit.edit_status_checks(repo, rule, edit))
    }

    pub fn edit_organization(&self, org: &str, edit: &OrganizationEdit) -> Result<()> {
        drive(&*self.http, self.edit.edit_organization(org, edit))
    }
}
