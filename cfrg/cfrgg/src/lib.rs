//! cfrgg: the GitHub write gate of cfrg: the decisions that keep a burst of pushes from ever reaching GitHub
//! (`gate`), the sync hint the gate publishes (`sync_hint`) and the `cfrg gate` command group (`cli`).

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{failure, Result};

/// Prints one result line. The gate's unit tests capture these lines instead of printing them (`cli::gate::say`).
macro_rules! say {
    ($($t:tt)*) => { $crate::cli::gate::say(&format!($($t)*)) };
}

pub mod cli;
pub mod gate;
pub mod sync_hint;
