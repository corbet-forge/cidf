//! cfrgi: the issue relay of cfrg: issues, comments and contributions kept in step across the forges, its
//! paced passes, the cascade of copies and the Postgres state store.

#![forbid(unsafe_code)]

pub(crate) use cfrgf::model;
pub(crate) use cfrgg::gate;
pub(crate) use cfrgl::{failure, Result, INTERRUPTED};
pub(crate) use cfrgp::{contributed, native};

pub mod relay;
