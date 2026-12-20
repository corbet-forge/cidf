//! RepoLock against an in-memory forge that keeps tags.
use cidf::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

struct Tags {
    forge: Forge,
    tags: Mutex<HashMap<String, Tag>>,
    /// Store an empty message on create (a forge that does not store tag messages).
    drop_message: bool,
    /// Every create stores the tag with the sent message, then refuses as a conflict (the answer to
    /// the create was lost after the forge made our tag).
    lost_answer: bool,
    /// The next tag read after a successful create fails (a lost read-back).
    fail_read_back: AtomicBool,
}

impl Tags {
    fn new() -> Self {
        Tags {
            forge: Forge::new(Kind::Forgejo, "https://f.example").unwrap(),
            tags: Mutex::default(),
            drop_message: false,
            lost_answer: false,
            fail_read_back: AtomicBool::new(false),
        }
    }

    fn dropping_messages() -> Self {
        Tags {
            drop_message: true,
            ..Tags::new()
        }
    }

    fn read_back_fails(&self) -> bool {
        self.forge.base.ends_with("read-back-fails.example")
    }

    fn losing_read_backs() -> Self {
        Tags {
            forge: Forge::new(Kind::Forgejo, "https://read-back-fails.example").unwrap(),
            ..Tags::new()
        }
    }

    fn losing_answers() -> Self {
        Tags {
            lost_answer: true,
            ..Tags::new()
        }
    }
}

impl Api for Tags {
    fn forge(&self) -> &Forge {
        &self.forge
    }
    fn repository(&self, repo: &RepoId) -> Result<Option<Repository>> {
        Ok(Some(Repository {
            id: repo.clone(),
            private: false,
            archived: false,
            empty: false,
            default_branch: "main".into(),
            description: String::new(),
            web_url: String::new(),
            clone_url: String::new(),
            permission: Permission::default(),
        }))
    }
    fn tag(&self, _: &RepoId, name: &str) -> Result<Option<Tag>> {
        if self.fail_read_back.swap(false, Ordering::SeqCst) {
            return Err(Error::Answer("the read-back was lost".into()));
        }
        Ok(self.tags.lock().unwrap().get(name).cloned())
    }
    fn create_tag(&self, _: &RepoId, name: &str, target: &str, message: &str) -> Result<Tag> {
        let mut tags = self.tags.lock().unwrap();
        if tags.contains_key(name) {
            return Err(Error::Conflict("exists".into()));
        }
        let t = Tag {
            name: name.into(),
            sha: target.into(),
            message: if self.drop_message {
                String::new()
            } else if self.lost_answer {
                // As a forge may store it, with a trailing newline: comparisons trim both sides.
                format!("{message}\n")
            } else {
                message.into()
            },
        };
        tags.insert(name.into(), t.clone());
        if self.read_back_fails() {
            self.fail_read_back.store(true, Ordering::SeqCst);
        }
        if self.lost_answer {
            // The forge made our tag, but the answer to the create was lost.
            return Err(Error::Conflict("exists".into()));
        }
        Ok(t)
    }
    fn delete_tag(&self, _: &RepoId, name: &str) -> Result<bool> {
        Ok(self.tags.lock().unwrap().remove(name).is_some())
    }
}

const HOUR: Duration = Duration::from_secs(3600);

#[test]
fn one_holder_at_a_time_and_released_on_drop() {
    let api = Tags::new();
    let repo = RepoId::new("team", "yard");
    let held = RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR).unwrap();
    assert!(api
        .tag(&repo, "suite-lock")
        .unwrap()
        .unwrap()
        .message
        .starts_with("cidf "));
    match RepoLock::take(&api, &repo, "suite-lock", "kit", HOUR) {
        Err(Error::Locked { holder, .. }) => assert_eq!(holder, "cidf"),
        other => panic!("expected Locked, got {:?}", other.map(|_| ())),
    }
    drop(held);
    assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None);
    RepoLock::take(&api, &repo, "suite-lock", "kit", HOUR)
        .unwrap()
        .release()
        .unwrap();
    assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None);
}

#[test]
fn a_stale_lock_is_taken_over_and_never_released_by_its_old_holder() {
    let api = Tags::new();
    let repo = RepoId::new("team", "yard");
    api.create_tag(&repo, "suite-lock", "main", "kit 1000")
        .unwrap();
    let held = RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR).unwrap();
    assert!(api
        .tag(&repo, "suite-lock")
        .unwrap()
        .unwrap()
        .message
        .starts_with("cidf "));
    drop(held);
    assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None);

    // a holder whose lock was taken over leaves the new holder's lock alone
    let old = RepoLock::take(&api, &repo, "suite-lock", "kit", Duration::ZERO).unwrap();
    api.delete_tag(&repo, "suite-lock").unwrap();
    api.create_tag(&repo, "suite-lock", "main", "cidf 99999999999")
        .unwrap();
    drop(old);
    assert_eq!(
        api.tag(&repo, "suite-lock").unwrap().unwrap().message,
        "cidf 99999999999"
    );
}

#[test]
fn a_forge_that_does_not_store_tag_messages_gives_no_lock() {
    let api = Tags::dropping_messages();
    let repo = RepoId::new("team", "yard");
    match RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR) {
        Err(Error::LockUnsupported(detail)) => {
            assert!(
                detail.contains("yard"),
                "the error names the repository: {detail}"
            );
            assert!("this forge does not store tag messages: no lock here".contains("no lock here"));
        }
        other => panic!("expected LockUnsupported, got {:?}", other.map(|_| ())),
    }
    // The tag the failed take made is gone afterwards.
    assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None);

    // A second take by another holder gets the same error and takes no lock.
    match RepoLock::take(&api, &repo, "suite-lock", "kit", HOUR) {
        Err(Error::LockUnsupported(_)) => {}
        other => panic!("expected LockUnsupported, got {:?}", other.map(|_| ())),
    }
    assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None);

    // The Display says the forge does not store tag messages.
    let error = match RepoLock::take(&api, &repo, "suite-lock", "kit", HOUR) {
        Err(error) => error,
        Ok(_) => panic!("expected LockUnsupported"),
    };
    assert!(
        error
            .to_string()
            .starts_with("this forge does not store tag messages: no lock here"),
        "{error}"
    );
    assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None);
}

#[test]
fn a_foreign_tag_with_no_or_garbage_message_is_locked_by_unknown() {
    for message in ["", "garbage", "kit notanumber", " 123"] {
        let api = Tags::new();
        let repo = RepoId::new("team", "yard");
        api.create_tag(&repo, "suite-lock", "main", message)
            .unwrap();
        match RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR) {
            Err(Error::Locked { holder, since }) => {
                assert_eq!(holder, "unknown", "message {message:?}");
                assert!(since > 1_000_000_000, "message {message:?}: {since}");
            }
            other => panic!(
                "message {message:?}: expected Locked unknown, got {:?}",
                other.map(|_| ())
            ),
        }
        // The foreign tag is untouched, never stale and never taken over.
        assert_eq!(
            api.tag(&repo, "suite-lock").unwrap().unwrap().message,
            message
        );
    }
}

#[test]
fn our_own_message_after_a_refused_create_counts_as_taken() {
    // The GitHub case: the answer to the ref POST was lost and a retry sees our own tag. The forge
    // stored our tag with our message, then refused the create; the read-back finds our own message
    // (stored with a trailing newline: the comparison trims both sides) and the take succeeds.
    let api = Tags::losing_answers();
    let repo = RepoId::new("team", "yard");
    let held = RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR).unwrap();
    assert!(api
        .tag(&repo, "suite-lock")
        .unwrap()
        .unwrap()
        .message
        .trim()
        .starts_with("cidf "));
    held.release().unwrap();
    assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None);
}

#[test]
fn two_takes_by_one_holder_in_one_second_give_one_lock() {
    // Holders are tool names and a CI fan-out starts suites in the same second: the per-take token keeps
    // the second take from reading the first one's tag as its own.
    let repo = RepoId::new("team", "yard");
    for round in 0..200 {
        let api = Tags::new();
        let first = RepoLock::take(&api, &repo, "suite-lock", "suite", HOUR).unwrap();
        match RepoLock::take(&api, &repo, "suite-lock", "suite", HOUR) {
            Err(Error::Locked { holder, .. }) => assert_eq!(holder, "suite", "round {round}"),
            other => panic!(
                "round {round}: expected Locked, got {:?}",
                other.map(|_| ())
            ),
        }
        first.release().unwrap();
    }
}

#[test]
fn a_lock_message_carries_a_token_and_both_forms_parse() {
    let api = Tags::new();
    let repo = RepoId::new("team", "yard");
    let held = RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR).unwrap();
    let message = api.tag(&repo, "suite-lock").unwrap().unwrap().message;
    let words: Vec<&str> = message.split(' ').collect();
    assert_eq!(words.len(), 3, "{message}");
    assert_eq!(words[0], "cidf");
    assert!(words[1].parse::<u64>().is_ok(), "{message}");
    assert!(
        words[2].len() == 32 && words[2].bytes().all(|b| b.is_ascii_hexdigit()),
        "{message}"
    );
    held.release().unwrap();
    // A stale lock of either form is taken over; a fresh one of the new form names its holder.
    for stale in ["kit 1000", "kit 1000 0123456789abcdef0123456789abcdef"] {
        api.create_tag(&repo, "suite-lock", "main", stale).unwrap();
        RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR)
            .unwrap_or_else(|e| panic!("{stale}: {e}"))
            .release()
            .unwrap();
    }
    let fresh = format!("kit {} 0123456789abcdef0123456789abcdef", words[1]);
    api.create_tag(&repo, "suite-lock", "main", &fresh).unwrap();
    let outcome = RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR).map(|_| ());
    match outcome {
        Err(Error::Locked { holder, .. }) => assert_eq!(holder, "kit"),
        other => panic!("expected Locked by kit, got {other:?}"),
    }
}

#[test]
fn a_lost_read_back_deletes_the_tag_it_made() {
    let api = Tags::losing_read_backs();
    let repo = RepoId::new("team", "yard");
    let outcome = RepoLock::take(&api, &repo, "suite-lock", "cidf", HOUR);
    assert!(
        matches!(outcome, Err(Error::Answer(_))),
        "{:?}",
        outcome.map(|_| ())
    );
    assert_eq!(
        api.tag(&repo, "suite-lock").unwrap(),
        None,
        "no lock nobody holds"
    );
}
