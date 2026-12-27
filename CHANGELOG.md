# Changelog

## 0.1.0 (unreleased)

- cglb: a GitLab path that redirects to a project waiting for deletion (`<path>-deletion_scheduled-<id>`) counts as no copy there:
  settings reads it as absent and the copy is created at the declared path (`cglb::native::PATH_HELD` when GitLab keeps the path).
  Any other redirect stays an error; nothing writes to where a redirect points. The transport tells a redirect's `location` and a
  400 "already been taken" as words of its own.
- cfrgf: a write answered with HTTP 429 is sent again after the wait the answer names, at most twice and for waits of at most 120 s, as
  reads already were; before, one "slow down" on a deletion ended the whole step. Without `Retry-After`, `RateLimit-Reset` is read.
- `Job` gains `handle: String`, the name a runner asks this attempt of the job by (Forgejo's `handle`), empty when the forge does
  not say. **A consumer that writes a `Job` struct literal adds `handle`.**
- `Job` gains `runs_on: Vec<String>`, the runner labels the job asks for (Forgejo and Gitea `runs_on`, GitHub `labels`,
  GitLab `tag_list`), empty when the forge does not say. **A consumer that writes a `Job` struct literal adds `runs_on`.**
- `CommitStatus` gains `id: Option<i64>`, the forge's own number for a status: of the updates of one context the higher is the later.
  Forgejo, Gitea, GitHub and GitLab send one; Bitbucket has none (`None`). **A consumer that writes a `CommitStatus` struct
  literal adds `id`.**
- GitLab and Bitbucket Cloud read commit statuses (`statuses`, `statuses_listing`), newest first, at most 1000, then
  `truncated`. GitLab lists every update (`all=true`); a job not yet ended is `Pending`, a canceled one `Error`, and a failure
  GitLab is told to allow is still `Failure`. Bitbucket keeps one status per `key` (the context) and gives it no id.
- More reads that answered `Error::NotSupported`: GitLab `branch_head`, `pull`, `pulls`, `issue`, `issue_comments`,
  `is_ancestor`, `wiki_exists`, `tag_verification`, `commit_verification`, `run_jobs`, `job_log`; Bitbucket Cloud
  `branch_head`, `pull`, `pulls`, `is_ancestor`. The README says what differs and what stays unread and why.
- Forgejo and Gitea `history` with `Some(n)` asks the forge for the page size `min(n, 50)` (it always asked 50): `Some(1)` is one request with
  `limit=1`, and no page is read beyond what `n` needs (`Some(120)` is pages of 50, 50 and 20 of the third). `None` is unchanged (50 a page, every page to the end).
  The GitHub, GitLab and Bitbucket drivers still ask a full page (100) for a limited history and cut it.
- Documented (README and `http::Retry`): one layer retries per failure kind. `Retry` owns the transport failures (five attempts) and
  never repeats an answer; a caller with its own retry loop builds its client without `Retry` or with `Retry::attempts(1)`, else its
  loop multiplies with the five. Test: `attempts(1)` makes one attempt on a broken GET (the default's five was already tested).
- A commit id that is not the full 40 hex characters (64 in a SHA-256 repository) stays refused before any request, on every
  driver, as `Error::Address`; the text now says what to do: `a commit id must be the full 40 hex characters (got N characters:
  "<the value, at most 12 characters>")`. A short id is ambiguous and the statuses are keyed by the full id; resolve it first.
- `StatusState` gains a variant, `Skipped` (`"skipped"`): Forgejo v17 and its development branch send it in a commit's statuses, v15 does not,
  and an unknown word used to fail the whole listing. **A consumer with an exhaustive `match` on `StatusState` stops compiling**
  until it names `Skipped` (or has a catch-all); a skipped status is not a success. An unknown word is still `Error::Answer`, now
  `unknown status state "<word>" on context <context>` (the context is left out when the forge sent none); the listing is not
  returned in part. GitHub, GitLab and Bitbucket send no state this changes.
- `Settings::hermetic()`: the strictest client settings (no ambient proxy, no redirects, https only, system roots), written as a full struct literal so a field added to `Settings` later takes its hermetic value, never a permissive default; write `Settings { what you need, ..Settings::hermetic() }`.
- `commit_files` with an `expected_head` on an absent branch and no base is `Error::Conflict` ("expected head X, found no branch"), not `Error::Invalid`, on all four drivers; without an `expected_head` the answer stays `Invalid`.
- `NewCommit::expected_head`: the commit lands only on the branch head the caller checked, else `Error::Conflict` with
  nothing written, on all four drivers. GitHub (parent plus a ref update without force) and Bitbucket (`parents`) hold it
  atomically; GitLab and Forgejo have no head precondition in their APIs, so the driver compares again right before the
  POST. The README's "Committing several files" names the window per forge. `NewCommit` gains a public field: struct
  literals outside the crate add `expected_head: None`.

- Repository objects for Forgejo and Gitea: the reads `Manage::hooks` (`RepositoryHook`: id, type, active, events,
  branch filter, config url and content type), `Manage::deploy_keys` (`DeployKey`) and
  `Manage::branch_protection_objects` (the rules as raw JSON objects, next to the typed `branch_protections`, which
  is unchanged), and the writes `Edit::create_hook`/`edit_hook`/`delete_hook` (`NewHook`/`HookEdit`/`HookConfig`;
  an edit carries no type), `create_deploy_key`/`delete_deploy_key` (`NewDeployKey`) and
  `create_branch_protection`/`edit_branch_protection`/`delete_branch_protection` (`NewBranchProtection`/
  `BranchProtectionEdit`; the rule name is one percent-encoded path segment and an edit sends exactly the fields it
  is given). `FakeForgejo` holds hooks, keys and protections as stored state with ids (`hook`, `deploy_key`,
  `stored_hooks`, `stored_deploy_keys`), keeps what an edit does not name, ignores the whitelist fields of a branch
  protection edit that does not carry `enable_push`, and answers 423 on an archived repository.

- System hooks and OAuth2 applications for Forgejo and Gitea: `Manage::system_hooks` and `Manage::oauth2_applications`
  (paged; `SystemHook` with its `SystemHookConfig`, `OAuth2Application`), and the writes `Edit::create_system_hook`
  (`NewSystemHook`, whose config carries `is_system_webhook` = `"true"`), `edit_system_hook` (`SystemHookEdit`, no `type`),
  `create_oauth2_application` (`NewOAuth2Application`; the answer gives the client id and the client secret is never kept)
  and `edit_oauth2_application` (`OAuth2ApplicationEdit`). `FakeForgejo` answers them as stored state (`system_hook`,
  `oauth2_application`, `stored_system_hooks`, `stored_oauth2_applications`, `dropping_events`; a hook made without
  `is_system_webhook` is a default webhook the listing never shows).
- Organization teams and organization Actions secrets for Forgejo and Gitea: the reads `Manage::teams`,
  `Manage::team` (by id), `Manage::team_repositories`, `Manage::team_members` and `Manage::organization_secrets`
  (`Team`: id, name, description, permission, `includes_all_repositories`, `units_map`; the secret listing names only),
  and the writes `Edit::create_team` / `Edit::edit_team` (`TeamEdit`, the body both send), `Edit::add_team_repository`,
  `Edit::remove_team_repository`, `Edit::add_team_member`, `Edit::remove_team_member` and
  `Edit::put_organization_secret` (the value is never read back or printed). `FakeForgejo` answers them
  (`team`, `team_json`, `stored_team`, `org_secret`, `stored_org_secret`); its `Debug` of a logged request never
  prints a secret value.
- `RepositoryEdit` takes `archived` (a boolean, `set("archived", …)`; a value of the wrong type is `Error::Invalid`), and
  the fake answers 423 like the forge: a write below `/repos/{owner}/{name}/topics`, `/hooks`, `/keys` or
  `/branch_protections` of a repository whose stored JSON has `"archived": true` fails with `{"message": "repository is archived"}`,
  while reads and `PATCH /repos/{owner}/{name}` (which lifts or sets the archive) are unchanged.
- Branch protections and file text for Forgejo and Gitea: `Manage::branch_protections` (`BranchProtection`: the rule's name, push
  setting, whitelist and protected-file flags and its required status checks), `Manage::file_text` (a file's text, base64 decoded,
  `None` for a directory or a missing path), and the write `Edit::edit_status_checks` (`StatusChecksEdit`): the one correction of an
  existing rule's required status checks, which sends the live push setting back unchanged and writes nothing else (no rule is
  created or removed). `FakeForgejo` answers them (`file_text`, `protection`, `stored_protections`).
- The forge adapters `cfgj`, `cglb`, `cghb` and `cbkt` are workspace members of this repository, with their history; their
  sources first came unchanged; they now import cfrg's letter crates instead of its `cfrg` facade, follow cfrg's main, and
  the CI check `adapters` tests them.
- `Api::statuses_listing` (and `Face::statuses_listing`) with `StatusList`: a commit's statuses with `truncated` (reading stopped at
  the page limit while a next page existed) and the forge's own `total` (`X-Total-Count`, where sent); `is_complete()`. A program that
  decides on what is missing from the list (a conflicting status) refuses a list that is not complete. `statuses` is unchanged.
- `Api::publish_prerelease` and `Draft::publish_prerelease`: publish a draft release flagged a prerelease; `ReleaseInfo.prerelease` reads the flag.
- `Api::tag_verification`, `commit_verification` (`Verification`) and `commit_runs` (`WorkflowRun`) (Forgejo, Gitea). `commit_runs` reads every page of the commit's runs (through `all_runs`, so also past 50 runs), keeps only a run that names the asked commit, and fails the call on a run without a `commit_sha`; `tag_verification` never verifies a tag of a tag.
- Listings that end on a page past the end (`release_by_tag`, `issue_comments`) also end on a short page without a next link or on a
  repeat of the previous page's last id (our forge answers a page past the end with the last page again).
- Forge Actions for Forgejo and Gitea (`actions` module): `Api::runs` (one page) and `all_runs` (every page; it ends on a short page or on a page it has read already, an error beyond 1000)
  filtered by `RunFilter` (commit, status, workflow; always with an explicit `page` and `limit`), `run`, `run_jobs`, `job_log`
  (`None` on 404), `dispatch_workflow` (`NewDispatch`) and `cancel_run`; the types `Run`, `Job`, `RunStatus`. `FakeForgejo` answers
  the routes (`run`, `job`, `job_log`).
- Administering writes for Forgejo and Gitea, apart from the reads: `Edit` (steps) and `Editor` (`editor(forge, http,
  token)`): `create_repository` (`NewRepository`, the one body with `private`), `edit_repository` (`RepositoryEdit`, no
  visibility field; `set` refuses any name that is not a setting with `Error::Invalid`), `set_topics`,
  `edit_organization` (`OrganizationEdit`). `Manage::organization` reads one organization; `Organization` carries
  `full_name`, `website` and `location`. `FakeForgejo` answers these writes and can `ignoring(prefix)` a write (a forge
  that does not converge).
- `Api::write_file` with `NewFile` and `FileWrite` (Forgejo, Gitea): write one file into a branch with at most one commit, replace by the
  blob read, leave identical bytes alone; `url::base64_decode`.
- `Api::issue`, `issue_comments` and `create_comment` with `Issue`, `IssueState` and `IssueComment` (Forgejo, Gitea). The comment
  listing reads every page and fails beyond 1000 comments instead of returning a cut list.
- Administering reads for Forgejo and Gitea: the `Manage` face and its blocking host `Admin` (`administer`):
  `organizations`, `search_repositories`, `repository_view`, `probe_repository` (`Probe::Found`, `Moved(location)`,
  `Absent`), `contents` (`Contents`, `Entry`, `EntryKind`) and `commit_exists`; `RepositoryView` and `Organization`.
  `http::Paced` (a pause between exchanges), `impl Http for Arc<T>`, and the `testing` feature with
  `testing::FakeForgejo` (an in-memory Forgejo that records every request). `http::ReadOnly` sends only GET and HEAD
  and refuses the rest with `Error::ReadOnly`. `RepositoryView.private` is required: a listing entry without it is
  an unreadable answer, never a public repository.
- The release interface of the Forgejo and Gitea driver (`release_by_tag`, `create_draft`, `publish_release`,
  `delete_release`, `upload_release_file`, `delete_release_file`, `download_release_file`, `branch_head`; `ReleaseInfo`,
  `ReleaseFile`, `NewRelease`), `draft::Draft` (size-checked uploads with repair of a broken one, put, fetch, publish,
  discard; a public release is final) and the release helpers of `draft` (`snapshot`, `sums_text`, `context_status`,
  `tag_commit`), `http::Retry` (a transport that repeats what broke on the way), and `Error::Refused`.

- `Face`, `face` and `Step`: every operation is a pure request/answer step, driven by any `http::Http` through
  `drive` (`cidf::drive`); `connect` now returns `Blocking`, a face plus an `Http`. The blocking `ureq` client
  (`http::Client`, `Settings`, `Roots`, `Redirects`) is behind the default `blocking` feature; without it the face,
  steps, model and sign-in build for `wasm32-unknown-unknown`.
- The forge model for a person's program: `detect`, `Forge` with web links, `parse_remote`, the `Api` trait with the
  Forgejo/Gitea driver (every operation) and the GitHub driver (the read side), `SignIn` (PKCE, loopback) with `renew`,
  `CredentialStore` (keychain, secret service, private file) and `Session` (quiet renewal).
- `Api::merge_pull` (`MergeStyle`: merge, rebase, squash) and `Api::close_pull` (Forgejo, Gitea); `PullState::Merged`
  answers "is it merged".
- `Api::tag`, `create_tag`, `delete_tag` (Forgejo, Gitea) and `RepoLock`: one holder at a time writes to a repository,
  held as an annotated tag, released on drop, taken over when stale; `Error::Locked` names the holder.
- `http::Roots` in `Settings::roots`: `System` (the default) or `Only(certificates)`, with `Roots::only_pem` for a private
  CA. `System` is the platform verifier: on Linux the system store, or the files named by `SSL_CERT_FILE` / `SSL_CERT_DIR`,
  as `curl` reads them. (Before, the client trusted ureq's bundled Mozilla roots, not the system's as documented.)
- `Error::Transport { kind, detail }`: the failure of an exchange is typed. `TransportKind` (`Timeout`, `Connect`, `Reset`,
  `Certificate`, `Limit`, `Other`) is read from ureq's error variant and the `io::ErrorKind` inside it (a TLS failure
  arrives as an I/O error that carries the rustls error), never from its text; `detail` and the Display text are the
  client's words as before. A failed name lookup has no kind of its own in the standard resolver: it is `Reset`.
- `http::Settings` for `Client`: connect timeout, https only, the environment's proxy on or off, and `Redirects`
  (none: the 3xx comes back with its `Location`; or follow up to n). `Method::Head`.
- Redirects are followed by cidf itself: every credential header (`SECRET_HEADERS`: `Authorization`,
  `PRIVATE-TOKEN`, `Cookie`) stays with the origin it was written for. Debug output hides all three.
