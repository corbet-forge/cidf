//! The `cfrg gate` command group: the gate command, its scripted-GitHub tests, repository deletion and renames.

pub mod delete;
pub mod gate;
#[cfg(test)]
pub mod gate_scripted;
pub mod github_rename;
