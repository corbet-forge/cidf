//! The settings contract of the forge adapters: what a primary says a copy must carry, what the copy shows, and
//! the types describing one planned change. Moved down from `cfrgp::native::settings`, which re-exports these items;
//! the decision procedure itself stays there.

use crate::endpoint::{Endpoint, Provider};
use serde::Serialize;
use serde_json::Value;

/// A copy to read or write: its forge, the credentialed API endpoint and its path.
#[derive(Debug, Clone)]
pub struct Target {
    pub provider: Provider,
    pub endpoint: Endpoint,
    /// `owner/repo` on that forge.
    pub path: String,
}

/// What an adapter did with one planned change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Applied {
    pub field: Field,
    /// `applied`, or `skipped` with the reason.
    pub outcome: &'static str,
    pub reason: Option<&'static str>,
}

impl Applied {
    pub fn done(field: Field) -> Self {
        Self {
            field,
            outcome: "applied",
            reason: None,
        }
    }
    pub fn skipped(field: Field, reason: &'static str) -> Self {
        Self {
            field,
            outcome: "skipped",
            reason: Some(reason),
        }
    }
}

/// What the Forgejo primary says a copy must match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Primary {
    pub private: bool,
    pub description: String,
    /// Forgejo calls it the website.
    pub homepage: String,
    pub topics: Vec<String>,
    pub default_branch: String,
    pub archived: bool,
}

/// What a copy shows, normalised by its adapter. `None`: the forge does not report it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub private: Option<bool>,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub topics: Option<Vec<String>>,
    pub default_branch: Option<String>,
    pub archived: Option<bool>,
    /// The forge's issue tracker is on (R38).
    pub issues: Option<bool>,
    /// The forge's wiki is on (R40).
    pub wiki: Option<bool>,
    /// The forge's own CI runs on the copy (R6).
    pub ci: Option<bool>,
    /// Automatic dependency or security update tooling is on (R35).
    pub updates: Option<bool>,
    /// Private vulnerability reporting is on (GitHub).
    pub vulnerability_reporting: Option<bool>,
}

/// One setting. The declaration order is the order of application: a copy is unarchived
/// before anything else is written, and archived only after everything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Field {
    Unarchive,
    Visibility,
    Description,
    Homepage,
    Topics,
    DefaultBranch,
    Issues,
    Wiki,
    Ci,
    Updates,
    VulnerabilityReporting,
    Archive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub field: Field,
    pub from: Value,
    pub to: Value,
}

/// How well the default branch of a copy is held for the mirroring alone (R43). Read-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Protection {
    /// The receiver lock is in place exactly as cfrg writes it.
    Locked,
    /// Some protection exists on the default branch, but it is not the receiver lock.
    Restricted { detail: String },
    /// The default branch is open to anyone with write access.
    Missing,
    /// The forge's tier cannot lock this copy, or the question was not asked.
    Unavailable { reason: String },
}
