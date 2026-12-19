//! cfrgp: the placement of cfrg: the declared model of where each repository lives and is copied, its pure
//! decisions (derive, settings, links, profiles, the sync ref table) and making the copies match it (transfer,
//! wiki sync, switch).

#![forbid(unsafe_code)]

pub(crate) use cfrgf::{model, replicate};
pub(crate) use cfrgg::gate;
pub(crate) use cfrgl::{canonical_repository, failure, process, Environment, Result};

pub mod contributed;
pub mod native;
pub mod placement;
pub mod profile;
pub mod switch;
pub mod sync;
