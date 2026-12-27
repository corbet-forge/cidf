# cfrg-cli

The `cfrg` binary: command line over the core library plus the four forge
adapters. Builds the per-forge registries (role maps, grant tables, status
targets, evidence dialects, bridge descriptors) and dispatches each
subcommand to them. No forge rules live here.

## Licences

`cfrg licence check --source <declaration> --forge <address>` prints one line per repository of every declared
organisation: visibility, the declared `licence`, what the files say, and whether they agree. It reads the forge's API and
writes nothing; with `FORGEJO_TOKEN` it reads the private repositories too. A repository without the field is "not set":
a licence is never guessed. It compares the licence texts at the root (or per declared folder) and the `license` of
`Cargo.toml`, `package.json` and `pyproject.toml`; SPDX lines in source files are not read. It fails when a repository
differs from its value.

## Organisation profiles

`cfrg profile render --source <declaration> --texts <dir> --out <dir> --forge <address>` renders one profile per declared
organisation for the forge (`.profile`), GitHub (`.github`) and GitLab (`gitlab-profile`): the same words everywhere, the
repository table listing what exists on that forge. An organisation without a declared description is left out, and one with no repository to list is
left alone, its own fields included. Reads are repeated with growing pauses (`Retry-After` and GitHub's rate limit reset
are obeyed) and go to GitLab in bursts of 20. An organisation that cannot be read is left as it is and named; the run
fails only when none could be read.
`--publish --author 'Name <address>'` writes the result and the organisation's name, description and website to the
primary forge, only where they differ. The page and the organisation's fields come from the declaration: a hand edit of
them is overwritten and reported. A shared file is written only where the repository has none; one that differs stays and
is reported. A private `.github` is written only when `--only` names the organisation.
