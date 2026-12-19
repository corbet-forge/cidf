//! cfrgbridge: the one-shot, opt-in contribution import of cfrg. It never executes imported code.

#![forbid(unsafe_code)]

pub(crate) use cfrgl::{failure, process, validate_command, Result};

pub mod bridge;
