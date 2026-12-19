//! cfrgq: the landing queue (`land`) and the read-only facts port (`observe`) of cfrg.

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{failure, Result};

pub mod land;
pub mod observe;
