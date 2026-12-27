#!/usr/bin/env bash
# The files of a cidf release, made by the release run (`cidr release build`; the tests ran on the commit):
#   cgpr       keeps identical clone trees on two machines in step without ever committing, merging or pushing
#   cilog      the Rust Forgejo Actions log reader beside the shell `ci-log` helper
#   mirrorrecv the Rust git-mirror forced command beside the shell `mirror-recv` helper
# cfrg (cfrg/.ci/release-build.sh): one x86_64 Linux (gnu) binary and three pinned upstream files.
# forgejo-runner and git-lfs: the pinned upstream files of one program, cross-built unmodified (cfrg/.ci/release-cross.sh), on a release
# line of their own whose version is the upstream one.
# Each other file is one static x86_64 Linux binary (musl, linked by the toolchain's own rust-lld), named <program>-v<version>-x86_64-unknown-linux-musl.
# The version and the output directory come from the release run; promotion adds SHA256SUMS.
set -euo pipefail
: "${CIDR_RELEASE_DIR:?run by cidr release build}"
: "${CIDR_RELEASE_VERSION:?run by cidr release build}"
: "${CIDR_RELEASE_PROGRAM:?run by cidr release build}"
# cfrg has a workspace, a target and further files of its own.
if [ "$CIDR_RELEASE_PROGRAM" = cfrg ]; then exec bash "$(git rev-parse --show-toplevel)/cfrg/.ci/release-build.sh"; fi
case "$CIDR_RELEASE_PROGRAM" in
  forgejo-runner|git-lfs)
    root=$(git rev-parse --show-toplevel)
    grep -qF "\"version\": \"$CIDR_RELEASE_VERSION\"" "$root/$CIDR_RELEASE_PROGRAM/package.json" \
      || { echo "$CIDR_RELEASE_PROGRAM/package.json does not say version $CIDR_RELEASE_VERSION" >&2; exit 1; }
    cd "$root/cfrg"
    exec nix shell --inputs-from . nixpkgs#go --command bash .ci/release-cross.sh "$CIDR_RELEASE_DIR" "$CIDR_RELEASE_PROGRAM" ;;
esac
target=x86_64-unknown-linux-musl
# The released programs, as directory:package:binary (every package of the list must say the release's version).
# cidr hands one program per build (`CIDR_RELEASE_PROGRAM` is that program's name in .ci/release.toml); only it is built.
all_programs=(cgpr:cgpr:cgpr cilog:cilog:cilog mirrorrecv:mirrorrecv:mirrorrecv)
programs=()
for program in "${all_programs[@]}"; do
  [ "${program%%:*}" = "$CIDR_RELEASE_PROGRAM" ] && programs+=("$program")
done
[ "${#programs[@]}" -eq 1 ] || { echo "CIDR_RELEASE_PROGRAM=$CIDR_RELEASE_PROGRAM names no released program" >&2; exit 1; }
root=$(git rev-parse --show-toplevel)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git -C "$root" archive HEAD | tar -x -C "$work"
export CARGO_TARGET_DIR="$work/target"
# No compiler cache, wrapper or incremental setting of the job's environment may touch the release's bytes: the same commit must
# give the same file on any machine (a rebuild by a reviewer compares the checksum).
export RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER=''
# The runner slot's cache profile sets CARGO_INCREMENTAL=1, which lays the code out differently: the release is never incremental.
export CARGO_INCREMENTAL=0

# The locked sources are fetched first, so that every directory the build reads from exists when the path prefixes are listed below
# (a cargo home that has never built this tree holds none of them yet, and its paths would stay in the binary).
(cd "$work" && cargo fetch --locked --target "$target")

sysroot=$(rustc --print sysroot)
host=$(rustc -vV | sed -n 's/^host: //p')
cargo_home=${CARGO_HOME:-$HOME/.cargo}
# Build paths end up in panic messages: map every local prefix to a neutral one, so the binary names no machine.
remap=(--remap-path-prefix="$work=/src" --remap-path-prefix="$sysroot=/rustc")
for src in "$cargo_home"/registry/src/*/ "$cargo_home"/git/checkouts/; do
  [ -d "$src" ] && remap+=(--remap-path-prefix="${src%/}=/cargo")
done
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$sysroot/lib/rustlib/$host/bin/rust-lld"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C linker-flavor=ld.lld -C target-feature=+crt-static -C strip=symbols ${remap[*]}"

for program in "${programs[@]}"; do
  dir=${program%%:*}
  grep -q "^version = \"$CIDR_RELEASE_VERSION\"$" "$work/$dir/Cargo.toml" \
    || { echo "$dir/Cargo.toml does not say version $CIDR_RELEASE_VERSION" >&2; exit 1; }
done
# The toolchain is part of what the checksum means: say which one made these files.
rustc -vV >&2
cd "$work"
packages=()
for program in "${programs[@]}"; do rest=${program#*:}; packages+=(-p "${rest%%:*}"); done
cargo build --locked --release --target "$target" "${packages[@]}"
for program in "${programs[@]}"; do
  bin=${program##*:}
  if [ "$bin" = "cgpr" ]; then
    [ "$(env -i "$CARGO_TARGET_DIR/$target/release/$bin" --version)" = "cgpr $CIDR_RELEASE_VERSION" ] \
      || { echo "cgpr --version does not say cgpr $CIDR_RELEASE_VERSION" >&2; exit 1; }
  fi
  out="$CIDR_RELEASE_DIR/$bin-v${CIDR_RELEASE_VERSION}-$target"
  install -m 0755 "$CARGO_TARGET_DIR/$target/release/$bin" "$out"
  # A release binary must be static and carry no build path.
  file -b "$out" | grep -q 'static' || { echo "$out is not statically linked: $(file -b "$out")" >&2; exit 1; }
  if grep -a -q -E "$work|$cargo_home|$sysroot" "$out"; then echo "a build path is left in $out" >&2; exit 1; fi
  # It starts and ends by itself when asked for help with an empty environment (only PATH, which a program that runs git or another
  # tool needs to find it): a status of its own (a usage text, an error, a failed git call), never 124 (still running), 126 or 127
  # (not executable) or a signal (129 and up). A daemon given no secret file stops at once; nothing here may stay running or
  # reach a network.
  set +e
  timeout 20 env -i PATH="$PATH" SECRET_FILE=/nonexistent "$out" --help </dev/null >/dev/null 2>&1; rc=$?
  set -e
  if [ "$rc" -eq 124 ] || [ "$rc" -eq 126 ] || [ "$rc" -eq 127 ] || [ "$rc" -ge 129 ]; then echo "$out does not start as expected (status $rc)" >&2; exit 1; fi
done
