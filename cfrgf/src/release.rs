//! The release contract of the forge adapters: one immutable published file and a registry's paths. Moved down from
//! `cfrgr::release`, which re-exports these items; the procedure itself stays there.

use crate::http::Auth;
use serde_json::Value;

/// One immutable published file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub owner: String,
    pub package: String,
    /// The exact commit the bytes were built from.
    pub version: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

/// The forge side of release. Implemented once per adapter.
pub trait ReleaseTarget {
    /// Path (below the origin) the bytes are PUT to; also the stable download path.
    fn file_path(&self, artifact: &Artifact) -> String;
    /// Path of the JSON listing that carries the stored hash of each file.
    fn listing_path(&self, artifact: &Artifact) -> String;
    fn auth(&self) -> Auth;
    /// SHA-256 the forge computed for `artifact.file`, if the listing has it.
    fn stored_sha256(&self, listing: &Value, artifact: &Artifact) -> Option<String>;
}
