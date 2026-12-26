# cfrg-cli

The `cfrg` binary: command line over the core library plus the four forge
adapters. Builds the per-forge registries (role maps, grant tables, status
targets, evidence dialects, bridge descriptors) and dispatches each
subcommand to them. No forge rules live here.

## Organisation profiles

`cfrg profile render --source <declaration> --texts <dir> --out <dir> --forge <address>` renders one profile per declared
organisation for the forge (`.profile`), GitHub (`.github`) and GitLab (`gitlab-profile`): the same words everywhere, the
repository table listing what exists on that forge. An organisation without a declared description is left out.
`--publish --author 'Name <address>'` writes the result and the organisation's name, description and website to the
primary forge, only where they differ. The source of truth is the declaration and the texts: a hand edit is overwritten
and reported.
