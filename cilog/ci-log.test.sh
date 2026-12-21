#!/usr/bin/env bash
# Offline tests for cilog/ci-log: bounded-listing guard, credential handling, flags, and output filtering.
set -euo pipefail
dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cilog=$dir/ci-log
tmp=$(mktemp -d)
trap 'rm -r -- "$tmp"' EXIT
fail=0
ok() { echo "  ok    $1"; }
bad() { echo "  FAIL  $1"; fail=1; }

# 1. bounded_listing guard table: 0 = allowed, 1 = refused
cases=(
  "0 actions/runs?head_sha=abc"
  "0 actions/runs?run_number=3&page=1&limit=5"
  "0 actions/runs?page=1&limit=50"
  "0 actions/runs?limit=50&page=2"
  "0 actions/tasks?page=1&limit=100"
  "0 actions/runs/77"
  "0 actions/runs/77/logs"
  "0 commits/abc/statuses"
  "1 actions/runs"
  "1 actions/runs?limit=5"
  "1 actions/tasks"
  "1 actions/tasks?limit=100"
  "1 actions/runs?page=1"
  "1 actions/runs?page=1&limit=101"
  "1 actions/runs?page=1&limit=0"
  "1 actions/runs?status=failure"
)

eval "$(sed -n '/^bounded_listing() {/,/^}/p' "$cilog")"
for c in "${cases[@]}"; do
  want=${c%% *}
  path=${c#* }
  got=0
  bounded_listing "$path" || got=1
  [ "$got" = "$want" ] && ok "bounded_listing $path -> $want" || bad "bounded_listing $path: want $want, got $got"
done

# 2. Stub curl and sops
mkdir "$tmp/bin"
cat > "$tmp/bin/sops" << 'EOF'
#!/bin/sh
echo "stub-sops-token"
EOF
cat > "$tmp/bin/curl" << 'EOF'
#!/usr/bin/env bash
# stub of the forge: records URL, argv, and stdin; answers like Forgejo for one repository
out=
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do [ "${args[i]}" = -o ] && out=${args[i + 1]}; done
url=${args[${#args[@]} - 1]}
echo "$url" >> "$STUB_CALLS"
printf '%s\n' "$@" >> "$STUB_ARGV"
cat >> "$STUB_STDIN"
case $url in
  */actions/tasks\?*) echo '{"workflow_runs":[{"id":10044390,"url":"https://forge.example/o/r/actions/runs/4"}]}' ;;
  */actions/runs\?run_number=4\&*) echo '{"workflow_runs":[{"index_in_repo":4,"id":77}]}' ;;
  */actions/runs\?run_number=8\&*) echo '{"workflow_runs":[{"index_in_repo":8,"id":88}]}' ;;
  */actions/runs\?run_number=9\&*) echo '{"workflow_runs":[{"index_in_repo":9,"id":99}]}' ;;
  */actions/runs\?run_number=*) echo '{"workflow_runs":[]}' ;;
  */actions/runs/77/logs)
    python3 -I -c 'import sys, zipfile; z = zipfile.ZipFile(sys.argv[1], "w"); z.writestr("job.log", "2026-12-10T00:00:00.0000000Z one line\n"); z.close()' "$out"
    ;;
  */actions/runs/88/logs)
    python3 -I -c '
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1], "w")
z.writestr("alpha.log", "2026-12-10T00:00:01.0000000Z \x1b[31malpha first\x1b[0m\n2026-12-10T00:00:02.0000000Z alpha second\n")
z.writestr("beta.log", "2026-12-10T00:00:03.0000000Z beta first\n2026-12-10T00:00:04.0000000Z \x1b[32mbeta second\x1b[0m\n")
z.close()
' "$out"
    ;;
  */actions/runs/99/logs)
    exit 22
    ;;
  *) echo "stub curl: unexpected $url" >&2; exit 22 ;;
esac
EOF
chmod +x "$tmp/bin/sops" "$tmp/bin/curl"

export STUB_CALLS=$tmp/calls
export STUB_ARGV=$tmp/argv
export STUB_STDIN=$tmp/stdin

reset_stubs() {
  : > "$STUB_CALLS"
  : > "$STUB_ARGV"
  : > "$STUB_STDIN"
}

calls_bounded() { # every recorded URL is a bounded listing or not a listing
  local u path
  while IFS= read -r u; do
    path=${u#*/api/v1/repos/o/r/}
    bounded_listing "$path" || { echo "        unbounded: $path"; return 1; }
  done < "$STUB_CALLS"
}

run_log() {
  reset_stubs
  env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
    PATH="$tmp/bin:$PATH" CI_LOG_FORGE="https://forge.example" CI_LOG_SECRET=/dev/null \
    bash "$cilog" o/r "$@" 2> "$tmp/err"
}

# 3. Core bounded-listing and lookup tests (ported from forge-listing-bounds.test.sh group 2)
if out=$(run_log 4) && [ "$out" = "one line" ]; then ok "ci-log o/r 4 prints the log"; else bad "ci-log o/r 4: $out $(cat "$tmp/err")"; fi
[ "$(wc -l < "$STUB_CALLS")" = 2 ] && calls_bounded && ok "a run number is one filtered call and the log" || bad "calls for a run number: $(cat "$STUB_CALLS")"

if out=$(run_log 10044390) && [ "$out" = "one line" ]; then ok "ci-log o/r <task id> prints the log"; else bad "ci-log o/r <task id>: $out $(cat "$tmp/err")"; fi
[ "$(wc -l < "$STUB_CALLS")" = 3 ] && calls_bounded && ok "a task id is one page of tasks, one filtered call and the log" || bad "calls for a task id: $(cat "$STUB_CALLS")"

rc=0; out=$(run_log 5) || rc=$?
[ "$rc" = 1 ] && grep -q 'run 5 of o/r not found' "$tmp/err" && ok "an unknown run is reported" || bad "unknown run: rc $rc, $(cat "$tmp/err")"
[ "$(wc -l < "$STUB_CALLS")" = 1 ] && calls_bounded && ok "an unknown run costs ONE filtered call, no walk through pages" || bad "calls for an unknown run: $(cat "$STUB_CALLS")"

rc=0; out=$(run_log 10099999) || rc=$?
[ "$rc" = 1 ] && grep -q 'task 10099999 is not among the newest 100 tasks of o/r' "$tmp/err" && [ "$(wc -l < "$STUB_CALLS")" = 1 ] && calls_bounded \
  && ok "an unknown task id fails after one bounded tasks call" || bad "unknown task id: rc $rc, $(cat "$tmp/err")"

# 4. --help / -h
reset_stubs
if out=$(env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET PATH="$tmp/bin:$PATH" bash "$cilog" --help 2>"$tmp/err") \
  && [[ $out == usage:\ ci-log* ]] && [ ! -s "$STUB_CALLS" ]; then
  ok "--help prints usage and exits 0 without calling curl"
else
  bad "--help failed: $out $(cat "$tmp/err")"
fi

reset_stubs
if out=$(env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET PATH="$tmp/bin:$PATH" bash "$cilog" -h 2>"$tmp/err") \
  && [[ $out == usage:\ ci-log* ]] && [ ! -s "$STUB_CALLS" ]; then
  ok "-h prints usage and exits 0 without calling curl"
else
  bad "-h failed: $out $(cat "$tmp/err")"
fi

# 5. Missing CI_LOG_FORGE -> exit 2 without calling curl
reset_stubs
rc=0
env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
  PATH="$tmp/bin:$PATH" CI_LOG_TOKEN="tok" bash "$cilog" o/r 4 >"$tmp/out" 2>"$tmp/err" || rc=$?
if [ "$rc" = 2 ] && grep -q 'forge URL required' "$tmp/err" && [ ! -s "$STUB_CALLS" ]; then
  ok "missing CI_LOG_FORGE exits 2 without calling curl"
else
  bad "missing CI_LOG_FORGE: rc=$rc err=$(cat "$tmp/err") calls=$(cat "$STUB_CALLS")"
fi

# 6. --forge flag strips trailing slash and overrides missing CI_LOG_FORGE
reset_stubs
if out=$(env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
  PATH="$tmp/bin:$PATH" CI_LOG_TOKEN="tok" bash "$cilog" --forge "https://forge.example///" o/r 4 2>"$tmp/err") \
  && [ "$out" = "one line" ] \
  && grep -qx 'https://forge.example/api/v1/repos/o/r/actions/runs?run_number=4&page=1&limit=5' "$STUB_CALLS"; then
  ok "--forge strips trailing slashes and reaches expected URL"
else
  bad "--forge flag failed: out=$out calls=$(cat "$STUB_CALLS") err=$(cat "$tmp/err")"
fi

# 7. Missing credentials -> exit 2 without calling curl
reset_stubs
rc=0
env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
  PATH="$tmp/bin:$PATH" CI_LOG_FORGE="https://forge.example" bash "$cilog" o/r 4 >"$tmp/out" 2>"$tmp/err" || rc=$?
if [ "$rc" = 2 ] && grep -q 'credentials required' "$tmp/err" && [ ! -s "$STUB_CALLS" ]; then
  ok "missing credentials exits 2 without calling curl"
else
  bad "missing credentials: rc=$rc err=$(cat "$tmp/err") calls=$(cat "$STUB_CALLS")"
fi

# 8. Credential sources: CI_LOG_TOKEN, CI_LOG_TOKEN_FILE, CI_LOG_SECRET -> stdin only, never argv
reset_stubs
if out=$(env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
  PATH="$tmp/bin:$PATH" CI_LOG_FORGE="https://forge.example" CI_LOG_TOKEN="tok-from-env" \
  bash "$cilog" o/r 4 2>"$tmp/err") \
  && [ "$out" = "one line" ] \
  && grep -qx 'header = "Authorization: token tok-from-env"' "$STUB_STDIN" \
  && ! grep -q 'tok-from-env' "$STUB_ARGV"; then
  ok "CI_LOG_TOKEN passes token on curl stdin and never in argv"
else
  bad "CI_LOG_TOKEN check failed: stdin=$(cat "$STUB_STDIN") argv=$(cat "$STUB_ARGV")"
fi

printf 'tok-from-file\nignored-second-line\n' > "$tmp/token-file"
reset_stubs
if out=$(env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
  PATH="$tmp/bin:$PATH" CI_LOG_FORGE="https://forge.example" CI_LOG_TOKEN_FILE="$tmp/token-file" \
  bash "$cilog" o/r 4 2>"$tmp/err") \
  && [ "$out" = "one line" ] \
  && grep -qx 'header = "Authorization: token tok-from-file"' "$STUB_STDIN" \
  && ! grep -q 'tok-from-file' "$STUB_ARGV" \
  && ! grep -q 'ignored-second-line' "$STUB_STDIN"; then
  ok "CI_LOG_TOKEN_FILE reads first line, passes token on curl stdin, never in argv"
else
  bad "CI_LOG_TOKEN_FILE check failed: stdin=$(cat "$STUB_STDIN") argv=$(cat "$STUB_ARGV")"
fi

printf 'tok-no-newline' > "$tmp/token-file-nonl"
reset_stubs
if out=$(env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
  PATH="$tmp/bin:$PATH" CI_LOG_FORGE="https://forge.example" CI_LOG_TOKEN_FILE="$tmp/token-file-nonl" \
  bash "$cilog" o/r 4 2>"$tmp/err") \
  && [ "$out" = "one line" ] \
  && grep -qx 'header = "Authorization: token tok-no-newline"' "$STUB_STDIN" \
  && ! grep -q 'tok-no-newline' "$STUB_ARGV"; then
  ok "CI_LOG_TOKEN_FILE handles file without trailing newline"
else
  bad "CI_LOG_TOKEN_FILE (no newline) check failed"
fi

reset_stubs
if out=$(env -u CI_LOG_FORGE -u CI_LOG_TOKEN -u CI_LOG_TOKEN_FILE -u CI_LOG_SECRET \
  PATH="$tmp/bin:$PATH" CI_LOG_FORGE="https://forge.example" CI_LOG_SECRET="/dev/null" \
  bash "$cilog" o/r 4 2>"$tmp/err") \
  && [ "$out" = "one line" ] \
  && grep -qx 'header = "Authorization: token stub-sops-token"' "$STUB_STDIN" \
  && ! grep -q 'stub-sops-token' "$STUB_ARGV"; then
  ok "CI_LOG_SECRET (via sops) passes token on curl stdin and never in argv"
else
  bad "CI_LOG_SECRET check failed: stdin=$(cat "$STUB_STDIN") argv=$(cat "$STUB_ARGV")"
fi

# 9. Multi-job zip, --job, --tail, --raw
want_multi=$'=== job: alpha.log\nalpha first\nalpha second\n=== job: beta.log\nbeta first\nbeta second'
if out=$(run_log 8) && [ "$out" = "$want_multi" ]; then
  ok "multi-job zip prints === job: headers and strips timestamps/ANSI"
else
  bad "multi-job zip mismatch: got=[$out]"
fi

want_job=$'alpha first\nalpha second'
if out=$(run_log 8 --job alpha) && [ "$out" = "$want_job" ]; then
  ok "--job selects one job without headers"
else
  bad "--job mismatch: got=[$out]"
fi

want_tail=$'=== job: alpha.log\nalpha second\n=== job: beta.log\nbeta second'
if out=$(run_log 8 --tail 1) && [ "$out" = "$want_tail" ]; then
  ok "--tail limits lines per job"
else
  bad "--tail mismatch: got=[$out]"
fi

want_job_tail='alpha second'
if out=$(run_log 8 --job alpha --tail 1) && [ "$out" = "$want_job_tail" ]; then
  ok "--job + --tail combined"
else
  bad "--job + --tail mismatch: got=[$out]"
fi

want_raw=$'2026-12-10T00:00:01.0000000Z \033[31malpha first\033[0m\n2026-12-10T00:00:02.0000000Z alpha second'
if out=$(run_log 8 --job alpha --raw) && [ "$out" = "$want_raw" ]; then
  ok "--raw preserves timestamps and ANSI colour codes"
else
  bad "--raw mismatch: got=[$out]"
fi

# 10. Expired / 404 log error
rc=0; out=$(run_log 9) || rc=$?
if [ "$rc" = 1 ] && grep -q 'the forge has no log for run 99 (expired or not started)' "$tmp/err"; then
  ok "expired/404 log exits 1 with clear error"
else
  bad "expired/404 log: rc=$rc err=$(cat "$tmp/err")"
fi

[ "$fail" = 0 ] && echo "ci-log.test.sh: all checks passed" || { echo "ci-log.test.sh: FAILED"; exit 1; }
