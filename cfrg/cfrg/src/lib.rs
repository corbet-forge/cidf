//! cfrg: forge placement, reconciliation, status, bridge and evidence collection.
//!
//! The forge-independent model lives in [`model`]: forges, access levels and
//! bridge descriptors. Capability traits live with their planners so each
//! capability reads in one place — [`access`] (`RoleMap`, `Grants`),
//! [`collect`] (`Transport`, `EvidenceSource`), [`status`] (`Transport`,
//! `StatusTarget`), [`profile`] (`ProfileConvention`) — and are implemented
//! once per adapter (`cfgj`, `cglb`, `cbkt`, `cghb`), which hold every
//! forge-specific rule. The CLI wires each forge to its adapter.
//!
//! Pure planners ([`placement`], [`access`], [`profile`], the [`sync`] ref
//! table) never touch the network, clock or filesystem. Bounded transports
//! ([`process`] for Git, in-process `cidf::http` for every API call; `curl` only
//! for the release upload) and the paced [`access::apply_plan`] executor
//! (stops on the first 401/403/429/402, records state) carry the side
//! effects. The binary maps these modules to
//! `cfrg validate/plan/decide/clone/sync/status/bridge/collect/contents/observe/access`.

#![forbid(unsafe_code)]

pub(crate) use cfrgl::failure;
pub use cfrgl::{process, Environment, Result, INTERRUPTED, SOURCE_REVISION, TARGET};

pub use cfrgbridge::bridge;
pub use cfrgc::collect;
pub use cfrgf::contents;
pub use cfrgf::model;
pub use cfrgg::{gate, sync_hint};
pub use cfrgp::contributed;
pub use cfrgp::native;
pub use cfrgp::placement;
pub use cfrgp::profile;
pub use cfrgq::land;
pub use cfrgq::observe;
pub use cfrgu::access;
pub use cfrgu::copy_access;
pub mod relay;
pub use cfrgc::status;
pub use cfrgf::replicate;
pub use cfrgh::serve;
pub use cfrgp::switch;
pub use cfrgp::sync;
pub use cfrgr::release;
