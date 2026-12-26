# Bridge operations

| | |
|---|---|
| Scope | Running the bridge: `cfrg-serve` (the receiver), `cfrg daily`, and the Renovate job that runs beside them. How to read it, how to prove a route, and the practices that keep a change from dropping events |
| Revision | 467a550 (2026-12-09) |
| Status of this page | Verified against the revision above. Options, files and routes are defined in [configuration](../../docs/configuration.md) and [deployment](../../docs/deployment.md); the design is in [Bridge design](Bridge-design.md) |

## 1. What runs

| Part | Form | Notes |
|---|---|---|
| `cfrg-serve serve` | one long-running process with two listeners, `internal` (Forgejo hooks, release and command hooks) and `public` (GitHub and GitLab webhooks) | receives hooks, runs the relay, the release upload and the wiki push in process, answers `GET /healthz`; stops on SIGTERM or SIGINT; run it under any supervisor |
| `cfrg daily` | one run started by a scheduler you provide (cron, a systemd timer, a Kubernetes CronJob) | steps `native`, `settings`, `wiki`, `sweep`, `releases`, `gitlab-key`, `copy`; cfrg ships no scheduler |
| Renovate | a separate scheduled job | not a step of the daily run, so that neither can starve the other |
| database | PostgreSQL for the relay (`forge_bridge`) | links, leases, intents, holds, counters; the connection is verified against a CA file |
| GitHub write gate | a state directory with a pause folder and a kill switch | the only write path for pushed refs to GitHub copies |

## 2. Practices for changing it

| Practice | Why |
|---|---|
| Use one build for `cfrg-serve`, `cfrg daily` and the gate, and fold a fix into that one build | separate builds drift, and a daily run can fail on a bug the receiver does not have |
| Put the new build on every host that can run the service before you switch the running service to it | a service switched to a build that its host does not have cannot start |
| Collect secret, configuration and version changes into one restart | a restart drops the hooks that arrive meanwhile: GitHub does not redeliver on its own, and GitLab disables a hook after repeated failures. The next event or the daily run completes what stopped |
| Run the whole `cfrg daily --dry` before a change | most defects show only in a real run: certificate stores, the async runtime, archived repositories |
| Validate volume mounts when editing the deployment manifest | a missing mount is not caught by a syntax check |
| Read secrets from the credentials directory, never from the environment | a missing file refuses that forge instead of falling back to another credential |
| Never touch contributed projects, and never write to GitHub outside the gate | the placement declares contributed projects, and `Contributed::refuse` stops every operation on them (R10, R11) |

## 3. Reading it

| Question | Where |
|---|---|
| Is the receiver up, did a hook arrive | `GET /healthz` on either listener, the service log, and the `200 duplicate` or `401` answers described in [configuration](../../docs/configuration.md#serve-configuration-cfrg-serve) |
| What did the last daily run do | the scheduler's log of the run: each step prints one row per destination, and the command exits non-zero when a step failed; exit 75 of a release step means "waiting for the tag", not failure |
| Did a release upload finish | the `release_intents` journal in the database; a pending intent is resumed at start and by the daily `releases` step. `cfrg-serve release-upload <github\|gitlab\|all> OWNER/REPO TAG --plan` shows what would be written |
| What is the state of a copy | `cfrg native --operation status` reads Forgejo's mirror list and the placement; no local state is needed |
| What is on hold | the relay's holds (`relay_holds`) and frozen objects; only a person lifts them ([relay](../../docs/relay.md)) |

## 4. Proving a route

Prove a route with a disposable repository that is named as such and deleted afterwards. The [quick start](../../docs/quickstart.md) runs one such proof end to end (a signed `release` event, the release arriving on a GitLab copy, then both throwaways deleted).

| Route | Proof |
|---|---|
| copy | create a repository and run the `copy` step; the copies exist |
| release upload | publish a release with assets and compare the checksum file on the copy; a second run writes nothing |
| wiki | edit the wiki; `cfrg native --operation wiki` without `--apply` prints what would be pushed, a repository without a wiki is reported as not declared |
| relay | open an issue on a throwaway copy and read the sibling on the others; repeat the event and see that nothing is written |
