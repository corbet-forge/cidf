# cidf

One model of a git forge for a program run by a person with their own credential: the kind of forge told from its
address, the web links into it, a person's sign-in with quiet renewal, and the operations a program asks of a forge,
behind one trait for every kind of forge.

| Operation | Forgejo / Gitea | GitHub | GitLab | Bitbucket |
|---|---|---|---|---|
| Kind from the address (a setting overrides it), web links, git remotes | yes | yes | yes | yes |
| Sign-in (PKCE to a loopback address), quiet renewal, the system's keyring | yes | not yet | not yet | not yet |
| Who am I; my repositories; a file at a revision | yes | yes | yes | yes |
| Pull requests and commit statuses, read | yes | yes | yes | yes |
| A release file | yes | yes | not yet | not yet |
| Open a pull request; set a commit status | yes | not yet | not yet | not yet |
| Whether one commit is an ancestor of another; a branch's head | yes | not yet | yes | yes |
| Read an issue, list its comments | yes | not yet | yes | not offered |
| Write a comment on an issue | yes | not yet | not yet | not offered |
| Whether a repository has a wiki | yes | not yet | yes | not offered |
| Administering writes: create a repository in an organization, set repository settings, replace topics, edit an organization's description | yes | not yet | not yet | not yet |
| Administering reads: organizations, repository search, one repository in full (and whether it moved), a path of a repository, whether a commit exists | yes | not yet | not yet | not yet |
| Whether the forge verifies a tag's or a commit's signature | yes | not yet | yes | not offered |
| The workflow runs on a commit | yes | not yet | not yet | not yet |
| Write one file into a branch (create, replace, or leave identical bytes) | yes | not yet | not yet | not yet |
| Releases: find by tag, create a draft, attach and remove files, read a file back, publish, delete | yes | not yet | not yet | not offered |
| Actions: the jobs of a run and a job's log | yes | not yet | yes | not yet |
| Actions: list the workflow runs of a repository (by commit, status, workflow), read one run, dispatch a workflow on a ref, cancel a run | yes | not yet | not yet | not yet |

GitLab and Bitbucket read in their own way:

* Commit statuses: GitLab's `name` and Bitbucket's `key` are the context. GitLab lists every update; Bitbucket keeps one
  status per key and gives it no id (`CommitStatus::id` is `None`).
* Pull requests: Bitbucket abbreviates commit ids, so the driver reads each full one; a side whose repository or commit is
  gone has an empty `sha`. GitLab names no base commit in a listing: `base.sha` is the target branch's head as read, empty
  when the branch is gone. GitLab's `PullFilter::Closed` page may hold fewer than asked. A page of Bitbucket holds at most 50.
* GitLab numbers issues apart from merge requests (`is_pull` is never set), and verifies only X.509 signatures on tags: a tag
  signed otherwise reads as not verified, with a reason that says so. `run` in `run_jobs` is a pipeline's id.
* Not read, because the model cannot say what the forge holds: GitLab's pipelines as runs (they name no workflow file) and
  its releases (a release has no number, a linked file no size) and generic packages (they belong to a project, a
  `PackageFile` names an owner). Bitbucket Cloud's pipelines and steps have no numeric ids or workflow file.

`api.is_ancestor(&repo, ancestor, descendant)` tells whether one full commit id is an ancestor of another (Forgejo and Gitea; equal commits are true without a request).

`api.issue(&repo, number)` returns the typed `Issue` (state, labels, author, body; `is_pull` marks a pull request's issue) or `None`;
`api.issue_comments(&repo, number)` returns every `IssueComment`, oldest first, over all pages (more than 1000 is an error, never a
cut list); `api.create_comment(&repo, number, body)` writes one and returns it (Forgejo and Gitea).

"Not yet" is an answer, not a guess: the operation returns `Error::NotSupported`.

```rust,no_run
use std::sync::Arc;

let http = Arc::new(cidf::http::Client::default());
let forge = cidf::detect(http.as_ref(), "https://codeberg.org", None)?;
let api = cidf::connect(forge.clone(), http, Some(cidf::Token::new("...")));
let me = api.whoami()?;
println!("{} at {}", me.login, forge.base);
# Ok::<(), cidf::Error>(())
```

The application a program signs in through is the program's setting (its client id at each forge): this crate knows
none. The synchronous client (`cidf::http::Client`) uses rustls with the system's certificate verifier; a program with
its own HTTP stack implements `cidf::http::Http`.

## Face and steps

Every operation also exists as pure steps: `cidf::face(forge, token)` returns a `Face` whose methods give a `Step`, the
request to send and how to read the answer. `cidf::drive(&http, step)` sends each request with any `http::Http` and
returns the final result; `connect` is the same loop over the blocking client (`Blocking`: a face plus an `Http`). The
default `blocking` feature enables `ureq` and `rustls` for `http::Client`, `Settings`, `Roots` and `Redirects`. Without
it, the model, the face and the steps still build for `wasm32-unknown-unknown`: a browser or a Cloudflare Worker drives
a step by sending the `Step::Send` request with its own fetch, building a `Response`, passing it to the closure and
repeating until `Step::Done` holds the result.

## Generic packages

The Forgejo and Gitea driver stores and reads one file of a generic package: `api.package_put(&file, &bytes)` writes
it and returns `Put::Created`, or `Put::Same` when the forge already holds the same bytes (a file with other bytes is
an error: generic packages are immutable); `api.package_get(&file)` returns its bytes, or `None` when absent. A
`PackageFile` names `owner`, `package`, `version` and `file`; `PackageFile::new` refuses empty or dot-only parts and
anything outside ASCII letters, digits and `.`, `_`, `-` (a version may also contain `+`). Other kinds of forge answer
`Error::NotSupported`.

## Administering a forge

A program that keeps a forge in a declared state reads through a second face, `Manage` (steps) with its blocking host
`Admin`: `cidf::administer(forge, http, token)`. It is for Forgejo and Gitea; every other kind answers
`Error::NotSupported`. Every operation is a typed method, with no raw escape for an endpoint the model does not name.

* `organizations(page)` lists the organizations (id, name, visibility, description); `search_repositories(page)` lists
  every repository the credential sees (all of them for an administrator), each as a `RepositoryView`: numeric id,
  fork, mirror, archived and empty flags, default branch, `updated_at`, topics, description, website and the `has_*`
  settings. A setting the forge did not state is `None`.
* `repository_view(repo)` is one repository in full (`None` when absent). `probe_repository(repo)` tells `Found`,
  `Absent` and `Moved(location)` apart; it needs an `Http` that does not follow redirects (`http::Redirects::None`).
* `contents(repo, path, rev)` is what a path holds (`One(entry)` or `Dir(entries)`; `""` is the root), `None` when
  nothing is there. `commit_exists(repo, oid)` asks whether the repository holds a full commit id.
* `http::ReadOnly` wraps any `Http` and sends only GET and HEAD: every other method answers `Error::ReadOnly` before
  anything reaches the wire, so a program that must only look (a plan) cannot write whatever its code asks for.
* `http::Paced` wraps any `Http` and keeps a pause between exchanges (from the end of the one before), for a forge's
  rate limit. It needs the default `blocking` feature (it sleeps).

## Changing a forge

The writes are apart from the reads on purpose. `cidf::editor(forge, http, token)` gives an `Editor` (steps: `Edit`); a
program that only looks holds an `Admin` over `http::ReadOnly` and has no way to write. The bodies are typed and have
no field for what is public or not: only `NewRepository` (`create_repository(org, &new)`) carries `private`. `RepositoryEdit::set(name, value)`
takes the settings of a repository (`has_wiki`, `has_issues`, `has_pull_requests`, `has_projects`, `has_releases`,
`has_packages`, `has_actions`, `default_branch`, `description`, `website`) and refuses any other name with `Error::Invalid`,
so a visibility field cannot be passed in. `set_topics` replaces the whole set. `edit_organization` takes an
`OrganizationEdit`: the forge sets the display name, website and location from the request whether it is sent or not, so
the edit carries the live values (`Admin::organization(name)` reads them). A write is read back by the caller: the
reads are the same `Admin` methods.

The feature `testing` adds `cidf::testing::FakeForgejo`, a Forgejo in memory that is an `Http`: it answers these reads,
records every request (`requests()`, `writes()` as method, path and JSON body, `reads()`), and fails a path on demand.
The crate's own tests use it; a program built on cidf can enable the feature in its dev-dependencies.

## Signatures and runs

`api.tag_verification(&repo, name)` and `api.commit_verification(&repo, sha)` return what the forge says of a signature
(`Verification { verified, reason }`; for a key a user registered, the reason names the user and the key). A tag that is not
annotated carries no signature: `None`. `api.commit_runs(&repo, sha)` lists the workflow runs on a commit, for a repository whose
CI posts no commit status. Forgejo and Gitea; GitLab reads both signatures too (see above).

## Writing a file

`api.write_file(&repo, &NewFile { path, content, message, branch, author })` writes one file into a branch (`None`: the default
branch) with at most one commit: `FileWrite::Created` when the path was empty, `Updated` when it held other bytes (the write
names the blob it replaces, so a file that changed in between is refused by the forge, never overwritten), `Unchanged` when it
held exactly these bytes (no commit). `author` sets the commit's author and committer. The path is relative, `/`-separated, with
no `.`, `..`, `.git` or empty segment; anything else is `Error::Address` before a request is made. A directory at the path is an
error. A repository with no commits answers the read with an empty listing: that is nothing held, and the write creates the file. For a program that keeps a generated file (a package-manager manifest) in a repository nobody edits by hand.

## Committing several files

`api.commit_files(&repo, &NewCommit { branch, base_if_absent, message, author, committer, expected_head, changes })` records
several writes and deletes as one commit (`CommitWrite::Committed { commit }`), or none when every change was already true
(`Unchanged`). Each write may name the blob it expects to replace; a file that changed in between is `Error::Conflict`.

`expected_head` is the branch head the caller checked: when set, the commit lands only on that head, otherwise
`Error::Conflict` and nothing is written. Every driver refuses a head that differs when it reads the branch; what guards the
moment between that read and the write differs by forge:

| Forge | How the head is held | Window left |
|---|---|---|
| GitHub | The commit's parent is `expected_head`; the ref update is sent without `force`, so a branch that moved is refused by the forge (422) | none: atomic |
| Bitbucket Cloud | The commit is posted with `parents` = `expected_head`; the forge refuses a branch whose tip is another commit (409) | none: atomic |
| GitLab | The commits API has no head precondition (it drops `target_sha` from the request); the driver reads the head again right before the POST and compares | between that read and the commit landing |
| Forgejo / Gitea | The files API has no head precondition (`ChangeFilesOptions` carries no last-commit id); the driver reads the head again right before the POST and compares | between that read and the commit landing |

The per-file expected blobs hold on every forge, also inside that window.

## Releases and drafts

The Forgejo and Gitea driver does the release interface: `release_by_tag` (draft or public; a draft is listed for a
credential that may write), `create_draft`, `upload_release_file`, `delete_release_file`, `download_release_file`,
`publish_release` (the draft becomes the public release and the forge makes its tag), `publish_prerelease` (the same, flagged a prerelease: not the forge's "latest") and `delete_release`, besides
`branch_head`, `tag` (the commit of a tag is `Tag::sha`) and `set_status` / `statuses`. A file of a draft may not be readable
with the credential that wrote it: `Draft::read_with` names a reading one.

`cidf::draft::Draft` is the draft of one commit (tag `<prefix><commit>`) and the rules around it: every upload is checked by
size on the release itself, a part of an upload the forge kept is removed and the file uploaded again (four attempts), a file
the draft holds with the right size is never touched, only a draft changes (a public release is final), and a draft is
renamed to its public tag to publish it. The module also holds the pure helpers of a release: `snapshot` of a flat directory,
`sums_text` (`SHA256SUMS`, coreutils format), `plain_asset_name`, `valid_sha`, `context_status`, `tag_commit`.

`http::Retry` wraps any `Http` and repeats an exchange that broke on the way (a timeout, a refusal or a reset of a GET or
HEAD; only a refusal of any other method, because nothing was sent), five attempts with a growing pause. A release is large:
make the client with a timeout of at least `draft::upload_limit(size)` and `with_limit` above the biggest file.

One layer retries per failure kind. `Retry` owns the transport failures (five attempts, nothing else) and never repeats an
answer, so a 5xx reaches the caller at once. A caller that keeps its own retry loop (for example one that also repeats on a
5xx) builds its client without `Retry` or with `Retry::attempts(1)` and owns both kinds itself: wrapped in a loop of three
tries, the default `Retry` would try a broken exchange 5 x 3 = 15 times.

## Workflow runs (Actions)

The Forgejo and Gitea driver reads and drives the workflow runs of a repository (`/api/v1/repos/{owner}/{repo}/actions/...`).
`api.runs(&repo, &filter, page)` is one page of `Run`s, newest first, narrowed by a `RunFilter` (`commit`: a full commit id,
`status`, `workflow`: a file name such as `ci.yml`); `api.all_runs(&repo, &filter)` reads every page and fails beyond 1000 runs
instead of returning a cut list. Every listing asks for an explicit `page` and `limit`: Forgejo answers its whole table of runs to a
request without `page`. `api.run(&repo, id)`, `api.run_jobs(&repo, run)` and `api.job_log(&repo, job)` answer `None` when the
forge answers 404 (a run that is gone, a job that never reported a line); 401 and 403 are errors. `RunStatus` keeps a word it does
not know as `Other` and `is_finished` says whether nothing more will happen. `api.dispatch_workflow(&repo, &NewDispatch)` starts a
workflow on a ref (a push made with a workflow's own token starts none); `api.cancel_run(&repo, id)` cancels a run that still goes
and answers `false` when there is no such run. `FakeForgejo` (feature `testing`) answers these routes with the forge's filters and
paging, from runs, jobs and logs a test sets.

## Forge adapters

The workspace also holds the four forge adapters that cfrg drives, each a crate of its own with its own README: `cfgj`
(Forgejo, Codeberg), `cglb` (GitLab), `cghb` (GitHub) and `cbkt` (Bitbucket Cloud). They came here with their history from
their former repositories. They implement the forge contract `cfrgf` (with `cfrgl` underneath); `cfrgf` is taken from this
workspace, and `cfrgl` by git from the main of the cidl repository. `cargo test` at the root tests
`cidf` alone; `cargo test --workspace` tests the adapters too (the CI check `adapters`).

Beside them sit `cfrgf` (the forge contract the adapters implement: forges, names and endpoints, adapter capabilities,
paced transports) and `clmr` (a resolver over declared stores), both moved here from the cfrg repository with their
history. `cfrgf` depends on the `cidf` of this workspace by path, so a program that takes `cfrgf` from here and `cidf`
from this repository's main compiles one `cidf`.

## Workspace crates and tools

| Member | What it is |
|---|---|
| `cidf` | The forge model crate: one trait over Forgejo, Gitea and GitHub (GitLab and Bitbucket next), with pure steps and a blocking client |
| `cfgj` | Forgejo and Codeberg adapter for the forge contract |
| `cglb` | GitLab adapter for the forge contract |
| `cghb` | GitHub adapter for the forge contract |
| `cbkt` | Bitbucket Cloud adapter for the forge contract |
| `cfrgf` | The forge contract the adapters implement: forges, names and endpoints, adapter capabilities, paced transports |
| `clmr` | A resolver over declared stores: pure pinned and moving selection, no topology in code |
| `cgpr` | Keeps identical clone trees on two machines in step without ever committing, merging or pushing |
| `cilog` | The Rust `cilog` binary beside the shell `ci-log` helper: a bounded Forgejo Actions run log reader |
| `mirrorrecv` | The Rust `mirrorrecv` binary beside the shell `mirror-recv` helper: the git-mirror forced command |

## cfrg

`cfrg/` holds the `cfrg` command line, its documents and its release scripts, moved here from the cfrg repository with
their history. It is a workspace of its own with its own lock: it sits on top of crates of other repositories that depend
on this one, and takes the crates of this repository from the tree beside it. Test it with
`cargo test --workspace --manifest-path cfrg/Cargo.toml` (CI check `cfrg`); its release is tagged `cfrg-v<version>`.

`cgpr`, `cilog` and `mirrorrecv` are released as static x86_64 Linux binaries (declared in `.ci/release.toml`); the release
builds made by `.ci/release-build.sh` are checked by the `release-build` CI check, which is never cached.

## Landing queue

`.forgejo/workflows/queue.yml` runs a landing queue (`cidq run`) on a push to `queue/<lane>/<topic>`: it merges what waits
onto main as one batch and checks that batch with `ci.yml` on the forge. When green, the batch is handed to the lander in
that file.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception (see `LICENSE` and `LICENSES/`).
