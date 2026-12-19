//! The profile convention contract of the forge adapters: one forge's profile conventions and the shared name
//! hygiene. Moved down from `cfrgp::profile`, which re-exports these items; the projection procedure itself stays there.

/// One forge's profile conventions. Implemented once per adapter (`cfgj`,
/// `cglb`, `cbkt`, `cghb`).
pub trait ProfileConvention {
    /// Profile repository name, or `None` where the forge keeps the profile
    /// in a workspace/account description instead of a repository.
    fn profile_repo(&self) -> Option<&'static str>;
    /// Profile README path inside the profile repository, if any.
    fn readme_path(&self) -> Option<&'static str>;
    /// Per-repository directory receiving org-wide default files, if any.
    fn default_dir(&self) -> Option<&'static str>;
    /// Whether the profile is read-only while the forge is frozen: nothing
    /// may be projected into it then.
    fn frozen_readonly(&self) -> bool;
    /// Whether a repository name is usable on this forge.
    fn valid_repo_name(&self, name: &str) -> bool {
        plain_name(name)
    }
}

/// Shared name hygiene shared by every forge's repository names.
pub fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 512
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}
