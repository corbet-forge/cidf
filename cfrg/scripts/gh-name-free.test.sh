#!/usr/bin/env bash
# gh-name-free with a stand-in for curl.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dir=$(mktemp -d); trap 'rm -rf "${dir:?}"' EXIT
cat > "$dir/curl" <<'SH'
#!/bin/sh
for a; do url=$a; done
case " $* " in *" -w "*) case $url in */free) printf 404 ;; */taken) printf 200 ;; *) printf 403 ;; esac ;; *) echo '  "type": "User",' ;; esac
SH
chmod +x "$dir/curl"
out=$(PATH="$dir:$PATH" bash "$here/gh-name-free" free taken other)
fail=0
for want in 'free .*FREE' 'taken .*taken (User)' 'other .*rate-limited'; do grep -q "$want" <<< "$out" && echo "ok   $want" || { echo "FAIL $want"; fail=1; }; done
if bash "$here/gh-name-free" > /dev/null 2>&1; then echo "FAIL no usage error"; fail=1; else echo "ok   usage error"; fi
exit "$fail"
