//! One rule for every write to a copy: what is private at its source never reaches a target that is not private.
//! No setting switches it off. A visibility that cannot be read is taken as the unsafe answer on both sides.
use serde_json::Value;

/// The error of a destination check that READ a public copy of a private source: nothing but this proof lets a pass remove its
/// own push mirror; a copy that cannot be read is only refused.
pub const PRIVATE_TO_PUBLIC: &str = "the source is private and the copy is public";

/// The visibility a forge's repository object states: `Some(true)` private, `Some(false)` anything else (GitLab's `internal` is
/// seen by every signed-in account), `None` when the object does not say.
pub fn private_in(repository: &Value) -> Option<bool> {
    repository["private"]
        .as_bool()
        .or_else(|| repository["is_private"].as_bool())
        .or_else(|| repository["visibility"].as_str().map(|v| v == "private"))
}

/// [`private_in`] for the SOURCE, a Forgejo repository object: `internal` (its owner is not public) counts as private even
/// where `private` is false, and an object that lacks either field does not say.
pub fn source_private_in(repository: &Value) -> Option<bool> {
    match (
        repository["private"].as_bool(),
        repository["internal"].as_bool(),
    ) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// Why nothing may be written, or `None` when the write is allowed. `source` and `target` are what the forge and the provider
/// answered ([`private_in`]).
pub fn refusal(source: Option<bool>, target: Option<bool>) -> Option<&'static str> {
    match (source, target) {
        (Some(false), _) | (_, Some(true)) => None,
        (Some(true), Some(false)) => Some(PRIVATE_TO_PUBLIC),
        (Some(true), None) => {
            Some("the source is private and the copy's visibility cannot be read")
        }
        (None, Some(false)) => {
            Some("the source's visibility cannot be read and the copy is public")
        }
        (None, None) => Some("neither the source's nor the copy's visibility can be read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_private_copy_or_a_public_source_may_be_written() {
        let (private, public, unread) = (Some(true), Some(false), None);
        for (source, target, written) in [
            (private, private, true),
            (private, public, false),
            (private, unread, false),
            (public, private, true),
            (public, public, true),
            (public, unread, true),
            (unread, private, true),
            (unread, public, false),
            (unread, unread, false),
        ] {
            assert_eq!(
                refusal(source, target).is_none(),
                written,
                "{source:?} {target:?}"
            );
        }
    }

    #[test]
    fn a_public_repository_of_an_owner_that_is_not_public_is_not_public() {
        for (object, said) in [
            (json!({"private": false, "internal": false}), Some(false)),
            (json!({"private": false, "internal": true}), Some(true)),
            (json!({"private": true}), Some(true)),
            (json!({"private": false}), None),
            (json!({"internal": false}), None),
        ] {
            assert_eq!(source_private_in(&object), said, "{object}");
        }
    }

    #[test]
    fn each_provider_says_it_in_its_own_field() {
        assert_eq!(private_in(&json!({"private": true})), Some(true));
        assert_eq!(private_in(&json!({"is_private": false})), Some(false));
        assert_eq!(private_in(&json!({"visibility": "private"})), Some(true));
        assert_eq!(private_in(&json!({"visibility": "internal"})), Some(false));
        assert_eq!(private_in(&json!({"private": "yes"})), None);
    }
}
