//! cfrgg: the GitHub write gate of cfrg: the decisions that keep a burst of pushes from ever reaching GitHub
//! (`gate`) and the sync hint the gate publishes (`sync_hint`).

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{failure, Result};

pub mod gate;
pub mod sync_hint;
