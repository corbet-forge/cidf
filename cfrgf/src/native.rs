//! The native replication contract of the forge adapters: organisation namespaces, repositories, destinations and
//! how a destination name move is planned. Moved down from `cfrgp::native`, which re-exports these items; the
//! placement procedure itself stays there.

use crate::endpoint::{Endpoint, Provider};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Forgejo organisation (lowercase) to provider to the namespace on that provider.
pub type OrgMap = BTreeMap<String, BTreeMap<Provider, String>>;

/// The identity senders write as when Forgejo is a receiver, and the
/// environment reference holding its (narrowly scoped) credential.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Receiver {
    pub mirror_user: String,
    pub password_env: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    pub path: String,
    pub source_id: u64,
    pub private: bool,
    pub default_branch: String,
    pub content: Content,
    /// Positive content/identity exceptions stay declared, never silently skipped.
    pub hold: Option<String>,
    pub destinations: Vec<Destination>,
    /// The placement's `org_map`, attached on loading; not part of the file format.
    #[serde(skip)]
    pub org_map: std::sync::Arc<OrgMap>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub provider: Provider,
    pub endpoint: Endpoint,
    /// Where the destination lives. Without `path_reason` the destination follows
    /// the primary's current `<org>/<repo>` and this only records the last known
    /// name (it may be left out); with a reason it is pinned to exactly this path.
    #[serde(default)]
    pub path: String,
    /// Why this destination deliberately keeps a name other than the primary's.
    /// Only a declared reason pins `path`; without one the destination is renamed
    /// whenever the primary is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_reason: Option<String>,
    /// The name as written in the file, before the destination followed its
    /// primary. Set on loading; not part of the file format.
    #[serde(skip)]
    pub recorded_path: String,
    /// Namespace ID for GitLab; existing project key for Bitbucket; the owner
    /// (organisation) login for GitHub.
    pub namespace: String,
    /// Immutable destination identity once known. Required for existing repos.
    pub repository_id: Option<String>,
    pub mirror_user: String,
    /// Bitbucket only: the user the branch restrictions admit (a user uuid). Without it the restrictions admit `mirror_user`,
    /// which is right only while the mirror logs in as that user; a mirror that logs in as `x-token-auth` declares the uuid here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restriction_user: Option<String>,
    pub password_env: String,
    #[serde(default)]
    pub use_ssh: bool,
    /// Whether the file the destination was loaded from wrote `use_ssh` (true or false). A policy rule such as
    /// `derive.bitbucket_lfs_ssh` fills only what a row leaves unset: an explicit `use_ssh` is the owner's word. Set on
    /// loading; not part of the file format.
    #[serde(skip)]
    pub use_ssh_declared: bool,
    pub interval_seconds: u64,
    /// Whether Forgejo pushes at every commit (the default) or only at the interval. A destination that is paced
    /// by a gate (GitHub) sets `false`: the interval coalesces any number of commits into one push.
    #[serde(default = "sync_on_commit_default")]
    pub sync_on_commit: bool,
    #[serde(default)]
    pub branch_filter: String,
    pub hold: Option<String>,
    #[serde(default)]
    pub absent: bool,
    /// Explicit ownership claim, also needed for declarative deletion.
    pub remote_name: Option<String>,
    /// Declared exception: the receiver cannot be locked on this destination
    /// (GitHub Free has no rulesets on private repositories). The value is the
    /// reason. Only a private GitHub destination may declare it; the mirror is
    /// then configured without the receiver lock and the pass reports `lock`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_exception: Option<String>,
    // There is deliberately no `ci` field (operating model R6, R7, R9, R42): no copy can declare its provider's CI
    // (GitHub Actions, GitLab CI, Bitbucket Pipelines) or Dependabot on, and the reconcile always switches them off.
    // `deny_unknown_fields` makes an old `"ci": ...` in a placement file a load error, so the declaration fails closed.
}

fn sync_on_commit_default() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    NativeGit,
    Lfs,
    Profile,
}

impl Destination {
    /// The user a Bitbucket branch restriction admits.
    pub fn restriction_user(&self) -> &str {
        self.restriction_user
            .as_deref()
            .unwrap_or(&self.mirror_user)
    }

    /// Only a declared reason pins the path; every other destination follows the
    /// primary's name.
    pub fn pinned(&self) -> bool {
        !self.path.is_empty()
            && self
                .path_reason
                .as_deref()
                .is_some_and(|reason| !reason.trim().is_empty())
    }
}

impl Repository {
    /// Whether the repository's own name starts with a dot (`.github`): a profile-like repository that native never mirrors.
    pub fn hidden_name(&self) -> bool {
        self.path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.starts_with('.'))
    }

    /// Where `dest` must live now: its pinned path, else the primary's current
    /// `<org>/<repo>` (this repository's `path`).
    pub fn destination_path(&self, dest: &Destination) -> String {
        if dest.pinned() {
            dest.path.clone()
        } else {
            self.mapped_path(dest.provider)
        }
    }

    /// Whether the placement declares, in `org_map`, a namespace for this repository's organisation on `provider`. Only then
    /// is a namespace change of its destination moved automatically; without it the change is reported `transfer-needed` and
    /// nothing moves implicitly.
    pub fn transfer_declared(&self, provider: Provider) -> bool {
        self.path
            .split_once('/')
            .and_then(|(org, _)| self.org_map.get(&org.to_ascii_lowercase()))
            .is_some_and(|targets| targets.contains_key(&provider))
    }

    /// The primary's path with its organisation replaced by what `org_map` says for `provider`.
    pub fn mapped_path(&self, provider: Provider) -> String {
        let Some((org, rest)) = self.path.split_once('/') else {
            return self.path.clone();
        };
        match self
            .org_map
            .get(&org.to_ascii_lowercase())
            .and_then(|targets| targets.get(&provider))
        {
            Some(namespace) => format!("{namespace}/{rest}"),
            None => self.path.clone(),
        }
    }
}

/// How the actual name of a destination compares with the wanted one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Naming {
    /// The destination already has the wanted name (or has no recorded identity
    /// to look it up by).
    Current,
    /// It lives at `from` and would be renamed; nothing was written.
    Planned { from: String },
    /// It lived at `from` and was renamed by this call.
    Renamed { from: String },
    /// It lives at `from` and cannot be renamed; reported, never forced.
    Blocked { from: String, reason: &'static str },
}

/// What a rename of `live` to `wanted` would have to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move<'a> {
    Same,
    /// Same namespace, other last component.
    Rename {
        leaf: &'a str,
    },
    /// The namespace differs: a transfer, which no adapter implements.
    Transfer,
}

pub fn plan_move<'a>(live: &str, wanted: &'a str) -> Move<'a> {
    if live == wanted {
        return Move::Same;
    }
    match (live.rsplit_once('/'), wanted.rsplit_once('/')) {
        (Some((live_ns, _)), Some((wanted_ns, leaf)))
            if live_ns.eq_ignore_ascii_case(wanted_ns) =>
        {
            Move::Rename { leaf }
        }
        _ => Move::Transfer,
    }
}
