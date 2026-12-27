# cfrg-cli

The `cfrg` binary: command line over the core library plus the four forge
adapters. Builds the per-forge registries (role maps, grant tables, status
targets, evidence dialects, bridge descriptors) and dispatches each
subcommand to them. No forge rules live here.

## Organisation profiles

`cfrg profile render --source <declaration> --texts <dir> --out <dir> --forge <address>` renders one profile per declared
organisation for the forge (`.profile`), GitHub (`.github`) and GitLab (`gitlab-profile`): the same words everywhere, the
repository table listing what exists on that forge. An organisation without a declared description is left out, and one with no repository to list is
left alone, its own fields included. Reads are repeated with growing pauses (`Retry-After` and GitHub's rate limit reset
are obeyed) and go to GitLab in bursts of 20. An organisation that cannot be read is left as it is and named; the run
fails only when none could be read.
`--publish --author 'Name <address>'` writes the result and the organisation's name, description and website to the
primary forge, only where they differ. The source of truth is the declaration and the texts: a hand edit is overwritten
and reported.
