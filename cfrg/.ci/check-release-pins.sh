#!/usr/bin/env bash
# release-pins: the three upstream names declared in .ci/release.toml must equal the names
# .ci/release-cross.sh's pins produce (RUNNER_VERSION, LFS_VERSION and its triples). Fails with a clear line per drift.
set -euo pipefail
set -f # word splitting of the build lines below must not glob-expand their patterns
root=$(cd "$(dirname "$0")/.." && pwd)
rel="$root/../.ci/release.toml"
cross="$root/.ci/release-cross.sh"
pin() { sed -n "s/^$1=//p" "$cross" | head -n 1; }
runner_version=$(pin RUNNER_VERSION)
lfs_version=$(pin LFS_VERSION)
[ -n "$runner_version" ] || { echo "release-pins: RUNNER_VERSION not found in .ci/release-cross.sh" >&2; exit 1; }
[ -n "$lfs_version" ] || { echo "release-pins: LFS_VERSION not found in .ci/release-cross.sh" >&2; exit 1; }
# Each `build` line of release-cross.sh is: build <module> <version-var> <goos> <goarch> <ldflags> <bin> <name> <triple> <kind>
expected=()
while IFS= read -r line; do
  set -- $line
  name=$8 triple=$9 var=$3
  case "$var" in
    *RUNNER_VERSION*) version=$runner_version ;;
    *LFS_VERSION*) version=$lfs_version ;;
    *) echo "release-pins: cannot tell the version pin of '$line' in .ci/release-cross.sh" >&2; exit 1 ;;
  esac
  expected+=("$name-v$version-$triple")
done < <(grep '^build ' "$cross")
[ "${#expected[@]}" -eq 3 ] || { echo "release-pins: expected 3 build lines in .ci/release-cross.sh, found ${#expected[@]}" >&2; exit 1; }
fail=0
for name in "${expected[@]}"; do
  if ! grep -qF "{ upstream = \"$name\" }" "$rel"; then
    echo "release-pins: .ci/release.toml does not declare upstream \"$name\" produced by .ci/release-cross.sh (RUNNER_VERSION=$runner_version, LFS_VERSION=$lfs_version)" >&2
    fail=1
  fi
done
for name in $(grep -o 'upstream = "[^"]*"' "$rel" | sed 's/upstream = "//; s/"//' ); do
  case " ${expected[*]} " in
    *" $name "*) ;;
    *) echo "release-pins: .ci/release.toml declares upstream \"$name\" but .ci/release-cross.sh pins produce: ${expected[*]}" >&2; fail=1 ;;
  esac
done
exit $fail
