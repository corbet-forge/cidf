//! The evidence-collection contract of the forge adapters: how one forge exposes organizations and repositories,
//! and the read-only transport that fetches them. Moved down from `cfrgc::collect`, which re-exports these items.

use crate::Result;
use cqlt::Document;
use serde_json::Value;

/// How one forge exposes organizations and repositories to evidence
/// collection. Implemented once per adapter (`cghb`, `cfgj`); the collector
/// stays forge-independent and receives the dialect from the CLI.
pub trait EvidenceSource {
    /// Source identity label recorded on snapshots (for example `Github`).
    /// The `source` field keeps the long-standing `{label}:{api-root}`
    /// shape; only the label moved here from a `Debug` format.
    fn source_label(&self) -> &'static str;
    /// Default API root, or `None` when `--api-url` is always required.
    fn default_api_base(&self) -> Option<&'static str>;
    /// Whether an existing `gh` login may supply the credential.
    fn prefers_gh_login(&self) -> bool;
    /// Pagination size parameter: `per_page` or `limit`.
    fn page_param(&self) -> &'static str;
    /// Membership-organization identity field.
    fn scope_login_field(&self) -> &'static str;
    /// Repository inventory path for one organization.
    fn repos_path(&self, login: &str) -> String;
    /// Organization profile repository name.
    fn profile_repo(&self) -> &'static str;
    /// Repository homepage field.
    fn repo_homepage_field(&self) -> &'static str;
    /// Organization display-name field.
    fn org_name_field(&self) -> &'static str;
    /// Organization website field.
    fn org_website_field(&self) -> &'static str;
    /// Default-branch commit identity field.
    fn branch_commit_field(&self) -> &'static str;
    /// Repository topics, embedded or via a dedicated endpoint.
    fn repo_topics(
        &self,
        transport: &dyn Transport,
        path: &str,
        row: &Value,
    ) -> Result<Vec<String>>;
    /// Repository README, natively or listed from the contents.
    fn repo_readme(
        &self,
        transport: &dyn Transport,
        path: &str,
        revision: &str,
        root: &[Value],
    ) -> Result<Document>;
    /// Organization profile document for a profile repository.
    fn org_profile(
        &self,
        transport: &dyn Transport,
        path: &str,
        revision: &str,
        root: Vec<Value>,
    ) -> Result<Document>;
}

/// Bounded evidence transport: plain HTTPS GET. The core `Client` speaks to
/// any API root; adapters resolve the exact paths per forge.
pub trait Transport {
    fn get(&self, path: &str) -> Result<Option<Value>>;
}
