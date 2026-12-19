//! The forge event vocabulary shared by the receivers and the adapters.

/// Webhook events the receiver understands; registration asks for exactly these.
pub const EVENTS: [&str; 3] = ["push", "pull_request", "pull_request_sync"];
