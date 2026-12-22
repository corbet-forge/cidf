//! The forge model: what a person's program sees of any forge, in one shape.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A repository's name at its forge: `owner/name`. On GitLab the owner may hold subgroups (`group/sub/name`): the name is
/// the last segment, the owner everything before it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RepoId {
    pub owner: String,
    pub name: String,
}

impl RepoId {
    pub fn new(owner: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
        }
    }

    /// `owner/name` (a trailing `.git` is dropped).
    pub fn parse(full: &str) -> Result<Self> {
        let full = full.trim().trim_matches('/');
        let full = full.strip_suffix(".git").unwrap_or(full);
        let (owner, name) = full
            .rsplit_once('/')
            .ok_or_else(|| Error::Address(full.to_owned()))?;
        let ok = |s: &str| {
            !s.is_empty()
                && s.split('/').all(|p| {
                    !p.is_empty()
                        && p != "."
                        && p != ".."
                        && p.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
        };
        if !ok(owner) || !ok(name) || name.contains('/') {
            return Err(Error::Address(full.to_owned()));
        }
        Ok(Self::new(owner, name))
    }
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// The person the credential belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub login: String,
    pub id: u64,
    /// The display name, when the person set one.
    pub name: Option<String>,
    /// The address the forge shows for the person, when it shows one to them.
    pub email: Option<String>,
}

/// What the credential may do in a repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permission {
    pub read: bool,
    pub write: bool,
    pub admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub id: RepoId,
    pub private: bool,
    pub archived: bool,
    pub empty: bool,
    pub default_branch: String,
    pub description: String,
    /// The repository's page in a browser.
    pub web_url: String,
    /// The address git clones over HTTPS.
    pub clone_url: String,
    pub permission: Permission,
}

/// One page of a listing: pages count from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRequest {
    pub page: u32,
    pub per_page: u32,
}

impl PageRequest {
    pub fn first(per_page: u32) -> Self {
        Self { page: 1, per_page }
    }
}

impl Default for PageRequest {
    fn default() -> Self {
        Self::first(50)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// The next page to ask for; `None` on the last page.
    pub next: Option<PageRequest>,
}

/// A commit's statuses and whether the list is the whole of them.
///
/// A forge's listing is cut by this crate's page limit, or by a page size the forge lowers: a program that decides
/// on what is NOT in the list (a conflict, a failure) must not trust a list that may be cut short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusList {
    /// The statuses read, newest first.
    pub items: Vec<CommitStatus>,
    /// True when reading stopped (the page limit) while the forge still had a next page.
    pub truncated: bool,
    /// The forge's own count of the statuses (`X-Total-Count`), where the endpoint sends it. A total larger than
    /// `items.len()` means the list is incomplete even when `truncated` is false (a forge that answered a smaller
    /// page than asked and sent no next link).
    pub total: Option<u64>,
}

impl StatusList {
    /// Whether every status of the commit is in `items`: not truncated, and no total larger than what was read.
    pub fn is_complete(&self) -> bool {
        !self.truncated
            && self
                .total
                .is_none_or(|total| total <= self.items.len() as u64)
    }
}

/// Which pull requests a listing returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullFilter {
    Open,
    Closed,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullState {
    Open,
    Closed,
    Merged,
}

/// One side of a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullSide {
    pub branch: String,
    pub sha: String,
    /// The repository the branch lives in (a fork for a pull request from one); `None` when the forge no longer knows it.
    pub repo: Option<RepoId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: PullState,
    pub draft: bool,
    pub author: String,
    pub head: PullSide,
    pub base: PullSide,
    pub web_url: String,
}

/// A tag: an annotated one carries a message. A lightweight tag reads with an empty message, as does every tag
/// of a listing on a forge whose listing carries none (GitHub's).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub name: String,
    /// The commit it points at.
    pub sha: String,
    pub message: String,
}

/// Whether an issue is still open. It serializes as `open` or `closed`, the forge's own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueState {
    Open,
    Closed,
}

/// An issue (the forge numbers issues and pull requests in one sequence; `is_pull` tells a pull request's issue).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: IssueState,
    /// The login of the person who opened it; empty when the forge no longer knows the account.
    pub author: String,
    /// The names of its labels.
    pub labels: Vec<String>,
    /// True for the issue behind a pull request.
    pub is_pull: bool,
    pub web_url: String,
}

/// One comment on an issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueComment {
    pub id: u64,
    /// The login of the person who wrote it; empty when the forge no longer knows the account.
    pub author: String,
    pub body: String,
    /// When it was written, as the forge writes it (RFC 3339).
    pub created: String,
    pub web_url: String,
}

/// How a pull request is merged; every forge with merges has these three.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeStyle {
    /// A merge commit.
    Merge,
    /// The head's commits rebased onto the base, no merge commit.
    Rebase,
    /// One commit with every change of the head.
    Squash,
}

impl MergeStyle {
    /// The name Forgejo, Gitea and GitHub use.
    pub fn as_str(self) -> &'static str {
        match self {
            MergeStyle::Merge => "merge",
            MergeStyle::Rebase => "rebase",
            MergeStyle::Squash => "squash",
        }
    }
}

/// A pull request to open: `head` is a branch of the same repository, or `owner:branch` for one of a fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPull {
    pub title: String,
    pub body: String,
    pub head: String,
    pub base: String,
}

/// The state of a commit status. Forgejo's `warning` reads as `Failure`; GitHub has no warning to set.
/// `Skipped` is a word newer Forgejo releases send (v17 and the development branch; v15 does not) and GitLab's word for a
/// job it skipped: a listing that carries it is read, and it is never a success. GitHub and Bitbucket send none of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatusState {
    Pending,
    Success,
    Failure,
    Error,
    Skipped,
}

impl StatusState {
    pub fn as_str(self) -> &'static str {
        match self {
            StatusState::Pending => "pending",
            StatusState::Success => "success",
            StatusState::Failure => "failure",
            StatusState::Error => "error",
            StatusState::Skipped => "skipped",
        }
    }

    /// The state a forge's word names, or `None` for a word this crate does not know.
    pub(crate) fn from_word(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => StatusState::Pending,
            "success" => StatusState::Success,
            "failure" | "warning" => StatusState::Failure,
            "error" => StatusState::Error,
            "skipped" => StatusState::Skipped,
            _ => return None,
        })
    }

    /// The state a forge's word names; an unknown word is [`Error::Answer`] that names it, and the context it was
    /// found on when that is known (`context` empty: not known).
    pub(crate) fn parse(s: &str, context: &str) -> Result<Self> {
        Self::from_word(s).ok_or_else(|| {
            Error::Answer(if context.is_empty() {
                format!("unknown status state \"{s}\"")
            } else {
                format!("unknown status state \"{s}\" on context {context}")
            })
        })
    }
}

/// A commit status to set. `context` names the check; a later status of the same context replaces the earlier one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewStatus {
    pub state: StatusState,
    pub context: String,
    pub description: String,
    pub target_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitStatus {
    /// The forge's own number for this status, which orders the updates of one context (the higher is the later). `None`
    /// where the forge gives a status no number (Bitbucket).
    pub id: Option<i64>,
    pub state: StatusState,
    pub context: String,
    pub description: String,
    pub target_url: Option<String>,
    /// When it was set, as the forge writes it (RFC 3339).
    pub created: String,
}

/// Which release a lookup means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Release {
    /// The newest release that is neither a draft nor a pre-release.
    Latest,
    Tag(String),
}

/// A file attached to a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub name: String,
    /// The tag of the release it belongs to.
    pub tag: String,
    pub size: u64,
    /// The address a browser or a download fetches it from (with the credential, when the repository is private).
    pub download_url: String,
}

/// A release of a repository as the forge lists it, draft or public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub id: u64,
    pub tag: String,
    /// The commit (or branch) the release's tag is cut from; empty when the forge does not say.
    pub target: String,
    /// A draft is visible to writers only, has no tag yet and may still change.
    pub draft: bool,
    /// Marked a prerelease: not the forge's "latest", shown apart.
    pub prerelease: bool,
    pub files: Vec<ReleaseFile>,
}

impl ReleaseInfo {
    /// The file `name`, if the release holds one.
    pub fn file(&self, name: &str) -> Option<&ReleaseFile> {
        self.files.iter().find(|file| file.name == name)
    }
}

/// A file attached to a release, with the forge's own id for it (deleting needs the id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFile {
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub download_url: String,
}

/// A draft release to create: `tag` does not exist yet and is made when the draft is published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRelease {
    pub tag: String,
    /// The commit the tag will name.
    pub target: String,
    pub title: String,
    pub notes: String,
}

/// One file of a generic package: `owner/package/version/file`. Every part is a safe path segment.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PackageFile {
    pub owner: String,
    pub package: String,
    pub version: String,
    pub file: String,
}

impl PackageFile {
    pub fn new(
        owner: impl Into<String>,
        package: impl Into<String>,
        version: impl Into<String>,
        file: impl Into<String>,
    ) -> Result<Self> {
        let owner = owner.into();
        let package = package.into();
        let version = version.into();
        let file = file.into();
        let ok = |part: &str, plus: bool| {
            !part.is_empty()
                && part.len() <= 255
                && part != "."
                && part != ".."
                && !part.starts_with('.')
                && part.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || b"_-".contains(&b)
                        || b == b'.'
                        || (plus && b == b'+')
                })
        };
        if !ok(&owner, false) || !ok(&package, false) || !ok(&version, true) || !ok(&file, false) {
            return Err(Error::Address(format!(
                "{owner}/{package}/{version}/{file}"
            )));
        }
        Ok(Self {
            owner,
            package,
            version,
            file,
        })
    }
}

/// What storing a generic package file did: written now, or already there with the same bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    Created,
    Same,
}

/// What the forge says of a signature on a tag or a commit: whether it verifies, and the forge's reason (for a signature of
/// a registered key, the user and the key, `user / keyid`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    pub verified: bool,
    pub reason: String,
}

/// One run of a repository's workflows on a commit, as the forge lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRun {
    pub id: u64,
    /// The workflow's file name, `ci.yml`.
    pub workflow: String,
    /// `success`, `failure`, `cancelled`, `skipped`, `running`, `waiting`, ...
    pub status: String,
}

/// A file to write into a repository's branch: one commit that creates it or replaces its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFile {
    /// The path inside the repository, `/`-separated, no `..`, no leading `/`.
    pub path: String,
    pub content: Vec<u8>,
    /// The commit message.
    pub message: String,
    /// The branch to commit to; `None` is the repository's default branch.
    pub branch: Option<String>,
    /// The commit's author and committer as (name, email); `None` is the credential's own identity.
    pub author: Option<(String, String)>,
}

/// What writing a file did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileWrite {
    /// The path was empty; one commit created the file.
    Created,
    /// The path held other bytes; one commit replaced them.
    Updated,
    /// The path held exactly these bytes: no commit was made.
    Unchanged,
}

/// Who a commit is by: a name and the address the forge shows for it. An input of the commit, never the forge
/// driver's choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// The version of a path a caller last saw, carried on a change so the write is refused when the path has moved
/// since that read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    /// The path held the blob with this id when the caller read it.
    Blob(String),
    /// The path did not exist when the caller read it (the change creates it).
    Absent,
}

/// One file of a commit: written with new bytes, or deleted. `expected` is the version the caller last saw of the
/// path; `None` is no guard beyond the call's own read-to-write window (the file is read fresh inside the call and
/// the write is by that read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The path holds `content` after the commit; it is created when nothing was there. `expected: None` only
    /// guards the call's own read-to-write window; `Some(Expected::Blob(_))` or `Some(Expected::Absent)` also
    /// refuses the write when the path no longer holds what the caller saw.
    Write {
        path: String,
        content: Vec<u8>,
        expected: Option<Expected>,
    },
    /// The path is absent after the commit. `expected: None` only guards the call's own read-to-write window;
    /// `Some(_)` also refuses the write when the path no longer holds what the caller saw.
    Delete {
        path: String,
        expected: Option<Expected>,
    },
}

impl Change {
    /// The path the change is to.
    pub fn path(&self) -> &str {
        match self {
            Change::Write { path, .. } | Change::Delete { path, .. } => path,
        }
    }

    /// The version the caller last saw of the path, when the change carries one.
    pub fn expected(&self) -> &Option<Expected> {
        match self {
            Change::Write { expected, .. } | Change::Delete { expected, .. } => expected,
        }
    }
}

/// The git blob id (SHA-1) of a file's bytes: `sha1("blob <len>\0" + bytes)`, the id a forge's tree and contents
/// listings give for the file in a SHA-1 repository. A forge that lists no blob id (Bitbucket) is checked by it.
pub fn blob_id(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Refuse a change whose `expected` version is not what the fresh read of the path found (`found` is the blob id
/// the read gave, or `None` when the path held nothing). A mismatch is a conflict naming the path, what was
/// expected and what was found; nothing is written. Shared by both drivers, and checked before a change is
/// judged already true, so an already-true change on a stale expectation still conflicts.
pub(crate) fn check_expected(
    path: &str,
    expected: &Option<Expected>,
    found: Option<&str>,
) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let held = match expected {
        Expected::Blob(sha) => found == Some(sha.as_str()),
        Expected::Absent => found.is_none(),
    };
    if held {
        return Ok(());
    }
    let want = match expected {
        Expected::Blob(sha) => format!("blob {sha}"),
        Expected::Absent => "no file".to_owned(),
    };
    let got = match found {
        Some(sha) => format!("blob {sha}"),
        None => "no file".to_owned(),
    };
    Err(Error::Conflict(format!(
        "{path}: expected {want}, found {got}"
    )))
}

/// Refuse a commit whose `expected_head` is not the branch head the driver read (`found` is that head, or
/// `None` when the branch was not there). A mismatch is a conflict naming the branch, what was expected and
/// what was found; nothing is written. Shared by every driver.
pub(crate) fn check_expected_head(
    branch: &str,
    expected: &Option<String>,
    found: Option<&str>,
) -> Result<()> {
    let Some(want) = expected else {
        return Ok(());
    };
    if found == Some(want.as_str()) {
        return Ok(());
    }
    Err(Error::Conflict(format!(
        "{branch}: expected head {want}, found {}",
        found.unwrap_or("no branch")
    )))
}

/// Several files to record as one commit on a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCommit {
    /// The branch to commit to.
    pub branch: String,
    /// When `branch` does not exist, it is created from this branch; `None` and a missing branch is an error.
    pub base_if_absent: Option<String>,
    /// The commit message.
    pub message: String,
    /// The commit's author. Both `None`: both forges record the account behind the credential, the truthful
    /// identity for a person's own save; agent and CI callers pass the house identity explicitly and never rely on
    /// `None`. Only one `None`, the forges differ:
    /// - Forgejo (its files service, `GetAuthorAndCommitterUsers`): the one given is used for BOTH author and
    ///   committer (an identity with an empty email counts as not given);
    /// - GitHub (REST "Create a commit"): a missing author is the account behind the credential, a missing
    ///   committer copies the author.
    pub author: Option<Identity>,
    /// The commit's committer; `None` as described on [`NewCommit::author`].
    pub committer: Option<Identity>,
    /// The branch head the caller last saw: when set, the commit lands only if the branch head is this
    /// commit; otherwise [`Error::Conflict`](crate::Error::Conflict), and nothing is written. A branch that
    /// does not exist has no head, so with `base_if_absent` it is a conflict too, never a branch made from
    /// the base.
    pub expected_head: Option<String>,
    pub changes: Vec<Change>,
}

/// What committing several files did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitWrite {
    /// One commit recorded the changes; `commit` is its id.
    Committed { commit: String },
    /// Every change was already true (each written file already held its bytes and each deleted path was already
    /// absent): no commit was made.
    Unchanged,
}

/// A branch: its name and the commit it points at. Reading that commit (its date, subject, author) is a separate
/// call ([`crate::Api::commit`]); the branch listing itself reads no commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub head: String,
}

/// A name a person gave (a branch, a tag or a commit), resolved to the commit it names; `branch` is set only when
/// the name was a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub commit: String,
    pub branch: Option<String>,
}

/// One file of a repository at a commit: blobs only, never a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    pub path: String,
    /// The file's size in bytes, when the listing gives one.
    pub size: Option<u64>,
    /// The forge's name for the file's content (a blob id), when the listing gives one.
    pub sha: Option<String>,
    /// The tree entry's mode as the forge gives it (for example `100644`, `100755` or `120000`), when the listing
    /// gives one.
    pub mode: Option<String>,
}

/// One commit that touched a path: the first line of its message, the author's name and the date as the forge gives
/// it. The date is the author date: when the change was made, as `git log` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub commit: String,
    pub date: String,
    pub subject: String,
    pub author: String,
}

/// A revision a web link points into: links into a commit stay valid, links into a branch follow it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rev {
    Commit(String),
    Branch(String),
    Tag(String),
}

/// Lines of a file, counted from 1, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lines {
    pub start: u32,
    pub end: u32,
}
