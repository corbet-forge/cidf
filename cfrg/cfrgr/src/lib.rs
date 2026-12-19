//! cfrgr: publish a build artifact for one exact commit on the primary forge.

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{failure, process, Result};

pub mod release;
