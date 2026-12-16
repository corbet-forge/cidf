//! A lock on a repository, held as an annotated tag: one holder at a time, among programs that all take it.
use crate::{Api, Error, RepoId, Result};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Held while the value lives; dropping it releases the lock (only while it is still this holder's).
///
/// The lock is the tag `name` on the default branch, its message `<holder> <unix seconds>`. Taking it is creating the
/// tag, which the forge does once only; a lock older than `max_age` is taken over (a holder that died). Two holders
/// that find the same stale lock at the same moment can both take it over: the lock is for cooperating programs such
/// as test suites, not a guard against an adversary.
pub struct RepoLock<'a> {
    api: &'a dyn Api,
    repo: RepoId,
    name: String,
    message: String,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The holder and the second of a lock's message.
fn parse(message: &str) -> (String, u64) {
    match message.trim().rsplit_once(' ') {
        Some((holder, since)) => (holder.to_owned(), since.parse().unwrap_or(0)),
        None => (message.trim().to_owned(), 0),
    }
}

impl<'a> RepoLock<'a> {
    pub fn take(
        api: &'a dyn Api,
        repo: &RepoId,
        name: &str,
        holder: &str,
        max_age: Duration,
    ) -> Result<Self> {
        let base = api
            .repository(repo)?
            .ok_or_else(|| Error::Address(format!("no repository {repo}")))?
            .default_branch;
        let message = format!("{holder} {}", now());
        for _ in 0..2 {
            let refused = match api.create_tag(repo, name, &base, &message) {
                Ok(_) => {
                    return Ok(RepoLock {
                        api,
                        repo: repo.clone(),
                        name: name.to_owned(),
                        message,
                    })
                }
                Err(e) => e,
            };
            let Some(held) = api.tag(repo, name)? else {
                return Err(refused);
            };
            let (by, since) = parse(&held.message);
            if now().saturating_sub(since) <= max_age.as_secs() {
                return Err(Error::Locked { holder: by, since });
            }
            api.delete_tag(repo, name)?;
        }
        Err(Error::Locked {
            holder: "another holder".into(),
            since: now(),
        })
    }

    /// Release now, with the answer (dropping releases too, ignoring a failure).
    pub fn release(mut self) -> Result<()> {
        let r = self.free();
        self.message.clear();
        r
    }

    fn free(&self) -> Result<()> {
        if self.message.is_empty() {
            return Ok(());
        }
        match self.api.tag(&self.repo, &self.name)? {
            Some(t) if t.message == self.message => {
                self.api.delete_tag(&self.repo, &self.name).map(|_| ())
            }
            _ => Ok(()),
        }
    }
}

impl Drop for RepoLock<'_> {
    fn drop(&mut self) {
        let _ = self.free();
    }
}
