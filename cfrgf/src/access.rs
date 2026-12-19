//! The access vocabulary of the forge adapters: each forge's role vocabulary, its grant-write API shapes and the
//! call a grant becomes. Moved down from `cfrgu::access`, which re-exports these items; the merge itself stays there.

use crate::model::Level;
use crate::Result;
use serde::Serialize;
use std::collections::BTreeSet;

/// One forge's role vocabulary. Implemented once per adapter (`cfgj`, `cglb`,
/// `cbkt`, `cghb`); the merge stays forge-independent and receives the
/// tables from the CLI. The accepted vocabularies are documented in
/// `docs/access-sync.md`: the collector must record a documented effective
/// permission, never a guessed one.
pub trait RoleMap {
    fn normalize_role(&self, role: &str) -> Result<Level>;
}

/// One forge's grant-write API shapes. Implemented once per adapter; the
/// planner builds calls through this table instead of naming any forge.
/// Endpoint templates are UNVERIFIED (see `docs/access-sync.md`); every
/// produced call carries `endpoint_verified: false` until a live transport
/// proves it.
pub trait Grants {
    fn write_call(
        &self,
        team: Option<&str>,
        repo: Option<&str>,
        level: Option<Level>,
        org: &str,
        handle: &str,
        is_new: bool,
    ) -> Call;
}

/// One exact intended API call. `endpoint_verified` is false for every
/// endpoint in this draft: templates still need live verification against
/// the official references in `docs/access-sync.md`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Call {
    pub forge: String,
    pub operation: String,
    pub method: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    pub lookups: Vec<String>,
    pub endpoint_verified: bool,
}

/// Moved down from `cfrgu::copy_access`, which re-exports it.
/// A member of a project on the primary. `repos` are the `owner/repo` paths the membership
/// covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The login on Forgejo.
    pub login: String,
    pub repos: BTreeSet<String>,
}
