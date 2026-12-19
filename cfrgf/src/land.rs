//! The landing contract of the forge adapters: the queue entry, the merge outcome and the forge side of landing.
//! Moved down from `cfrgq::land`, which re-exports these items; the procedure itself stays there.

use crate::status::State;
use crate::Result;

/// Marks a pull request as a landing queue entry owned by this procedure.
pub const MARKER: &str = "<!-- cfrg-land v1 -->";

/// One queued landing as the forge reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub number: u64,
    pub branch: String,
    /// Exact commit the landing is about.
    pub head: String,
    /// Default-branch tip at the time of the read.
    pub base_tip: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Merge {
    Merged,
    /// The forge refused for now (mergeability still being computed, checks
    /// not yet accepted); try again on the next pass.
    NotReady,
    /// The branch head is no longer the exact commit that was verified.
    HeadMoved,
}

/// The forge side of landing. Implemented once per adapter.
pub trait LandTarget {
    /// Open queue entries for the default branch, oldest first.
    fn queue(&mut self) -> Result<Vec<Entry>>;
    /// Find or create the queue entry for `branch`.
    fn enqueue(&mut self, branch: &str) -> Result<Entry>;
    /// Whether the entry head already contains the default-branch tip.
    fn contains_tip(&mut self, entry: &Entry) -> Result<bool>;
    /// Latest commit status per context for one exact commit.
    fn statuses(&mut self, sha: &str) -> Result<Vec<(String, State)>>;
    /// Native "merge when checks succeed" with fast-forward-only for the exact
    /// head. It fires on the next success status only; it is not a promise.
    fn schedule(&mut self, entry: &Entry) -> Result<()>;
    /// Whether the forge itself refuses to merge a pull request into the
    /// default branch unless every one of these status contexts succeeded.
    /// Only then is the native merge scheduling safe: on a branch without such
    /// protection the forge treats "no required checks" as success and merges
    /// a head that has no status at all.
    fn gated(&mut self, contexts: &[String]) -> Result<bool>;
    /// Cancel a natively scheduled merge of the entry (none scheduled is fine).
    fn unschedule(&mut self, entry: &Entry) -> Result<()>;
    /// Native rebase of the entry branch onto the default branch. `None`
    /// means the rebase conflicts and nothing changed.
    fn rebase(&mut self, entry: &Entry) -> Result<Option<Entry>>;
    /// The first of `forbidden` that is `head` itself or one of its ancestors,
    /// if any. A forbidden commit the forge does not have cannot be in the
    /// history of any head it holds, so that answers `None`.
    fn forbidden_ancestor(&mut self, head: &str, forbidden: &[String]) -> Result<Option<String>>;
    /// Whether any commit the entry head adds beyond the default branch (or
    /// its net change) touches one of `paths` (see [`path_matches`]). Must
    /// fail closed: an answer that cannot be complete is `true`.
    fn touches_paths(&mut self, entry: &Entry, paths: &[String]) -> Result<bool>;
    /// Fast-forward-only merge of exactly `entry.head`.
    fn merge(&mut self, entry: &Entry) -> Result<Merge>;
    /// Remove the entry from the queue, with an explanation for the author.
    fn abandon(&mut self, entry: &Entry, reason: &str) -> Result<()>;
    /// The commit that landed for this entry, when the forge merged it (for
    /// example through native merge scheduling) without cfrg's help.
    fn merged(&mut self, number: u64) -> Result<Option<String>>;
}

/// Whether a changed file path falls under a declared protected path: the
/// path itself, or anything below it when it names a directory (a trailing
/// slash is optional).
pub fn path_matches(changed: &str, protected: &str) -> bool {
    let protected = protected.trim_end_matches('/');
    changed == protected
        || changed
            .strip_prefix(protected)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_path_matching_is_by_component() {
        assert!(path_matches("secrets/a/b", "secrets/"));
        assert!(path_matches("secrets/a", "secrets"));
        assert!(path_matches("a.yml", "a.yml"));
        assert!(!path_matches("secrets-x/a", "secrets/"));
        assert!(!path_matches("docs/secrets/a", "secrets/"));
    }
}
