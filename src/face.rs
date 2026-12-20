//! The face of a forge: every operation as pure [`Step`]s, with no transport in it. [`drive`](crate::step::drive)
//! feeds the steps to any [`Http`](crate::http::Http); the blocking client is one host.
use crate::actions::{Job, NewDispatch, Run, RunFilter};
use crate::api::Token;
use crate::forge::{Forge, Kind};
use crate::http::Request;
use crate::lfs::Pointer;
use crate::model::*;
use crate::step::Step;
use crate::Error;

fn unsupported<T: 'static>(forge: &Forge, operation: &'static str) -> Step<T> {
    Step::fail(Error::NotSupported {
        kind: forge.kind,
        operation,
    })
}

/// One operation per [`Api`](crate::Api) method, returning a [`Step`] instead of a result. An operation a kind of
/// forge's driver does not do yet answers [`Error::NotSupported`] (the trait's default), never another forge's shape.
pub trait Face: Send + Sync {
    /// The forge this driver speaks to (its kind and address; the web links are on it).
    fn forge(&self) -> &Forge;

    /// The person the credential belongs to.
    fn whoami(&self) -> Step<User> {
        unsupported(self.forge(), "who am I")
    }

    /// The repositories the person owns or was given access to (through an organisation, a team or as a collaborator),
    /// one page at a time. Public repositories of others are not listed.
    fn repositories(&self, page: PageRequest) -> Step<Page<Repository>> {
        let _ = page;
        unsupported(self.forge(), "listing repositories")
    }

    /// One repository; `None` when it does not exist or the credential cannot see it.
    fn repository(&self, repo: &RepoId) -> Step<Option<Repository>> {
        let _ = repo;
        unsupported(self.forge(), "reading a repository")
    }

    /// Whether `path` is a file at `rev` (a branch, tag or commit). A directory is not a file.
    fn file_exists(&self, repo: &RepoId, path: &str, rev: &str) -> Step<bool> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "probing a file")
    }

    /// The bytes of the file `path` at `rev`; `None` when there is no such file.
    fn file(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Vec<u8>>> {
        let _ = (repo, path, rev);
        unsupported(self.forge(), "reading a file")
    }

    fn pulls(
        &self,
        repo: &RepoId,
        filter: PullFilter,
        page: PageRequest,
    ) -> Step<Page<PullRequest>> {
        let _ = (repo, filter, page);
        unsupported(self.forge(), "listing pull requests")
    }

    fn pull(&self, repo: &RepoId, number: u64) -> Step<Option<PullRequest>> {
        let _ = (repo, number);
        unsupported(self.forge(), "reading a pull request")
    }

    fn open_pull(&self, repo: &RepoId, pull: &NewPull) -> Step<PullRequest> {
        let _ = (repo, pull);
        unsupported(self.forge(), "opening a pull request")
    }

    /// Merge an open pull request. A pull request the forge will not merge (conflicts, a check, a protection) is
    /// an error carrying the forge's answer.
    fn merge_pull(&self, repo: &RepoId, number: u64, style: MergeStyle) -> Step<()> {
        let _ = (repo, number, style);
        unsupported(self.forge(), "merging a pull request")
    }

    /// Close a pull request without merging it.
    fn close_pull(&self, repo: &RepoId, number: u64) -> Step<PullRequest> {
        let _ = (repo, number);
        unsupported(self.forge(), "closing a pull request")
    }

    /// The tag `name`; `None` when there is none.
    fn tag(&self, repo: &RepoId, name: &str) -> Step<Option<Tag>> {
        let _ = (repo, name);
        unsupported(self.forge(), "reading a tag")
    }

    /// Create the annotated tag `name` on `target` (a branch, a tag or a commit). A name that already exists is
    /// refused as [`Error::Conflict`] only when the forge's answer says the tag (or reference) already exists;
    /// any other refusal — GitHub's 422 at the tag-object step, which never looks at the name, or a refusal
    /// whose message does not say "already exists" — is the ordinary failure for a refused write.
    fn create_tag(&self, repo: &RepoId, name: &str, target: &str, message: &str) -> Step<Tag> {
        let _ = (repo, name, target, message);
        unsupported(self.forge(), "creating a tag")
    }

    /// Delete the tag `name`; `false` when there was none.
    fn delete_tag(&self, repo: &RepoId, name: &str) -> Step<bool> {
        let _ = (repo, name);
        unsupported(self.forge(), "deleting a tag")
    }

    /// One page of the tags of a repository. On GitHub the listing carries no messages (each listed tag's
    /// `message` is empty); [`Face::tag`] reads one tag's message.
    fn list_tags(&self, repo: &RepoId, page: PageRequest) -> Step<Page<Tag>> {
        let _ = (repo, page);
        unsupported(self.forge(), "listing tags")
    }

    /// Set a status on a commit (it replaces an earlier status of the same context).
    fn set_status(&self, repo: &RepoId, sha: &str, status: &NewStatus) -> Step<CommitStatus> {
        let _ = (repo, sha, status);
        unsupported(self.forge(), "setting a commit status")
    }

    /// The statuses of a commit, newest first, every context and every update of it.
    fn statuses(&self, repo: &RepoId, sha: &str) -> Step<Vec<CommitStatus>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "reading commit statuses")
    }

    /// The statuses of a commit, with whether the list is complete (see [`StatusList`]).
    fn statuses_listing(&self, repo: &RepoId, sha: &str) -> Step<StatusList> {
        let _ = (repo, sha);
        unsupported(self.forge(), "reading commit statuses")
    }

    /// Whether the repository's wiki has a page.
    fn wiki_exists(&self, repo: &RepoId) -> Step<bool> {
        let _ = repo;
        unsupported(self.forge(), "probing a wiki")
    }

    /// Open the repository's wiki with its first page.
    fn open_wiki(&self, repo: &RepoId, title: &str, content: &[u8], message: &str) -> Step<()> {
        let _ = (repo, title, content, message);
        unsupported(self.forge(), "opening a wiki")
    }

    /// The file `name` attached to a release; `None` when the release or the file does not exist.
    fn release_asset(&self, repo: &RepoId, release: &Release, name: &str) -> Step<Option<Asset>> {
        let _ = (repo, release, name);
        unsupported(self.forge(), "finding a release file")
    }

    /// Store a generic package file: `Created` when this call wrote it, `Same` when it was already there with the same
    /// bytes. A file already there with other bytes is an error (generic packages are immutable).
    fn package_put(&self, file: &PackageFile, body: &[u8]) -> Step<Put> {
        let _ = (file, body);
        unsupported(self.forge(), "storing a package file")
    }

    /// The bytes of a generic package file; `None` when there is no such file.
    fn package_get(&self, file: &PackageFile) -> Step<Option<Vec<u8>>> {
        let _ = file;
        unsupported(self.forge(), "reading a package file")
    }

    /// Whether `ancestor` is an ancestor of `descendant` (both full commit ids); equal commits are ancestors of each
    /// other without asking the forge.
    fn is_ancestor(&self, repo: &RepoId, ancestor: &str, descendant: &str) -> Step<bool> {
        let _ = (repo, ancestor, descendant);
        unsupported(self.forge(), "checking commit ancestry")
    }

    /// One issue; `None` when the forge answers 404 (it does not exist, or the credential may not see its repository). Any
    /// other refusal (401, 403) is an error.
    fn issue(&self, repo: &RepoId, number: u64) -> Step<Option<Issue>> {
        let _ = (repo, number);
        unsupported(self.forge(), "reading an issue")
    }

    /// Every comment of an issue, oldest first. An issue with more comments than the listing's bound (1000) is an
    /// error, never a cut list: a caller that looks for a marker among them must not miss one. An issue the forge does not
    /// find (404) is an error here, not an empty list.
    fn issue_comments(&self, repo: &RepoId, number: u64) -> Step<Vec<IssueComment>> {
        let _ = (repo, number);
        unsupported(self.forge(), "listing issue comments")
    }

    /// Write a comment on an issue and return it. The forge refuses an empty body (422) and an issue it does not find
    /// (404): both are errors carrying its answer.
    fn create_comment(&self, repo: &RepoId, number: u64, body: &str) -> Step<IssueComment> {
        let _ = (repo, number, body);
        unsupported(self.forge(), "writing an issue comment")
    }

    /// The commit a branch points at; `None` when there is no such branch.
    fn branch_head(&self, repo: &RepoId, branch: &str) -> Step<Option<String>> {
        let _ = (repo, branch);
        unsupported(self.forge(), "reading a branch")
    }

    /// The release (draft or public) that carries `tag`; `None` when the whole list holds none. Two releases with one tag are an
    /// error. A draft is listed only for a credential that may write.
    fn release_by_tag(&self, repo: &RepoId, tag: &str) -> Step<Option<ReleaseInfo>> {
        let _ = (repo, tag);
        unsupported(self.forge(), "finding a release")
    }

    /// Create a draft release: no tag exists until it is published.
    fn create_draft(&self, repo: &RepoId, release: &NewRelease) -> Step<ReleaseInfo> {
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
    ) -> Step<ReleaseInfo> {
        let _ = (repo, id, tag, title, notes);
        unsupported(self.forge(), "publishing a release")
    }

    /// Make the draft `id` a public PRERELEASE `tag`: a release that is not the forge's "latest" and that a releases page
    /// shows apart (what a delivery of a commit is, as opposed to a versioned release).
    fn publish_prerelease(
        &self,
        repo: &RepoId,
        id: u64,
        tag: &str,
        title: &str,
        notes: &str,
    ) -> Step<ReleaseInfo> {
        let _ = (repo, id, tag, title, notes);
        unsupported(self.forge(), "publishing a prerelease")
    }

    /// Delete a release with its files (the tag of a public release stays); `false` when there was none.
    fn delete_release(&self, repo: &RepoId, id: u64) -> Step<bool> {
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
    ) -> Step<ReleaseFile> {
        let _ = (repo, release, name, body);
        unsupported(self.forge(), "uploading a release file")
    }

    /// Remove one file of a release; `false` when there was none.
    fn delete_release_file(&self, repo: &RepoId, release: u64, file: u64) -> Step<bool> {
        let _ = (repo, release, file);
        unsupported(self.forge(), "deleting a release file")
    }

    /// The bytes of a release file, whose length must be the size the forge lists (a shorter body is an error); `None` when the forge
    /// answers 404. A draft's files are readable only with a credential that may read them.
    fn download_release_file(&self, repo: &RepoId, file: &ReleaseFile) -> Step<Option<Vec<u8>>> {
        let _ = (repo, file);
        unsupported(self.forge(), "reading a release file")
    }

    /// Write a file into a branch of a repository: create it, replace other bytes with one commit, or leave identical
    /// bytes alone. The write is by the file's current blob (a file changed in between is refused by the forge, never
    /// overwritten blindly). Only the one path changes.
    fn write_file(&self, repo: &RepoId, file: &NewFile) -> Step<FileWrite> {
        let _ = (repo, file);
        unsupported(self.forge(), "writing a file")
    }

    /// Record several files as one commit on a branch (created from `base_if_absent` when it does not exist), or leave
    /// every change already true alone. What is guarded is the call's own read-to-write window for every touched
    /// path (each path is read fresh inside the call and the write is by that read), plus the caller's `expected`
    /// versions when a change carries one; a failure of either is [`Error::Conflict`] and nothing is written.
    /// `None` for both the commit's author and committer records the account behind the credential, the truthful
    /// identity for a person's own save; agent and CI callers pass the house identity explicitly and never rely on
    /// `None`. With only one `None` the forges differ: see [`NewCommit::author`](crate::NewCommit::author).
    fn commit_files(&self, repo: &RepoId, commit: &NewCommit) -> Step<CommitWrite> {
        let _ = (repo, commit);
        unsupported(self.forge(), "committing files")
    }

    /// Every branch of a repository, with the commit it points at. Reading that commit is a separate call
    /// ([`Face::commit`]); this listing reads no commits.
    fn branches(&self, repo: &RepoId) -> Step<Vec<Branch>> {
        let _ = repo;
        unsupported(self.forge(), "listing branches")
    }

    /// One commit by its full id (40 or 64 hex digits; anything else is refused before a request); `None` when
    /// there is no such commit. This is the call a consumer makes for the
    /// commits of the branches [`Face::branches`] lists.
    fn commit(&self, repo: &RepoId, sha: &str) -> Step<Option<Version>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "reading a commit")
    }

    /// Resolve a branch, tag or commit by the name a person gave it to its commit; `None` when there is no such
    /// branch, tag or commit. `Resolved::branch` is set only when the name was a branch.
    fn resolve(&self, repo: &RepoId, name: &str) -> Step<Option<Resolved>> {
        let _ = (repo, name);
        unsupported(self.forge(), "resolving a ref")
    }

    /// Every file of a repository at `commit` (blobs only, directories left out).
    fn tree(&self, repo: &RepoId, commit: &str) -> Step<Vec<TreeFile>> {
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
    ) -> Step<Vec<Version>> {
        let _ = (repo, rev, path, limit);
        unsupported(self.forge(), "reading a history")
    }

    /// What the forge says of the signature of the annotated tag `name`; `None` when the tag does not exist or is not annotated (a lightweight tag carries no signature).
    fn tag_verification(&self, repo: &RepoId, name: &str) -> Step<Option<Verification>> {
        let _ = (repo, name);
        unsupported(self.forge(), "verifying a tag")
    }

    /// What the forge says of the signature of the commit `sha`; `None` when there is no such commit.
    fn commit_verification(&self, repo: &RepoId, sha: &str) -> Step<Option<Verification>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "verifying a commit")
    }

    /// The workflow runs on the commit `sha`, every page (a repository whose CI posts no commit status is judged by its runs). A run the forge lists without a commit id fails the call.
    fn commit_runs(&self, repo: &RepoId, sha: &str) -> Step<Vec<WorkflowRun>> {
        let _ = (repo, sha);
        unsupported(self.forge(), "listing workflow runs")
    }

    /// One page of the workflow runs of a repository, newest first, narrowed by `filter`. `Page::next` is set when the
    /// forge says (or, when it does not, a full page suggests) that there is another page. A repository the forge
    /// does not find (404) is an error, as are 401 and 403.
    fn runs(&self, repo: &RepoId, filter: &RunFilter, page: PageRequest) -> Step<Page<Run>> {
        let _ = (repo, filter, page);
        unsupported(self.forge(), "listing workflow runs")
    }

    /// Every run the filter matches, newest first. More than 1000 matching runs is an error, never a cut list: a caller that
    /// judges a commit by its runs must not miss one.
    fn all_runs(&self, repo: &RepoId, filter: &RunFilter) -> Step<Vec<Run>> {
        let _ = (repo, filter);
        unsupported(self.forge(), "listing workflow runs")
    }

    /// One run by its id; `None` when the forge answers 404 (the run is gone, or the credential may not see it). Any other
    /// refusal (401, 403) is an error.
    fn run(&self, repo: &RepoId, id: u64) -> Step<Option<Run>> {
        let _ = (repo, id);
        unsupported(self.forge(), "reading a workflow run")
    }

    /// The jobs of a run; `None` when the forge answers 404 (the run is gone).
    fn run_jobs(&self, repo: &RepoId, run: u64) -> Step<Option<Vec<Job>>> {
        let _ = (repo, run);
        unsupported(self.forge(), "listing the jobs of a run")
    }

    /// The log of one job as the forge holds it (text); `None` when the forge answers 404. A job that ended without
    /// reporting a line to the forge has no log.
    fn job_log(&self, repo: &RepoId, job: u64) -> Step<Option<Vec<u8>>> {
        let _ = (repo, job);
        unsupported(self.forge(), "reading a job log")
    }

    /// Start the workflow on a ref. A workflow or ref the forge does not find (404), or inputs it refuses (422), are
    /// errors carrying its answer.
    fn dispatch_workflow(&self, repo: &RepoId, dispatch: &NewDispatch) -> Step<()> {
        let _ = (repo, dispatch);
        unsupported(self.forge(), "dispatching a workflow")
    }

    /// Cancel a run that still goes; `false` when the forge answers 404 (there is no such run). A run that cannot be
    /// cancelled (already ended) is an error carrying the forge's answer.
    fn cancel_run(&self, repo: &RepoId, id: u64) -> Step<bool> {
        let _ = (repo, id);
        unsupported(self.forge(), "cancelling a workflow run")
    }

    /// Re-run a job; `false` when the forge answers 404 (there is no such job). Any other refusal is an error carrying
    /// the forge's answer.
    fn rerun_job(&self, repo: &RepoId, job: u64) -> Step<bool> {
        let _ = (repo, job);
        unsupported(self.forge(), "re-running a job")
    }

    /// The object request an LFS download of `pointer` in `repo` wants sent, with the pointer its bytes must
    /// match: the batch call is this face's, and the transfer is the host's streaming (see
    /// [`crate::lfs::download`]).
    fn lfs_download(&self, repo: &RepoId, pointer: &Pointer) -> Step<(Request, Pointer)> {
        let _ = (repo, pointer);
        unsupported(self.forge(), "downloading a Git LFS object")
    }

    /// Store `bytes` as a Git LFS object of `repo` and return the pointer to commit in their place; an object
    /// the forge already has sends nothing.
    fn lfs_upload(&self, repo: &RepoId, bytes: &[u8]) -> Step<Pointer> {
        let _ = (repo, bytes);
        unsupported(self.forge(), "uploading a Git LFS object")
    }
}

/// The face for a forge. `token` is `None` for what anyone may read.
pub fn face(forge: Forge, token: Option<Token>) -> Box<dyn Face> {
    match forge.kind {
        Kind::Forgejo | Kind::Gitea => Box::new(crate::forgejo::Forgejo::new(forge, token)),
        Kind::Github => Box::new(crate::github::Github::new(forge, token)),
        Kind::Gitlab => Box::new(crate::gitlab::Gitlab::new(forge, token)),
        Kind::Bitbucket => crate::bitbucket::Bitbucket::face(forge, token),
    }
}
