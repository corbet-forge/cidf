//! RepoLock against an in-memory forge that keeps tags.
use cidf::*;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

struct Tags {
    forge: Forge,
    tags: Mutex<HashMap<String, Tag>>,
}

impl Tags {
    fn new() -> Self {
        Tags {
            forge: Forge::new(Kind::Forgejo, "https://f.example").unwrap(),
            tags: Mutex::default(),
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
            return Err(Error::Status {
                status: 409,
                body: "exists".into(),
            });
        }
        let t = Tag {
            name: name.into(),
            sha: target.into(),
            message: message.into(),
        };
        tags.insert(name.into(), t.clone());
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
