#!/usr/bin/env python3
"""Record the finished moves of the cfrg bridge in a placement file.

Give the placement file with --placement or the PLACEMENT_FILE environment variable.

`cfrg native --operation reconcile --apply` moves a destination into another namespace (GitLab group, GitHub owner, Bitbucket
workspace; docs/native-mirrors.md "Transfers") and reports a `transferred` row carrying `provider`, `old_repository_id`,
`destination` (the new path) and `detail.repository_id` (the id now). Until the placement says the same, every pass reports the
move again without writing, and a Bitbucket destination whose recorded uuid is gone cannot be found by `naming`.

This reads such rows (a cfrg report: a JSON document with a `repositories` list, a JSON list of rows, or the daily run's log with
one JSON object per line; anything else in the log is ignored) and rewrites, for the destination that matches the row's provider
and `old_repository_id` in exactly one repository, `repository_id` and the recorded `path`; a GitHub destination also gets the
owner as `namespace` (cfrg validates it). A GitLab group id (`namespace`) and a Bitbucket project key are re-read from the forge
by placement-record-ids.py, run it afterwards. Idempotent: a destination already at the new id is left alone.

Usage: placement-apply-transfers.py [--placement FILE] [--check] REPORT|-
  --check   print what would change and exit 1 when the placement is stale
Exit 2: a row matches no destination or more than one (nothing is written then).
"""
import argparse
import json
import os
import sys
from pathlib import Path


def placement_path(options, parser):
    path = options.placement or os.environ.get("PLACEMENT_FILE")
    if not path:
        parser.error("--placement or the PLACEMENT_FILE environment variable is required")
    return path


def rows_of(text):
    """Every `transferred` row in `text`, whatever shape the report has."""
    found = []

    def take(value):
        if isinstance(value, list):
            for item in value:
                take(item)
        elif isinstance(value, dict):
            if value.get("state") == "transferred":
                found.append(value)
            for key in ("repositories", "rows"):
                if key in value:
                    take(value[key])

    try:
        take(json.loads(text))
    except json.JSONDecodeError:
        for line in text.splitlines():
            line = line.strip()
            if line.startswith("{") or line.startswith("["):
                try:
                    take(json.loads(line))
                except json.JSONDecodeError:
                    pass
    return found


def apply(document, rows):
    """Returns (messages, errors); mutates `document`."""
    messages, errors = [], []
    for row in rows:
        provider = row.get("provider")
        old = row.get("old_repository_id")
        new = (row.get("detail") or {}).get("repository_id")
        path = row.get("destination")
        if not (provider and old and new and path):
            errors.append(f"incomplete transferred row for {row.get('source')}: needs provider, old_repository_id, destination, detail.repository_id")
            continue
        matches = [
            (repo, dest)
            for repo in document["native"]["repositories"]
            for dest in repo["destinations"]
            if dest["provider"] == provider and str(dest.get("repository_id")) in (str(old), str(new))
        ]
        if len(matches) != 1:
            errors.append(f"{provider} {path}: {len(matches)} destinations match repository_id {old}")
            continue
        _, dest = matches[0]
        before = (dest.get("repository_id"), dest["path"], dest["namespace"])
        wanted = {"repository_id": str(new), "path": path}
        if provider == "github":
            wanted["namespace"] = path.split("/")[0]
        dest.update(wanted)
        after = (dest["repository_id"], dest["path"], dest["namespace"])
        if before != after:
            messages.append(f"{provider} {before[1]}/{before[0]} -> {path}/{new}")
            if provider == "gitlab":
                messages.append(f"gitlab {path}: the group id (namespace) is stale; run placement-record-ids.py")
    return messages, errors


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("report", help="a cfrg report or the daily log; - reads stdin")
    parser.add_argument("--placement")
    parser.add_argument("--check", action="store_true")
    options = parser.parse_args()
    placement = placement_path(options, parser)
    text = sys.stdin.read() if options.report == "-" else Path(options.report).read_text()
    document = json.loads(Path(placement).read_text())
    messages, errors = apply(document, rows_of(text))
    for message in messages:
        print(message)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        sys.exit(2)
    changed = any(" -> " in m for m in messages)
    if options.check:
        sys.exit(1 if changed else 0)
    if changed:
        Path(placement).write_text(json.dumps(document, indent=2, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
