#!/usr/bin/env bash
# The files of a cfrg release, made by the release run (`cidr release build`; the tests ran on the commit) through .ci/release-build.sh
# of the repository, which runs this script for the program cfrg:
#   cfrg   one x86_64 Linux (gnu) binary, named cfrg-v<version>-x86_64-unknown-linux-gnu,
# plus the three pinned upstream files of .ci/release-cross.sh (the Forgejo runner for macOS and FreeBSD,
# git-lfs for macOS), which a build clone for those systems needs. The version and the output directory
# come from the release run; promotion adds SHA256SUMS. cfrg-serve is not declared here: cidh releases it.
# cfrg/ is a workspace of its own beside the crates of the repository it is built from.
# cidr 0.1.3 builds bare (it hands over only CIDR_RELEASE_*), so this script obtains its own tools the way
# the references do: cargo/rustc from the runner's PATH, and Go for release-cross.sh from the nixpkgs the
# cfrg/flake.nix pins (`nix shell --inputs-from . nixpkgs#go`), as the hand-written workflow did. The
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
# cfrg/ is a workspace of its own that takes ../cglb, ../cghb, ... from outside its root, and cargo puts the ABSOLUTE path of
# such a dependency into the identity of the crate and of all that depends on it: the same commit built in another folder is
# another file, whatever --remap-path-prefix says. So the committed tree is compiled at ONE path, wherever the checkout lies.
src=/tmp/cfrg-release-source
exec 9>"$src.lock"
flock 9
rm -rf "$src"
mkdir "$src"
work=
trap 'rm -rf "$src" ${work:+"$work"}' EXIT
git -C "$root" archive HEAD | tar -x -C "$src"
cd "$src/cfrg"
# The same commit must give the same file on any machine, and the public file names none: the build has its own
# target directory and maps every local path prefix to a neutral one.
unset CARGO_BUILD_TARGET CARGO_ENCODED_RUSTFLAGS CARGO_BUILD_RUSTFLAGS RUSTFLAGS
work=$(mktemp -d)
export CARGO_TARGET_DIR="$work/target"
# The locked sources are fetched first, so that every directory the build reads from exists when the prefixes are listed.
cargo fetch --locked --target x86_64-unknown-linux-gnu
sysroot=$(rustc --print sysroot)
cargo_home=${CARGO_HOME:-$HOME/.cargo}
remap=(--remap-path-prefix="$src=/src" --remap-path-prefix="$work=/build" --remap-path-prefix="$sysroot=/rustc")
for dir in "$cargo_home"/registry/src/*/ "$cargo_home"/git/checkouts/; do
  [ -d "$dir" ] && remap+=(--remap-path-prefix="${dir%/}=/cargo")
done
# With the rust-src component installed rustc names the standard library by its local path, without it by
# /rustc/<commit>: map the one to the other (the last matching prefix wins).
remap+=(--remap-path-prefix="$sysroot/lib/rustlib/src/rust=/rustc/$(rustc -vV | sed -n 's/^commit-hash: //p')")
# Added to the target flags the job has, which stay: RUSTFLAGS would replace them.
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS:-} ${remap[*]}"
# The C code of the build (aws-lc, ring) records source paths too.
cmap="-ffile-prefix-map=$src=/src -ffile-prefix-map=$work=/build -ffile-prefix-map=$cargo_home=/cargo"
export CFLAGS_x86_64_unknown_linux_gnu="${CFLAGS_x86_64_unknown_linux_gnu:-} $cmap"
export CXXFLAGS_x86_64_unknown_linux_gnu="${CXXFLAGS_x86_64_unknown_linux_gnu:-} $cmap"
rustc -vV >&2
cargo build --release --locked -p cfrg-cli
install -m 0755 "$CARGO_TARGET_DIR/release/cfrg" "$CIDR_RELEASE_DIR/cfrg-v$CIDR_RELEASE_VERSION-x86_64-unknown-linux-gnu"
# A build path left in the file is refused, never published.
if grep -a -q -F -e "$root/" -e "$src/" -e "$work/" -e "$cargo_home/" -e "$sysroot/" -e "$HOME/" "$CIDR_RELEASE_DIR/cfrg-v$CIDR_RELEASE_VERSION-x86_64-unknown-linux-gnu"; then
  echo "a build path is left in the released cfrg" >&2
  exit 1
fi
[ "$(env -i "$CIDR_RELEASE_DIR/cfrg-v$CIDR_RELEASE_VERSION-x86_64-unknown-linux-gnu" --version)" = "cfrg-cli $CIDR_RELEASE_VERSION" ] || { echo "released cfrg --version does not name $CIDR_RELEASE_VERSION" >&2; exit 1; }
cd "$root/cfrg"
nix shell --inputs-from . nixpkgs#go --command bash .ci/release-cross.sh "$CIDR_RELEASE_DIR"
