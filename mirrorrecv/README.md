# mirrorrecv

`mirror-recv` is the one forced command behind every SSH key of a git
mirror copy. It is installed as an sshd `command="mirror-recv MODE [PATH]"`
forced command, so a key can do nothing but the one job it was admitted
for. Transport and storage stay with `git`; this script only decides
what may run.

## Modes

```text
mirror-recv rw <owner/repo>
mirror-recv ro
mirror-recv admin
mirror-recv --help
```

- `rw <owner/repo>` — a push mirror's key. Serves only
  `git-receive-pack` for that repository (or its wiki twin) and for
  nothing else. After a successful receive into a repository that has a
  declared unit (see `MIRROR_NOTIFY_UNITS`), it writes the copy-head
  metric and starts that unit with `systemctl start --no-block`. A
  failing receive does neither, and a failing unit start is logged to
  stderr without changing the push's exit status.
- `ro` — the probe key. Serves only `git-upload-pack` (for example
  `ls-remote`) on any repository below the root.
- `admin` — the administrator's key. Reads one command per line on
  stdin and answers one line each:
  - `ensure <owner/repo> <branch> <wiki>` — create the bare repository
    (and its `<owner>/<repo>.wiki.git` twin when `<wiki>` is `1`), set
    `HEAD` to `<branch>`, and apply the mirror settings on every call:
    `uploadpack.allowReachableSHA1InWant true`,
    `receive.denyNonFastForwards false`, `receive.denyDeletes false`,
    `receive.denyDeleteCurrent ignore`, `gc.pruneExpire never`, and
    `repack.writeBitmaps true`. Answers `ok`, or `ok wiki-created` when
    the wiki twin was just created. A repository is never deleted.
  - `admit <owner/repo> ssh-ed25519 <key>` — write the key's line into
    the keys file: `restrict` (with `from="…"` when `MIRROR_FROM` is
    set) and `command="<MIRROR_COMMAND> rw <owner/repo>"`, tagged
    `cfrg-mirror <owner/repo>` so a later `admit` or `revoke` replaces
    exactly that line. Only `ssh-ed25519` keys are admitted. The file
    is rewritten atomically (same directory, then rename) under
    `flock`, with mode `0600`.
  - `revoke <owner/repo>` — remove that repository's line from the keys
    file, atomically under `flock` as above.
  Invalid input is answered with an `err …` line and exit status `1`;
  an unknown admin command gets `err unknown command`.
- `--help`, `-h` — print usage to stdout and exit `0`.

Repository paths are `<owner>/<repo>`: lowercase ASCII, no component
made of dots only, and never ending in `.git` or `.wiki`.

## Environment

Required:

| Variable         | Meaning                                                   |
| ---------------- | --------------------------------------------------------- |
| `MIRROR_ROOT`    | root of the bare repositories (`<owner>/<repo>.git`)      |
| `MIRROR_KEYS`    | file of admitted mirror keys (rewritten atomically)       |
| `MIRROR_COMMAND` | this script's stable absolute path, as named in key lines |

Optional:

| Variable                  | Meaning                                                                 |
| ------------------------- | ----------------------------------------------------------------------- |
| `MIRROR_FROM`             | sshd `from=` addresses for admitted keys, comma separated; empty: anywhere |
| `MIRROR_NOTIFY_UNITS`     | one `repository=unit` mapping per line; empty: no unit is started     |
| `MIRROR_HEAD_METRIC`      | node-exporter textfile for the copy-head metric; empty: no metric     |
| `MIRROR_HEAD_METRIC_NAME` | copy-head metric name (default `mirror_recv_copy_head_timestamp_seconds`); must match `[a-zA-Z_:][a-zA-Z0-9_:]*` |
| `MIRROR_HEAD_METRIC_HELP` | copy-head metric help line (default `Committer time of the repository copy main commit received by mirror-recv.`); must not contain a newline |

## Rust binary

`mirrorrecv` is also a std-only Rust binary crate in this workspace
(`mirrorrecv/Cargo.toml`, `mirrorrecv/src/{lib,main}.rs`), with zero
external dependencies. It implements the same modes (`rw`, `ro`,
`admin`, `--help`/`-h`, `--version`/`-V` printing `mirrorrecv 0.1.0`)
and the same environment variables as `mirror-recv`, and it locks the
keys file with `File::lock()` on `<MIRROR_KEYS>.lock`. The shell
`mirror-recv` beside it is kept intact; the Rust binary is its twin,
proved byte-for-byte by running `test-mirror-recv.sh` against both
(see Tests).

## Requirements

For the shell script: `bash`, `git`, `awk`, `flock` (util-linux), and
`systemctl` (only when a notify unit is declared). For the Rust
binary: `git` and `systemctl` (only when a notify unit is declared).
No other tool is used.

## Tests

```bash
bash mirrorrecv/test-mirror-recv.sh
```

With no argument the test targets the `mirror-recv` beside it; an
explicit path may be given to test any other copy:
`bash mirrorrecv/test-mirror-recv.sh /path/to/mirror-recv`. The test
needs no `sshd`; `git` and `systemctl` are stubbed on `PATH` for the
notify and metric checks, and a real push (force, tags, deletions)
goes through the script via a fake SSH command.

The same suite passes unchanged against the Rust binary, which is the
parity proof:

```bash
cargo build -p mirrorrecv
bash mirrorrecv/test-mirror-recv.sh "$(cargo metadata --format-version 1 --no-deps | \
  python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/debug/mirrorrecv"
cargo test -p mirrorrecv
```

`cargo test -p mirrorrecv` runs the unit tests in `src/lib.rs` and the
integration tests in `mirrorrecv/tests/cli.rs`, which replay every
case above (ensure, invalid paths, admit/revoke, the `rw`/`ro`
matrices, the notify/metric stubs, and a real force/prune push)
against the compiled binary.
