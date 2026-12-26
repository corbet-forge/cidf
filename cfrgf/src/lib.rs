//! cfrgf: the forge client vocabulary of cfrg: forges and access levels, names and endpoints, what an adapter
//! provides, the paced HTTP transport and the authenticated JSON API transport.

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{failure, Environment, Result, INTERRUPTED};

pub mod access;
pub mod agent;
pub mod api;
pub mod capability;
pub mod collect;
pub mod contents;
pub mod endpoint;
pub mod http;
pub mod land;
pub mod model;
pub mod native;
pub mod observe;
pub mod profile;
pub mod relay;
pub mod release;
pub mod replicate;
pub mod serve;
pub mod settings;
pub mod status;
pub mod visibility;
