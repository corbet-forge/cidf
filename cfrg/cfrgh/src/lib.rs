//! cfrgh: the receiver core of `cfrg serve`: a signed webhook receiver that marks repositories dirty, a pure
//! schedule and the reconcile lanes.

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{event, failure, Result, SOURCE_REVISION};

pub mod serve;
