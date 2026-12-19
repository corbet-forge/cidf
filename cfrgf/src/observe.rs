//! The read-only facts contract of the forge adapters. Moved down from `cfrgq::observe`, which re-exports it.

use crate::status::State;
use crate::Result;

/// The forge side of observe. Implemented once per adapter.
pub trait Observe {
    /// Head commit of `branch`; `None` when the branch does not exist.
    fn branch_head(&mut self, branch: &str) -> Result<Option<String>>;
    /// Latest status per context for one exact commit.
    fn commit_statuses(&mut self, commit: &str) -> Result<Vec<(String, State)>>;
}
