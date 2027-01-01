# Changelog

All notable changes are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project follows
[Semantic Versioning](https://semver.org/); while it is below 1.0 a minor version may change behaviour.

## [Unreleased]

## [0.5.17]

### Changed

- `cfrg forwards render`: a certificate of corbet.ch is called after its service alone (`fwd-git`, its Secret `fwd-git-tls`, mounted at
  `/tls-fwd/git`), no longer `fwd-git-corbet-ch`. Other domains keep theirs behind it (`fwd-git-corbet-internal`). Mount the new names beside the old
  before the first render with this version: the map of the server follows at once.

## [0.5.16]

### Changed

- The Forgejo runner (macOS, FreeBSD) and git-lfs (macOS) for build clones are also released on lines of their own,
  `forgejo-runner-v<upstream>` and `git-lfs-v<upstream>`; cfrg releases carry them until their users have moved.
- `cfrg profile render`: one request per GitLab group lists its projects with their releases (GraphQL), where it took
  one more per released repository.
- `cfrg profile render`: a wait for a forge longer than a few seconds is said on standard error: which host, which
  answer, until when.

## [0.5.15]

### Changed
- `cfrg daily` asks a repository for its `.gitattributes` once until it changes (kept in the stamps directory, which the
  `wiki` step now gets too).

### Fixed
- An upload is given 300 s for the answer by every client, not 60.
- A write answered with HTTP 429 waits as the answer says and is sent again; one such answer ended the `native` step.
- A GitLab path that redirects to a project waiting for deletion counts as no copy, and the copy is created there.

## [0.5.14]

### Added
- `cfrg licence check`: what every repository's files say about its licence, beside the declared value; reads only.

### Changed
- `cfrg profile render --publish` writes a shared file only where the repository has none (an organisation's own stays,
  and a difference is reported), and writes nothing into a private `.github` unless `--only` names the organisation.
- `cfrg profile render`: an organisation with no repository to list has no page and its fields are not written; an
  organisation that cannot be read is left as it is and named instead of ending the run, which fails only when none could
  be read; reads are repeated with growing pauses, obeying `Retry-After` and GitHub's rate limit reset, and GitLab is
  read in bursts of 20.

## [0.5.13]

### Changed
- `cfrg native --operation settings`: a public copy of a private repository is made private at once, also when the copy
  is archived. A declared hold on a copy wins over this: the copy is left as it is and reported as exposed.
- Git over SSH (copies and wikis, and the reference checks) sends keepalives; a copy or wiki transfer is ended when it
  stands still, not when it takes long. A command is standing still only when no thread of it works or waits for a
  processor.
- `cfrg-serve`: a read that a provider answers with a gateway error (502, 503, 504) is asked again before a release copy
  counts as failed; the downsync handoff no longer hangs on a dead connection.
- The CI commands built into `cfrg` follow ccid 0.1.8, the landing queue of cidq 0.2.5 and the release and package code of
  the current cidr.

- `cfrg gate flush --create --execute` writes the description, homepage and topics of a copy where they differ from the configuration.
  `homepage` and `topics` are new optional keys of a listed repository. These writes have a file of their own
  (`settings.jsonl`), so an older version still reads `ledger.jsonl`.
- `cfrg gate`: a repository declared `"held": true` is written nowhere and takes no creation slot; a description, homepage or topics write GitHub refuses (400, 422)
  waits until the configured words change; a rename whose new name already exists is asked once and then counts as done.

A configuration that uses `homepage`, `topics` or `held` is not read by 0.5.12 and older.

## [0.5.12]

### Added

- `cfrg profile render`: one profile page per organisation from the declaration, for the forge (`.profile`), GitHub
  (`.github`) and GitLab (`gitlab-profile`); `--publish` writes what it rendered to the forge.

### Changed
- `cfrg gate`: nothing is created on GitHub under a name that a rename row is still to give; a rename that fails no longer
  holds back the rows behind it.
- `cfrg gate flush --create --execute` lists the organisations: a listed repository without a copy is queued without a push
  (as many as the day's creation budgets allow), and a private copy is made public when the forge says its source is public
  and has every ref the copy holds. A creation that fails is recorded with its reason, the flush goes on and takes that
  repository last from then on.
- `cfrg gate status` says under `copies` which listed repositories have a copy, only one under an old name, none, or failed.
- `cfrg gate`: a copy is created only for a repository the forge has under exactly that name, and a copy that is gone is not
  created again by itself; a flush says when the work left only waits.
- `cfrg-serve`: the gate runs again when it leaves work that only a wait holds; a failed run of a Renovate pull request
  starts a pass.
- Native copies: `gitlab-profile` is copied to GitLab only.
- `cfrg gate flush --create` without `--execute` previews every creation, rename and publication a fill would make and writes
  nothing.
- Native copies: a started Bitbucket move survives a restart. Settings: a repository declared never copied to GitHub counts
  as held, not absent.

## [0.5.11]

### Removed
- The Nix flake offers no `cfrg` package and no NixOS module any more: take a release file, or build with cargo.

### Changed
- A repository whose owner is not public, or that is `internal`, counts as private everywhere: in the native copies, their
  derived placement and the forge listing. A public copy of one is made private.
- `cfrg gate`: a private source never reaches a copy that is not private; before a creation and before a push the forge is
  asked without a credential. Needs the `forge` block (`url`, `ca_file`) in the gate configuration: without it an executing
  gate stops at its start, and an older cfrg refuses the file that has it.
- A placement that declares the wrong visibility is named as such.

### Fixed
- `forwards render`: a moved tool whose former repository is deleted stays a name, in the organisation of its new home. Before,
  the first snapshot without the repository refused the whole set.
  A tool that changed organisation keeps its flat name and takes the family names of the new one: `cdgr`, `cbkt`, `cfgj`,
  `cghb` and `cglb` go from `.cos` and `.libre` to `.cid` and `.forge`, `cdpl` from `.ccch`, `.chq` and `.infra` to `.cid` and
  `.forge`, `cnwk` from `.cos` and `.libre` to `.ccch`, `.chq` and `.infra`.
- The release is compiled at one fixed path, so the same commit gives the same bytes from any checkout.
- `daily` reads a step report by bytes, and refuses a step name that does not exist.

## [0.5.10]

### Added
- A replica that cannot be read says git's exit code and error line in `detail`.
- The summary of the native and the settings pass counts why each repository was compared or not (`stamps`).

### Changed
- Each service has its own request clock; GitHub waits for every earlier request as before. The native pass asks our
  own forge at the pace the copy pass already used (a read a second).

### Fixed
- GitLab's protected branches and deploy keys are no longer asked for a second, empty page.
- The git copy asks for one page of a repository's mirrors, admits a new mirror key before the next repository, and
  goes on past a repository with two mirrors (it reports it). A mirror with an error makes the pass incomplete.
- A wiki server that stops answering no longer holds the settings pass: the read ends after 30 s without data.
- The lag book is written whole, and a failed write is counted.
- A run of one repository (`daily --repository owner/repo`) no longer creates its copy mirror: the copy hook does, and two
  writers at once made two mirrors. Needs the copy hook that also takes a renamed or transferred repository.
- An empty forge snapshot stops the access plan (cidu 89fd413).

## [0.5.9]

### Fixed
- A settings run for one repository (`daily --only native,settings --repository owner/repo`, as a placement runs it) derives and
  judges that repository alone. It no longer sweeps the whole forge three times, and no longer fails on old pending entries of
  other repositories.
- The released program no longer names paths of the machine that built it, so builds on different machines can be equal.

## [0.5.8]

### Changed
- The Forgejo runner carried for macOS and FreeBSD is v13.3.0 (was v13.1.0): the version the dispatcher registers with.
- cfrg's probe client takes `..Settings::hermetic()` (cidf abc6608) instead of `..Settings::default()`: a field cidf
  adds later takes its strictest value there, never a permissive default.

## [0.5.7]

### Changed
- cfrg takes cidf main and the letter crates that build against it (cidc, cidg): the HTTP client gains cidf's stall bound
  (`Settings::stall`, the longest no byte moves; unset, as before, in cfrg's own probes) and its separate name lookup and
  connect bounds (`Settings::connect_bound`); cidf's Error::Unauthorized carries the forge's own words. cfrg's probe client names every field that
  matters and takes cidf's default for any later one.

### Added
- `forwards render`: a moved chain is followed to its end. When a tool's new home is itself a moved tool, every forward
  leads to the end of the chain (the folders joined by `/`, e.g. `K/q/p`), and only the end is checked against the forge,
  archived and self gates — an archived intermediate is accepted. A loop refuses the set with one line naming the chain.
  `names.json` `moved` lists each row as written (its own home and date). `forge.tsv`'s `archived` column is read exactly (`yes` or
  `no`, lowercase; a `forge.tsv` without the column stays valid): any other value refuses the set, one line per row.

## [0.5.6]

The first release after the crate split: cfrg's own crate is cfrg-cli; the library crates live in their letter
repositories (cidl, cidf, cidv, cidg, cidh, cidr, cidu, cidp, cidi, cidq, cida, cidc) and are taken from there.
`cfrg-serve` lives in cidh and is released there, no longer by this repository.

### Fixed
- `forwards render`: the flat and readable wiki, releases, packages and knowledge names of a moved tool now lead to the new
  repository. Their map values are overwritten with `{org}/{repository}` (computed after the per-name `git` rules), so the
  flat rules of those services carry them to the new home; the dead per-name rules are gone.
### Added
- `forwards render`: the optional `moved.tsv` of the names directory (`former`, `org`, `repository`, `path`, `date`; an absent
  file is an empty one). A tool that moved into a letter repository as a folder keeps every generated name — repository level
  and letter word in all family forms, and the flat and readable wiki, releases, packages and knowledge names — but leads to
  the new home: `git` to `/{org}/{repository}/src/branch/main/{path}` (letter repositories' default branch is `main`), the
  other services to the same page of the new repository. The family level is unchanged. The `date` column is required,
  validated as `YYYY-MM-DD` and carried in `names.json` `moved`. A row whose home is no `forge.tsv` repository, is archived
  there or is the moved tool itself, whose `former` is no known name, names more than one tool, repeats a `former`, gives
  one target two different homes, or whose `path` is empty or not plain folder names refuses the set; `names.json` lists the moved names under `moved`
  only when there are rows.

## [0.5.5]

### Fixed
- The wiki sync finds the id of its GitLab deploy key without an administrator. GitLab refuses to create a key that already sits on another
  project (HTTP 400), so a copy that lacks the key must enable it by id; the id came from the instance's key list (administrators only,
  HTTP 403 for cfrg's account) or from a project that was pushed earlier in the same run, and a copy whose wiki is in sync never asks for
  the key, so three copies failed the daily `wiki` step every day. The id is now also read from the key lists of the GitLab copies the run has
  already seen (the first holder ends the search, each project is read once per run, at most 100 reads a call). When no id is found the
  error names `--wiki-key-id`.
- `cfrg native` unarchives a GitLab copy that is archived while its Forgejo primary is not, before it writes to it. GitLab answers
  HTTP 403 to every write on an archived project (the rename, the pipelines switch, the branch protection, the deploy key), so such a
  copy failed the daily `native` step every day. A copy whose primary is archived too is left as it is; the settings step archives a
  copy again only when its primary is archived.

## [0.5.4]

### Added
- `cfrg-serve`: a green run of a pull request whose head branch is `renovate/*` of the repository itself plans the repository's
  `rebasered` job, like a green run of its default branch, so a green proposal is merged at once. A fork's branch, a human's pull
  request and a `hold/` branch do not.

### Fixed
- Release upload: a `<asset>.tested` or `<asset>.checked` attestation file (the `sha256sum` lines a build leg attaches next to its
  binary) counts as a checksum file. It was refused as an asset without an entry in the main checksum file, which left the release
  open and ended the daily `releases` step non-zero every day. An attestation that contradicts another checksum file still stops
  the release.
- `cfrg native` no longer skips a declared destination without a word. A present destination native does not mirror gets an
  `unmirrored` row with the reason; it is a finding (the row carries `failing`, the summary counts it and the run ends non-zero) when
  it is a Bitbucket or GitLab destination of an LFS repository that is not an SSH pointers-only mirror and has no hold. A profile or
  hidden-name repository, a hold, and a GitHub destination (the gate's copy) stay non-failing rows.
- The Bitbucket LFS rule of the derive policy (`bitbucket_lfs_ssh`, `bitbucket_lfs_hold`) also applies to declared rows, but fills
  only what a row leaves unset: a declared `use_ssh` or `hold` is never overridden.
- `settings`: a `not-owned` copy native should own waits for native's next pass (the lag book) and is a finding after the lag limit
  (24 hours); a profile, GitHub or held copy never fails.

## [0.5.3]

### Changed
- `collect` and `status` send through `cidf::http` (in process) instead of a `curl` child: the same limits (https only, no redirect, no
  proxy from the environment, 10 s to connect, 30 s for the exchange, 16 MiB resp. 4 MiB of answer), the token only in the request's header.
  Their requests now carry the User-Agent `cfrg/<version>` instead of curl's.
- The GitHub calls of the gate (`gate`, `delete`, the rename and its notice) and the bridge API's `HttpTransport` send through
  `cidf::http` too, with the same limits; the rename notice keeps the environment's proxy as before. No `curl` child remains on
  these paths, and the token no longer passes through a child's environment. Their User-Agent is `cfrg/<version>`.
- The paced native transport (`native::http`: the provider API calls of the native
  commands) sends through `cidf::http` too, with the same limits, pacing, windows and retry rules. A read that gets no answer is
  retried when the transport error is a timeout, an unresolved name, a refused or reset connection or a stalled body (it was: nine curl
  exit codes); an untrusted certificate and an answer over 4 MiB still end it. The error text is `Native transport failed: <cause>`
  (it was `curl failed: exit status: N`).
- The tag hint to the bridge (`sync_hint`) and the three probes of `cfrg resolve` (the primary lookup by HEAD, the canonical
  pointer's liveness, the Forgejo store probe) send through `cidf::http` too, with the same limits: the hint keeps the environment's
  proxy and trusts only `ca_file` when it is set; the probes use no proxy, follow no redirect (the liveness probe follows at most two,
  to https only) and send no credential but the store's own token. The hint's answer is read up to 1 MiB, the lookup's up to 64 KiB.
  A hint that fails reports cidf's text ("the forge could not be reached: ...") instead of curl's exit status.
- The native transport decides a retry by the kind of cidf's transport error (`cidf::TransportKind`: a timeout, a connection not
  made, a connection that broke), not by the start of its text; the table of text prefixes is gone. The reasons recorded in the
  `native-retry` event are now `transport-timeout`, `transport-connect`, `transport-reset` (they were `transport-io`,
  `-timeout`, `-host-not-found`, `-connection-failed`, `-body-stalled`). A failure of TLS itself (a peer that does not speak TLS,
  a rejected handshake) is final; it was retried when it arrived as an I/O error. The error text is unchanged.
- Certificates: every path on `cidf::http` trusts the system's certificates, and `SSL_CERT_FILE` / `SSL_CERT_DIR` as the
  `curl` child did (cidf 28da09f).
- Percent-encoding, and the names and parsing of `Forge`, come from cidf (`cidf::url::encode`, `cidf::Kind`); `gitea` stays refused.

### Added
- `gate`: per-repository `keep` ref patterns (glob): kept refs are left out of updates, prune and conflicts, recorded in the plan's
  kept list, and never cause a hold. Top-level `diverged` (`"hold"` default or `"force-ours"`) and `own_identities` (glob patterns
  matched against `Name <email>`): with `force-ours`, a non-fast-forward branch or moved tag is written with
  `--force-with-lease=<ref>:<destination object>` and `+` only when every destination-only commit has an own author and committer;
  otherwise it is held and its divergence record lists the ref and the foreign identities (`foreign`). The flush fetches missing
  destination objects into `refs/cfrg-gate/destination/` of the source mirror for the walk; an unreadable object counts as foreign.
- `gate`: the prune guard holds a repository as `foreign-copy-only` ("a copy-only ref holds commits by someone else") instead of
  deleting a copy-only branch or tag that holds commits by someone else; an ours-only copy-only ref is pruned as before.
- `cfrg-serve`: `/hooks/ciswitch` (Forgejo `push`): a push to the repository's default branch that adds, changes or removes `.ci/ccid.toml` queues
  `hook_commands.ciswitch` with `OWNER/REPO` (key `OWNER/REPO`, the lane of the cluster commands). A push with more commits than the payload lists
  is queued as well. The deployment uses it to reconcile one repository's Actions setting at the push instead of at the next full run.
- `forwards render`: the services `releases` and `packages` (switched per domain like the others). Both take the wiki's names
  (flat and readable): `releases` leads to the repository's releases page, `packages` to its packages, and a family key or word
  below `packages` to the organisation's packages page (`/<org>/-/packages`). Neither answers at the bare service name. A
  switched-off service renders nothing, so the files stay byte-identical until one is switched on.
- `forwards render`: `issuers.<domain>` names the cert-manager ClusterIssuer of a domain's certificates; a domain with an
  issuer gets one Certificate per enabled service, as the public domain always did. Without it nothing changes: `corbet.ch` uses
  `letsencrypt-dns01`, `corbet.internal` gets none.
- `forwards render`: the wiki forward (`services.wiki.<domain>`), flat and readable: `<repository>.wiki.<domain>` and
  `<letter word>.<family word>.wiki.<domain>` lead to the repository's wiki. No family level and no answer for `wiki.<domain>`
  itself; a repository name held by two organisations gets no name and is listed. Certificates: `*.wiki` and one wildcard per
  family word.
- `forwards render`: the knowledge forward (`services.knowledge.<domain>`), the repository level only: the wiki's names, flat and
  readable, lead to the page `services.knowledge.target` chooses, `repository` (the repository itself) or `yard` (the yard of the
  repository's family: the family's piece with the word `yard`; a repository without one family, or a family without a yard, gets
  no name). A name equal to a family's key or word is never a knowledge name, and `knowledge.<domain>` itself is not served: those
  levels are views of their own. Switched on without a target the set is refused; switched off, a target changes nothing.
  `names.json` lists `knowledge_names` and `knowledge_target`.
- `forwards render`: `skip_organisations` leaves organisations out of every service; `names.json` counts what was skipped.

### Fixed
- `forwards render`: a certificate from an issuer of the configuration (a private CA) carries its first name as common name;
  OpenBao's signing roles refuse a request without one. The default public issuer's certificates are unchanged.
- `native`, GitHub destinations: the receiver lock of a public repository no longer asks GitHub `GET /user` nor whether the
  API credential itself may bypass the lock (cghb b0cf9cf). Under the GitHub App credential both questions were about the App,
  not about the mirror principal: `/user` names no owner, so no installation token could be minted for it, and every public
  repository with a native GitHub copy ended in "a GitHub App token needs a repository of the owner first" (corbet-libre cfgj,
  cglb, cbkt, cghb, since 2026-11-30). The lock now rests on what the push needs: its one bypass actor is OrganizationAdmin and
  the mirror principal is an active admin of the owner.

## [0.5.2]

### Added
- `cfrg-serve`: a configuration key `replicate_list`, the path of a JSON file with an array of `OWNER/REPO`. `/hooks/replicate`
  drops a push to any repository that is not on the list, as `/hooks/rebasered` drops a green run it filters: the answer is
  `200 ignored`, nothing is queued, and the line in the log is `filtered` with the repository and the running total since the
  start. The replication covers only a few repositories, so every push to the others started a run that ended with nothing to do.
  The file is read at each event (a mounted ConfigMap that changes is followed without a restart) and names are compared without
  case. Without the key, or when the file is missing, unreadable, malformed or lists no repository, nothing is dropped: every
  repository is queued as before, and a configured list that cannot be used is logged as `unfiltered` with the reason, so a broken
  list can never lose a replication silently.

## [0.5.1]

### Fixed
- `cfrg-serve`: `/hooks/rebasered` read the repository of an `action_run_success` from the top level of the payload, where
  Forgejo does not put it (the payload is `action`, `run`, `prior_status`): no green run ever planned a pass. It reads
  `run.repository.full_name` now.

### Changed
- `cfrg-serve`: `/hooks/rebasered` plans a pass for a green run only when the run can have changed what the pass acts on:
  a run of the repository's default branch (`run.prettyref` equals `run.repository.default_branch`) or of a tag (the full
  `ref` of the original event in `run.event_payload` is `refs/tags/...`, or it is a tag creation or a release). A green run of
  a pull request, of a `queue-batch/*` or `hold/*` branch or of any other branch plans nothing and is not queued, so it cannot
  shadow a real event of the same repository; each one is logged as `filtered` with the repository, the ref and the running
  total since the start.
- `cfrg-serve`: `/hooks/replicate` names the repository the push happened in: one queue key per repository and the command is
  called with `OWNER/REPO` appended (it was one key for every push and no argument). Pushes to one repository still coalesce into
  one run, pushes to different repositories are separate keys, and the command called without a repository is the full sweep (a
  scheduled run keeps it as the net). `/hooks/rebasered` already carried the repository; the deployment hands the set of
  repositories recorded since its last take to the job, so a job's length follows the size of the change.

## [0.5.0]

### Added
- `cfrg-serve`: `start_commands` in the configuration queues the named hook commands once at start, with no arguments
  (`["copy"]` = the git copy of every repository): the catch-up for deliveries sent while the service was down, which Forgejo
  never retries. Unconfigured keys are logged and skipped. The `copy` step of `cfrg daily` stays as the daily audit of the copy.
- `cfrg-serve`: two hooks that wake a cluster job instead of a timer. `/hooks/replicate` (every `push`, one coalesced key) runs
  `hook_commands.replicate`; `/hooks/rebasered` (`action_run_success`, or a `push` to the default branch) runs
  `hook_commands.rebasered` with `OWNER/REPO`, one key per repository. Both run on a third worker of their own, so a
  command that talks to the cluster never delays a copy. The intended command only records the event where a separate,
  unexposed worker sees it and starts the Job: the receiver needs no right to start Jobs.
- `cfrg-serve`: `/hooks/store` (`package`, action `created`; one coalesced key) runs `hook_commands.store` on the same
  worker: the copy of the forge's package objects on publication instead of at the next scheduled run.

## [0.4.0]

### Added
- `renames` in the gate configuration: `cfrg gate flush --execute` renames the listed GitHub copies first, at the creation
  pace (one per creation gap), with the reads and stops of `cfrg gate rename`. When every row of a batch is finished, the flush
  writes `rename-batch-done` with the batch name once into the gate's event log and posts it once to the optional
  `notice_url`. A dry flush lists the due rows without asking GitHub.

## [0.3.1]

### Fixed
- A repository renamed on Forgejo since the placement was written is placed under either name: `cfrg native --repository`
  (and `cfrg daily --repository`, the `/hooks/place` route) selects the declared row by the primary's immutable id
  (`source_id`) when the given path is not declared, and the one-repository listing of the derived pass asks for a declared
  repository by its id. Before, the new name was refused as not declared and the old one failed the run with HTTP 301.
- `cfrg daily --repository` limits the parallel settings sweeps to that repository too; each sweep covered every repository
  before. A dry run (`--dry`) already wrote nothing and still does not.

## [0.3.0]

### Changed
- The GitHub write gate stops for nothing but the kill switch, which only a person sets and removes. A pause record per
  organisation (written by the gate on a throttling answer and by the flag probe, removed by a person) is gone: such entries
  hold nothing and an executing flush removes them. A rate-limit answer of GitHub (429, or 403 with `retry-after`, with
  `x-ratelimit-remaining: 0` or with a secondary-limit message; a plain permission 403 is no longer taken for one) is waited out
  exactly as GitHub says (`retry-after`, else `x-ratelimit-reset`, else one minute doubled per earlier answer), and the pace is
  halved for the next hour and grows back as the answers age (`paused_dir/pace.json`, `status` `pace`). What the daily probe
  reads about an organisation (`flagged`) is reported by `status` and holds nothing; unexpected runs or bot pull requests
  after a first push are reported and hold nothing. The settings, wiki and transfer writes of `cfrg native` wait for the same
  record ([gate](docs/gate.md)). `docs/gate.md` states how far below GitHub's documented limits the budgets in use are.

### Added
- The release carries three third-party programs for build clones, cross-built with Go from pinned upstream versions: the Forgejo
  runner for macOS and for FreeBSD (`forgejo-runner-v13.1.0-x86_64-apple-darwin`, `forgejo-runner-v13.1.0-x86_64-unknown-freebsd`)
  and git-lfs for macOS (`git-lfs-v3.8.1-x86_64-apple-darwin`). Upstream publishes the runner for Linux only and Apple's git has no
  `git lfs`. `.ci/release-cross.sh` builds and checks them; the release workflow runs it before anything is published
  ([release](docs/release.md)).
- `cfrg rename`: the deterministic text side of renaming repositories. `map` generates the rename map from a list of repositories;
  `tree` rewrites every reference in checkouts (a dry run unless `--apply`, `--check` for a failing check), with a proven
  `flake.lock` rewrite that touches nothing but `url` strings ([rename](docs/rename.md)).
- `cfrg gate rename`: renames one GitHub copy at the creation pace (shared creation budgets and gap, kill switch, rate-limit wait,
  nothing written unless the reads agree) ([rename](docs/rename.md)).
- Adapter capability `transfer`: a namespace change of a destination is moved by `plan` (`transfer-planned`) and
  `reconcile --apply` (`transferred`) instead of being reported `rename-blocked`. GitLab uses the project transfer, GitHub the
  repository transfer behind the write gate, Bitbucket creates the repository in the target workspace, mirrors it, compares every
  ref and deletes the old copy only on an exact match ([native mirrors](docs/native-mirrors.md)).
- The placement's `org_map`: the namespace a Forgejo organisation has on each provider.

## [0.2.0] - 2026-11-16

The first public release. The workspace carried the number `0.1.0` internally while it was private; no `0.1.0` was ever
published, so the first public version is `0.2.0`, a minor step because it adds the relay, the receiver and take-in and
changes the licence and some defaults.

### Added
- Issue, comment and pull or merge request relay between Forgejo, GitHub and GitLab (`cfrg relay apply`, `cfrg relay sweep`),
  on a PostgreSQL store with per-object leases, a journal written before every provider write, pacing across jobs, a
  kill switch and deletion caps ([relay](docs/relay.md)).
- Outside contributions: a credited sibling request on the other copies and one `contribution` notice on the primary, an
  abuse screen (`screen`: `hold_all` default, or `rate_limit`) and a per-author daily cap.
- `cfrg take-in`: takes exactly the reviewed commit of a contribution into the primary by fast-forward or merge commit,
  never by rebase or squash, and refuses a contribution that moved since the review ([take-in](docs/take-in.md)).
- `cfrg-serve`, the signed receiver: Forgejo, GitHub and GitLab events with one HMAC key per forge and replay protection,
  the relay in-process, release upload to GitHub and GitLab copies against a checksum contract, wiki push, and a hook runner for
  commands you supply ([configuration](docs/configuration.md), [release upload](docs/release-upload.md)).
- `cfrg daily`: one run for a scheduler (drift reconcile, copy settings, wiki push, relay sweep, key
  renewal hook), each step alone.
- Native mirror management beyond push mirrors: copy settings (visibility, description, topics, default branch, links back
  to the primary, CI and Dependabot off), a member plan that never grants write, a default-branch protection check, wiki push, and
  mirror ownership derived from Forgejo's own mirror list instead of recorded state ([native mirrors](docs/native-mirrors.md)).
- A Nix flake: packages `cfrg`, `cfrg-serve` and `cfrg-serve-image` (a container image), and a NixOS module
  ([deployment](docs/deployment.md)).
- Documentation for publication: README, concepts, configuration reference, deployment, security model, a quick start that
  runs end to end ([quick start](docs/quickstart.md)), CONTRIBUTING with the AI-assistance disclosure.

### Changed
- The four drivers `cfgj`, `cghb`, `cglb` and `cbkt` moved out of the workspace into their own public repositories
  and are depended on by pinned git revision.
- Licence changed from FSL-1.1-ALv2 to LGPL-3.0-only WITH LGPL-3.0-linking-exception. Licence texts in `LICENSES/`,
  per-file declarations in `REUSE.toml`, `license` field in every `Cargo.toml`.
- `cfrg native --operation members` requires `--operator LOGIN` (the login that is never touched); it no longer has a default.
- `cfrg take-in` requires `--forge`, `--primary-host` and `--reviewer`, reads its Forgejo token from `CFRG_FORGEJO_TOKEN`
  only, and commits with the git identity you have configured. Nothing is preset.
- `cfrg-serve`: `forge_hosts` defaults to the host of `forge_web` instead of a preset host name.

- Native API: an HTTP 403 that is not a rate limit (no `Retry-After`, `x-ratelimit-remaining` not 0) refuses that one request
  instead of stopping the provider for the run; three such refusals in a row on one scope, without a success in between (a
  flagged or suspended account), still end the run. `settings` reports a refused write as a `drift` row naming the fields and
  wanted values, not as an error. The `derive.exclude` patterns now also hold for the `settings` rows of every provider.

- `cfrg gate`: `budgets.new_repos_per_day_by_org` gives single organisations their own daily creation cap (a ramp for a
  fresh GitHub App installation); an organisation without an entry keeps `new_repos_per_day_org`.

- `cfrg native --operation members --apply`: writes the planned GitHub grants (triage only, paced, `--max-writes` per run, never lowering a role),
  with the token in `CFRG_GITHUB_MEMBERS_TOKEN`.

- `cfrg gate`: every command that decides on the ledger or the queue (flush, create, dispatch, delete, enqueue) now holds an
  exclusive lock on the state directory while it loads and uses them. Before, the receiver's hook and a hand call could decide
  on the same stale snapshot and together exceed a budget (66 pushes against 60 a day, 18 against 12 an hour).

- `cfrg native`: creating a push mirror for an ARCHIVED Forgejo primary (HTTP 423) lifts the archive for that one call and puts
  it back, also when the creation fails.

- `derive.bitbucket_public_namespace`: the Bitbucket project a PUBLIC copy is created in (a project never holds public and
  private repositories); private copies keep the owner's project.

- `derive.bitbucket_private_namespace` and the PUB/PRV layout: a Bitbucket copy's project follows the primary's visibility,
  is created on demand, and a visibility change moves the copy between the projects in the safe order (`docs/native-mirrors.md`).

- `native members --apply`: an invitation the person has not accepted yet is reported as `invitation-pending` and not sent again
  (the repository's invitations are read once per run); before, every run re-sent the pending ones and spent its write budget on them.

- `native` mirrors LFS repositories that the placement's `external_content` declares `pointers-only` for every forge they are copied to,
  when all their destinations are SSH push mirrors (`Placement::mirrorable`); undeclared LFS repositories stay exceptions.

- `native`: the pointers-only/SSH test for LFS repositories is per destination (`Placement::destination_mirrorable`); a pointers-only
  GitLab copy has `lfs_enabled` switched off on create and corrected when it drifted.

### Not provided
- Prebuilt release binaries. Build from the flake or from source ([deployment](docs/deployment.md)).
- Writing member roles to copies: `cfrg native --operation members --apply` is refused; only the plan exists.
- A private channel for vulnerability reports; use the issue tracker ([security](docs/security.md)).

### Earlier, internal
Native push mirrors, the GitHub write gate, `land`, `serve` (the land lane), `release`, `switch`, access sync, `collect`,
`contents`, `observe`, `status` and the experimental GitLab contribution bridge existed before this release; they are
described in the pages of `docs/`.
