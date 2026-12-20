#!/usr/bin/env bash
# The files of a cfrg release, made by the release run (`cidr release build`; the tests ran on the commit):
#   cfrg   one x86_64 Linux (gnu) binary, named cfrg-v<version>-x86_64-unknown-linux-gnu,
# plus the three pinned upstream files of .ci/release-cross.sh (the Forgejo runner for macOS and FreeBSD,
# git-lfs for macOS), which a build clone for those systems needs. The version and the output directory
# come from the release run; promotion adds SHA256SUMS. cfrg-serve is not declared here: cidh releases it.
# cidr 0.1.3 builds bare (it hands over only CIDR_RELEASE_*), so this script obtains its own tools the way
# the references do: cargo/rustc from the runner's PATH, and Go for release-cross.sh from the nixpkgs the
# repository's flake pins (`nix shell --inputs-from . nixpkgs#go`), as the hand-written workflow did. The
# remaining tools (git, file, grep, install) come from PATH as in the references.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
: "${CIDR_RELEASE_PROGRAM:?run by cidr release build}"
[ "$CIDR_RELEASE_PROGRAM" = "cfrg" ] || { echo "CIDR_RELEASE_PROGRAM=$CIDR_RELEASE_PROGRAM names no released program" >&2; exit 1; }
export CARGO_INCREMENTAL=0
# The job's environment may name a shared target directory or a compiler wrapper (the runner slot's cache profile): the release builds
# in its own target directory, with no wrapper, so the binary is where this script copies it from and no cache touches its bytes.
export RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=''
export CFRG_SOURCE_REVISION="${CIDR_RELEASE_COMMIT:-$(git rev-parse HEAD)}"
root=$(git rev-parse --show-toplevel)
cd "$root"
export CARGO_TARGET_DIR="$root/target"
cargo build --release --locked -p cfrg-cli
install -m 0755 "$CARGO_TARGET_DIR/release/cfrg" "$CIDR_RELEASE_DIR/cfrg-v$CIDR_RELEASE_VERSION-x86_64-unknown-linux-gnu"
[ "$(env -i "$CIDR_RELEASE_DIR/cfrg-v$CIDR_RELEASE_VERSION-x86_64-unknown-linux-gnu" --version)" = "cfrg-cli $CIDR_RELEASE_VERSION" ] || { echo "released cfrg --version does not name $CIDR_RELEASE_VERSION" >&2; exit 1; }
nix shell --inputs-from . nixpkgs#go --command bash .ci/release-cross.sh "$CIDR_RELEASE_DIR"
