#!/usr/bin/env python3
"""Record the live identity of every declared GitLab and Bitbucket destination in a placement file.

Give the placement file with --placement or the PLACEMENT_FILE environment variable.
`cfrg native` moves an owned mirror to a renamed or moved destination only when the placement records the destination's
`repository_id` (GitLab project id, Bitbucket repository uuid) and its `namespace` (GitLab group id, Bitbucket project key).
This reads both from the forges (CFRG_GITLAB_TOKEN, CFRG_BITBUCKET_TOKEN in the environment) for every destination that
exists at its declared path and rewrites only those two fields. With --forget-missing a Bitbucket destination whose recorded
repository is gone from the declared path (the repository moved) gets repository_id null, so that `cfrg native` creates it.
Rewrites the placement file in place (indent 2, as committed); prints one line per changed destination.
The forge API base URLs can be overridden with GITLAB_API_BASE and BITBUCKET_API_BASE (trailing slashes are stripped).
"""
import argparse, json, os, sys, urllib.error, urllib.parse, urllib.request
from pathlib import Path


def get(url, headers):
    request = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return None
        raise


def placement_path(options, parser):
    path = options.placement or os.environ.get("PLACEMENT_FILE")
    if not path:
        parser.error("--placement or the PLACEMENT_FILE environment variable is required")
    return path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--forget-missing", action="store_true")
    parser.add_argument("--check", action="store_true", help="exit 1 when the file would change")
    parser.add_argument("--placement")
    options = parser.parse_args()
    placement = placement_path(options, parser)
    gitlab_base = os.environ.get("GITLAB_API_BASE", "https://gitlab.com/api/v4").rstrip("/")
    bitbucket_base = os.environ.get("BITBUCKET_API_BASE", "https://api.bitbucket.org/2.0").rstrip("/")
    text = Path(placement).read_text()
    document = json.loads(text)
    gitlab = {"PRIVATE-TOKEN": os.environ.get("CFRG_GITLAB_TOKEN", "")}
    bitbucket = {"Authorization": "Bearer " + os.environ.get("CFRG_BITBUCKET_TOKEN", "")}
    changed = 0
    for repo in document["native"]["repositories"]:
        for dest in repo["destinations"]:
            if dest.get("absent") or dest["provider"] not in ("gitlab", "bitbucket"):
                continue
            path = dest["path"]
            if dest["provider"] == "gitlab":
                live = get(gitlab_base + "/projects/" + urllib.parse.quote(path, safe=""), gitlab)
                if live is None:
                    continue
                wanted = {"repository_id": str(live["id"]), "namespace": str(live["namespace"]["id"])}
            else:
                live = get(bitbucket_base + "/repositories/" + path, bitbucket)
                if live is None:
                    if options.forget_missing and dest.get("repository_id"):
                        wanted = {"repository_id": None, "namespace": dest["namespace"]}
                    else:
                        continue
                else:
                    wanted = {"repository_id": live["uuid"], "namespace": (live.get("project") or {}).get("key", dest["namespace"])}
            if any(dest.get(k) != v for k, v in wanted.items()):
                print(f'{dest["provider"]} {path}: {dest.get("repository_id")}/{dest.get("namespace")} -> {wanted["repository_id"]}/{wanted["namespace"]}')
                dest.update(wanted)
                changed += 1
    if options.check:
        sys.exit(1 if changed else 0)
    if changed:
        Path(placement).write_text(json.dumps(document, indent=2, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
