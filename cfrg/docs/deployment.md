# Deployment

| Form | Where it is defined | Notes |
|---|---|---|
| Nix flake | `flake.nix` | outputs `cfrg` for `x86_64-linux` and `aarch64-linux`, and a NixOS module `nixosModules.default` with `programs.cfrg.enable`, which only puts `cfrg` on the system path. Services are the deployer's own configuration. |
| The receiver `cfrg-serve` | the [cidh](https://git.corbet.ch/corbet-forge/cidh) repository, `cfrg-serve/Cargo.toml` | cidh's release workflow `release-cfrg-serve.yml` builds a static Linux x86_64 binary `cfrg-serve-v<version>-x86_64-unknown-linux-musl` for a release tagged `cfrg-serve-v<version>`; until the first such release, build it from source. From source: `cargo install --locked --git https://git.corbet.ch/corbet-forge/cidh cfrg-serve`. |
| Build from source | `cfrg-cli/Cargo.toml` | `cargo build --release -p cfrg-cli`; the binary is `cfrg`. Current stable Rust, no exact compiler pin (the workspace sets no `rust-version`). |

Release files come from the chain's release of cfrg (tag `v<version>`): `cfrg-v<version>-x86_64-unknown-linux-gnu`, the third-party programs listed in [release](release.md), and a `SHA256SUMS` file. (`cfrg-serve` is released by cidh.) For any other platform, build from the flake or from source.

## With Nix

```sh
nix build 'git+https://git.corbet.ch/corbet-forge/cidf?dir=cfrg#cfrg'
```

## From source

```sh
git clone https://git.corbet.ch/corbet-forge/cidf.git
cd cidf/cfrg
cargo build --release -p cfrg-cli
./target/release/cfrg source-revision      # the revision embedded at build time (CFRG_SOURCE_REVISION)
```

The four drivers (`cfgj`, `cghb`, `cglb`, `cbkt`) and `cqlt` are git dependencies, each pinned by revision in `Cargo.toml`.
A Nix build of those needs their hashes in `flake.nix` (`outputHashes`); the CI check `verify` evaluates the flake
packages so that a missing hash fails the push.

## Runtime requirements

* `git`. Every forge and provider API call is made in process (`cidf::http`), so `curl` is not needed for `cfrg bridge`
  ([contribution bridge](pr-bridge.md)), `collect`, `status`, `contents`, `observe`, `native` or the gate. Only the release
  upload of `cfrg release` still starts `curl` (8.3 or newer: `--variable`), until the release tool takes the upload.
* `cfrg native`: environment variables named in the placement (`token_env`, `password_env`) hold the tokens.
* `cfrg-serve`: a configuration file and a credentials directory ([configuration](configuration.md)), a TLS-terminated way
  to reach the `public` listener from GitHub and GitLab (the listener itself can serve TLS 1.3 from `tls_dir` or plain
  HTTP behind a terminator), and, for the relay, a PostgreSQL database whose connection is verified against a CA file.
* Persistent private storage for `--state` / `--state-dir`: rate windows, pacing, uncertain intents. Outside Git.

## Long-running modes

* `cfrg-serve serve` is the receiver: signed webhooks, in-process relay, release upload, wiki push. It stops on SIGTERM or
  SIGINT. Run it under any supervisor; the example in the quick start runs it as a background process.
* `cfrg serve` is the older land lane: signed webhooks and a periodic sweep drive landing and mirror verification. It is one
  process per state directory; a second one refuses to start ([serve](serve.md)).
* `cfrg daily` is one run for a scheduler to start ([configuration](configuration.md#daily-run-cfrg-daily)). cfrg ships no scheduler.

## Command events

Every command cfrg runs (`git`, and `curl` for the release upload) writes one JSON event when it ends:
`{"event":"command","executable":"git","seconds":0.42,"exit_code":0}` (`exit_code` is `null` when a signal ended the
command). The variable `CFRG_COMMAND_EVENTS` chooses which:

| Value | Events written |
|---|---|
| unset, `all` or any other value | one per command (the default) |
| `failed` | only the commands that did not exit 0: a nonzero exit code, or a signal |

A long-running process that runs many commands, such as the contribution bridge (`cfrg bridge`), can set `failed` to keep one line per
successful call out of its log; a failed command still writes its event, and the operation that ran it still reports the
error. The setting is read when a command runner is created (`cfrgl/src/process.rs` in the cidl repository, tests `command_events_setting` and
`every_command_event_by_default_only_failures_when_asked`).
