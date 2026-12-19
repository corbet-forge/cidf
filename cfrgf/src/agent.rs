//! The HTTP user agent the tool sends to the forges. The binary hands it down once at start-up, so no library
//! crate reads its own package version for it.

use std::sync::OnceLock;

static AGENT: OnceLock<String> = OnceLock::new();

/// Set the user agent (for example `cfrg/0.5.5`). The first call wins; later calls are ignored.
pub fn set_user_agent(agent: &str) {
    let _ = AGENT.set(agent.to_owned());
}

/// The user agent set by the binary, or the bare `cfrg` when none was set (unit tests).
pub fn user_agent() -> String {
    AGENT.get().cloned().unwrap_or_else(|| "cfrg".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_the_bare_name_and_the_first_set_wins() {
        assert_eq!(user_agent(), "cfrg");
        set_user_agent("cfrg/1.2.3");
        set_user_agent("other/9");
        assert_eq!(user_agent(), "cfrg/1.2.3");
    }
}
