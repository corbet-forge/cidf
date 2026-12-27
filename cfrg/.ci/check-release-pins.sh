#!/usr/bin/env bash
# release-pins: the files .ci/release-cross.sh builds are declared in .ci/release.toml, by the program's own release line
# (<name>-v{version}-<triple>) and, as long as the cfrg release carries them too, as cfrg's upstream names at the pinned versions
# (<name>/package.json). Fails with a clear line per drift.
set -euo pipefail
set -f # word splitting of the build lines below must not glob-expand their patterns
root=$(cd "$(dirname "$0")/.." && pwd)
rel="$root/../.ci/release.toml"
cross="$root/.ci/release-cross.sh"
pin() { sed -n 's/^ *"version": *"\([0-9][0-9.]*\)".*/\1/p' "$root/../$1/package.json"; }
runner_version=$(pin forgejo-runner)
lfs_version=$(pin git-lfs)
[ -n "$runner_version" ] || { echo "release-pins: forgejo-runner/package.json names no version" >&2; exit 1; }
[ -n "$lfs_version" ] || { echo "release-pins: git-lfs/package.json names no version" >&2; exit 1; }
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
  if ! grep -qF "\"$name-v{version}-$triple\"" "$rel"; then
    echo "release-pins: .ci/release.toml declares no \"$name-v{version}-$triple\" for the release line of $name" >&2
    exit 1
  fi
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
# Nothing of a release line is declared that the script does not build.
for name in $(grep -oE '"(forgejo-runner|git-lfs)-v\{version\}-[A-Za-z0-9_-]+"' "$rel" | tr -d '"'); do
  program=${name%-v\{version\}-*} triple=${name#*-v\{version\}-}
  grep -qE "^build .* $program $triple " "$cross" \
    || { echo "release-pins: .ci/release.toml declares $name, which .ci/release-cross.sh does not build" >&2; fail=1; }
done
exit $fail
