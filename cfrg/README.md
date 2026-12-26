# cfrg

cfrg keeps a project that lives on a Forgejo (or Codeberg) server present on
GitHub, GitLab and Bitbucket, without running anything on those three.

Status: pre-1.0 (`0.5.5`, see the [changelog](CHANGELOG.md)). Every feature below names the code, test or page that
backs it. What is not in the table does not exist.

## The problem

Open-source projects want a home they control, and most of their users and
contributors are on GitHub and GitLab. Maintaining the project in several places
by hand means copied settings that drift, release files uploaded twice, issues
split across forges, and CI minutes spent on every copy. Hosted copies also
bring their own automation (Actions, pipelines, Dependabot) that starts running
the moment code arrives.

cfrg treats one forge as the platform and the others as copies. Code, settings
and releases flow outward from the primary; copies never run CI.

## Who it is for

Projects whose primary is Forgejo (including Codeberg) and that also want to be
found, starred, forked and reported on at GitHub, GitLab and, for code only,
Bitbucket. You need a Forgejo account that can set up push mirrors, and a token
for each copy.

It is not for you if your primary is GitHub or GitLab. A switch of primary is
documented ([switch](docs/switch.md)) but cfrg is designed around Forgejo.

## What it does and does not do

| Capability | State | Evidence |
|---|---|---|
| Push mirrors from Forgejo to GitLab and Bitbucket, created and reconciled per repository | built | [native mirrors](docs/native-mirrors.md); `cfgj/src/native.rs` in the [cidf](https://git.corbet.ch/corbet-forge/cidf) repository, `cglb/src/native.rs` in the [cidf](https://git.corbet.ch/corbet-forge/cidf) repository, `cbkt/src/native.rs` in the [cidf](https://git.corbet.ch/corbet-forge/cidf) repository |
| Copy settings (visibility, description, topics, default branch, links back to the primary) | built | `cfrgp/src/native/links.rs` in the cidp repository unit tests |
| Receiver lock: only the mirror may write the default branch of a copy | built | [native mirrors](docs/native-mirrors.md#the-receiver-lock-protects-the-default-branch-only) |
| CI and Dependabot switched off on every copy, with no way to switch them on | built | `cghb/src/native.rs` in the [cidf](https://git.corbet.ch/corbet-forge/cidf) repository test `actions_and_dependabot_are_switched_off_with_no_way_to_keep_them_on`; `cfrgp/tests/it/zero_ci.rs` in the cidp repository |
| GitHub copies fed through one paced writer with budgets, kill switch and ledger | built | [gate](docs/gate.md); tests in `cfrg-cli/tests/it/gate_*.rs` |
| Merge only exact green commits into the primary | built | [land](docs/land.md) |
| Webhook-driven long-running mode for landing and mirror verification (`cfrg serve`) | built | [serve](docs/serve.md); tests of `cfrgh/src/serve.rs` in the cidh repository |
| Rename a repository: generated map, deterministic rewrite of every reference, paced GitHub rename | built | [rename](docs/rename.md); tests in `cfrg-cli/tests/it/rename_tree.rs`, `gate_rename.rs` |
| Release publication by commit and hash | built | [release](docs/release.md) |
| Opt-in import of GitLab merge requests as WIP pull requests on the primary | built, experimental | [contribution bridge](docs/pr-bridge.md); `cfrgbridge/src/bridge/tests.rs` in the cidi repository, `cfrg-cli/tests/it/pr_bridge_cli.rs` |
| Projects that are not ours are never mirrored or relayed | built | [contributed](docs/contributed.md); `cfrgp/src/contributed.rs` in the cidp repository |
| Issues, comments and pull or merge requests relayed between Forgejo, GitHub and GitLab | built | [relay](docs/relay.md); `cfrgi/src/relay/tests.rs` in the cidi repository, `cfrgi/src/relay/tests_contrib.rs` in the cidi repository |
| Outside contributions held on Forgejo behind an abuse screen, with one credited notice on the primary | built | [relay](docs/relay.md); `screen` in the [configuration](docs/configuration.md#relay-configuration) |
| `cfrg take-in` of a reviewed outside contribution (fast-forward or merge, never rebase or squash) | built | [take-in](docs/take-in.md); `cfrg-relay/src/take_in.rs` in the cidi repository tests |
| Signed receiver `cfrg-serve` for Forgejo, GitHub and GitLab events, with replay protection | built | [configuration](docs/configuration.md#serve-configuration-cfrg-serve); `cfrg-serve/tests/receiver.rs` in the cidh repository |
| Release file upload to GitHub and GitLab copies, against a checksum contract | built | [release upload](docs/release-upload.md); `cfrg-serve/tests/release.rs` in the cidh repository |
| Wiki push to GitLab and public GitHub copies, fast-forward only | built | [native mirrors](docs/native-mirrors.md); `cfrgp/src/native/wiki_sync.rs` in the cidp repository |
| Copy settings, member plan (read or triage only, plan only), default-branch protection check; mirror ownership derived from Forgejo | built | [native mirrors](docs/native-mirrors.md); `cfrgp/src/native/settings.rs` in the cidp repository, `cfrgu/src/copy_access.rs` in the cidu repository |
| `cfrg daily`: one run for a scheduler (drift reconcile, copy settings, wiki, relay sweep, key renewal hook) | built; the key renewal step runs a script you provide | [configuration](docs/configuration.md#daily-run-cfrg-daily); `cfrg-cli/src/daily.rs` tests |
| Prebuilt release binaries | The chain's release of cfrg (tag `v<version>`) carries `cfrg-v<version>-x86_64-unknown-linux-gnu` with a `SHA256SUMS` file (`cfrg-serve` binaries come from releases of [cidh](https://git.corbet.ch/corbet-forge/cidh)), with the Forgejo runner (macOS, FreeBSD) and git-lfs (macOS) cross-built for build clones ([release](docs/release.md)); other platforms | build from source |

What it does not do: it does not run CI or any check executor, it does not
schedule itself (schedulers dispatch; [`cfrg-serve`](docs/quickstart.md) reacts to
webhooks), it does not create GitLab or Bitbucket accounts, namespaces or
workspaces, and it never deletes a destination repository, with one exception: a
move to another Bitbucket workspace, which Bitbucket cannot transfer, deletes the
old repository once every branch and tag of the new one matches
([native mirrors](docs/native-mirrors.md)). It does not adopt the F3 format.

## The flow

```
                 contributors, issues, stars
        GitHub ◀──────────┐         ┌──────────▶ GitLab
          ▲               │         │               ▲
          │ gate          │         │ native push   │
          │ (paced push)  │         │ mirror        │
          │               │         │               │
          └───────────  Forgejo (primary)  ─────────┘
                           │   ▲
                           │   │ merge when green (cfrg land)
                 native    │   │
                 push      ▼   │
                 mirror   Bitbucket (code only)

   Copies: no CI, no Dependabot, default branch locked to the mirror.
   Outside contributions: relayed as credited requests plus one notice on Forgejo,
   taken in only after review (cfrg take-in).
```

## Quick start

The [quick start](docs/quickstart.md) runs end to end with Nix and cargo: it builds `cfrg-serve` from the [cidh](https://git.corbet.ch/corbet-forge/cidh) repository, writes a minimal
configuration, starts the receiver against a throwaway Forgejo repository and a throwaway GitLab project, delivers a
signed `release` event and shows the release arriving on the GitLab copy, then deletes both throwaways. About ten
commands:

```sh
curl -fsSLO https://git.corbet.ch/corbet-forge/cidf/raw/branch/main/cfrg/docs/examples/quickstart.sh
export FORGE_URL=https://forge.example.org FORGE_TOKEN=... GITLAB_TOKEN=... GITLAB_PATH=your-gitlab-user
cargo install --locked --root cfrg-serve-result --git https://git.corbet.ch/corbet-forge/cidh cfrg-serve
PATH="$PWD/cfrg-serve-result/bin:$PATH" nix shell nixpkgs#curl nixpkgs#git nixpkgs#jq nixpkgs#openssl \
  --command bash quickstart.sh
```

For the mirrors themselves, `cfrg` reads one placement file ([configuration](docs/configuration.md#placement-fields)):

```sh
git clone https://git.corbet.ch/corbet-forge/cidf.git
cargo build --release --locked -p cfrg-cli --manifest-path cidf/cfrg/Cargo.toml --target-dir cfrg-result
export PATH="$PWD/cfrg-result/release:$PATH"
export FORGE_TOKEN=...                   # Forgejo token, read from the environment only
export GITLAB_TOKEN=...
cfrg native --placement placement.json --state native-state.json                      # plan (the default operation): writes nothing
cfrg native --placement placement.json --state native-state.json --operation status   # read-only status
cfrg native --placement placement.json --state native-state.json --operation reconcile --apply
```

The default operation is `plan` (`cfrgnative/src/native.rs` in the cidp repository, `default_value = "plan"`); changes are made only with
`--operation reconcile --apply`. A minimal placement is in the [configuration reference](docs/configuration.md).

## The forge adapters

The code that speaks to each forge lives in the public [cidf](https://git.corbet.ch/corbet-forge/cidf) repository, one crate
per forge in its workspace, depended on by git from its main (`[workspace.dependencies]` in `Cargo.toml`):

| Crate | Forge | Directory in cidf |
|---|---|---|
| `cfgj` | Forgejo and Codeberg | `cfgj/` |
| `cghb` | GitHub | `cghb/` |
| `cglb` | GitLab | `cglb/` |
| `cbkt` | Bitbucket | `cbkt/` |

Each is licensed LGPL-3.0-only WITH LGPL-3.0-linking-exception, builds and tests on its own with `cargo test -p <crate>` in cidf (no network, no
credentials), and keeps every rule specific to its forge so that the planners in this repository stay forge-independent.
Issues and pull requests for an adapter go to the cidf repository.

## Crates in other repositories

This repository holds the command line `cfrg` (`cfrg-cli`). Every other crate of cfrg lives in a repository of its own, with its
history, and is depended on by git from that repository's main (`[workspace.dependencies]` in `Cargo.toml`). Issues and pull requests for one of them go to its repository.

| Crate | What it holds | Repository |
|---|---|---|
| `cfrgl` | shared primitives: errors, the explicit environment, the interruption flag, bounded command execution | [cidl](https://git.corbet.ch/corbet-forge/cidl) |
| `cfrgf` | the forge contract the adapters implement: forges, names and endpoints, adapter capabilities, paced transports | [cidf](https://git.corbet.ch/corbet-forge/cidf) |
| `clmr` | the resolver over declared stores | [cidf](https://git.corbet.ch/corbet-forge/cidf) |
| `cfrgv` | webhook signature verification: one verifier per forge and the replay guard | [cidv](https://git.corbet.ch/corbet-forge/cidv) |
| `cfrgg` | the GitHub write gate: budgets, the ledger, the queue order and the verdict for one mutation | [cidg](https://git.corbet.ch/corbet-forge/cidg) |
| `cfrgh` | the receiver core of `cfrg serve`: signed webhook receiver, schedule and reconcile lanes | [cidh](https://git.corbet.ch/corbet-forge/cidh) |
| `cfrgr` | release publishing: one build artifact for one exact commit, immutable per version | [cidr](https://git.corbet.ch/corbet-forge/cidr) |
| `cfrgu` | access mirroring: role maps, grants, identity maps and the membership of copies | [cidu](https://git.corbet.ch/corbet-forge/cidu) |
| `cfrgp` | placement: the declared model, its pure decisions and making the copies match it | [cidp](https://git.corbet.ch/corbet-forge/cidp) |
| `cfrgnative` | the `cfrg native` command group and `cfrg rename` | [cidp](https://git.corbet.ch/corbet-forge/cidp) |
| `cfrgi` | the issue relay: issues, comments and contributions kept in step across forges | [cidi](https://git.corbet.ch/corbet-forge/cidi) |
| `cfrgbridge` | the one-shot, opt-in import of a GitLab merge request into Forgejo | [cidi](https://git.corbet.ch/corbet-forge/cidi) |
| `cfrg-relay` | the issue relay as a library, with the live forge drivers | [cidi](https://git.corbet.ch/corbet-forge/cidi) |
| `cfrg-serve` | the webhook receiver and release upload (a program; cidh's release workflow builds its binary) | [cidh](https://git.corbet.ch/corbet-forge/cidh) |
| `cfrgc` | evidence collection and native commit statuses | [cidc](https://git.corbet.ch/corbet-forge/cidc) |
| `cfrgq` | the landing queue and read-only facts port | [cidq](https://git.corbet.ch/corbet-forge/cidq) |
| `cfrga` | the `cfrg land` and `cfrg observe` commands | [cida](https://git.corbet.ch/corbet-forge/cida) |

## Documentation

| Page | Contents |
|---|---|
| [Why we built it](docs/why-we-built-it.md) | the short story, fit for an announcement |
| [Quick start](docs/quickstart.md) | build, configure and run `cfrg-serve` against throwaway repositories |
| [Concepts](docs/concepts.md) | primary, copy, placement, drivers, relay, receiver, contributed projects |
| [Configuration](docs/configuration.md) | serve, relay, placement and daily formats, credential file names |
| [Deployment](docs/deployment.md) | Nix flake, source, where `cfrg-serve` comes from |
| [Security model](docs/security.md) | zero CI on copies, credentials, take-in after review |
| Per-feature pages | [relay](docs/relay.md), [take-in](docs/take-in.md), [release upload](docs/release-upload.md), [native mirrors](docs/native-mirrors.md), [gate](docs/gate.md), [land](docs/land.md), [serve](docs/serve.md), [release](docs/release.md), [switch](docs/switch.md), [access sync](docs/access-sync.md), [collect](docs/collect.md), [contents](docs/contents.md), [forwards](docs/forwards.md), [observe](docs/observe.md), [native status](docs/native-status.md), [repository policy](docs/repository-policy.md), [contribution bridge](docs/pr-bridge.md), [contributed](docs/contributed.md) |

The library forbids unsafe code (`Cargo.toml`, `unsafe_code = "forbid"`).

## Contributing and contact

See [CONTRIBUTING.md](CONTRIBUTING.md). Contact goes through the issue tracker
of the project; this repository publishes no personal contact addresses.
Changes are recorded in [CHANGELOG.md](CHANGELOG.md).

## License

LGPL-3.0-only WITH LGPL-3.0-linking-exception (SPDX expression). The texts are
in `LICENSES/`; per-file licensing is declared in `REUSE.toml`. The linking
exception is a permission granted on top of the LGPL for conveying combined
works; its exact terms are in `LICENSES/LGPL-3.0-linking-exception.txt`.
