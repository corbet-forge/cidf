//! The operations a person's program asks of a forge. Every kind of forge has a driver behind [`Api`]; an operation its
//! driver does not do yet answers [`Error::NotSupported`] (the trait's default), never another forge's shape.
use crate::actions::{Job, NewDispatch, Run, RunFilter};
use crate::face::{face, Face};
use crate::forge::Forge;
use crate::http::Http;
use crate::lfs::Pointer;
use crate::model::*;
use crate::{Error, Result};
use std::sync::Arc;

/// A credential the forge accepts: a sign-in's access token or a token the person made. Never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(<hidden>)")
    }
}

fn unsupported<T>(forge: &Forge, operation: &'static str) -> Result<T> {
    Err(Error::NotSupported {
        kind: forge.kind,
        operation,
    })
}

pub trait Api: Send + Sync {
    /// The forge this client speaks to (its kind and address; the web links are on it).
    fn forge(&self) -> &Forge;

    /// The person the credential belongs to.
    fn whoami(&self) -> Result<User> {
        unsupported(self.forge(), "who am I")
    }

    /// The repositories the person owns or was given access to (through an organisation, a team or as a collaborator),
    /// one page at a time. Public repositories of others are not listed.
    fn repositories(&self, page: PageRequest) -> Result<Page<Repository>> {
        let _ = page;
        unsupported(self.forge(), "listing repositories")
    }

    /// One repository; `None` when it does not exist or the credential cannot see it.
    fn repository(&self, repo: &RepoId) -> Result<Option<Repository>> {
        let _ = repo;
        unsupported(self.forge(), "reading a repository")
    }

    /// Whether `path` is a file at `rev` (a branch, tag or commit). A directory is not a file.
    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Result<bool> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "probing a file")
    }

    /// The bytes of the file `path` at `rev`; `None` when there is no such file.
    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<Vec<u8>>> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "reading a file")
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Result<Page<PullRequest>> {
        let _ = (repo, filter, page);
        unsupported(self.forge(), "listing pull requests")
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Result<Option<PullRequest>> {
        let _ = (repo, number);
        unsupported(self.forge(), "reading a pull request")
    }

    fn open_pull(&self, repo: &RepoId, pull: &NewPull) -> Result<PullRequest> {
        let _ = (repo, pull);
        unsupported(self.forge(), "opening a pull request")
    }

    /// Merge an open pull request. A pull request the forge will not merge (conflicts, a check, a protection) is
    /// an error carrying the forge's answer.
    fn merge_pull(&self, repo: &RepoId, number: u64, style: MergeStyle) -> Result<()> {
        let _ = (repo, number, style);
        unsupported(self.forge(), "merging a pull request")
    }

    /// Close a pull request without merging it.
    fn close_pull(&self, repo: &RepoId, number: u64) -> Result<PullRequest> {
        let _ = (repo, number);
        unsupported(self.forge(), "closing a pull request")
    }

    /// The tag `name`; `None` when there is none.
    fn tag(&self, repo: &RepoId, name: &str) -> Result<Option<Tag>> {
        let _ = (repo, name);
        unsupported(self.forge(), "reading a tag")
    }

    /// Create the annotated tag `name` on `target` (a branch, a tag or a commit). A name that already exists is
    /// refused as [`Error::Conflict`] only when the forge's answer says the tag (or reference) already exists;
    /// any other refusal — GitHub's 422 at the tag-object step, which never looks at the name, or a refusal
    /// whose message does not say "already exists" — is the ordinary failure for a refused write.
    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Result<Tag> {
        let _ = (repo, name, target, message);
        unsupported(self.forge(), "creating a tag")
    }

    /// Delete the tag `name`; `false` when there was none.
    fn delete_tag(&self, repo: &RepoId, name: &str) -> Result<bool> {
        let _ = (repo, name);
        unsupported(self.forge(), "deleting a tag")
    }

    /// One page of the tags of a repository. On GitHub the listing carries no messages (each listed tag's
    /// `message` is empty); [`Api::tag`] reads one tag's message.
    fn list_tags(&self, repo: &RepoId, page: PageRequest) -> Result<Page<Tag>> {
        let _ = (repo, page);
        unsupported(self.forge(), "listing tags")
    }

    /// Set a status on a commit (it replaces an earlier status of the same context).
    fn set_status(&self, repo: &RepoId, sha: &str, status: &NewStatus) -> Result<CommitStatus> {
        let _ = (repo, sha, status);
        unsupported(self.forge(), "setting a commit status")
    }

    /// The statuses of a commit, newest first, every context and every update of it.
    fn statuses(&self, repo: &RepoId, sha: &str) -> Result<Vec<CommitStatus>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "reading commit statuses")
    }

    /// The statuses of a commit with whether the list is complete: `truncated` when reading stopped at this crate's
    /// page limit with a next page left, and the forge's own `total` where it sends one. A driver that does not
    /// know reports neither (the default builds the list from [`Api::statuses`]); a program that decides on what
    /// is missing from the list should also refuse a list as long as the most this crate reads.
    fn statuses_listing(&self, repo: &RepoId, sha: &str) -> Result<StatusList> {
        Ok(StatusList {
            items: self.statuses(repo, sha)?,
            truncated: false,
            total: None,
        })
    }

    /// Whether the repository's wiki has a page.
    fn wiki_exists(&self, repo: &RepoId) -> Result<bool> {
        let _ = repo;
        unsupported(self.forge(), "probing a wiki")
    }

    /// Open the repository's wiki with its first page.
    fn open_wiki(&self, repo: &RepoId, title: &str, content: &[u8], message: &str) -> Result<()> {
        let _ = (repo, title, content, message);
        unsupported(self.forge(), "opening a wiki")
    }

    /// The file `name` attached to a release; `None` when the release or the file does not exist.
    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Result<Option<Asset>> {
        let _ = (repo, release, name);
        unsupported(self.forge(), "finding a release file")
    }

    /// Store a generic package file: `Created` when this call wrote it, `Same` when it was already there with the same
    /// bytes. A file already there with other bytes is an error (generic packages are immutable).
    fn package_put(&self, file: &PackageFile, body: &[u8]) -> Result<Put> {
        let _ = (file, body);
        unsupported(self.forge(), "storing a package file")
    }

    /// The bytes of a generic package file; `None` when there is no such file.
    fn package_get(&self, file: &PackageFile) -> Result<Option<Vec<u8>>> {
        let _ = file;
        unsupported(self.forge(), "reading a package file")
    }

    /// Whether `ancestor` is an ancestor of `descendant` (both full commit ids); equal commits are ancestors of each
    /// other without asking the forge.
    fn is_ancestor(&self, repo: &RepoId, ancestor: &str, descendant: &str) -> Result<bool> {
        let _ = (repo, ancestor, descendant);
        unsupported(self.forge(), "checking commit ancestry")
    }

    /// One issue; `None` when the forge answers 404 (it does not exist, or the credential may not see its repository). Any
    /// other refusal (401, 403) is an error.
    fn issue(&self, repo: &RepoId, number: u64) -> Result<Option<Issue>> {
        let _ = (repo, number);
        unsupported(self.forge(), "reading an issue")
    }

    /// Every comment of an issue, oldest first. An issue with more comments than the listing's bound (1000) is an
    /// error, never a cut list: a caller that looks for a marker among them must not miss one. An issue the forge does not
    /// find (404) is an error here, not an empty list.
    fn issue_comments(&self, repo: &RepoId, number: u64) -> Result<Vec<IssueComment>> {
        let _ = (repo, number);
        unsupported(self.forge(), "listing issue comments")
    }

    /// Write a comment on an issue and return it. The forge refuses an empty body (422) and an issue it does not find
    /// (404): both are errors carrying its answer.
    fn create_comment(&self, repo: &RepoId, number: u64, body: &str) -> Result<IssueComment> {
        let _ = (repo, number, body);
        unsupported(self.forge(), "writing an issue comment")
    }

    /// The commit a branch points at; `None` when there is no such branch.
    fn branch_head(&self, repo: &RepoId, branch: &str) -> Result<Option<String>> {
        let _ = (repo, branch);
        unsupported(self.forge(), "reading a branch")
    }

    /// The release (draft or public) that carries `tag`; `None` when the whole list holds none. Two releases with one tag are an
    /// error. A draft is listed only for a credential that may write.
    fn release_by_tag(&self, repo: &RepoId, tag: &str) -> Result<Option<ReleaseInfo>> {
        let _ = (repo, tag);
        unsupported(self.forge(), "finding a release")
    }

    /// Create a draft release: no tag exists until it is published.
    fn create_draft(&self, repo: &RepoId, release: &NewRelease) -> Result<ReleaseInfo> {
        let _ = (repo, release);
        unsupported(self.forge(), "creating a draft release")
    }

    /// Make the draft `id` the public release `tag` (the forge creates the tag on the draft's target).
    fn publish_release(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Result<ReleaseInfo> {
        let _ = (repo, id, tag, title, notes);
        unsupported(self.forge(), "publishing a release")
    }

    /// Make the draft `id` a public prerelease `tag` (not the forge's "latest", shown apart).
    fn publish_prerelease(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Result<ReleaseInfo> {
        let _ = (repo, id, tag, title, notes);
        unsupported(self.forge(), "publishing a prerelease")
    }

    /// Delete a release with its files (the tag of a public release stays); `false` when there was none.
    fn delete_release(&self, repo: &RepoId, id: u64) -> Result<bool> {
        let _ = (repo, id);
        unsupported(self.forge(), "deleting a release")
    }

    /// Attach `body` to the release as the file `name`. The forge keeps the part of an upload that broke off, so a caller checks the
    /// size it holds afterwards (see [`crate::draft::Draft`]).
    fn upload_release_file(
        &self,
        repo: &RepoId,
        release: u64,
        name: &str,
        body: &[u8],
    ) -> Result<ReleaseFile> {
        let _ = (repo, release, name, body);
        unsupported(self.forge(), "uploading a release file")
    }

    /// Remove one file of a release; `false` when there was none.
    fn delete_release_file(&self, repo: &RepoId, release: u64, file: u64) -> Result<bool> {
        let _ = (repo, release, file);
        unsupported(self.forge(), "deleting a release file")
    }

    /// The bytes of a release file, whose length must be the size the forge lists (a shorter body is an error); `None` when the forge
    /// answers 404. A draft's files are readable only with a credential that may read them.
    fn download_release_file(&self, repo: &RepoId, file: &ReleaseFile) -> Result<Option<Vec<u8>>> {
        let _ = (repo, file);
        unsupported(self.forge(), "reading a release file")
    }

    /// Write a file into a branch of a repository: create it, replace other bytes with one commit, or leave identical
    /// bytes alone. The write is by the file's current blob (a file changed in between is refused by the forge, never
    /// overwritten blindly). Only the one path changes.
    fn write_file(&self, repo: &RepoId, file: &NewFile) -> Result<FileWrite> {
        let _ = (repo, file);
        unsupported(self.forge(), "writing a file")
    }

    /// Record several files as one commit on a branch (created from `base_if_absent` when it does not exist), or leave
    /// every change already true alone. What is guarded is the call's own read-to-write window for every touched
    /// path (each path is read fresh inside the call and the write is by that read), plus the caller's `expected`
    /// versions when a change carries one; a failure of either is [`Error::Conflict`](crate::Error::Conflict) and
    /// nothing is written. The forges differ in what else refuses: on GitHub any move of the branch since the head
    /// was read refuses the ref update; on Forgejo only a touched file that moved is refused. A repository with no
    /// branch at all cannot get its first commit through this call. A file over GitHub's 1 MB contents limit
    /// reads back without content, so an unchanged large file is written again. `Unchanged` on a new branch does
    /// not create the branch. On Forgejo an update of a file whose mode is not `100644` cannot keep it and is
    /// refused with [`Error::FileMode`](crate::Error::FileMode) before any write (deleting such a file is allowed).
    /// `None` for both the commit's author and committer records the account behind the credential, the truthful
    /// identity for a person's own save; agent and CI callers pass the house identity explicitly and never rely on
    /// `None`. With only one `None` the forges differ: see [`NewCommit::author`](crate::NewCommit::author).
    fn commit_files(&self, repo: &RepoId, commit: &NewCommit) -> Result<CommitWrite> {
        let _ = (repo, commit);
        unsupported(self.forge(), "committing files")
    }

    /// Every branch of a repository, with the commit it points at. Reading that commit is a separate call
    /// ([`Api::commit`]); this listing reads no commits.
    fn branches(&self, repo: &RepoId) -> Result<Vec<Branch>> {
        let _ = repo;
        unsupported(self.forge(), "listing branches")
    }

    /// One commit by its full id (40 or 64 hex digits; anything else is refused before a request); `None` when
    /// there is no such commit. This is the call a consumer makes for the
    /// commits of the branches [`Api::branches`] lists.
    fn commit(&self, repo: &RepoId, sha: &str) -> Result<Option<Version>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "reading a commit")
    }

    /// Resolve a branch, tag or commit by the name a person gave it to its commit; `None` when there is no such
    /// branch, tag or commit. `Resolved::branch` is set only when the name was a branch.
    fn resolve(&self, repo: &RepoId, name: &str) -> Result<Option<Resolved>> {
        let _ = (repo, name);
        unsupported(self.forge(), "resolving a ref")
    }

    /// Every file of a repository at `commit` (blobs only, directories left out).
    fn tree(&self, repo: &RepoId, commit: &str) -> Result<Vec<TreeFile>> {
        let _ = (repo, commit);
        unsupported(self.forge(), "listing a tree")
    }

    /// The commits that touched `path` on `rev`, newest first, at most `limit` of them (`None` is every one;
    /// past the listing's page bound is an error, not a cut list). An empty `path` is the whole repository.
    fn history(
        &self,
        repo: &RepoId,
        rev: &str,
        path: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Version>> {
        let _ = (repo, rev, path, limit);
        unsupported(self.forge(), "reading a history")
    }

    /// What the forge says of the signature of the annotated tag `name`; `None` when the tag does not exist or is not annotated (a lightweight tag carries no signature).
    fn tag_verification(&self, repo: &RepoId, name: &str) -> Result<Option<Verification>> {
        let _ = (repo, name);
        unsupported(self.forge(), "verifying a tag")
    }

    /// What the forge says of the signature of the commit `sha`; `None` when there is no such commit.
    fn commit_verification(&self, repo: &RepoId, sha: &str) -> Result<Option<Verification>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "verifying a commit")
    }

    /// The workflow runs on the commit `sha`, every page (a repository whose CI posts no commit status is judged by its runs). A run the forge lists without a commit id fails the call.
    fn commit_runs(&self, repo: &RepoId, sha: &str) -> Result<Vec<WorkflowRun>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "listing workflow runs")
    }

    /// One page of the workflow runs of a repository, newest first, narrowed by `filter`. `Page::next` is set when the
    /// forge says (or, when it does not, a full page suggests) that there is another page. A repository the forge
    /// does not find (404) is an error, as are 401 and 403.
    fn runs(&self, repo: &RepoId, filter: &RunFilter, page: PageRequest) -> Result<Page<Run>> {
        let _ = (repo, filter, page);
        unsupported(self.forge(), "listing workflow runs")
    }

    /// Every run the filter matches, newest first. More than 1000 matching runs is an error, never a cut list: a caller that
    /// judges a commit by its runs must not miss one.
    fn all_runs(&self, repo: &RepoId, filter: &RunFilter) -> Result<Vec<Run>> {
        let _ = (repo, filter);
        unsupported(self.forge(), "listing workflow runs")
    }

    /// One run by its id; `None` when the forge answers 404 (the run is gone, or the credential may not see it). Any other
    /// refusal (401, 403) is an error.
    fn run(&self, repo: &RepoId, id: u64) -> Result<Option<Run>> {
        let _ = (repo, id);
        unsupported(self.forge(), "reading a workflow run")
    }

    /// The jobs of a run; `None` when the forge answers 404 (the run is gone).
    fn run_jobs(&self, repo: &RepoId, run: u64) -> Result<Option<Vec<Job>>> {
        let _ = (repo, run);
        unsupported(self.forge(), "listing the jobs of a run")
    }

    /// The log of one job as the forge holds it (text); `None` when the forge answers 404. A job that ended without
    /// reporting a line to the forge has no log.
    fn job_log(&self, repo: &RepoId, job: u64) -> Result<Option<Vec<u8>>> {
        let _ = (repo, job);
        unsupported(self.forge(), "reading a job log")
    }

    /// Start the workflow on a ref. A workflow or ref the forge does not find (404), or inputs it refuses (422), are
    /// errors carrying its answer.
    fn dispatch_workflow(&self, repo: &RepoId, dispatch: &NewDispatch) -> Result<()> {
        let _ = (repo, dispatch);
        unsupported(self.forge(), "dispatching a workflow")
    }

    /// Cancel a run that still goes; `false` when the forge answers 404 (there is no such run). A run that cannot be
    /// cancelled (already ended) is an error carrying the forge's answer.
    fn cancel_run(&self, repo: &RepoId, id: u64) -> Result<bool> {
        let _ = (repo, id);
        unsupported(self.forge(), "cancelling a workflow run")
    }

    /// Re-run a job; `false` when the forge answers 404 (there is no such job). Any other refusal is an error carrying
    /// the forge's answer.
    fn rerun_job(&self, repo: &RepoId, job: u64) -> Result<bool> {
        let _ = (repo, job);
        unsupported(self.forge(), "re-running a job")
    }

    /// The content the LFS `pointer` stands for in `repo`, checked against the pointer (sha256 and size) as it
    /// streams: bytes that do not match are an error and are never returned. The sink may hold bytes from
    /// before the error, so a caller that needs all-or-nothing writes to a temporary file and renames it only
    /// on success. No size cap of this crate's applies to the object.
    fn lfs_download_to(
        &self,
        repo: &RepoId,
        pointer: &Pointer,
        sink: &mut dyn std::io::Write,
    ) -> Result<()> {
        let _ = (repo, pointer, sink);
        unsupported(self.forge(), "downloading a Git LFS object")
    }

    /// The content the LFS `pointer` stands for in `repo`, checked against the pointer (sha256 and size):
    /// bytes that do not match are an error and are never returned. It goes through
    /// [`Api::lfs_download_to`] with a `Vec` sink, so no cap of this crate's applies to it either.
    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.lfs_download_to(repo, pointer, &mut bytes)?;
        Ok(bytes)
    }

    /// Store `bytes` as a Git LFS object of `repo` and return the pointer to commit in their place; an object
    /// the forge already has sends nothing.
    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Result<Pointer> {
        let _ = (repo, bytes);
        unsupported(self.forge(), "uploading a Git LFS object")
    }
}

/// The blocking host of a face: drives its steps with `http` (the in-process `Client` or any other [`Http`]); see
/// [`crate::face`].
pub struct Blocking {
    pub face: Box<dyn Face>,
    pub http: Arc<dyn Http>,
}

impl Api for Blocking {
    fn forge(&self) -> &Forge {
        self.face.forge()
    }

    fn whoami(&self) -> Result<User> {
        crate::step::drive(&*self.http, self.face.whoami())
    }

    fn repositories(&self, page: PageRequest) -> Result<Page<Repository>> {
        crate::step::drive(&*self.http, self.face.repositories(page))
    }

    fn repository(&self, repo: &RepoId) -> Result<Option<Repository>> {
        crate::step::drive(&*self.http, self.face.repository(repo))
    }

    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Result<bool> {
        crate::step::drive(&*self.http, self.face.file_exists(repo, path, rev))
    }

    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Result<Option<Vec<u8>>> {
        crate::step::drive(&*self.http, self.face.file(repo, path, rev))
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Result<Page<PullRequest>> {
        crate::step::drive(&*self.http, self.face.pulls(repo, filter, page))
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Result<Option<PullRequest>> {
        crate::step::drive(&*self.http, self.face.pull(repo, number))
    }

    fn open_pull(&self, repo: &RepoId, pull: &NewPull) -> Result<PullRequest> {
        crate::step::drive(&*self.http, self.face.open_pull(repo, pull))
    }

    fn merge_pull(&self, repo: &RepoId, number: u64, style: MergeStyle) -> Result<()> {
        crate::step::drive(&*self.http, self.face.merge_pull(repo, number, style))
    }

    fn close_pull(&self, repo: &RepoId, number: u64) -> Result<PullRequest> {
        crate::step::drive(&*self.http, self.face.close_pull(repo, number))
    }

    fn tag(&self, repo: &RepoId, name: &str) -> Result<Option<Tag>> {
        crate::step::drive(&*self.http, self.face.tag(repo, name))
    }

    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Result<Tag> {
        crate::step::drive(
            &*self.http,
            self.face.create_tag(repo, name, target, message),
        )
    }

    fn delete_tag(&self, repo: &RepoId, name: &str) -> Result<bool> {
        crate::step::drive(&*self.http, self.face.delete_tag(repo, name))
    }

    fn list_tags(&self, repo: &RepoId, page: PageRequest) -> Result<Page<Tag>> {
        crate::step::drive(&*self.http, self.face.list_tags(repo, page))
    }

    fn set_status(&self, repo: &RepoId, sha: &str, status: &NewStatus) -> Result<CommitStatus> {
        crate::step::drive(&*self.http, self.face.set_status(repo, sha, status))
    }

    fn statuses(&self, repo: &RepoId, sha: &str) -> Result<Vec<CommitStatus>> {
        crate::step::drive(&*self.http, self.face.statuses(repo, sha))
    }

    fn statuses_listing(&self, repo: &RepoId, sha: &str) -> Result<StatusList> {
        crate::step::drive(&*self.http, self.face.statuses_listing(repo, sha))
    }

    fn wiki_exists(&self, repo: &RepoId) -> Result<bool> {
        crate::step::drive(&*self.http, self.face.wiki_exists(repo))
    }

    fn open_wiki(&self, repo: &RepoId, title: &str, content: &[u8], message: &str) -> Result<()> {
        crate::step::drive(
            &*self.http,
            self.face.open_wiki(repo, title, content, message),
        )
    }

    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Result<Option<Asset>> {
        crate::step::drive(&*self.http, self.face.release_asset(repo, release, name))
    }

    fn package_put(&self, file: &PackageFile, body: &[u8]) -> Result<Put> {
        crate::step::drive(&*self.http, self.face.package_put(file, body))
    }

    fn package_get(&self, file: &PackageFile) -> Result<Option<Vec<u8>>> {
        crate::step::drive(&*self.http, self.face.package_get(file))
    }

    fn is_ancestor(&self, repo: &RepoId, ancestor: &str, descendant: &str) -> Result<bool> {
        crate::step::drive(
            &*self.http,
            self.face.is_ancestor(repo, ancestor, descendant),
        )
    }

    fn issue(&self, repo: &RepoId, number: u64) -> Result<Option<Issue>> {
        crate::step::drive(&*self.http, self.face.issue(repo, number))
    }

    fn issue_comments(&self, repo: &RepoId, number: u64) -> Result<Vec<IssueComment>> {
        crate::step::drive(&*self.http, self.face.issue_comments(repo, number))
    }

    fn create_comment(&self, repo: &RepoId, number: u64, body: &str) -> Result<IssueComment> {
        crate::step::drive(&*self.http, self.face.create_comment(repo, number, body))
    }

    fn branch_head(&self, repo: &RepoId, branch: &str) -> Result<Option<String>> {
        crate::step::drive(&*self.http, self.face.branch_head(repo, branch))
    }

    fn release_by_tag(&self, repo: &RepoId, tag: &str) -> Result<Option<ReleaseInfo>> {
        crate::step::drive(&*self.http, self.face.release_by_tag(repo, tag))
    }

    fn create_draft(&self, repo: &RepoId, release: &NewRelease) -> Result<ReleaseInfo> {
        crate::step::drive(&*self.http, self.face.create_draft(repo, release))
    }

    fn publish_release(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Result<ReleaseInfo> {
        crate::step::drive(
            &*self.http,
            self.face.publish_release(repo, id, tag, title, notes),
        )
    }

    fn publish_prerelease(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Result<ReleaseInfo> {
        crate::step::drive(
            &*self.http,
            self.face.publish_prerelease(repo, id, tag, title, notes),
        )
    }

    fn delete_release(&self, repo: &RepoId, id: u64) -> Result<bool> {
        crate::step::drive(&*self.http, self.face.delete_release(repo, id))
    }

    fn upload_release_file(
        &self,
        repo: &RepoId,
        release: u64,
        name: &str,
        body: &[u8],
    ) -> Result<ReleaseFile> {
        crate::step::drive(
            &*self.http,
            self.face.upload_release_file(repo, release, name, body),
        )
    }

    fn delete_release_file(&self, repo: &RepoId, release: u64, file: u64) -> Result<bool> {
        crate::step::drive(
            &*self.http,
            self.face.delete_release_file(repo, release, file),
        )
    }

    fn download_release_file(&self, repo: &RepoId, file: &ReleaseFile) -> Result<Option<Vec<u8>>> {
        crate::step::drive(&*self.http, self.face.download_release_file(repo, file))
    }

    fn write_file(&self, repo: &RepoId, file: &NewFile) -> Result<FileWrite> {
        crate::step::drive(&*self.http, self.face.write_file(repo, file))
    }

    fn commit_files(&self, repo: &RepoId, commit: &NewCommit) -> Result<CommitWrite> {
        crate::step::drive(&*self.http, self.face.commit_files(repo, commit))
    }

    fn branches(&self, repo: &RepoId) -> Result<Vec<Branch>> {
        crate::step::drive(&*self.http, self.face.branches(repo))
    }

    fn commit(&self, repo: &RepoId, sha: &str) -> Result<Option<Version>> {
        crate::step::drive(&*self.http, self.face.commit(repo, sha))
    }

    fn resolve(&self, repo: &RepoId, name: &str) -> Result<Option<Resolved>> {
        crate::step::drive(&*self.http, self.face.resolve(repo, name))
    }

    fn tree(&self, repo: &RepoId, commit: &str) -> Result<Vec<TreeFile>> {
        crate::step::drive(&*self.http, self.face.tree(repo, commit))
    }

    fn history(
        &self,
        repo: &RepoId,
        rev: &str,
        path: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Version>> {
        crate::step::drive(&*self.http, self.face.history(repo, rev, path, limit))
    }

    fn tag_verification(&self, repo: &RepoId, name: &str) -> Result<Option<Verification>> {
        crate::step::drive(&*self.http, self.face.tag_verification(repo, name))
    }

    fn commit_verification(&self, repo: &RepoId, sha: &str) -> Result<Option<Verification>> {
        crate::step::drive(&*self.http, self.face.commit_verification(repo, sha))
    }

    fn commit_runs(&self, repo: &RepoId, sha: &str) -> Result<Vec<WorkflowRun>> {
        crate::step::drive(&*self.http, self.face.commit_runs(repo, sha))
    }

    fn runs(&self, repo: &RepoId, filter: &RunFilter, page: PageRequest) -> Result<Page<Run>> {
        crate::step::drive(&*self.http, self.face.runs(repo, filter, page))
    }

    fn all_runs(&self, repo: &RepoId, filter: &RunFilter) -> Result<Vec<Run>> {
        crate::step::drive(&*self.http, self.face.all_runs(repo, filter))
    }

    fn run(&self, repo: &RepoId, id: u64) -> Result<Option<Run>> {
        crate::step::drive(&*self.http, self.face.run(repo, id))
    }

    fn run_jobs(&self, repo: &RepoId, run: u64) -> Result<Option<Vec<Job>>> {
        crate::step::drive(&*self.http, self.face.run_jobs(repo, run))
    }

    fn job_log(&self, repo: &RepoId, job: u64) -> Result<Option<Vec<u8>>> {
        crate::step::drive(&*self.http, self.face.job_log(repo, job))
    }

    fn dispatch_workflow(&self, repo: &RepoId, dispatch: &NewDispatch) -> Result<()> {
        crate::step::drive(&*self.http, self.face.dispatch_workflow(repo, dispatch))
    }

    fn cancel_run(&self, repo: &RepoId, id: u64) -> Result<bool> {
        crate::step::drive(&*self.http, self.face.cancel_run(repo, id))
    }

    fn rerun_job(&self, repo: &RepoId, job: u64) -> Result<bool> {
        crate::step::drive(&*self.http, self.face.rerun_job(repo, job))
    }

    fn lfs_download_to(
        &self,
        repo: &RepoId,
        pointer: &Pointer,
        sink: &mut dyn std::io::Write,
    ) -> Result<()> {
        let (request, want) =
            crate::step::drive(&*self.http, self.face.lfs_download(repo, pointer))?;
        crate::lfs::download_to(&*self.http, &request, &want, sink)
    }

    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.lfs_download_to(repo, pointer, &mut bytes)?;
        Ok(bytes)
    }

    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Result<Pointer> {
        crate::step::drive(&*self.http, self.face.lfs_upload(repo, bytes))
    }
}

/// The client for a forge. `token` is `None` for what anyone may read.
pub fn connect(forge: Forge, http: Arc<dyn Http>, token: Option<Token>) -> Box<dyn Api> {
    Box::new(Blocking {
        face: face(forge, token),
        http,
    })
}
