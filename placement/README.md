# Placement tools

Two standard-library Python scripts reconcile a `cfrg` JSON placement file
(`native.repositories[].destinations[]` entries with `provider`, `path`,
`namespace` and `repository_id`) with what the forges report. They were
moved as they were from an internal tools directory; run them from this
directory.

Both scripts take the placement file from `--placement FILE` or, if that
flag is omitted, from the `PLACEMENT_FILE` environment variable. Without
either one they exit with code 2 and print an error on stderr.

## placement-apply-transfers.py

Records the finished moves reported by `cfrg native --operation reconcile
--apply`. It reads a transfer report — a JSON document with a
`repositories` list, a JSON list of rows, or a log with one JSON object per
line (anything else is ignored) — and, for the destination matching each
`transferred` row's `provider` and `old_repository_id`, rewrites
`repository_id` and `path`. A GitHub destination also gets the new owner
(the first path component) as `namespace`. The command is idempotent: a
destination already at the new id and path is left alone.

```sh
python3 placement-apply-transfers.py [--placement FILE] [--check] REPORT|-
```

`-` reads the report from standard input. Exit codes:

| Code | Meaning |
|---|---|
| 0 | Placement updated, or already up to date. |
| 1 | `--check` only: the placement is stale and would change. Nothing is written. |
| 2 | A row matches no destination (or more than one), or a row is incomplete, or no placement file was given. Nothing is written. |

Output is one line per change, `{provider} {old_path}/{old_id} ->
{new_path}/{new_id}`, plus a hint for GitLab rows to run
`placement-record-ids.py` afterwards (the GitLab group id cannot be
derived from the report). The file is rewritten with `indent=2` and a
trailing newline.

## placement-record-ids.py

Reads the live identity of every declared GitLab and Bitbucket destination
from the forge APIs and rewrites only `repository_id` and `namespace`
(GitLab project id and group id; Bitbucket repository uuid and project
key). Destinations marked `absent: true` and providers other than GitLab
and Bitbucket are skipped. A destination that returns 404 is left alone,
unless `--forget-missing` is given, in which case a Bitbucket destination
gets `repository_id: null` so `cfrg native` recreates it.

```sh
python3 placement-record-ids.py [--placement FILE] [--check] [--forget-missing]
```

Tokens come from the environment: `CFRG_GITLAB_TOKEN` is sent as the
GitLab `PRIVATE-TOKEN` header and `CFRG_BITBUCKET_TOKEN` as a Bitbucket
`Authorization: Bearer` header. The API base URLs default to
`https://gitlab.com/api/v4` and `https://api.bitbucket.org/2.0` and can be
overridden with `GITLAB_API_BASE` and `BITBUCKET_API_BASE` (trailing
slashes are stripped) — the tests use this to point at a loopback server.

Exit codes:

| Code | Meaning |
|---|---|
| 0 | Placement updated, or already up to date. |
| 1 | `--check` only: the placement is stale and would change. Nothing is written. |
| 2 | No placement file was given (`--placement` and `PLACEMENT_FILE` both absent). |

Output is one line per change,
`{provider} {path}: {old_id}/{old_ns} -> {new_id}/{new_ns}`. The file is
rewritten with `indent=2` (non-ASCII kept as-is) and a trailing newline.

## Tests

Offline unit and CLI tests, including loopback-HTTP tests for
`placement-record-ids.py` against a local stub server (no network), run
with:

```sh
python3 -m unittest placement/test_placement.py
```

(run from the repository root), or `python3 -m unittest` inside this
directory.
