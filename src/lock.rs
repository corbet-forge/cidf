//! A lock on a repository, held as an annotated tag: one holder at a time, among programs that all take it.
//!
//! Taking the lock creates the tag, then reads it back: the read-back must carry this take's message (both
//! sides trimmed), or the take fails safe with [`Error::LockUnsupported`] and deletes the tag it made. A forge
//! that does not store tag messages (an empty or changed message on the read-back, or no tag at all) cannot
//! hold a lock here: guessing would let two holders believe they hold it at once.
//!
//! The message is `<holder> <unix seconds> <token>`, the token 32 random hex digits of this take, so no two
//! takes write the same message. A refused create is read back too: our own message on the tag counts as taken
//! (the GitHub case where the answer to the ref POST was lost and a retry sees our own tag). Someone else's tag
//! whose message is empty or does not parse is [`Error::Locked`] with holder `"unknown"`, never stale and never
//! taken over; an older `<holder> <unix seconds>` lock parses and is taken over when stale.
//!
//! When a take cannot delete the tag it made (the delete after [`Error::LockUnsupported`], or after a read-back
//! that failed), the tag stays, and every later take answers `Locked` by `"unknown"` (or by this holder) until
//! the tag `name` is deleted by hand on the forge.
use crate::{Api, Error, RepoId, Result};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Held while the value lives; dropping it releases the lock (only while it is still this holder's).
///
/// The lock is the tag `name` on the default branch, its message `<holder> <unix seconds>`. Taking it is creating the
/// tag, which the forge does once only, then reading the tag back: if the read-back is absent or its message is not
/// this take's message (both sides trimmed), the forge does not store tag messages, the tag is deleted and the take
/// fails safe with [`Error::LockUnsupported`] — no lock here. A lock older than `max_age` is taken over (a holder
/// that died); a foreign tag whose message is empty or does not parse as `<holder> <unix seconds>` is
/// [`Error::Locked`] with holder `"unknown"`, never stale and never taken over. Two holders that find the same
/// stale lock at the same moment can both take it over: the lock is for cooperating programs such as test suites,
/// not a guard against an adversary.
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

/// The holder and the second of a lock's message: `<holder> <unix seconds> <token>`, the token 32 lowercase hex
/// digits; the older form `<holder> <unix seconds>` (no token) is read too, so a stale lock of an older version is
/// still taken over. The holder is not empty. Anything else is `None`.
fn parse(message: &str) -> Option<(String, u64)> {
    let message = message.trim();
    let rest = match message.rsplit_once(' ') {
        Some((rest, token)) if is_token(token) => rest,
        _ => message,
    };
    let (holder, since) = rest.rsplit_once(' ')?;
    if holder.is_empty() {
        return None;
    }
    Some((holder.to_owned(), since.parse().ok()?))
}

fn is_token(word: &str) -> bool {
    word.len() == 32
        && word
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 16 random bytes as 32 lowercase hex digits: one take's own mark, so two takers with the same holder name in
/// the same second never read each other's message as their own.
fn token() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b)
        .map_err(|e| Error::Invalid(format!("no randomness for a lock token: {e}")))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn same_message(a: &str, b: &str) -> bool {
    a.trim() == b.trim()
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
        let message = format!("{holder} {} {}", now(), token()?);
        for _ in 0..2 {
            let refused = match api.create_tag(repo, name, &base, &message) {
                Ok(_) => {
                    // Read the tag back: only a forge that stored our message can hold a lock. Fail safe
                    // (delete what we made) when it did not.
                    let stored = match api.tag(repo, name) {
                        Ok(stored) => stored,
                        Err(e) => {
                            // The tag was made but cannot be read back: do not leave a lock nobody holds.
                            let _ = api.delete_tag(repo, name);
                            return Err(e);
                        }
                    };
                    if !stored
                        .as_ref()
                        .is_some_and(|t| same_message(&t.message, &message))
                    {
                        let _ = api.delete_tag(repo, name);
                        let kind = api.forge().kind.name();
                        return Err(Error::LockUnsupported(format!("{kind} {repo}")));
                    }
                    return Ok(RepoLock {
                        api,
                        repo: repo.clone(),
                        name: name.to_owned(),
                        message,
                    });
                }
                Err(e) => e,
            };
            let Some(held) = api.tag(repo, name)? else {
                return Err(refused);
            };
            // Our own message on the tag after a refused create counts as taken: the answer to the create
            // was lost (on GitHub, the ref POST) and this is our own tag. The token makes the message this
            // take's alone, so another taker with the same holder name never matches it.
            if same_message(&held.message, &message) {
                return Ok(RepoLock {
                    api,
                    repo: repo.clone(),
                    name: name.to_owned(),
                    message,
                });
            }
            let Some((by, since)) = parse(&held.message) else {
                return Err(Error::Locked {
                    holder: "unknown".into(),
                    since: now(),
                });
            };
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
            Some(t) if same_message(&t.message, &self.message) => {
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
