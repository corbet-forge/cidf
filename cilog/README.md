# cilog

`ci-log` is a read-only shell helper that fetches and prints the log of a Forgejo Actions workflow run via the Forgejo API (`GET /api/v1/repos/{owner}/{repo}/actions/runs/{run_id}/logs`).

## Requirements

- `bash`
- `curl`
- `jq`
- `unzip`
- `sops` (only when authenticating via `CI_LOG_SECRET`)

## Usage

```sh
ci-log [--forge URL] <owner/repo> <run number | task id> [--job NAME] [--tail N] [--raw]
```

### Arguments and flags

- `--forge URL` — Base URL of the Forgejo instance (trailing `/` is stripped). Overrides `CI_LOG_FORGE`.
- `<owner/repo>` — Repository slug (`owner/repo`).
- `<run number | task id>` — Either a workflow run number (the number in `.../actions/runs/4`) or a job task id (`>= 10000000`, resolved against the newest 100 tasks of the repository).
- `--job NAME` — Print only the log matching `*NAME*` inside the run's zip archive.
- `--tail N` — Print only the last `N` lines (per job when multiple jobs are printed).
- `--raw` — Keep ANSI colour escape sequences and leading ISO-8601 timestamps (stripped by default).
- `-h`, `--help` — Print usage and exit `0`.

When a run archive contains more than one job log and `--job` is not passed, each job is prefixed with `=== job: <filename>`.

## Configuration and credentials

`ci-log` has no hardcoded forge URL and no default secret path; both fail closed with exit code `2` if missing.

- `CI_LOG_FORGE` — Base URL of the Forgejo instance (required unless `--forge URL` is passed).

Credentials are resolved in order:

1. `CI_LOG_TOKEN` — API token passed directly in the environment (when non-empty).
2. `CI_LOG_TOKEN_FILE` — Path to a file whose first line is the API token (trailing newline stripped).
3. `CI_LOG_SECRET` — Path to a `sops`-encrypted file containing an `api_token` key, decrypted via `sops --decrypt --extract '["api_token"]'`.

The resolved token is passed to `curl` on standard input (`-K -`) and never appears in `argv`.

## Bounded-listing guard

Forgejo 17 applies `limit` on `GET .../actions/runs` and `GET .../actions/tasks` only when `page` is also present; without `page`, it returns the entire table. Every Actions listing path sent by `ci-log` passes through `bounded_listing()` before `curl` is invoked, allowing only:

- non-listing endpoints (such as `actions/runs/<id>/logs`),
- server-filtered queries carrying `head_sha=` or `run_number=`, or
- explicitly paged queries carrying both `page=<n>` and `limit=<1..100>`.

Any other Actions listing is refused before a request is sent.

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Log printed (or `--help` / `-h` shown) |
| `1` | Run or task not found, log expired/not started, or refused unbounded listing |
| `2` | Invalid arguments, missing forge URL, or missing/unreadable credentials |

## Tests

Run the offline test suite (uses stub `curl` and `sops`, makes no network requests):

```sh
bash cilog/ci-log.test.sh
```

## The Rust binary

`cilog` (the crate in this directory) is the same helper built with `cargo`: `cargo build -p cilog` gives
`target/debug/cilog` with the same usage, the same credentials and flags, the same bounded-listing guard and
the same output. It speaks to the forge through `cidf`'s HTTP client and unpacks the log zip in pure Rust
(stored and deflated entries, including entries a streaming server writes with a data descriptor), so it
needs no `curl`, `jq` or `unzip` at run time — `sops` is still used when the token comes from
`CI_LOG_SECRET`. `cargo test -p cilog` covers the guard table, the API sequence and the binary against a
loopback forge.
