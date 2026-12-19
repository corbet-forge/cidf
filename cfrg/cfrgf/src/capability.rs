//! What a forge adapter provides of a procedure.
use serde::Serialize;

/// How much of a procedure the forge provides natively.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Support {
    /// The forge does the whole procedure itself.
    Native,
    /// The forge does the core and cfrg fills a documented gap.
    NativeFill,
    /// No native mechanism; the adapter implements it with plain Git/API calls.
    AdapterOnly,
    /// Not implemented for this forge. Never approximated.
    Unsupported,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Capability {
    pub support: Support,
    pub note: &'static str,
}

impl Capability {
    pub const fn unsupported(note: &'static str) -> Self {
        Self {
            support: Support::Unsupported,
            note,
        }
    }
}
