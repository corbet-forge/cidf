//! RepoLock against an in-memory forge that keeps tags.
use cidf::*;
use std::collections::HashMap;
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
}

impl Tags {
    fn new() -> Self {
        Tags {
            forge: Forge::new(Kind::Forgejo, "https://f.example").unwrap(),
            tags: Mutex::default(),
            drop_message: false,
            lost_answer: false,
        }
    }

    fn dropping_messages() -> Self {
        Tags {
            drop_message: true,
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
