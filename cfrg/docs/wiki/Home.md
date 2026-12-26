# cfrg: Home

| | |
|---|---|
| Repository | `cfrg` (corbet-cid) |
| Revision | fac05f0 (2026-12-09) |
| License | LGPL-3.0-only WITH LGPL-3.0-linking-exception |
| Status of this page | Verified against the revision above |

`cfrg` keeps a project that lives on a Forgejo (or Codeberg) server present on GitHub, GitLab and Bitbucket, without running anything on those three: forge placement, reconciliation, the issue and pull-request relay, release upload, take-in of outside contributions, evidence collection, repository contents, observation and access planning.

According to the README, `cfrg` does not run CI or any check executor; check execution belongs to `ccid`, which goes through `cfrg` for everything that touches the copies on other forges.

## Wiki pages

| Page | Content |
|---|---|
| [Bridge design](Bridge-design.md) | The design: components, flows, relay design rules (RD) and failure modes (RF). Source comments cite it by number. |
| [Bridge operations](Bridge-operations.md) | Running the receiver and the daily run: what runs, practices for changing it, reading it, proving a route. |

The rules the `R` numbers in source comments refer to are on the ccid wiki page [Operating model](https://git.corbet.ch/corbet-cid/ccid/wiki/Operating-model).

## Status

The Cargo workspace members are `cfrg`, `cfrg-relay`, `cfrg-cli`, `cfrg-serve` and `clmr` (`Cargo.toml`). The four forge drivers `cfgj`, `cghb`, `cglb` and `cbkt` are separate repositories, pinned by revision in `[workspace.dependencies]`.
The workspace package version is 0.2.0, the first public release (`CHANGELOG.md`).

## License

`LICENSE` states that cfrg is licensed under LGPL-3.0-only WITH LGPL-3.0-linking-exception; the texts are in `LICENSES/` and the per-file declarations in `REUSE.toml`. `Cargo.toml` declares the same SPDX expression.

## Repository documents

The documents live in the repository, next to the code, and are linked at the revision above.

| Document | Content |
|---|---|
| [README.md](../../README.md) | Document titled "cfrg". |
| [CHANGELOG.md](../../CHANGELOG.md) | Document titled "Changelog". |
| [CONTRIBUTING.md](../../CONTRIBUTING.md) | Document titled "Contributing". |
| [LICENSE](../../LICENSE) | The license statement. |
| [cfrg-cli/README.md](../../cfrg-cli/README.md) | Document titled "cfrg-cli". |
| [cfrg-serve/README.md](https://git.corbet.ch/corbet-forge/cidh/src/branch/main/cfrg-serve) | Document titled "cfrg-serve". |
| [cfrg/README.md](https://git.corbet.ch/corbet-forge/cidl/src/branch/main/cfrgl) | Document titled "cfrg (core)". |
| [clmr/README.md](../../../clmr) | Document titled "clmr". |
| [docs/access-sync.md](../../docs/access-sync.md) | Document titled "Access sync across forges". |
| [docs/collect.md](../../docs/collect.md) | Document titled "Forge evidence collection". |
| [docs/concepts.md](../../docs/concepts.md) | Document titled "Concepts". |
| [docs/configuration.md](../../docs/configuration.md) | Document titled "Configuration reference". |
| [docs/contents.md](../../docs/contents.md) | Document titled "Repository contents". |
| [docs/contributed.md](../../docs/contributed.md) | Document titled "Contributed projects". |
| [docs/deployment.md](../../docs/deployment.md) | Document titled "Deployment". |
| [docs/forge-sync.md](../../docs/forge-sync.md) | Document titled "Fast-forward-only reconciliation". |
| [docs/gate.md](../../docs/gate.md) | Document titled "gate". |
| [docs/land.md](../../docs/land.md) | Document titled "Landing". |
| [docs/native-mirrors.md](../../docs/native-mirrors.md) | Document titled "Native push mirrors". |
| [docs/native-status.md](../../docs/native-status.md) | Document titled "Native job status reporting". |
| [docs/observe.md](../../docs/observe.md) | Document titled "Observe". |
| [docs/pr-bridge.md](../../docs/pr-bridge.md) | Document titled "Contribution bridge (experimental)". |
| [docs/quickstart.md](../../docs/quickstart.md) | Document titled "Quick start". |
| [docs/relay.md](../../docs/relay.md) | Document titled "cfrg relay". |
| [docs/release-upload.md](../../docs/release-upload.md) | Document titled "Release upload". |
| [docs/release.md](../../docs/release.md) | Document titled "Release". |
| [docs/repository-policy.md](../../docs/repository-policy.md) | Document titled "Repository placement and failover". |
| [docs/security.md](../../docs/security.md) | Document titled "Security model". |
| [docs/serve.md](../../docs/serve.md) | Document titled "Serve (the land lane, `cfrg serve`)". |
| [docs/switch.md](../../docs/switch.md) | Document titled "Replication with any primary, and the primary switch". |
| [docs/take-in.md](../../docs/take-in.md) | Document titled "Take-in". |
| [docs/why-we-built-it.md](../../docs/why-we-built-it.md) | Document titled "Why we built cfrg". |

## Sources

| Id | Source |
|---|---|
| S1 | `cfrg` fac05f0 (2026-12-09): `Cargo.toml`, `LICENSE`, `README.md`, `CHANGELOG.md` |
