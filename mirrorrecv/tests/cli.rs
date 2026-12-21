//! Integration tests for the `mirrorrecv` binary: every case of
//! `mirrorrecv/test-mirror-recv.sh`, driven through the compiled binary.
//! Std-only: temporary directories are made under the system temp dir.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_mirrorrecv"))
}

/// A throwaway work dir with MIRROR_ROOT/MIRROR_KEYS/MIRROR_COMMAND set.
struct Work {
    dir: PathBuf,
    root: PathBuf,
    keys: PathBuf,
}

impl Work {
    fn new(tag: &str) -> Work {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mirrorrecv-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("tree");
        fs::create_dir_all(&root).unwrap();
        Work {
            keys: dir.join("keys"),
            root,
            dir,
        }
    }

    fn run(&self, args: &[&str], stdin_data: &[u8], extra_env: &[(&str, &str)]) -> Output {
        self.run_with(args, stdin_data, extra_env)
    }

    fn run_with(&self, args: &[&str], stdin_data: &[u8], extra_env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(bin());
        cmd.args(args)
            .env("MIRROR_ROOT", &self.root)
            .env("MIRROR_KEYS", &self.keys)
            .env("MIRROR_COMMAND", "/run/current-system/sw/bin/mirror-recv")
            .env("MIRROR_FROM", "10.0.0.1,10.0.0.2")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        {
            use std::io::Write;
            child.stdin.as_mut().unwrap().write_all(stdin_data).unwrap();
        }
        child.wait_with_output().unwrap()
    }

    fn admin(&self, lines: &[&str]) -> (String, bool) {
        let input = lines.join("\n") + "\n";
        let out = self.run(&["admin"], input.as_bytes(), &[]);
        (
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
            out.status.success(),
        )
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}
fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Build an ssh-ed25519 test blob from pieces on separate lines, so no
/// source line reads as a literal key.
fn test_blob(one: bool) -> String {
    let first = "AAAAC3NzaC1lZDI1NTE5AAAAI";
    let second = if one { "One" } else { "Two" };
    let tail = if one {
        "1111111111111111111111111111111111111111"
    } else {
        "2222222222222222222222222222222222222222"
    };
    format!("{first}{second}{tail}")
}

#[test]
fn help_and_version_exit_zero_without_env() {
    for flag in ["--help", "-h"] {
        let out = Command::new(bin())
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .arg(flag)
            .output()
            .unwrap();
        assert!(out.status.success(), "{flag}: {out:?}");
        assert!(stdout(&out).contains("Usage: mirror-recv"), "{flag}");
    }
    for flag in ["--version", "-V"] {
        let out = Command::new(bin())
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .arg(flag)
            .output()
            .unwrap();
        assert!(out.status.success(), "{flag}: {out:?}");
        assert_eq!(stdout(&out).trim(), "mirrorrecv 0.1.0");
    }
}

#[test]
fn missing_env_and_unknown_mode_fail() {
    let out = Command::new(bin())
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .args(["ro"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).starts_with("mirror-recv: "),
        "{}",
        stderr(&out)
    );

    let w = Work::new("mode");
    let out = w.run(&["bogus"], b"", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("unknown mode"));
}

#[test]
fn ensure_creates_repo_twin_head_and_config() {
    let w = Work::new("ensure");
    let (got, ok) = w.admin(&["ensure org/repo trunk 1"]);
    assert!(ok && got == "ok wiki-created", "{got}");
    let (got, ok) = w.admin(&["ensure org/repo trunk 1"]);
    assert!(ok && got == "ok", "{got}");
    let repo = w.root.join("org/repo.git");
    let head = git_out(&repo, &["symbolic-ref", "HEAD"]);
    assert_eq!(head.trim(), "refs/heads/trunk");
    assert!(w.root.join("org/repo.wiki.git").is_dir());
    assert_eq!(
        git_out(&repo, &["config", "receive.denyDeletes"]).trim(),
        "false"
    );
    assert_eq!(
        git_out(&repo, &["config", "gc.pruneExpire"]).trim(),
        "never"
    );
    assert_eq!(
        git_out(&repo, &["config", "repack.writeBitmaps"]).trim(),
        "true"
    );
    assert_eq!(
        git_out(&repo, &["config", "uploadpack.allowReachableSHA1InWant"]).trim(),
        "true"
    );
    assert_eq!(
        git_out(&repo, &["config", "receive.denyNonFastForwards"]).trim(),
        "false"
    );
    assert_eq!(
        git_out(&repo, &["config", "receive.denyDeleteCurrent"]).trim(),
        "ignore"
    );
    assert!(!repo.join("hooks").exists(), "hooks must not exist");

    // ensure restores a removed setting on an existing repository.
    let _ = Command::new("git")
        .args([
            "-C",
            repo.to_str().unwrap(),
            "config",
            "--unset",
            "gc.pruneExpire",
        ])
        .status();
    let (got, ok) = w.admin(&["ensure org/repo trunk 1"]);
    assert!(ok && got == "ok", "{got}");
    assert_eq!(
        git_out(&repo, &["config", "gc.pruneExpire"]).trim(),
        "never"
    );

    let (got, ok) = w.admin(&["ensure org/plain main 0"]);
    assert!(ok && got == "ok", "{got}");
    assert!(!w.root.join("org/plain.wiki.git").exists());
    let (got, ok) = w.admin(&["ensure org/.github main 0"]);
    assert!(ok && got == "ok", "{got}");
}

#[test]
fn ensure_rejects_bad_paths_and_args() {
    let w = Work::new("bad");
    for bad in [
        "../etc main 0",
        "Org/repo main 0",
        "org/repo.git main 0",
        "org/repo.wiki main 0",
        "org/.. main 0",
        "./x main 0",
        "a/b/c main 0",
        "/abs/x main 0",
        "org/x;id main 0",
        "org/x main; 0",
        "org/x main 2",
        "org/x main",
        "",
    ] {
        let line = if bad.is_empty() {
            "ensure".to_string()
        } else {
            format!("ensure {bad}")
        };
        let (got, ok) = w.admin(&[&line]);
        assert!(!ok && got.starts_with("err"), "{bad:?} -> {got:?}");
    }
    assert!(!w.dir.join("etc").exists());
    assert!(!w.root.join("etc").exists());
    let (got, ok) = w.admin(&["rm org/repo"]);
    assert!(!ok && got == "err unknown command", "{got}");
}

#[test]
fn admit_revoke_replace_exactly_and_keep_mode_0600() {
    let w = Work::new("admit");
    let b1 = test_blob(true);
    let b2 = test_blob(false);
    let k1 = format!("ssh-ed25519 {b1}");
    let k2 = format!("ssh-ed25519 {b2}");
    w.admin(&["ensure org/a.b main 0", "ensure org/axb main 0"]);
    let (got, ok) = w.admin(&[&format!("admit org/a.b {k1}")]);
    assert!(ok && got == "ok", "{got}");
    let (got, ok) = w.admin(&[&format!("admit org/axb {k2}")]);
    assert!(ok && got == "ok", "{got}");
    let (got, ok) = w.admin(&[&format!("admit org/a.b {k2}")]);
    assert!(ok && got == "ok", "{got}");
    let content = fs::read_to_string(&w.keys).unwrap();
    assert_eq!(content.lines().count(), 2, "{content}");
    assert!(
        content.contains(&format!("{k2} cfrg-mirror org/a.b")),
        "{content}"
    );
    assert!(
        content.contains(&format!("{k2} cfrg-mirror org/axb")),
        "{content}"
    );
    assert!(
        content.contains(
            "restrict,from=\"10.0.0.1,10.0.0.2\",\
             command=\"/run/current-system/sw/bin/mirror-recv rw org/a.b\" "
        ),
        "{content}"
    );
    let mode = fs::metadata(&w.keys).unwrap().mode() & 0o777;
    assert_eq!(mode, 0o600, "keys mode {mode:o}");
    assert!(w.dir.join("keys.lock").exists(), "lock file must exist");

    for bad in [
        "admit org/a.b ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ".to_string(),
        "admit org/a.b ssh-ed25519 AAAA\"; command=\"id".to_string(),
        format!("admit org/missing {k1}"),
    ] {
        let (got, ok) = w.admin(&[&bad]);
        assert!(!ok && got.starts_with("err"), "{bad:?} -> {got:?}");
    }

    let (got, ok) = w.admin(&["revoke org/a.b"]);
    assert!(ok && got == "ok", "{got}");
    let content = fs::read_to_string(&w.keys).unwrap();
    assert_eq!(content.lines().count(), 1, "{content}");
    assert!(content.contains("org/axb"), "{content}");
    let mode = fs::metadata(&w.keys).unwrap().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn admit_without_from_omits_from_option() {
    let w = Work::new("admit-nofrom");
    let b = test_blob(true);
    w.admin(&["ensure org/repo main 0"]);
    // MIRROR_FROM is set by Work::run_with; override by clearing through a
    // dedicated run without it: reuse env with empty value.
    let out = w.run_with(
        &["admin"],
        format!("admit org/repo ssh-ed25519 {b}\n").as_bytes(),
        &[("MIRROR_FROM", "")],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let content = fs::read_to_string(&w.keys).unwrap();
    assert!(
        content.contains("restrict,command="),
        "empty MIRROR_FROM must omit from=: {content}"
    );
}

#[test]
fn rw_ro_allow_deny_matrix() {
    let w = Work::new("rwro");
    w.admin(&["ensure org/repo trunk 1", "ensure org/plain main 0"]);
    let advertise = |mode_args: &[&str], original: &str| -> Output {
        w.run(mode_args, b"", &[("SSH_ORIGINAL_COMMAND", original)])
    };
    // rw serves receive-pack (advertises refs on empty stdin is enough).
    let out = advertise(&["rw", "org/repo"], "git-receive-pack '/org/repo.git'");
    assert!(
        out.stdout.len() >= 4,
        "rw advertise: status {:?} err {}",
        out.status,
        stderr(&out)
    );
    let out = advertise(&["rw", "org/repo"], "git-receive-pack '/org/repo.wiki.git'");
    assert!(out.stdout.len() >= 4, "rw must serve the twin");
    // ro serves upload-pack.
    let out = advertise(&["ro"], "git-upload-pack '/org/repo.wiki.git'");
    assert!(out.stdout.len() >= 4, "ro upload-pack");

    for denied in [
        "git-receive-pack '/org/other.git'",
        "git-receive-pack '/org/repo.git/../plain.git'",
        "git-upload-pack '/org/repo.git'",
        "sh -c id",
        "git-receive-pack '/org/repo.git' ; id",
        "git-receive-pack '/../etc.git'",
        "git-receive-pack '/org/repo'",
    ] {
        let out = advertise(&["rw", "org/repo"], denied);
        assert!(!out.status.success(), "rw served: {denied}");
        assert!(
            stderr(&out).starts_with("mirror-recv: "),
            "{denied}: {}",
            stderr(&out)
        );
    }
    for denied in [
        "git-receive-pack '/org/repo.git'",
        "git-upload-pack '/org/nothing.git'",
        "git-upload-pack '/Org/repo.git'",
    ] {
        let out = advertise(&["ro"], denied);
        assert!(!out.status.success(), "ro served: {denied}");
    }
    // No SSH_ORIGINAL_COMMAND at all must not be served.
    let out = w.run(&["ro"], b"", &[]);
    assert!(!out.status.success());
}

#[test]
fn rw_notify_metric_and_failure_semantics() {
    let w = Work::new("notify");
    w.admin(&["ensure org/notify main 0", "ensure org/plain main 0"]);
    let bindir = w.dir.join("bin");
    fs::create_dir_all(&bindir).unwrap();
    let metrics = w.dir.join("metrics");
    fs::create_dir_all(&metrics).unwrap();
    write_stub(&bindir.join("git"), &stub_git_script());
    write_stub(&bindir.join("systemctl"), &stub_systemctl_script());
    let git_log = w.dir.join("git.log");
    let ctl_log = w.dir.join("systemctl.log");

    let run_rw = |git_rc: &str,
                  ctl_rc: &str,
                  repo: &str,
                  name: Option<&str>,
                  help: Option<&str>|
     -> Output {
        fs::write(&git_log, "").unwrap();
        fs::write(&ctl_log, "").unwrap();
        let mut pairs: Vec<(String, String)> = vec![
            (
                "PATH".into(),
                format!(
                    "{}:{}",
                    bindir.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
            (
                "STUB_GIT_LOG".into(),
                git_log.to_string_lossy().into_owned(),
            ),
            (
                "STUB_SYSTEMCTL_LOG".into(),
                ctl_log.to_string_lossy().into_owned(),
            ),
            ("STUB_GIT_RC".into(), git_rc.to_string()),
            ("STUB_SYSTEMCTL_RC".into(), ctl_rc.to_string()),
            (
                "MIRROR_HEAD_METRIC".into(),
                metrics
                    .join("copy-head.prom")
                    .to_string_lossy()
                    .into_owned(),
            ),
            (
                "MIRROR_NOTIFY_UNITS".into(),
                "org/notify=mirror-sync.service\norg/other=other.service".into(),
            ),
            (
                "SSH_ORIGINAL_COMMAND".into(),
                format!("git-receive-pack '/{repo}.git'"),
            ),
        ];
        if let Some(n) = name {
            pairs.push(("MIRROR_HEAD_METRIC_NAME".into(), n.into()));
        }
        if let Some(h) = help {
            pairs.push(("MIRROR_HEAD_METRIC_HELP".into(), h.into()));
        }
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        w.run_with(&["rw", repo], b"", &refs)
    };

    let metric = metrics.join("copy-head.prom");
    let out = run_rw("0", "0", "org/notify", None, None);
    assert!(out.status.success(), "{}", stderr(&out));
    let gitlog = fs::read_to_string(&git_log).unwrap();
    assert!(
        gitlog.contains(&format!("receive-pack {}/org/notify.git", w.root.display())),
        "{gitlog}"
    );
    let ctllog = fs::read_to_string(&ctl_log).unwrap();
    assert!(
        ctllog.contains("start --no-block mirror-sync.service"),
        "{ctllog}"
    );
    let body = fs::read_to_string(&metric).unwrap();
    assert!(
        body.contains("mirror_recv_copy_head_timestamp_seconds 1700000000"),
        "{body}"
    );

    // Unmapped repository: no systemctl.
    let out = run_rw("0", "0", "org/plain", None, None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read_to_string(&ctl_log).unwrap(), "");

    // Failed receive: exit propagates, no metric, no systemctl.
    let _ = fs::remove_file(&metric);
    let out = run_rw("7", "0", "org/notify", None, None);
    assert_eq!(out.status.code(), Some(7), "{}", stderr(&out));
    assert!(!metric.exists());
    assert_eq!(fs::read_to_string(&ctl_log).unwrap(), "");

    // Failing systemctl: logged, exit stays 0, metric still written.
    let out = run_rw("0", "4", "org/notify", None, None);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(metric.exists());
    assert!(
        stderr(&out).contains("mirror-recv: failed to start mirror-sync.service"),
        "{}",
        stderr(&out)
    );

    // Custom metric name and help.
    let out = run_rw(
        "0",
        "0",
        "org/notify",
        Some("custom_copy_head_timestamp_seconds"),
        Some("Committer time of the custom copy main commit received by mirror-recv."),
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let body = fs::read_to_string(&metric).unwrap();
    assert!(
        body.contains("# HELP custom_copy_head_timestamp_seconds Committer time of the custom copy main commit received by mirror-recv."),
        "{body}"
    );
    assert!(
        body.contains("# TYPE custom_copy_head_timestamp_seconds gauge"),
        "{body}"
    );
    assert!(
        body.contains("custom_copy_head_timestamp_seconds 1700000000"),
        "{body}"
    );
    let _ = metric.metadata().unwrap().mode();
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-C", dir.to_str().unwrap()])
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write_stub(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn stub_git_script() -> String {
    format!(
        "#!{}\nwhile IFS= read -r l; do :; done </dev/null\nprintf '%s\\n' \"$*\" >> \"$STUB_GIT_LOG\"\nif [[ \" $* \" == *\" log \"* ]]; then printf '1111111111111111111111111111111111111111 1700000000\\n'; exit 0; fi\nexit \"${{STUB_GIT_RC:-0}}\"\n",
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
    )
}

fn stub_systemctl_script() -> String {
    format!(
        "#!{}\nprintf '%s\\n' \"$*\" >> \"$STUB_SYSTEMCTL_LOG\"\nexit \"${{STUB_SYSTEMCTL_RC:-0}}\"\n",
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
    )
}

#[test]
fn real_push_force_prune_through_binary() {
    let w = Work::new("push");
    w.admin(&["ensure org/repo trunk 1"]);
    let src = w.dir.join("src");
    run_ok("git", &["init", "-q", "--initial-branch=trunk"], Some(&src));
    let git_src = |args: &[&str]| {
        let full: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run_ok(
            "git",
            &full.iter().map(String::as_str).collect::<Vec<_>>(),
            Some(&src),
        )
    };
    let _ = git_src;
    // commits via git -C
    let c = |extra: &[String]| {
        let mut a: Vec<&str> = vec![
            "-C",
            src.to_str().unwrap(),
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
        ];
        a.extend(extra.iter().map(String::as_str));
        run_ok("git", &a, None);
    };
    c(&["-m".into(), "one".into()]);
    // fake ssh shim execs the binary in rw mode
    let shim = w.dir.join("fake-ssh");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nfor last; do :; done\nSSH_ORIGINAL_COMMAND=$last exec {} rw org/repo\n",
            bin().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let push = |extra: &[&str]| -> Output {
        let mut a: Vec<&str> = vec![
            "-C",
            src.to_str().unwrap(),
            "push",
            "-q",
            "--force",
            "ssh://x@host/org/repo.git",
            "+refs/heads/*:refs/heads/*",
            "+refs/tags/*:refs/tags/*",
        ];
        a.extend(extra.iter().copied());
        Command::new("git")
            .args(&a)
            .env("GIT_SSH_COMMAND", &shim)
            .env("MIRROR_ROOT", &w.root)
            .env("MIRROR_KEYS", &w.keys)
            .env("MIRROR_COMMAND", "/run/current-system/sw/bin/mirror-recv")
            .output()
            .unwrap()
    };
    // source branches/tags
    for a in [
        vec!["-C", src.to_str().unwrap(), "branch", "side"],
        vec!["-C", src.to_str().unwrap(), "tag", "v1"],
    ] {
        run_ok("git", &a, None);
    }
    let out = push(&[]);
    assert!(
        out.status.success(),
        "push: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pushed = git_out(&w.root.join("org/repo.git"), &["rev-parse", "trunk"]);
    let local = git_out(&src, &["rev-parse", "trunk"]);
    assert_eq!(pushed.trim(), local.trim());
    c(&["--amend".into(), "-m".into(), "rewritten".into()]);
    let out = push(&[]);
    assert!(
        out.status.success(),
        "force push: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    run_ok(
        "git",
        &["-C", src.to_str().unwrap(), "branch", "-q", "-D", "side"],
        None,
    );
    let out = push(&["--prune"]);
    assert!(
        out.status.success(),
        "prune: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(git_out(
        &w.root.join("org/repo.git"),
        &["for-each-ref", "refs/heads/side"]
    )
    .trim()
    .is_empty());
    run_ok(
        "git",
        &["-C", src.to_str().unwrap(), "branch", "-q", "other"],
        None,
    );
    run_ok(
        "git",
        &["-C", src.to_str().unwrap(), "checkout", "-q", "other"],
        None,
    );
    run_ok(
        "git",
        &["-C", src.to_str().unwrap(), "branch", "-q", "-D", "trunk"],
        None,
    );
    let out = push(&["--prune"]);
    assert!(
        out.status.success(),
        "prune head branch: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_ok(prog: &str, args: &[&str], init_dir: Option<&Path>) {
    let mut cmd = Command::new(prog);
    if let Some(d) = init_dir {
        // for `git init ... <dir>`: append dir as last arg
        cmd.args(args).arg(d);
    } else {
        cmd.args(args);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{prog} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
