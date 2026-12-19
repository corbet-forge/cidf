//! The native commit-status contract of the forge adapters: the states, how a forge authenticates, one resolved
//! request, one forge's status API and the transport that sends it. Moved down from `cfrgc::status`, which
//! re-exports these items.

use crate::Result;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Pending,
    Success,
    Failure,
}

/// How one forge authenticates status requests. The scheme selects the
/// header; the credential itself always comes from the target's `token_env`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthScheme {
    Token,
    PrivateToken,
    Bearer,
}

/// One fully resolved status HTTP request: origin, credential source,
/// authentication scheme, path and optional JSON body.
#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub origin: String,
    pub token_env: String,
    pub auth: AuthScheme,
    pub path: String,
    pub body: Option<Value>,
}

/// One forge's native status API. Implemented once per adapter (`cfgj`,
/// `cglb`, `cbkt`); the paced reporter stays forge-independent and receives
/// the table from the CLI. GitHub has no implementation: it is not a
/// supported status destination.
pub trait StatusTarget {
    fn validate(&self, origin: &str, repository: &str) -> Result<()>;
    fn auth(&self) -> AuthScheme;
    fn commit_path(&self, repository: &str, sha: &str) -> String;
    fn status_path(&self, repository: &str, sha: &str) -> String;
    fn status_body(&self, name: &str, url: &str, state: State) -> Value;
    fn commit_field(&self) -> &'static str;
}

/// Bounded status transport: pacing, credential handling and plain HTTPS.
/// The core `Paced` implementation speaks to any origin; adapters resolve the
/// exact paths, bodies and credential headers per forge.
pub trait Transport {
    fn request(&mut self, spec: &RequestSpec) -> Result<(u16, Value)>;
}
