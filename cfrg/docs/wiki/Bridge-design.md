# Bridge design

| | |
|---|---|
| Scope | How cfrg keeps a Forgejo-primary project present on GitHub, GitLab and Bitbucket: code, issues, pull requests, releases, wiki and settings, with Forgejo as the router |
| Revision | 467a550 (2026-12-09) |
| Status of this page | Verified against the revision above. Behaviour and configuration in detail are in the `docs/` directory of the repository; this page is the design: why the parts exist and which rules they follow |
| Binding rules | The `R` numbers are the rules of the [Operating model](https://git.corbet.ch/corbet-cid/ccid/wiki/Operating-model). The `RD` numbers (design rules) and `RF` numbers (failure modes) are defined in sections 9 and 10 of this page. Source comments cite all three by number; a number that is not listed here is not used |

## 1. Principle: Forgejo is the platform, cfrg fills only the gaps (R55, R56)

| Need | Done by | cfrg's own part |
|---|---|---|
| Git and tags on every copy (R2, R3) | Forgejo's native push mirrors | configures and reconciles them per repository (`cfrg native`) |
| Signals inside the primary forge | Forgejo webhooks and system hooks | none |
| Signals from GitHub and GitLab | (Forgejo cannot receive them) | `cfrg-serve`: verify the provider signature, answer fast, then run the relay or the release upload in process |
| Who is who on which forge (R43) | an identity table | `cfrg access` plans from it |
| Settings and members on copies (R42, R43) | Forgejo is the source of truth | `cfrg native` carries settings over; the member change is planned, not applied |
| Release files on copies (R45) | Forgejo releases are the source | `cfrg-serve` uploads them to GitHub and GitLab |
| Wiki on copies (R40) | the Forgejo wiki is the source | `cfrg native --operation wiki` pushes it to GitLab and public GitHub copies |
| Dependency and security updates (R48, R49) | Renovate, run as its own job | none beyond the configuration it reads |
| Issue and pull-request relay (R37-R39, R50-R53) | | the relay: the one real gap |
| Mapping of linked objects | | one small PostgreSQL schema (section 5) |

## 2. Components

```
 GitHub ──hook──▶  cfrg-serve   ── verify signature ──▶ relay / release upload / wiki push
 GitLab ──hook──▶  (one small    ── read the object from its forge, write the siblings
 Forgejo ─hook──▶   service)     ── mapping and leases in PostgreSQL
 a scheduler ───▶  cfrg daily    ── reconcile drift, settings, wiki, sweep, release resume, copy, key renewal
 a maintainer ──▶  cfrg take-in  ── bring one reviewed contribution into the primary
```

| Component | Runs | Holds |
|---|---|---|
| `cfrg-serve` | anywhere that can be reached by the providers' webhooks; one process, two listeners (`internal`, `public`) | one HMAC key per forge; the credentials of the relay and of the release upload, read from a credentials directory |
| `cfrg daily` | started by a scheduler you provide (cron, a timer, a Kubernetes CronJob) | the same credentials directory |
| `cfrg native`, `cfrg gate`, `cfrg land` | by hand or from a scheduler | provider tokens named by environment variables of the configuration |
| `cfrg take-in` | on a maintainer's machine | the maintainer's own git credential |

cfrg has no scheduler and no queue of its own: an event is a hint, one attempt is made per event, and the next event or the daily run completes what stopped ([concepts](../../docs/concepts.md)).

## 3. Flows

### 3.1 An issue is opened on any forge (R37, R38, R50)

1. The forge's webhook reaches `cfrg-serve` (GitHub through the App's webhook, GitLab through a project hook, Forgejo through a system hook).
2. `cfrg-serve` verifies the signature over the raw body, then runs the relay in process. It passes on only five fields: forge, repository id, kind, number, action. Nothing else is trusted from the payload (RD1).
3. The relay re-reads the object from its forge, takes the lease of its logical object, and creates or updates each sibling, the Forgejo object first (RD2). The abuse screen (R51) runs before fan-out beyond Forgejo; held items stay on Forgejo only.
4. Every relayed post carries the credit header (R41): author, origin forge, link, and an @mention where the identity is known.

### 3.2 Comments, edits, labels, close and reopen (R50)

The same path. Each sibling keeps its own state and the relay converges the siblings to the latest change (RD3). Deletions cascade only on a confirmed deletion by the author or a maintainer, within the hourly caps (10 fleet-wide and 3 per repository by default); otherwise they are held. Confidential issues and advisories are never relayed (RD12).

### 3.3 A pull or merge request is opened on a copy (R36, R39, R52)

1. Forgejo gets a notice, an issue labelled `contribution`, with the links and the take-in command. No outside commit is stored on Forgejo before take-in.
2. The other copy forge gets a real pull or merge request, credited to the author. On a GitHub copy the head is the branch `cforge/<origin forge>-<number>` inside the copy, which the GitHub write gate never prunes. On a GitLab copy the head lives in a relay fork in the subgroup `<group>/cforge`, because Forgejo's native mirror deletes branches that exist only on a copy. Bitbucket is not relayed (R55).
3. CI never runs on any copy (R6). The relay moves the commits with a bare `git fetch` of the exact reference and a `git push`; nothing is checked out.
4. Take-in: `cfrg take-in <repo>#<notice>` fetches exactly the reviewed commit from the origin, refuses if it moved since the review, fast-forwards or merges (never rebase or squash) and pushes with the maintainer's own credential. Mirroring carries the commits to every copy and the pull requests on the copies close as merged; any request still open is closed with a note.

### 3.4 Releases (R24, R45)

A published, non-draft Forgejo release (system hook) makes `cfrg-serve` upload the files and the notes to the GitHub and GitLab copies, verified against the release's own checksum file. It never creates tags and never pushes git. When a copy does not have the tag yet the result is `pending` (exit 75 on the command line: waiting, not failed). The tag's arrival is the next event; the daily run resumes what a restart cut off (the `release_intents` journal). Bitbucket copies carry git and tags only ([release upload](../../docs/release-upload.md)).

### 3.5 Wiki (R40)

The wiki is written on Forgejo only. A wiki event (or the daily `wiki` step) pushes it to every GitLab copy and every public GitHub copy as `<repo>.wiki.git`, fast-forward only; a diverged copy is held, not overwritten. A private GitHub copy has no wiki and links to the primary's wiki; Bitbucket has none.

### 3.6 Settings and members (R42, R43)

`cfrg native` carries visibility, description with links back to the primary, topics, default branch and archived state to the copies. Memberships are planned (read or triage only, never write) and not applied. A change made through the platform triggers the reconcile by event; drift that it did not cause is caught by the daily run (R49).

### 3.7 Mirror ownership is derived from Forgejo (R56)

`cfrg native` keeps no ownership state. A push mirror is owned by cfrg exactly when its remote address equals a destination that the placement declares for that repository (or it carries a declared `remote_name`). Every other push mirror is foreign and never touched. A lost state directory cannot break this ([native mirrors](../../docs/native-mirrors.md)).

### 3.8 Placement is derived, not hand-written (R63)

The placement may declare a `derive` policy: from a repository's organisation, visibility, kind and content it derives the destinations (which forges, which group or workspace) and the copy settings. Hand-written entries remain for exceptions. A repository whose organisation has no entry in the policy is a hold, not an error (`derive-hold`). A repository that is created, renamed or changes visibility reaches the same code through the hook `/hooks/place`, which runs the matching steps for that repository only (`cfrg daily --only <step> --repository <name>`); anything the hook missed is caught by the daily run. A rename follows the primary (`cfrg/src/native/derive.rs`).

### 3.9 Bitbucket copies of repositories with LFS (R4, R64)

Bitbucket gets a git copy of every repository where the provider allows it. For a repository with LFS content the copy carries pointer files only. With `bitbucket_lfs_ssh` set in the placement the Bitbucket destination of such a repository is an SSH push mirror (history only, pointers-only); without it, `bitbucket_lfs_hold` keeps the destination on hold ([native mirrors](../../docs/native-mirrors.md)). Bitbucket never gets issues, pull requests or a wiki (R55).

## 4. Identity and credit (R41, R43)

| Who | How they appear on other forges |
|---|---|
| Members | An identity table (`cfrg access`) maps a person to their handle on each forge. That account is mentioned and, once the member step is applied, given read or triage on the copies. |
| Outsiders | Named in the credit header with a link to the original, and mentioned where their handle on that forge is known. |
| The relay itself | One identity per forge: a GitHub App on GitHub, a service account on GitLab, a bot user on Forgejo. The relay recognises its own writes by immutable user id, never by login (RD4, RD9). |

Contributed commits are taken in unchanged (no squash, original author), so code credit is real on every forge.

## 5. Mapping store (PostgreSQL schema `forge_bridge`)

| Rule | Why |
|---|---|
| One logical object per group of siblings; its id is derived from the origin, never drawn from a sequence (RD10) | a multi-writer database cannot rely on cross-node sequences |
| A lease per logical object (`relay_leases`): exactly one writer at a time, whether `cfrg-serve` or a job | no conflicting writes of the same row |
| Every write is an idempotent `INSERT ... ON CONFLICT DO UPDATE` of the full desired row | a retried job or a duplicate event changes nothing |
| An intent row (`relay_intents`) is written before every provider write and settled after it | a lost response is recovered by finding the posted marker, never by posting twice |
| Tombstones on deleted objects | a late event cannot resurrect a deleted object |
| No other state | everything else is read live from the forges |

Tables and limits are listed in [relay](../../docs/relay.md).

## 6. Event paths and the one schedule (R30, R49)

| Trigger | Path |
|---|---|
| GitHub | one GitHub App webhook to the `public` listener (`/hooks/github`, HMAC-SHA256 in `X-Hub-Signature-256`) |
| GitLab | a project webhook with a signing token to the `public` listener (`/hooks/gitlab`, Standard Webhooks: HMAC-SHA256 over `id.timestamp.body`, five-minute window) |
| Forgejo | system hooks (issues, comments, pull requests, release, wiki, push) to the `internal` listener (`/hooks/forgejo`, `/hooks/release`, `/hooks/sync` and the command hooks) |
| Daily run | one run of `cfrg daily` started by a scheduler; the only schedule |

`cfrg daily` runs these steps in order, each alone (a failing step is logged and the next still runs; the command exits non-zero if any failed): `native`, `settings`, `wiki`, `sweep`, `releases`, `gitlab-key`, `copy`. A step whose credential is absent is a no-op that says so. A refusal on one destination becomes an error row of that step's report and the step goes on; only transport stops (a rate window, an authentication failure, a server error, an uncertain write) end it. Renovate is not a step: it runs as a separate job, so that a failure in one cannot starve the other ([configuration](../../docs/configuration.md#daily-run-cfrg-daily)).

## 7. Zero CI on the copies (R6, R7, R9)

| Guard | Where |
|---|---|
| Actions and Dependabot off on every copy, with no way to keep them on | GitHub, enforced by `cfrg native` (the `cghb` driver) |
| CI off on every project | GitLab, enforced by `cfrg native` (the `cglb` driver) |
| Pipelines off | Bitbucket (the `cbkt` driver) |
| The placement has no CI field; a document that carries one is refused | `cfrg/tests/it/zero_ci.rs` |
| A fresh GitHub copy is created with Actions off and the first push waits for a verified off state | the gate (`docs/gate.md`) |
| No mirror-forge CI file is ever rendered | `ccid render` |
| Outside code never reaches Forgejo before take-in | notices only (R52) |

## 8. Credentials (R31, R65)

Secrets are files of one credentials directory, never environment variables of the service; configuration holds names, never values. A missing or empty file means that forge has no adapter: no request is made to it and the engine treats it as an outage. The files are listed in [configuration](../../docs/configuration.md#credentials-directory). Each credential should carry only the rights its job needs (R65): one HMAC key per forge, a Forgejo token for the relay's reads and notices, a GitHub App for GitHub, a service account for GitLab. GitLab keys on the free plan expire; the `gitlab-key` step of the daily run runs a renewal script that the operator provides.

## 9. Relay design rules (RD)

| ID | Rule |
|---|---|
| RD1 | **Events are hints.** A delivery only names (forge, repository, object kind, object id). The relay reads the object's current state from that forge and converges every sibling to it. Duplicates, replays and out-of-order deliveries cost one idempotent read. |
| RD2 | **Forgejo is the hub.** A change seen on a spoke is first applied to the hub copy on Forgejo, then fanned out to the other spokes. If the hub object exists and cannot be read, nothing is written. |
| RD3 | **Three-way convergence.** Per sibling, the store keeps the state the relay last synced. A sibling's local change is its current state minus that snapshot. Changes merge into the hub: label sets by additions and removals, scalar fields (title, body, open or closed) by last processed wins, comments as an append-only set keyed by origin. |
| RD4 | **Two loop guards.** (a) A delivery whose actor is a relay identity is dropped. (b) A write that would not change its target is not made. Either guard alone stops a loop between forges. |
| RD5 | **Only the relay identity writes** issues, comments and pull or merge requests on copies. |
| RD9 | **Marked writes.** Every object the relay creates carries a hidden marker `<!-- cforge:v1:<logical id>:<forge> -->`. A marker is trusted only on an object or comment whose author is the relay identity (compared by id), so an outsider who pastes a marker gains nothing. |
| RD10 | **The forges are the truth.** The store holds links, leases, intents, holds and counters; the identity of a logical object is derived from its origin, not drawn. Heads and notices are pure functions of the origin and are read live. |
| RD11 | **Pacing per identity and forge.** Writes are spaced and capped per (forge, namespace). The first refusal (401, 402, 403 or 429) puts that namespace on hold, and only a person lifts the hold. There is a kill switch. |
| RD12 | **Never relayed:** confidential issues, security advisories, objects of excluded repositories (R2) and of contributed projects (R11). The check runs before any read or write. |

## 10. Relay failure modes (RF)

| ID | Situation | Behaviour |
|---|---|---|
| RF1 | A provider's API is down, or a credential is missing | Writes to that forge fail and are treated as an outage. The intent stays pending. The next event for the object or `cfrg relay sweep` resumes it. Other forges carry on. There is no retry loop. |
| RF4 | A delivery is replayed | A repeated delivery id is answered `200 duplicate`. Under a new id it is still a hint: it costs one read and no write. |
| RF5 | A forged, unsigned or oversized request | `401` for a missing or wrong signature, before anything is parsed; `413` above 1 MiB. |
| RF6 | Deliveries arrive out of order | Irrelevant: each pass reads the current state; comments are created on targets in origin creation order. |
| RF7 | The same field is changed on two forges at once | RD3: the last processed wins; label sets merge. |
| RF8 | A loop (for example a third-party bot on a copy that reacts to the relay's comments) | RD4. As a backstop, 30 writing passes on one logical object within an hour (the default) freeze the object and report it; a person releases it. |
| RF9 | Rate limits and account flags | Writes are spaced (2 s between writes and 12 s between creations per namespace by default) and capped per hour and day, far below the providers' documented ceilings. The first refusal holds the namespace (RD11). |
| RF10 | Spam or abuse from an outsider | The object exists on Forgejo only until the abuse screen (R51) and the per-author daily cap let it fan out. |
| RF11 | A head changes during relay or take-in | The relay re-reads the origin; take-in is bound to the reviewed commit and refuses a moved head. |
| RF14 | A rename, transfer or visibility change | Repositories are addressed by immutable id (GitHub id, GitLab project id, Forgejo id); the copies follow through `cfrg native`. |

## 11. Dependency and security updates (R35, R47, R48, R49)

Renovate runs as its own job (a daily schedule) over every owned repository: version and lock updates, vulnerability alerts, and auto-merge when the required checks are green. Its dependency dashboard is an issue, which the relay shows on every forge (R47). Auto-merge is meant for repositories whose verify job runs on pull requests and whose default branch requires those checks, so that an update is never merged without a verdict. Renovate's branches are mirrored to the copies while they exist; CI is off there, so they start nothing.

## 12. Licensing and packaging

| Item | Statement |
|---|---|
| License | LGPL-3.0-only WITH LGPL-3.0-linking-exception (`LICENSE`, `LICENSES/`, `REUSE.toml`); every file is annotated |
| Drivers | `cfgj` (Forgejo), `cghb` (GitHub), `cglb` (GitLab), `cbkt` (Bitbucket), each its own repository, pinned by revision in `Cargo.toml` |
| Packaging | a Nix flake, a container image of `cfrg-serve`, and Linux x86_64 binaries attached to the `v0.2.0` release ([deployment](../../docs/deployment.md)) |
| Data format | the F3 format is not adopted |

## 13. Non-goals

- No CI on any copy (R6).
- No own job queue, scheduler or polling loop (R30).
- No outside code on Forgejo before take-in (R52).
- No issue or wiki relay to Bitbucket (R55).
- No shadow accounts on other forges: credit is a header and a mention.
