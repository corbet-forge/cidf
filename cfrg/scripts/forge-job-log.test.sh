#!/usr/bin/env bash
# forge-job-log.test.sh: forge-job-log sends its token only to the declared forge. Offline: sops, curl and kubectl are stand-ins
# on PATH that record their calls; no secret is read and nothing leaves the machine. Exit 0 when every case passes.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tool=${FORGE_JOB_LOG_TOOL:-$here/forge-job-log}
dir=$(mktemp -d); trap 'rm -rf "${dir:?}"' EXIT
mkdir -p "$dir/bin"
cat > "$dir/bin/sops" <<SH
#!/bin/sh
echo "\$*" >> "$dir/sops.log"
case "\$*" in *api_url*) echo https://forge.example/api/v1 ;; *api_token*) echo marker-token ;; *) exit 1 ;; esac
SH
cat > "$dir/bin/curl" <<SH
#!/bin/sh
cat > "$dir/curl.stdin"; echo "\$*" >> "$dir/curl.log"
echo '{"workflow_runs":[{"id":10351500,"run_number":7,"name":"verify"}]}'
SH
cat > "$dir/bin/kubectl" <<SH
#!/bin/sh
echo "\$*" >> "$dir/kubectl.log"
case "\$*" in *"get pods"*) echo pod/forgejo-abc12-def34 ;; *) if [ -n "\${STUB_EMPTY_LOG:-}" ]; then exit 0; fi; if [ -n "\${STUB_NO_LOG:-}" ]; then echo "forge-job-log: no log object for task 1 (stub)" >&2; exit 3; fi; echo "log text" ;; esac
SH
cat > "$dir/bin/zstd" <<'SH'
#!/bin/sh
cat
SH
chmod +x "$dir/bin/"*
export PATH="$dir/bin:$PATH"
export FORGE_TOKEN_SOPS="$dir/forge.yml" FORGE_KUBE_CONTEXT=stub
unset FORGE_API
fail=0
ok() { echo "ok   $1"; }; bad() { echo "FAIL $1"; fail=1; }
rc=0; FORGE_API=http://127.0.0.1:1/api/v1 "$tool" o/r 7 < /dev/null > /dev/null 2> "$dir/err" || rc=$?
[ "$rc" -eq 2 ] && grep -q "only to the declared forge" "$dir/err" && ok "a FORGE_API other than the declared forge is refused" || bad "a foreign FORGE_API was not refused (exit $rc)"
grep -q api_token "$dir/sops.log" 2> /dev/null && bad "the token was decrypted before the refusal" || ok "the refusal comes before the token is decrypted"
[ -e "$dir/curl.log" ] && bad "a request went out to the foreign address" || ok "no request went out"
rm -f "$dir/sops.log"
rc=0; out=$("$tool" o/r 7 < /dev/null 2> "$dir/err") || rc=$?
[ "$rc" -eq 0 ] && [ "$out" = "log text" ] && ok "the declared forge is used by default" || bad "the default run failed (exit $rc): $(cat "$dir/err")"
grep -q "https://forge.example/api/v1/repos/o/r/actions/tasks" "$dir/curl.log" && ok "the request goes to the declared forge" || bad "the request went elsewhere: $(cat "$dir/curl.log")"
grep -q marker-token "$dir/curl.log" && bad "the token was on curl's command line" || ok "the token is not on curl's command line"
grep -q "Authorization: token marker-token" "$dir/curl.stdin" && ok "curl reads the header from its standard input" || bad "the header did not reach curl"
# a number that is neither a run number nor a task with a log: exit 3, the run-id hint, no zstd noise
cat > "$dir/bin/zstd" <<'SH'
#!/bin/sh
echo "zstd: unexpected end of file" >&2; cat
SH
rc=0; STUB_NO_LOG=1 "$tool" o/r 10566300 < /dev/null > "$dir/out" 2> "$dir/err" || rc=$?
[ "$rc" -eq 3 ] && grep -q "RUN id" "$dir/err" && ok "an id without a log gets the run-id hint and exit 3" || bad "no hint for an id without a log (exit $rc): $(cat "$dir/err")"
grep -q "zstd" "$dir/err" && bad "zstd noise reached the user" || ok "no zstd noise"
rc=0; STUB_NO_LOG=1 "$tool" o/r 7 < /dev/null > /dev/null 2> "$dir/err" || rc=$?
[ "$rc" -eq 3 ] && ! grep -q "RUN id" "$dir/err" && ok "a known run number gets no run-id hint" || bad "a run number got the hint or wrong exit ($rc)"
rc=0; STUB_EMPTY_LOG=1 "$tool" o/r 7 < /dev/null > /dev/null 2> "$dir/err" || rc=$?
[ "$rc" -eq 1 ] && grep -q "is empty" "$dir/err" && ok "an empty log object says so (exit 1)" || bad "an empty log was silent or wrong (exit $rc): $(cat "$dir/err")"
exit "$fail"
