//! cfrgu: access mirroring of cfrg: the role map and grants, the identity map, the paced apply executor
//! and the membership of copies.

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{failure, Result};

pub mod access;
pub mod copy_access;
