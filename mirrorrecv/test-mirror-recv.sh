#!/usr/bin/env bash
# Behaviour test of mirror-recv: the admin channel, the key file and the two key modes, with no sshd.
# Usage: test-mirror-recv.sh [/path/to/mirror-recv]
set -euo pipefail
recv=$(realpath "${1:-$(dirname "$(realpath "$0")")/mirror-recv}")
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
export MIRROR_ROOT=$work/tree MIRROR_KEYS=$work/keys MIRROR_COMMAND=/run/current-system/sw/bin/mirror-recv MIRROR_FROM='10.0.0.1,10.0.0.2'
mkdir -p "$MIRROR_ROOT"
pass=0
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { pass=$((pass + 1)); }
[[ $("$recv" --help) == *'Usage: mirror-recv'* ]] || fail "--help"; ok
[[ $("$recv" -h) == *'Usage: mirror-recv'* ]] || fail "-h"; ok
admin() { printf '%s\n' "$@" | "$recv" admin; }
expect_admin() { # expect_admin 'answer prefix' command...
  local want=$1 got
  shift
  got=$(printf '%s\n' "$@" | "$recv" admin 2>&1) || true
  [[ $got == "$want"* ]] || fail "'$*' answered '$got', wanted '$want'"
  ok
}

# ensure: the repository, the twin, HEAD; the twin is reported once
[[ $(admin 'ensure org/repo trunk 1') == 'ok wiki-created' ]] || fail "first ensure"; ok
[[ $(admin 'ensure org/repo trunk 1') == ok ]] || fail "second ensure"; ok
[[ $(git -C "$MIRROR_ROOT/org/repo.git" symbolic-ref HEAD) == refs/heads/trunk ]] || fail "HEAD"; ok
[[ -d $MIRROR_ROOT/org/repo.wiki.git ]] || fail "twin"; ok
[[ $(git -C "$MIRROR_ROOT/org/repo.git" config receive.denyDeletes) == false ]] || fail "denyDeletes"; ok
[[ ! -e $MIRROR_ROOT/org/repo.git/hooks ]] || fail "hooks"; ok
[[ $(git -C "$MIRROR_ROOT/org/repo.git" config gc.pruneExpire) == never && $(git -C "$MIRROR_ROOT/org/repo.wiki.git" config gc.pruneExpire) == never ]] || fail "gc must never prune"; ok
[[ $(git -C "$MIRROR_ROOT/org/repo.git" config repack.writeBitmaps) == true ]] || fail "repacks write bitmaps"; ok
git -C "$MIRROR_ROOT/org/repo.git" config --unset gc.pruneExpire
admin 'ensure org/repo trunk 1' >/dev/null
[[ $(git -C "$MIRROR_ROOT/org/repo.git" config gc.pruneExpire) == never ]] || fail "ensure must restore the settings of an existing repository"; ok
[[ $(admin 'ensure org/plain main 0') == ok && ! -e $MIRROR_ROOT/org/plain.wiki.git ]] || fail "no twin without a wiki"; ok
[[ $(admin 'ensure org/.github main 0') == ok ]] || fail "dot repository"; ok

# the paths that must never get through
for bad in '../etc main 0' 'Org/repo main 0' 'org/repo.git main 0' 'org/repo.wiki main 0' 'org/.. main 0' './x main 0' 'a/b/c main 0' '/abs/x main 0' 'org/x;id main 0' 'org/x main; 0' 'org/x main 2' 'org/x main'; do
  expect_admin err "ensure $bad"
done
[[ ! -e $work/etc && ! -e $MIRROR_ROOT/etc ]] || fail "escaped the root"; ok
expect_admin 'err unknown command' 'rm org/repo'

# admit: one tagged line per path, exact replacement, other lines untouched
key1='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOne1111111111111111111111111111111111111111'
key2='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITwo22222222222222222222222222222222222222222'
admin 'ensure org/a.b main 0' 'ensure org/axb main 0' >/dev/null
[[ $(admin "admit org/a.b $key1") == ok ]] || fail "admit"; ok
[[ $(admin "admit org/axb $key2") == ok ]] || fail "admit 2"; ok
[[ $(admin "admit org/a.b $key2") == ok ]] || fail "re-admit"; ok
[[ $(wc -l <"$MIRROR_KEYS") -eq 2 ]] || fail "one line per path"; ok
grep -q "$key2 cfrg-mirror org/a.b\$" "$MIRROR_KEYS" || fail "replaced"; ok
grep -q "$key2 cfrg-mirror org/axb\$" "$MIRROR_KEYS" || fail "the pattern-like neighbour was touched"; ok
grep -q '^restrict,from="10.0.0.1,10.0.0.2",command="/run/current-system/sw/bin/mirror-recv rw org/a.b" ' "$MIRROR_KEYS" || fail "line options"; ok
[[ $(stat -c %a "$MIRROR_KEYS") == 600 ]] || fail "keys mode"; ok
expect_admin err "admit org/a.b ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ"
expect_admin err "admit org/a.b ssh-ed25519 AAAA\"; command=\"id"
expect_admin err "admit org/missing $key1"
[[ $(admin 'revoke org/a.b') == ok && $(wc -l <"$MIRROR_KEYS") -eq 1 ]] || fail "revoke"; ok
grep -q 'org/axb$' "$MIRROR_KEYS" || fail "revoke removed the neighbour"; ok

# the key modes: rw serves only receive-pack of its own repository (and twin), ro only upload-pack
[[ $(SSH_ORIGINAL_COMMAND="git-receive-pack '/org/repo.git'" "$recv" rw org/repo </dev/null 2>/dev/null | head -c 4 | wc -c) -eq 4 ]] || fail "rw receive-pack advertises"; ok
for denied in "git-receive-pack '/org/other.git'" "git-receive-pack '/org/repo.git/../plain.git'" "git-upload-pack '/org/repo.git'" "sh -c id" "git-receive-pack '/org/repo.git' ; id" "git-receive-pack '/../etc.git'" "git-receive-pack '/org/repo'"; do
  if SSH_ORIGINAL_COMMAND=$denied "$recv" rw org/repo </dev/null >/dev/null 2>&1; then fail "rw served: $denied"; fi
  ok
done
[[ $(SSH_ORIGINAL_COMMAND="git-receive-pack '/org/repo.wiki.git'" "$recv" rw org/repo </dev/null 2>/dev/null | head -c 4 | wc -c) -eq 4 ]] || fail "rw must serve the twin"; ok
[[ $(SSH_ORIGINAL_COMMAND="git-upload-pack '/org/repo.wiki.git'" "$recv" ro </dev/null 2>/dev/null | head -c 4 | wc -c) -eq 4 ]] || fail "ro upload-pack"; ok
for denied in "git-receive-pack '/org/repo.git'" "git-upload-pack '/org/nothing.git'" "git-upload-pack '/Org/repo.git'"; do
  if SSH_ORIGINAL_COMMAND=$denied "$recv" ro </dev/null >/dev/null 2>&1; then fail "ro served: $denied"; fi
  ok
done
if "$recv" ro </dev/null >/dev/null 2>&1; then fail "no command must not be served"; fi
if "$recv" bogus </dev/null >/dev/null 2>&1; then fail "unknown mode"; fi

# rw events: a successful receive into a declared repository writes the copy-head metric and starts its unit; a failed receive does neither;
# a failing systemctl is logged and never changes the push's exit status. Stub git and systemctl on PATH.
admin 'ensure org/notify main 0' 'ensure org/plain main 0' >/dev/null
mkdir -p "$work/bin" "$work/metrics"
cat >"$work/bin/git" <<SH
#!$(command -v bash)
printf '%s\n' "\$*" >> "\$STUB_GIT_LOG"
if [[ " \$* " == *" log "* ]]; then printf '1111111111111111111111111111111111111111 1700000000\n'; exit 0; fi
exit "\${STUB_GIT_RC:-0}"
SH
cat >"$work/bin/systemctl" <<SH
#!$(command -v bash)
printf '%s\n' "\$*" >> "\$STUB_SYSTEMCTL_LOG"
exit "\${STUB_SYSTEMCTL_RC:-0}"
SH
chmod +x "$work/bin/git" "$work/bin/systemctl"
rw_stub() { # git-rc systemctl-rc repository
  : >"$work/git.log"; : >"$work/systemctl.log"
  PATH="$work/bin:$PATH" STUB_GIT_LOG="$work/git.log" STUB_SYSTEMCTL_LOG="$work/systemctl.log" \
    STUB_GIT_RC="$1" STUB_SYSTEMCTL_RC="$2" MIRROR_HEAD_METRIC="$work/metrics/copy-head.prom" \
    MIRROR_NOTIFY_UNITS=$'org/notify=mirror-sync.service\norg/other=other.service' \
    SSH_ORIGINAL_COMMAND="git-receive-pack '/${3}.git'" "$recv" rw "$3" </dev/null 2>"$work/rw.err"
}
rc=0; rw_stub 0 0 org/notify || rc=$?
[[ $rc -eq 0 ]] || fail "mapped rw success exited $rc"; ok
grep -q "receive-pack $MIRROR_ROOT/org/notify.git" "$work/git.log" || fail "rw did not run receive-pack"; ok
grep -qx 'start --no-block mirror-sync.service' "$work/systemctl.log" || fail "mapped rw did not start the declared unit"; ok
grep -qx 'mirror_recv_copy_head_timestamp_seconds 1700000000' "$work/metrics/copy-head.prom" || fail "head metric"; ok
rc=0; rw_stub 0 0 org/plain || rc=$?
[[ $rc -eq 0 && ! -s "$work/systemctl.log" ]] || fail "unmapped rw must start nothing"; ok
rm -f "$work/metrics/copy-head.prom"
rc=0; rw_stub 7 0 org/notify || rc=$?
[[ $rc -eq 7 && ! -s "$work/systemctl.log" && ! -e "$work/metrics/copy-head.prom" ]] || fail "failed receive must not start or write the metric (exit $rc)"; ok
rc=0; rw_stub 0 4 org/notify || rc=$?
[[ $rc -eq 0 && -s "$work/metrics/copy-head.prom" ]] || fail "systemctl failure changed the push status (exit $rc)"; ok
grep -q 'mirror-recv: failed to start mirror-sync.service' "$work/rw.err" || fail "systemctl failure not logged"; ok

# a custom head-metric name and help line are honoured
rw_custom() {
  : >"$work/git.log"; : >"$work/systemctl.log"
  PATH="$work/bin:$PATH" STUB_GIT_LOG="$work/git.log" STUB_SYSTEMCTL_LOG="$work/systemctl.log" \
    STUB_GIT_RC=0 STUB_SYSTEMCTL_RC=0 MIRROR_HEAD_METRIC="$work/metrics/copy-head.prom" \
    MIRROR_HEAD_METRIC_NAME=custom_copy_head_timestamp_seconds \
    MIRROR_HEAD_METRIC_HELP='Committer time of the custom copy main commit received by mirror-recv.' \
    MIRROR_NOTIFY_UNITS='org/notify=mirror-sync.service' \
    SSH_ORIGINAL_COMMAND="git-receive-pack '/org/notify.git'" "$recv" rw org/notify </dev/null 2>"$work/rw.err"
}
rc=0; rw_custom || rc=$?
[[ $rc -eq 0 ]] || fail "custom metric rw exited $rc"; ok
grep -qx '# HELP custom_copy_head_timestamp_seconds Committer time of the custom copy main commit received by mirror-recv.' "$work/metrics/copy-head.prom" || fail "custom metric HELP"; ok
grep -qx '# TYPE custom_copy_head_timestamp_seconds gauge' "$work/metrics/copy-head.prom" || fail "custom metric TYPE"; ok
grep -qx 'custom_copy_head_timestamp_seconds 1700000000' "$work/metrics/copy-head.prom" || fail "custom metric value"; ok

# a real mirror push (force, tags, a deleted branch, a deleted default branch) through the shim
src=$work/src
git init -q --initial-branch=trunk "$src"
git -C "$src" -c user.name=t -c user.email=t@t commit -q --allow-empty -m one
git -C "$src" branch side
git -C "$src" tag v1
cat >"$work/fake-ssh" <<SH
#!$(command -v bash)
for last; do :; done
SSH_ORIGINAL_COMMAND=\$last exec "$recv" rw org/repo
SH
chmod +x "$work/fake-ssh"
push() { GIT_SSH_COMMAND=$work/fake-ssh git -C "$src" push -q --force "ssh://x@host/org/repo.git" '+refs/heads/*:refs/heads/*' '+refs/tags/*:refs/tags/*' "$@"; }
push || fail "push"; ok
[[ $(git -C "$MIRROR_ROOT/org/repo.git" rev-parse trunk) == $(git -C "$src" rev-parse trunk) ]] || fail "pushed"; ok
git -C "$src" -c user.name=t -c user.email=t@t commit -q --allow-empty --amend -m rewritten
push || fail "force push"; ok
git -C "$src" branch -q -D side
push --prune || fail "delete"; ok
[[ -z $(git -C "$MIRROR_ROOT/org/repo.git" for-each-ref refs/heads/side) ]] || fail "branch deleted"; ok
git -C "$src" branch -q other
git -C "$src" checkout -q other
git -C "$src" branch -q -D trunk
push --prune || fail "delete the branch HEAD points at"; ok
echo "mirror-recv: $pass checks passed"
