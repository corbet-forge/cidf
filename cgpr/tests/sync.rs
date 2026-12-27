//! Integration tests on scratch repos; the "peer" is reached through a local binary instead of SSH.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

static N: AtomicU32 = AtomicU32::new(0);
const BIN: &str = env!("CARGO_BIN_EXE_cgpr"); // rename: this literal must follow the package name

struct World {
    base: PathBuf,
    a: PathBuf,
    b: PathBuf,
    cfg_a: PathBuf,
    cfg_b: PathBuf,
    origin: PathBuf,
    path_env: String,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim_end().to_string()
}

fn cfg_json(
    me: &str,
    peer: &str,
    root: &Path,
    peer_root: &Path,
    peer_cfg: &Path,
    rt: &Path,
    exec: Option<Vec<String>>,
) -> String {
    let exec = exec.unwrap_or_else(|| {
        vec![
            BIN.into(),
            "--config".into(),
            peer_cfg.display().to_string(),
        ]
    });
    serde_json::json!({"self": me, "peer": peer, "root": root, "peer_root": peer_root, "peer_exec": exec,
        "runtime_dir": rt, "debounce_secs": 0, "watch": false, "max_untracked_bytes": 100000, "max_big_files": 3}).to_string()
}

impl World {
    fn new(repos: usize) -> World {
        let base = std::env::temp_dir().join(format!(
            "cgpr-it-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let (a, b, origin) = (base.join("A"), base.join("B"), base.join("origin"));
        for d in [&a, &b, &origin] {
            fs::create_dir_all(d.join("org")).unwrap();
        }
        for i in 0..repos {
            let bare = origin.join(format!("org/r{i}.git"));
            let seed = base.join(format!("seed{i}"));
            fs::create_dir_all(&seed).unwrap();
            git(&seed, &["init", "-q", "-b", "main", "."]);
            fs::write(seed.join("a.txt"), "one\n").unwrap();
            fs::write(seed.join("keep.txt"), "keep\n").unwrap();
            git(&seed, &["add", "-A"]);
            git(&seed, &["commit", "-qm", "init"]);
            git(
                &base,
                &[
                    "clone",
                    "-q",
                    "--bare",
                    seed.to_str().unwrap(),
                    bare.to_str().unwrap(),
                ],
            );
            for root in [&a, &b] {
                git(
                    &base,
                    &[
                        "clone",
                        "-q",
                        bare.to_str().unwrap(),
                        root.join(format!("org/r{i}")).to_str().unwrap(),
                    ],
                );
            }
            fs::remove_dir_all(&seed).unwrap();
        }
        let (cfg_a, cfg_b) = (base.join("a.json"), base.join("b.json"));
        fs::write(
            &cfg_a,
            cfg_json("alpha", "beta", &a, &b, &cfg_b, &base.join("rt-a"), None),
        )
        .unwrap();
        fs::write(
            &cfg_b,
            cfg_json("beta", "alpha", &b, &a, &cfg_a, &base.join("rt-b"), None),
        )
        .unwrap();
        World {
            base: base.clone(),
            a,
            b,
            cfg_a,
            cfg_b,
            origin,
            path_env: std::env::var("PATH").unwrap_or_default(),
        }
    }
    fn ra(&self, i: usize) -> PathBuf {
        self.a.join(format!("org/r{i}"))
    }
    fn rb(&self, i: usize) -> PathBuf {
        self.b.join(format!("org/r{i}"))
    }
    fn run(&self, cfg: &Path, args: &[&str]) -> (String, String) {
        let o = Command::new(BIN)
            .arg("--config")
            .arg(cfg)
            .args(args)
            .env("PATH", &self.path_env)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        (
            String::from_utf8_lossy(&o.stdout).to_string(),
            String::from_utf8_lossy(&o.stderr).to_string(),
        )
    }
    fn sync_a(&self) -> String {
        self.run(&self.cfg_a, &["sync"]).0
    }
    fn sync_b(&self) -> String {
        self.run(&self.cfg_b, &["sync"]).0
    }
    /// A, B, A, B: enough for publish -> apply -> echo -> settle.
    fn settle(&self) {
        self.sync_a();
        self.sync_b();
        self.sync_a();
        self.sync_b();
    }
    fn status(&self, cfg: &Path) -> serde_json::Value {
        let rt = if cfg == self.cfg_a { "rt-a" } else { "rt-b" };
        serde_json::from_str(&fs::read_to_string(self.base.join(rt).join("status.json")).unwrap())
            .unwrap()
    }
    fn origin_state(&self) -> String {
        let mut s = String::new();
        let mut dirs: Vec<_> = fs::read_dir(self.origin.join("org"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for d in dirs {
            s += &git(&d, &["for-each-ref"]);
        }
        s
    }
}
impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn read(p: PathBuf) -> String {
    fs::read_to_string(p).unwrap_or_else(|_| "<absent>".into())
}
fn commit_all(d: &Path, msg: &str) {
    git(d, &["add", "-A"]);
    git(d, &["commit", "-qm", msg]);
}

#[test]
fn t1_commit_and_other_branch_propagate() {
    let w = World::new(1);
    fs::write(w.ra(0).join("a.txt"), "two\n").unwrap();
    commit_all(&w.ra(0), "c2");
    git(&w.ra(0), &["branch", "feat"]);
    git(&w.ra(0), &["checkout", "-q", "feat"]);
    fs::write(w.ra(0).join("f.txt"), "f\n").unwrap();
    commit_all(&w.ra(0), "on feat");
    git(&w.ra(0), &["checkout", "-q", "main"]);
    w.settle();
    assert_eq!(
        git(&w.rb(0), &["rev-parse", "main"]),
        git(&w.ra(0), &["rev-parse", "main"])
    );
    assert_eq!(
        git(&w.rb(0), &["rev-parse", "feat"]),
        git(&w.ra(0), &["rev-parse", "feat"])
    );
    assert_eq!(read(w.rb(0).join("a.txt")), "two\n");
    assert_eq!(git(&w.rb(0), &["symbolic-ref", "--short", "HEAD"]), "main"); // feat created, not checked out
    assert_eq!(git(&w.rb(0), &["status", "--porcelain"]), "");
}

#[test]
fn t2_uncommitted_edit_and_new_file_appear_unstaged_without_commits() {
    let w = World::new(1);
    let head = git(&w.rb(0), &["rev-parse", "HEAD"]);
    fs::write(w.ra(0).join("a.txt"), "edited\n").unwrap();
    fs::create_dir_all(w.ra(0).join("sub/dir")).unwrap();
    fs::write(w.ra(0).join("sub/dir/new.txt"), "new\n").unwrap();
    w.settle();
    assert_eq!(read(w.rb(0).join("a.txt")), "edited\n");
    assert_eq!(read(w.rb(0).join("sub/dir/new.txt")), "new\n");
    let sb = git(&w.rb(0), &["status", "--porcelain"]);
    assert!(sb.contains(" M a.txt") && sb.contains("?? sub/"), "{sb}");
    assert_eq!(sb, git(&w.ra(0), &["status", "--porcelain"]));
    // invariant 1: nothing committed on any branch, snapshots only under hidden refs
    assert_eq!(git(&w.rb(0), &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&w.ra(0), &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(&w.rb(0), &["for-each-ref", "refs/heads"])
            .lines()
            .count(),
        1
    );
    assert!(
        git(&w.ra(0), &["for-each-ref", "refs/sync/alpha/wip"])
            .contains("refs/sync/alpha/wip/main")
    );
}

#[test]
fn t3_both_edited_nothing_lost_reported() {
    let w = World::new(1);
    fs::write(w.ra(0).join("a.txt"), "from A\n").unwrap();
    fs::write(w.rb(0).join("a.txt"), "from B\n").unwrap();
    w.settle();
    assert_eq!(read(w.ra(0).join("a.txt")), "from A\n");
    assert_eq!(read(w.rb(0).join("a.txt")), "from B\n");
    for (cfg, root) in [(&w.cfg_a, w.ra(0)), (&w.cfg_b, w.rb(0))] {
        let st = w.status(cfg);
        assert_eq!(st["repos"]["org/r0"]["state"], "conflict", "{st}");
        assert_eq!(git(&root, &["status", "--porcelain"]), " M a.txt"); // no markers, no extra files
        assert!(!read(root.join("a.txt")).contains("<<<<"));
    }
    // both states survive as refs
    assert!(git(&w.rb(0), &["for-each-ref", "refs/sync/alpha/wip"]).contains("wip/main"));
    assert!(git(&w.ra(0), &["for-each-ref", "refs/sync/beta/wip"]).contains("wip/main"));
    let a_blob = git(&w.rb(0), &["show", "refs/sync/alpha/wip/main:a.txt"]);
    assert_eq!(a_blob, "from A");
}

#[test]
fn t4_tracked_and_untracked_deletes_propagate_and_stay_deleted() {
    let w = World::new(1);
    fs::write(w.ra(0).join("u.txt"), "untracked\n").unwrap();
    w.settle();
    assert_eq!(read(w.rb(0).join("u.txt")), "untracked\n");
    fs::remove_file(w.ra(0).join("u.txt")).unwrap();
    fs::remove_file(w.ra(0).join("keep.txt")).unwrap();
    w.settle();
    w.settle();
    assert!(
        !w.rb(0).join("u.txt").exists(),
        "untracked delete resurrected or not propagated"
    );
    assert!(!w.rb(0).join("keep.txt").exists());
    assert!(
        !w.ra(0).join("u.txt").exists(),
        "deleted file came back on the deleting side"
    );
    assert_eq!(git(&w.rb(0), &["status", "--porcelain"]), " D keep.txt");
}

#[test]
fn t5_rename() {
    let w = World::new(1);
    fs::rename(w.ra(0).join("a.txt"), w.ra(0).join("renamed.txt")).unwrap();
    w.settle();
    assert!(!w.rb(0).join("a.txt").exists());
    assert_eq!(read(w.rb(0).join("renamed.txt")), "one\n");
}

#[test]
fn t6_peer_offline_is_one_try_and_quiet() {
    let w = World::new(5);
    fs::write(
        w.cfg_a.clone(),
        cfg_json(
            "alpha",
            "beta",
            &w.a,
            &w.b,
            &w.cfg_b,
            &w.base.join("rt-a"),
            Some(vec!["/nonexistent/ssh".into(), "peer".into()]),
        ),
    )
    .unwrap();
    fs::write(w.ra(2).join("a.txt"), "offline edit\n").unwrap();
    let (out, err) = w.run(&w.cfg_a, &["sync"]);
    assert_eq!(
        err.lines().count(),
        1,
        "one quiet line expected, got: {err}"
    );
    assert!(out.contains("repos=5"));
    // local snapshot still taken so the peer finds it when it returns
    assert!(git(&w.ra(2), &["for-each-ref", "refs/sync/alpha/wip"]).contains("wip/main"));
    assert_eq!(w.status(&w.cfg_a)["peer_reachable"], false);
}

#[test]
fn t7_diverged_is_never_merged() {
    let w = World::new(1);
    fs::write(w.ra(0).join("x.txt"), "A\n").unwrap();
    commit_all(&w.ra(0), "A side");
    fs::write(w.rb(0).join("y.txt"), "B\n").unwrap();
    commit_all(&w.rb(0), "B side");
    let (ha, hb) = (
        git(&w.ra(0), &["rev-parse", "main"]),
        git(&w.rb(0), &["rev-parse", "main"]),
    );
    w.settle();
    assert_eq!(git(&w.ra(0), &["rev-parse", "main"]), ha);
    assert_eq!(git(&w.rb(0), &["rev-parse", "main"]), hb);
    assert_eq!(
        git(&w.ra(0), &["rev-parse", "refs/sync/beta/heads/main"]),
        hb
    ); // both kept
    assert_eq!(w.status(&w.cfg_a)["repos"]["org/r0"]["state"], "diverged");
    assert!(!w.ra(0).join("y.txt").exists());
}

#[test]
fn t8_origin_untouched_no_push_no_merge_no_config_write_explicit_urls_only() {
    let w = World::new(2);
    // wrapper that records every git invocation
    let wrap = w.base.join("wrap");
    fs::create_dir_all(&wrap).unwrap();
    let log = w.base.join("git.log");
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    fs::write(
        wrap.join("git"),
        format!(
            "#!/bin/sh\necho \"prompt=$GIT_TERMINAL_PROMPT $*\" >> {}\nexec {real} \"$@\"\n",
            log.display()
        ),
    )
    .unwrap();
    Command::new("chmod")
        .args(["+x", wrap.join("git").to_str().unwrap()])
        .status()
        .unwrap();
    let mut w = w;
    w.path_env = format!("{}:{}", wrap.display(), w.path_env);
    let before = w.origin_state();
    let cfgs_before = (
        read(w.ra(0).join(".git/config")),
        read(w.rb(0).join(".git/config")),
    );
    fs::write(w.ra(0).join("a.txt"), "x\n").unwrap();
    fs::write(w.ra(1).join("a.txt"), "y\n").unwrap();
    commit_all(&w.ra(1), "c");
    w.settle();
    assert_eq!(before, w.origin_state());
    assert_eq!(
        cfgs_before,
        (
            read(w.ra(0).join(".git/config")),
            read(w.rb(0).join(".git/config"))
        )
    );
    let l = read(log);
    assert!(l.lines().count() > 10);
    for bad in [
        " push",
        " pull",
        " merge ",
        " rebase",
        " cherry-pick",
        " reset",
        " checkout",
        " stash",
        " remote",
        " config",
        "origin",
    ] {
        assert!(!l.contains(bad), "forbidden git use {bad:?}:\n{l}");
    }
    assert!(
        l.lines().all(|x| x.starts_with("prompt=0 ")),
        "GIT_TERMINAL_PROMPT must be 0"
    );
    for f in l.lines().filter(|x| x.contains(" fetch ")) {
        assert!(
            f.contains(&w.b.display().to_string()) || f.contains(&w.a.display().to_string()),
            "fetch without explicit peer path: {f}"
        );
    }
}

#[test]
fn t9_idle_pass_cost_for_50_repos() {
    let w = World::new(50);
    w.settle();
    let t = Instant::now();
    let out = w.sync_a();
    let ms = t.elapsed().as_millis();
    println!("T9 idle pass 50 repos: {out} wall={ms} ms");
    let procs: u64 = out
        .split("procs=")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(out.contains("actions=0"), "{out}");
    assert!(procs <= 50 * 5, "procs={procs}"); // ~3 git processes per idle repo, zero ssh/fetch
    assert!(ms < 20_000, "{ms}");
}

#[test]
fn deadlock_commit_of_applied_snapshot_ends_clean() {
    let w = World::new(1);
    fs::write(w.ra(0).join("a.txt"), "work in progress\n").unwrap();
    fs::write(w.ra(0).join("n.txt"), "new file\n").unwrap();
    w.settle(); // B holds it uncommitted
    assert_eq!(git(&w.rb(0), &["status", "--porcelain"]).lines().count(), 2);
    commit_all(&w.ra(0), "commit what B holds");
    w.settle();
    assert_eq!(
        git(&w.rb(0), &["rev-parse", "main"]),
        git(&w.ra(0), &["rev-parse", "main"])
    );
    assert_eq!(git(&w.rb(0), &["status", "--porcelain"]), "");
    assert_eq!(read(w.rb(0).join("a.txt")), "work in progress\n");
    assert_eq!(w.status(&w.cfg_b)["repos"]["org/r0"]["state"], "in_sync");
}

#[test]
fn no_ping_pong_after_convergence() {
    let w = World::new(1);
    fs::write(w.ra(0).join("a.txt"), "edit\n").unwrap();
    w.settle();
    w.settle();
    let snap = |w: &World| {
        (
            git(&w.ra(0), &["for-each-ref"]),
            git(&w.rb(0), &["for-each-ref"]),
        )
    };
    let s0 = snap(&w);
    for _ in 0..3 {
        w.settle();
    }
    assert_eq!(s0, snap(&w), "refs kept changing: ping-pong");
    assert!(w.sync_a().contains("actions=0") && w.sync_b().contains("actions=0"));
}

#[test]
fn in_progress_operation_is_skipped_and_reported() {
    let w = World::new(2);
    fs::write(w.ra(0).join("a.txt"), "dirty\n").unwrap();
    fs::create_dir(w.ra(0).join(".git/rebase-merge")).unwrap();
    fs::write(w.ra(1).join("a.txt"), "dirty\n").unwrap();
    fs::write(w.ra(1).join(".git/index.lock"), "").unwrap();
    w.settle();
    for i in 0..2 {
        assert_eq!(
            w.status(&w.cfg_a)["repos"][format!("org/r{i}")]["state"],
            "skipped"
        );
        assert_eq!(git(&w.ra(i), &["for-each-ref", "refs/sync"]), "");
        assert_eq!(read(w.rb(i).join("a.txt")), "one\n");
    }
}

#[test]
fn lfs_paths_are_skipped_and_reported_without_filters_running() {
    let w = World::new(1);
    for r in [w.ra(0), w.rb(0)] {
        fs::write(
            r.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )
        .unwrap();
        fs::write(
            r.join("big.bin"),
            "version https://git-lfs.github.com/spec/v1\noid sha256:aa\nsize 3\n",
        )
        .unwrap();
        commit_all(&r, "lfs setup");
    }
    // identical history on both sides is needed: use the same commit
    let ha = git(&w.ra(0), &["rev-parse", "HEAD"]);
    git(
        &w.rb(0),
        &["fetch", "-q", w.ra(0).to_str().unwrap(), "main"],
    );
    git(&w.rb(0), &["reset", "-q", "--hard", &ha]);
    fs::write(
        w.ra(0).join("big.bin"),
        "huge content that must not travel\n",
    )
    .unwrap();
    fs::write(w.ra(0).join("other.txt"), "travels\n").unwrap();
    // a filter that would fail loudly if it ran
    git(&w.ra(0), &["update-ref", "refs/x", "HEAD"]);
    w.settle();
    assert_eq!(read(w.rb(0).join("other.txt")), "travels\n");
    assert!(read(w.rb(0).join("big.bin")).starts_with("version https://git-lfs"));
    let st = w.status(&w.cfg_a);
    assert!(st["repos"]["org/r0"]["notes"].to_string().contains("LFS"));
}

#[test]
fn restore_from_backup_ref() {
    let w = World::new(1);
    fs::write(w.ra(0).join("a.txt"), "peer edit\n").unwrap();
    fs::write(w.ra(0).join("n.txt"), "peer new\n").unwrap();
    w.settle();
    assert_eq!(read(w.rb(0).join("n.txt")), "peer new\n");
    // the peer goes back to clean: B's applied state is replaced by HEAD; a backup must exist
    git(&w.ra(0), &["checkout", "-q", "--", "a.txt"]);
    fs::remove_file(w.ra(0).join("n.txt")).unwrap();
    w.settle();
    assert!(!w.rb(0).join("n.txt").exists());
    let (out, _) = w.run(&w.cfg_b, &["backups", "org/r0"]);
    let r = out
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(_, n)| n.to_string())
        .filter(|n| n.contains("/backup/"))
        .find(|n| {
            Command::new("git")
                .arg("-C")
                .arg(w.rb(0))
                .args(["cat-file", "-e", &format!("{n}:n.txt")])
                .status()
                .unwrap()
                .success()
        })
        .expect("a backup ref holding the replaced state");
    git(
        &w.rb(0),
        &[
            "restore",
            &format!("--source={r}"),
            "--worktree",
            "--",
            "n.txt",
            "a.txt",
        ],
    );
    assert_eq!(read(w.rb(0).join("n.txt")), "peer new\n");
    assert_eq!(read(w.rb(0).join("a.txt")), "peer edit\n");
}

#[test]
fn prune_removes_only_old_backups() {
    let w = World::new(1);
    let r = w.rb(0);
    let head = git(&r, &["rev-parse", "HEAD"]);
    git(
        &r,
        &["update-ref", "refs/sync/beta/backup/1000-0/main", &head],
    );
    git(
        &r,
        &[
            "update-ref",
            &format!(
                "refs/sync/beta/backup/{}-0/main",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
            ),
            &head,
        ],
    );
    let (out, _) = w.run(&w.cfg_b, &["prune"]);
    assert!(out.contains("pruned 1"), "{out}");
    assert_eq!(
        git(&r, &["for-each-ref", "refs/sync/beta/backup"])
            .lines()
            .count(),
        1
    );
}

/// A daemon under test; it dies with the test, also when an assertion fails.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Running {
    /// CPU ticks so far, its ended children included, when it sleeps and has no child; `None` while it moves.
    fn resting(&self) -> Option<u64> {
        let dir = format!("/proc/{0}", self.0.id());
        let children = fs::read_to_string(format!("{dir}/task/{}/children", self.0.id())).ok()?;
        let stat = fs::read_to_string(format!("{dir}/stat")).ok()?;
        // the fields after the command name: state first, utime, stime, cutime, cstime as the 12th to 15th
        let fields: Vec<&str> = stat.rsplit_once(") ")?.1.split(' ').collect();
        if fields[0] != "S" || !children.trim().is_empty() {
            return None;
        }
        Some(
            fields[11..15]
                .iter()
                .map(|f| f.parse::<u64>().unwrap())
                .sum(),
        )
    }
}

/// Waits for `done`, however long a busy machine takes, as long as both daemons live. `stuck` sees them and may end
/// the wait.
fn wait_for(
    daemons: &mut [Running; 2],
    what: &str,
    mut done: impl FnMut() -> bool,
    mut stuck: impl FnMut(&[Running; 2]) -> bool,
) {
    while !done() {
        for d in daemons.iter_mut() {
            if let Some(status) = d.0.try_wait().unwrap() {
                panic!("{what}: a daemon ended ({status})");
            }
        }
        assert!(
            !stuck(daemons) || done(),
            "{what}: both daemons are at rest and nothing is scheduled"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn daemon_notify_converges_over_the_socket() {
    let w = World::new(1);
    // what each daemon says goes to a file, read at the end
    let said = |rt: &str| w.base.join(format!("{rt}.log"));
    let status = |rt: &str| w.base.join(rt).join("status.json").exists();
    let spawn = |cfg: &Path, rt: &str| {
        Running(
            Command::new(BIN)
                .arg("--config")
                .arg(cfg)
                .arg("daemon")
                .stdout(Stdio::null())
                .stderr(fs::File::create(said(rt)).unwrap())
                .spawn()
                .unwrap(),
        )
    };
    // at every look: nobody is ever reported unreachable
    let quiet = || {
        for rt in ["rt-a", "rt-b"] {
            let log = read(said(rt));
            assert!(!log.contains("unreachable"), "{rt}: {log}");
        }
    };
    // Both at the same moment: they greet each other while both are busy with their first pass.
    let mut daemons = [spawn(&w.cfg_a, "rt-a"), spawn(&w.cfg_b, "rt-b")];
    let reachable = |cfg: &Path| w.status(cfg)["peer_reachable"] == true;
    // each writes its status at the end of its first reconcile
    wait_for(
        &mut daemons,
        "the first reconcile",
        || {
            quiet();
            status("rt-a") && status("rt-b")
        },
        |_| false,
    );
    fs::write(w.ra(0).join("a.txt"), "via daemon\n").unwrap();
    // The daemon answers between passes; on a busy machine its first answer can take longer than the client waits, so ask again.
    let notified = || {
        Command::new(BIN)
            .arg("--config")
            .arg(&w.cfg_a)
            .args(["notify", "org/r0"])
            .env("PATH", &w.path_env)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap()
            .status
            .success()
    };
    wait_for(&mut daemons, "the notify", notified, |_| false);
    // A daemon that could not reach the other tries again by itself. With both peers reachable, both asleep, no child
    // and no CPU used since the last look, only the half-hourly safety pass is left: then the edit is not coming.
    let mut last = None;
    wait_for(
        &mut daemons,
        "the edit at the peer",
        || {
            quiet();
            read(w.rb(0).join("a.txt")) == "via daemon\n"
        },
        |daemons| {
            let now = match (daemons[0].resting(), daemons[1].resting()) {
                (Some(a), Some(b)) if reachable(&w.cfg_a) && reachable(&w.cfg_b) => Some((a, b)),
                _ => None,
            };
            std::mem::replace(&mut last, now) == now && now.is_some()
        },
    );
    assert!(reachable(&w.cfg_a) && reachable(&w.cfg_b));
    quiet();
}

#[test]
fn diverged_side_branch_does_not_stop_uncommitted_sync() {
    let w = World::new(1);
    git(&w.ra(0), &["branch", "side"]);
    git(&w.rb(0), &["branch", "side"]);
    for (r, f) in [(w.ra(0), "sa.txt"), (w.rb(0), "sb.txt")] {
        git(&r, &["checkout", "-q", "side"]);
        fs::write(r.join(f), f).unwrap();
        commit_all(&r, "side");
        git(&r, &["checkout", "-q", "main"]);
    }
    fs::write(w.ra(0).join("a.txt"), "uncommitted\n").unwrap();
    w.settle();
    assert_eq!(read(w.rb(0).join("a.txt")), "uncommitted\n");
    assert!(
        w.status(&w.cfg_b)["repos"]["org/r0"]["detail"]
            .to_string()
            .contains("diverged")
    );
}

// ---- branch sync base (0.1.2): refs/sync/<self>/base/<branch> = the tip both sides last agreed on ----

/// Own base and the mirror of the peer's base of `branch` in one clone ("<oid> <ref>" lines; empty = none).
fn bases(dir: &Path, branch: &str) -> String {
    let all = git(
        dir,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/sync",
        ],
    );
    all.lines()
        .filter(|l| l.ends_with(&format!("/base/{branch}")))
        .collect::<Vec<_>>()
        .join("\n")
}
fn backup_holds(w: &World, cfg: &Path, branch: &str, oid: &str) -> bool {
    let (out, _) = w.run(cfg, &["backups", "org/r0"]);
    out.lines().any(|l| {
        l.split_once(' ')
            .is_some_and(|(o, n)| o == oid && n.ends_with(&format!("/{branch}")))
    })
}
fn commit_on(dir: &Path, branch: &str, file: &str) {
    git(dir, &["checkout", "-q", branch]);
    fs::write(dir.join(file), file).unwrap();
    commit_all(dir, file);
    git(dir, &["checkout", "-q", "main"]);
}
fn state_of(w: &World, cfg: &Path) -> serde_json::Value {
    w.status(cfg)["repos"]["org/r0"].clone()
}

/// A branch deleted on one side is deleted on the other (backup ref of its tip first), its base refs go, nothing comes back.
/// (Replaces the 0.1.1 test that pinned "a deletion never reaches the peer".)
fn delete_propagates(deleter_is_a: bool) {
    let w = World::new(1);
    let (s, p) = pair(&w, deleter_is_a);
    git(&s.dir(), &["branch", "old"]);
    commit_on(&s.dir(), "old", "o.txt");
    w.settle();
    let tip = git(&p.dir(), &["rev-parse", "old"]);
    assert_eq!(tip, git(&s.dir(), &["rev-parse", "old"]));
    git(&s.dir(), &["branch", "-D", "old"]);
    w.settle();
    w.settle();
    for x in [&s, &p] {
        assert_eq!(
            git(&x.dir(), &["branch", "--list", "old"]),
            "",
            "branch survived or came back"
        );
        assert_eq!(bases(&x.dir(), "old"), "", "base refs left behind");
        assert_eq!(x.status()["state"], "in_sync", "{}", x.status());
    }
    assert!(
        backup_holds(&w, p.cfg(), "old", &tip),
        "no backup ref of the deleted tip on the following side"
    );
}
#[test]
fn deleted_branch_propagates_and_is_not_recreated_a() {
    delete_propagates(true);
}
#[test]
fn deleted_branch_propagates_and_is_not_recreated_b() {
    delete_propagates(false);
}

#[test]
fn deletion_against_a_move_on_the_peer_keeps_the_moved_branch() {
    let w = World::new(1);
    git(&w.ra(0), &["branch", "feat"]);
    w.settle();
    commit_on(&w.rb(0), "feat", "b.txt"); // B moves feat ...
    git(&w.ra(0), &["branch", "-D", "feat"]); // ... while A deletes it; neither has synced
    let moved = git(&w.rb(0), &["rev-parse", "feat"]);
    w.sync_b();
    assert_eq!(
        git(&w.rb(0), &["rev-parse", "feat"]),
        moved,
        "the moved branch was deleted"
    );
    w.sync_a();
    assert_eq!(
        git(&w.ra(0), &["rev-parse", "feat"]),
        moved,
        "the move did not win over the delete"
    );
    assert!(
        state_of(&w, &w.cfg_a)["detail"]
            .to_string()
            .contains("recreated"),
        "not reported: {}",
        state_of(&w, &w.cfg_a)
    );
    w.settle();
    for (r, c) in [(w.ra(0), &w.cfg_a), (w.rb(0), &w.cfg_b)] {
        assert_eq!(git(&r, &["rev-parse", "feat"]), moved);
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
        assert!(
            bases(&r, "feat").lines().count() == 2
                && bases(&r, "feat").lines().all(|l| l.starts_with(&moved)),
            "{}",
            bases(&r, "feat")
        );
    }
}

#[test]
fn reset_propagates_with_a_backup_ref_on_the_peer() {
    let w = World::new(1);
    let init = git(&w.ra(0), &["rev-parse", "main"]);
    fs::write(w.ra(0).join("a.txt"), "two\n").unwrap();
    commit_all(&w.ra(0), "c2");
    let c2 = git(&w.ra(0), &["rev-parse", "main"]);
    w.settle();
    assert_eq!(git(&w.rb(0), &["rev-parse", "main"]), c2);
    git(&w.ra(0), &["reset", "-q", "--hard", &init]); // main back from a local-only tip to origin/main
    w.settle();
    assert_eq!(
        git(&w.ra(0), &["rev-parse", "main"]),
        init,
        "the resetting side was moved forward again"
    );
    assert_eq!(
        git(&w.rb(0), &["rev-parse", "main"]),
        init,
        "the reset was not followed"
    );
    assert_eq!(read(w.rb(0).join("a.txt")), "one\n");
    assert_eq!(git(&w.rb(0), &["status", "--porcelain"]), "");
    assert!(
        backup_holds(&w, &w.cfg_b, "main", &c2),
        "no backup ref of the replaced tip"
    );
    for (r, c) in [(w.ra(0), &w.cfg_a), (w.rb(0), &w.cfg_b)] {
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
        assert!(
            bases(&r, "main").lines().count() == 2
                && bases(&r, "main").lines().all(|l| l.starts_with(&init)),
            "{}",
            bases(&r, "main")
        );
    }
}

#[test]
fn reset_against_a_move_on_the_peer_is_diverged_and_changes_nothing() {
    let w = World::new(1);
    let init = git(&w.ra(0), &["rev-parse", "main"]);
    fs::write(w.ra(0).join("a.txt"), "two\n").unwrap();
    commit_all(&w.ra(0), "c2");
    w.settle();
    git(&w.ra(0), &["reset", "-q", "--hard", &init]);
    fs::write(w.rb(0).join("b.txt"), "b\n").unwrap();
    commit_all(&w.rb(0), "c3 on B");
    let c3 = git(&w.rb(0), &["rev-parse", "main"]);
    w.settle();
    assert_eq!(
        git(&w.ra(0), &["rev-parse", "main"]),
        init,
        "the reset was undone (the 0.1.1 rules fast-forward it back)"
    );
    assert_eq!(
        git(&w.rb(0), &["rev-parse", "main"]),
        c3,
        "B's commit was dropped"
    );
    for (r, c) in [(w.ra(0), &w.cfg_a), (w.rb(0), &w.cfg_b)] {
        assert_eq!(state_of(&w, c)["state"], "diverged", "{}", state_of(&w, c));
        assert_eq!(git(&r, &["status", "--porcelain"]), "");
    }
    assert!(!w.ra(0).join("b.txt").exists());
}

#[test]
fn both_deleting_drops_the_bases() {
    let w = World::new(1);
    git(&w.ra(0), &["branch", "old"]);
    w.settle();
    for r in [w.ra(0), w.rb(0)] {
        assert_eq!(bases(&r, "old").lines().count(), 2);
        git(&r, &["branch", "-D", "old"]);
    }
    w.settle();
    for (r, c) in [(w.ra(0), &w.cfg_a), (w.rb(0), &w.cfg_b)] {
        assert_eq!(git(&r, &["branch", "--list", "old"]), "");
        assert_eq!(bases(&r, "old"), "", "base refs left behind");
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
    }
}

#[test]
fn deletion_together_with_the_sync_refs_still_propagates() {
    // branches deleted on the server together with their refs/sync refs came back from the peer within minutes
    let w = World::new(1);
    git(&w.ra(0), &["branch", "old"]);
    w.settle();
    git(&w.ra(0), &["branch", "-D", "old"]);
    for n in git(
        &w.ra(0),
        &["for-each-ref", "--format=%(refname)", "refs/sync"],
    )
    .lines()
    .filter(|n| n.ends_with("/old"))
    {
        git(&w.ra(0), &["update-ref", "-d", n]);
    }
    assert_eq!(bases(&w.ra(0), "old"), "");
    w.settle();
    w.settle();
    for (r, c) in [(w.ra(0), &w.cfg_a), (w.rb(0), &w.cfg_b)] {
        assert_eq!(
            git(&r, &["branch", "--list", "old"]),
            "",
            "deleted branch came back or was kept"
        );
        assert_eq!(bases(&r, "old"), "");
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
    }
}

#[test]
fn differing_bases_after_a_race_are_resolved_from_the_newer_base() {
    // server (A) moves two branches, the laptop (B)
    // follows and records the new tips, server rewrites one and deletes the other before a pass of its own saw the laptop's
    // record. 0.1.2 kept both on the laptop for ever ("sync bases differ"), server's rewrite read as diverged.
    let w = World::new(1);
    let (server, lap) = (w.ra(0), w.rb(0));
    for b in ["rail", "audit"] {
        git(&server, &["branch", b]);
        commit_on(&server, b, &format!("{b}1.txt"));
    }
    w.settle();
    let tip = |d: &Path, b: &str| git(d, &["rev-parse", b]);
    let old_rail = tip(&lap, "rail");
    for b in ["rail", "audit"] {
        commit_on(&server, b, &format!("{b}2.txt"));
    }
    w.sync_b(); // the laptop follows and records the new tips; server runs no pass of its own
    let (new_rail, new_audit) = (tip(&lap, "rail"), tip(&lap, "audit"));
    assert_eq!(new_rail, tip(&server, "rail"));
    git(&server, &["branch", "-f", "rail", &old_rail]);
    commit_on(&server, "rail", "rail2b.txt"); // rewritten: a sibling of new_rail
    git(&server, &["branch", "-D", "audit"]);
    let rewritten = tip(&server, "rail");
    // the race state: each side's own record differs from the other's
    let base =
        |d: &Path, who: &str, b: &str| git(d, &["rev-parse", &format!("refs/sync/{who}/base/{b}")]);
    assert_eq!(
        (base(&server, "alpha", "rail"), base(&lap, "beta", "rail")),
        (old_rail.clone(), new_rail.clone())
    );
    assert_ne!(base(&server, "alpha", "audit"), base(&lap, "beta", "audit"));
    // server first: it moved since its own record, the laptop did not since its own -> server changes and reports nothing
    w.sync_a();
    assert_eq!(tip(&server, "rail"), rewritten);
    assert_eq!(
        git(&server, &["branch", "--list", "audit"]),
        "",
        "server recreated the branch it deleted"
    );
    let st = state_of(&w, &w.cfg_a);
    assert_eq!(st["state"], "in_sync", "{st}");
    assert!(!st["detail"].to_string().contains("bases differ"), "{st}");
    // the laptop: still at its own record, server left its own -> follows the rewrite and the deletion, backup refs first
    w.sync_b();
    assert_eq!(tip(&lap, "rail"), rewritten, "the rewrite was not followed");
    assert_eq!(
        git(&lap, &["branch", "--list", "audit"]),
        "",
        "the deletion was not followed"
    );
    assert!(
        backup_holds(&w, &w.cfg_b, "rail", &new_rail)
            && backup_holds(&w, &w.cfg_b, "audit", &new_audit),
        "no backup ref of a replaced tip"
    );
    w.settle();
    w.settle();
    for (r, c) in [(&server, &w.cfg_a), (&lap, &w.cfg_b)] {
        assert_eq!(tip(r, "rail"), rewritten);
        assert_eq!(git(r, &["branch", "--list", "audit"]), "");
        assert!(
            bases(r, "rail").lines().count() == 2
                && bases(r, "rail").lines().all(|l| l.starts_with(&rewritten)),
            "{}",
            bases(r, "rail")
        );
        assert_eq!(bases(r, "audit"), "", "base refs left behind");
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
    }
}

#[test]
fn commit_then_reset_before_the_own_pass_is_followed_back_by_the_peer() {
    // server committed a commit, the laptop followed, server reset back to the earlier tip before a
    // pass of its own saw the laptop's record ("undo the last commit"). 0.1.2 fast-forwarded server back over its own reset.
    let w = World::new(1);
    let (server, lap) = (w.ra(0), w.rb(0));
    w.settle();
    let tip = |d: &Path| git(d, &["rev-parse", "main"]);
    let old = tip(&server);
    fs::write(server.join("undo.txt"), "undone\n").unwrap();
    commit_all(&server, "to be undone");
    let new = tip(&server);
    w.sync_b(); // the laptop follows the checked-out main and records the new tip; server runs no pass of its own
    assert_eq!(tip(&lap), new);
    git(&server, &["reset", "-q", "--hard", &old]);
    let base = |d: &Path, who: &str| git(d, &["rev-parse", &format!("refs/sync/{who}/base/main")]);
    assert_eq!(
        (base(&server, "alpha"), base(&lap, "beta")),
        (old.clone(), new.clone()),
        "not the race state"
    );
    w.sync_a();
    assert_eq!(
        tip(&server),
        old,
        "server was moved forward over its own reset"
    );
    w.sync_b();
    assert_eq!(tip(&lap), old, "the laptop did not follow the reset");
    assert!(!lap.join("undo.txt").exists());
    assert!(
        backup_holds(&w, &w.cfg_b, "main", &new),
        "no backup ref of the replaced tip"
    );
    w.settle();
    w.settle();
    for (r, c) in [(&server, &w.cfg_a), (&lap, &w.cfg_b)] {
        assert_eq!(
            tip(r),
            old,
            "server must not move, the laptop must stay back at the old tip"
        );
        assert_eq!(git(r, &["status", "--porcelain"]), "");
        assert!(
            bases(r, "main").lines().count() == 2
                && bases(r, "main").lines().all(|l| l.starts_with(&old)),
            "{}",
            bases(r, "main")
        );
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
    }
}

#[test]
fn amend_twice_before_the_own_pass_is_followed_by_the_peer() {
    // quick succession of amends (commit, amend, amend): server amends, the laptop follows
    // and records the amend, server amends again before a pass of its own saw that record. The two records are forks.
    let w = World::new(1);
    let (server, lap) = (w.ra(0), w.rb(0));
    let tip = |d: &Path| git(d, &["rev-parse", "main"]);
    let amend = |text: &str| {
        fs::write(server.join("lane.txt"), text).unwrap();
        git(&server, &["add", "-A"]);
        git(&server, &["commit", "-q", "--amend", "-m", text]);
    };
    fs::write(server.join("lane.txt"), "v1\n").unwrap();
    commit_all(&server, "v1");
    w.settle();
    let v1 = tip(&server);
    assert_eq!(tip(&lap), v1);
    amend("v2\n");
    let v2 = tip(&server);
    w.sync_b(); // the laptop follows the amend of its checked-out main and records it; server runs no pass of its own
    assert_eq!(tip(&lap), v2);
    amend("v3\n");
    let v3 = tip(&server);
    let base = |d: &Path, who: &str| git(d, &["rev-parse", &format!("refs/sync/{who}/base/main")]);
    assert_eq!(
        (base(&server, "alpha"), base(&lap, "beta")),
        (v1.clone(), v2.clone()),
        "not the race state"
    );
    w.sync_a();
    assert_eq!(tip(&server), v3, "server was moved off its own amend");
    let st = state_of(&w, &w.cfg_a);
    assert_eq!(st["state"], "in_sync", "{st}");
    assert!(!st["detail"].to_string().contains("bases differ"), "{st}");
    w.sync_b();
    assert_eq!(tip(&lap), v3, "the second amend was not followed");
    assert_eq!(read(lap.join("lane.txt")), "v3\n");
    assert!(
        backup_holds(&w, &w.cfg_b, "main", &v2),
        "no backup ref of the replaced tip"
    );
    w.settle();
    w.settle();
    for (r, c) in [(&server, &w.cfg_a), (&lap, &w.cfg_b)] {
        assert_eq!(tip(r), v3);
        assert_eq!(git(r, &["status", "--porcelain"]), "");
        assert!(
            bases(r, "main").lines().count() == 2
                && bases(r, "main").lines().all(|l| l.starts_with(&v3)),
            "{}",
            bases(r, "main")
        );
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
    }
}

#[test]
fn a_fresh_clone_on_one_side_deletes_nothing_on_the_other() {
    // A re-clone (or a wiped refs/sync) holds no base at all: what it lacks is not a deletion, its branches come back.
    let w = World::new(1);
    git(&w.ra(0), &["branch", "feat"]);
    commit_on(&w.ra(0), "feat", "f.txt"); // local-only: origin never saw it
    w.settle();
    let tip = git(&w.rb(0), &["rev-parse", "feat"]);
    fs::remove_dir_all(w.rb(0)).unwrap();
    git(
        &w.base,
        &[
            "clone",
            "-q",
            w.origin.join("org/r0.git").to_str().unwrap(),
            w.rb(0).to_str().unwrap(),
        ],
    );
    w.settle();
    for (r, c) in [(w.ra(0), &w.cfg_a), (w.rb(0), &w.cfg_b)] {
        assert_eq!(
            git(&r, &["rev-parse", "feat"]),
            tip,
            "a branch was lost to the re-clone"
        );
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
    }
}

#[test]
fn first_run_initialises_bases_for_in_sync_branches_and_changes_nothing_else() {
    let w = World::new(1);
    git(&w.ra(0), &["branch", "same"]);
    for (r, f) in [(w.ra(0), "da.txt"), (w.rb(0), "db.txt")] {
        git(&r, &["branch", "d"]);
        commit_on(&r, "d", f);
    } // diverged
    fs::write(w.ra(0).join("a.txt"), "uncommitted\n").unwrap();
    w.settle();
    w.settle();
    // back to the 0.1.1 layout: no base ref and no base mirror anywhere
    for r in [w.ra(0), w.rb(0)] {
        for n in git(&r, &["for-each-ref", "--format=%(refname)", "refs/sync"])
            .lines()
            .filter(|n| n.contains("/base/"))
        {
            git(&r, &["update-ref", "-d", n]);
        }
    }
    let rest = |w: &World| {
        [w.ra(0), w.rb(0)].map(|r| {
            let refs = git(&r, &["for-each-ref"])
                .lines()
                .filter(|l| !l.contains("/base/"))
                .collect::<Vec<_>>()
                .join("\n");
            (
                refs,
                git(&r, &["status", "--porcelain"]),
                read(r.join("a.txt")),
            )
        })
    };
    let before = rest(&w);
    w.settle();
    assert_eq!(
        before,
        rest(&w),
        "the first run changed more than base refs"
    );
    assert_eq!(read(w.rb(0).join("a.txt")), "uncommitted\n");
    for (r, me, peer) in [(w.ra(0), "alpha", "beta"), (w.rb(0), "beta", "alpha")] {
        for b in ["main", "same"] {
            let tip = git(&r, &["rev-parse", b]);
            for who in [me, peer] {
                assert_eq!(
                    git(&r, &["rev-parse", &format!("refs/sync/{who}/base/{b}")]),
                    tip,
                    "{who} base of {b}"
                );
            }
        }
        assert_eq!(bases(&r, "d"), "", "a diverged branch has no agreed tip");
    }
}

#[test]
fn unreachable_or_branchless_peer_never_deletes() {
    let w = World::new(1);
    git(&w.ra(0), &["branch", "old"]);
    commit_on(&w.ra(0), "old", "o.txt");
    w.settle();
    let heads = |r: &Path| git(r, &["for-each-ref", "refs/heads"]);
    let before = heads(&w.rb(0));
    assert_eq!(before.lines().count(), 2);
    // B's mirror of A's branch is gone and A cannot be reached: an absent peer branch proves nothing
    git(&w.rb(0), &["update-ref", "-d", "refs/sync/alpha/heads/old"]);
    let good = read(w.cfg_b.clone());
    fs::write(
        &w.cfg_b,
        cfg_json(
            "beta",
            "alpha",
            &w.b,
            &w.a,
            &w.cfg_a,
            &w.base.join("rt-b"),
            Some(vec!["/nonexistent/ssh".into(), "peer".into()]),
        ),
    )
    .unwrap();
    w.sync_b();
    assert_eq!(
        heads(&w.rb(0)),
        before,
        "deleted on the word of an unreachable peer"
    );
    fs::write(&w.cfg_b, good).unwrap();
    // A lists no branch at all (unborn HEAD, damaged refs): a broken listing, not a mass deletion
    let (main, old) = (
        git(&w.ra(0), &["rev-parse", "main"]),
        git(&w.ra(0), &["rev-parse", "old"]),
    );
    for b in ["refs/heads/old", "refs/heads/main"] {
        git(&w.ra(0), &["update-ref", "-d", b]);
    }
    w.sync_b();
    assert_eq!(
        heads(&w.rb(0)),
        before,
        "deleted on the word of a peer without branches"
    );
    // A comes back: nothing was lost on either side
    git(&w.ra(0), &["update-ref", "refs/heads/main", &main]);
    git(&w.ra(0), &["update-ref", "refs/heads/old", &old]);
    w.settle();
    assert_eq!(heads(&w.ra(0)), before);
    assert_eq!(heads(&w.rb(0)), before);
    for c in [&w.cfg_a, &w.cfg_b] {
        assert_eq!(state_of(&w, c)["state"], "in_sync", "{}", state_of(&w, c));
    }
}

#[test]
fn linked_worktrees_are_skipped_and_their_branch_never_moved() {
    let w = World::new(1);
    git(&w.ra(0), &["branch", "lane"]);
    git(&w.rb(0), &["branch", "lane"]);
    // a linked worktree inside the root: .git is a file
    let wt = w.a.join("org/lane-wt");
    git(
        &w.ra(0),
        &["worktree", "add", "-q", wt.to_str().unwrap(), "lane"],
    );
    assert!(wt.join(".git").is_file());
    // the peer advances lane
    git(&w.rb(0), &["checkout", "-q", "lane"]);
    fs::write(w.rb(0).join("l.txt"), "l").unwrap();
    commit_all(&w.rb(0), "lane c");
    git(&w.rb(0), &["checkout", "-q", "main"]);
    let before = git(&w.ra(0), &["rev-parse", "lane"]);
    w.settle();
    assert_eq!(
        git(&w.ra(0), &["rev-parse", "lane"]),
        before,
        "branch checked out in a worktree was moved"
    );
    let st = w.status(&w.cfg_a);
    assert!(
        st["repos"]["org/r0"]["detail"]
            .to_string()
            .contains("checked out in worktree"),
        "{st}"
    );
    assert!(
        st["repos"].get("org/lane-wt").is_none(),
        "linked worktree must not be a repo"
    );
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
}

#[test]
fn large_untracked_files_are_not_carried_and_too_many_skip_the_snapshot() {
    let w = World::new(1);
    fs::write(w.ra(0).join("big.iso"), vec![7u8; 150_000]).unwrap();
    fs::write(w.ra(0).join("small.txt"), "small\n").unwrap();
    w.settle();
    assert_eq!(read(w.rb(0).join("small.txt")), "small\n");
    assert!(!w.rb(0).join("big.iso").exists(), "large file shipped");
    assert!(
        w.status(&w.cfg_a)["repos"]["org/r0"]["notes"]
            .to_string()
            .contains("big.iso")
    );
    // the blob must not even be in A's snapshot
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(w.ra(0))
            .args(["cat-file", "-e", "refs/sync/alpha/wip/main:big.iso"])
            .status()
            .unwrap()
            .code()
            != Some(0)
    );
    for i in 0..4 {
        fs::write(w.ra(0).join(format!("huge{i}.bin")), vec![1u8; 120_000]).unwrap();
    }
    fs::write(w.ra(0).join("small2.txt"), "x\n").unwrap();
    w.settle();
    assert_eq!(w.status(&w.cfg_a)["repos"]["org/r0"]["state"], "skipped");
    assert!(!w.rb(0).join("small2.txt").exists());
}

#[test]
fn interrupted_fast_forward_gets_its_index_repaired() {
    let w = World::new(1);
    fs::write(w.ra(0).join("a.txt"), "two\n").unwrap();
    commit_all(&w.ra(0), "c2");
    w.sync_a();
    let r = w.rb(0);
    // reproduce the crash state: branch moved + marker written, real index still at the old tree
    git(&r, &["fetch", "-q", w.ra(0).to_str().unwrap(), "main"]);
    let new = git(&r, &["rev-parse", "FETCH_HEAD"]);
    git(&r, &["checkout", "-q", "--detach", "HEAD"]); // keep worktree files at old state, then move the branch ref only
    git(
        &r,
        &["update-ref", "refs/sync/beta/pending-index/main", &new],
    );
    git(&r, &["update-ref", "refs/heads/main", &new]);
    git(&r, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    fs::write(r.join("a.txt"), "two\n").unwrap(); // worktree == new tree, index == old tree
    assert_ne!(git(&r, &["status", "--porcelain"]), "");
    // user's git holds the lock: the repo is skipped and the marker stays
    fs::write(r.join(".git/index.lock"), "").unwrap();
    w.sync_b();
    assert!(
        git(&r, &["for-each-ref", "refs/sync/beta/pending-index"]).contains("pending-index/main")
    );
    fs::remove_file(r.join(".git/index.lock")).unwrap();
    w.sync_b();
    assert_eq!(git(&r, &["status", "--porcelain"]), "");
    assert_eq!(
        git(&r, &["for-each-ref", "refs/sync/beta/pending-index"]),
        ""
    );
}

#[test]
fn path_traversal_in_repo_names_is_refused() {
    let w = World::new(1);
    for args in [
        ["notify", "../.."],
        ["list", "../.."],
        ["sync", "org/../../x"],
    ] {
        let o = Command::new(BIN)
            .arg("--config")
            .arg(&w.cfg_a)
            .args(args)
            .output()
            .unwrap();
        assert!(!o.status.success(), "{args:?} accepted");
    }
}

fn set_cfg(cfg: &Path, key: &str, v: serde_json::Value) {
    let mut j: serde_json::Value = serde_json::from_str(&fs::read_to_string(cfg).unwrap()).unwrap();
    j[key] = v;
    fs::write(cfg, j.to_string()).unwrap();
}

#[test]
fn repos_pair_by_identity_across_different_layouts_and_report_the_unpaired() {
    let w = World::new(3);
    // the peer keeps its clones under other names; r1 lost its origin there, r2 stays put
    fs::create_dir_all(w.b.join("short")).unwrap();
    fs::rename(w.rb(0), w.b.join("short/zero")).unwrap();
    fs::rename(w.rb(1), w.b.join("short/one")).unwrap();
    git(&w.b.join("short/one"), &["remote", "remove", "origin"]);
    let b0 = w.b.join("short/zero");
    fs::write(w.ra(0).join("a.txt"), "from A\n").unwrap();
    commit_all(&w.ra(0), "A commit");
    fs::write(w.ra(2).join("a.txt"), "r2 edit\n").unwrap();
    fs::write(w.ra(1).join("a.txt"), "r1 edit\n").unwrap();
    w.settle();
    assert_eq!(read(b0.join("a.txt")), "from A\n");
    assert_eq!(read(w.rb(2).join("a.txt")), "r2 edit\n");
    assert_eq!(
        read(w.b.join("short/one/a.txt")),
        "one\n",
        "unpaired repo must be left alone"
    );
    let st = w.status(&w.cfg_a);
    assert_eq!(st["repos"]["org/r1"]["state"], "unpaired");
    assert!(
        st["repos"]["org/r1"]["detail"]
            .to_string()
            .contains("no twin"),
        "{st}"
    );
    // and back: a commit on the renamed twin reaches A
    fs::write(b0.join("n.txt"), "n\n").unwrap();
    commit_all(&b0, "B side commit");
    w.settle();
    assert_eq!(
        git(&w.ra(0), &["rev-parse", "main"]),
        git(&b0, &["rev-parse", "main"])
    );
}

#[test]
fn a_git_level_fetch_error_is_that_repos_problem_not_a_peer_outage() {
    let w = World::new(2);
    fs::write(w.rb(0).join("a.txt"), "B uncommitted\n").unwrap();
    fs::write(w.rb(1).join("c.txt"), "c\n").unwrap();
    commit_all(&w.rb(1), "B commit");
    w.sync_b(); // publish
    // break B's repo 1: remove the new commit object so upload-pack fails for it
    let c = git(&w.rb(1), &["rev-parse", "HEAD"]);
    fs::remove_file(
        w.rb(1)
            .join(format!(".git/objects/{}/{}", &c[..2], &c[2..])),
    )
    .unwrap();
    let (out, err) = w.run(&w.cfg_a, &["sync"]);
    assert!(
        !err.contains("unreachable"),
        "whole peer marked offline: {err}"
    );
    assert!(out.contains("repos=2"));
    let st = w.status(&w.cfg_a);
    assert_eq!(st["peer_reachable"], true);
    assert_eq!(st["repos"]["org/r1"]["state"], "error", "{st}");
    assert_eq!(
        read(w.ra(0).join("a.txt")),
        "B uncommitted\n",
        "the healthy repo must still sync"
    );
}

#[test]
fn allowlist_limits_which_repos_sync() {
    let w = World::new(2);
    let id = format!("{}", w.origin.join("org/r0.git").display()).to_lowercase();
    set_cfg(&w.cfg_a, "only", serde_json::json!([id.clone()]));
    set_cfg(&w.cfg_b, "only", serde_json::json!([id]));
    fs::write(w.ra(0).join("a.txt"), "in allowlist\n").unwrap();
    fs::write(w.ra(1).join("a.txt"), "outside\n").unwrap();
    w.settle();
    assert_eq!(read(w.rb(0).join("a.txt")), "in allowlist\n");
    assert_eq!(read(w.rb(1).join("a.txt")), "one\n");
    assert!(
        git(&w.ra(1), &["for-each-ref", "refs/sync"]).is_empty(),
        "repo outside the allowlist was touched"
    );
    assert!(w.status(&w.cfg_a)["repos"].get("org/r1").is_none());
}

#[test]
fn skip_prefixes_ignore_repos_entirely() {
    let w = World::new(2);
    set_cfg(&w.cfg_a, "skip_prefixes", serde_json::json!(["org/r1"]));
    set_cfg(&w.cfg_b, "skip_prefixes", serde_json::json!(["org/r1"]));
    fs::write(w.ra(0).join("a.txt"), "x\n").unwrap();
    fs::write(w.ra(1).join("a.txt"), "y\n").unwrap();
    w.settle();
    assert_eq!(read(w.rb(0).join("a.txt")), "x\n");
    assert_eq!(read(w.rb(1).join("a.txt")), "one\n");
    assert!(w.status(&w.cfg_a)["repos"].get("org/r1").is_none());
}

// ---- clean again after published uncommitted state: the peer must converge to clean, not keep a stale copy ----
// (found in the notes repository: create on one side, edit on the other, delete on the first -> the file used to come back)

/// One side of a pair: its repo directory and its sync function. `S` is the side that creates and finally deletes, `P` the other.
struct Side<'a> {
    w: &'a World,
    a_side: bool,
}
impl Side<'_> {
    fn dir(&self) -> PathBuf {
        if self.a_side {
            self.w.ra(0)
        } else {
            self.w.rb(0)
        }
    }
    fn cfg(&self) -> &Path {
        if self.a_side {
            &self.w.cfg_a
        } else {
            &self.w.cfg_b
        }
    }
    fn sync(&self) -> String {
        if self.a_side {
            self.w.sync_a()
        } else {
            self.w.sync_b()
        }
    }
    fn status(&self) -> serde_json::Value {
        self.w.status(if self.a_side {
            &self.w.cfg_a
        } else {
            &self.w.cfg_b
        })["repos"]["org/r0"]
            .clone()
    }
    fn put(&self, f: &str, c: &str) {
        fs::write(self.dir().join(f), c).unwrap();
    }
    fn rm(&self, f: &str) {
        fs::remove_file(self.dir().join(f)).unwrap();
    }
    fn has(&self, f: &str) -> bool {
        self.dir().join(f).exists()
    }
    fn text(&self, f: &str) -> String {
        read(self.dir().join(f))
    }
    fn porcelain(&self) -> String {
        git(&self.dir(), &["status", "--porcelain"])
    }
    fn head(&self) -> String {
        git(&self.dir(), &["rev-parse", "HEAD"])
    }
}
fn pair(w: &World, creator_is_a: bool) -> (Side<'_>, Side<'_>) {
    (
        Side {
            w,
            a_side: creator_is_a,
        },
        Side {
            w,
            a_side: !creator_is_a,
        },
    )
}

/// Both sides clean, in sync, and still converged after more passes (no ping-pong, no stray worktree change).
fn assert_converged_clean(w: &World, s: &Side, p: &Side, head: &str) {
    let refs = |w: &World| {
        (
            git(&w.ra(0), &["for-each-ref"]),
            git(&w.rb(0), &["for-each-ref"]),
        )
    };
    w.settle();
    let r0 = refs(w);
    for _ in 0..3 {
        w.settle();
    }
    assert_eq!(r0, refs(w), "refs kept changing: ping-pong");
    assert!(w.sync_a().contains("actions=0") && w.sync_b().contains("actions=0"));
    for x in [s, p] {
        assert_eq!(x.porcelain(), "", "side not clean");
        assert_eq!(x.head(), head, "HEAD moved: cgpr must never commit");
        assert_eq!(x.status()["state"], "in_sync", "{}", x.status());
    }
}

fn create_edit_delete(creator_is_a: bool) {
    let w = World::new(1);
    let (s, p) = pair(&w, creator_is_a);
    let head = s.head();
    s.put("note.md", "first\n");
    w.settle();
    assert_eq!(p.text("note.md"), "first\n");
    p.put("note.md", "first, edited on the peer\n");
    w.settle();
    assert_eq!(
        s.text("note.md"),
        "first, edited on the peer\n",
        "the peer's edit did not arrive"
    );
    // the creator deletes the file again: it only ever existed as uncommitted work
    s.rm("note.md");
    w.settle();
    assert!(
        !p.has("note.md"),
        "deleted note came back / was never removed on the peer"
    );
    assert!(!s.has("note.md"));
    // and the replaced state is recoverable from a backup ref on the peer (backup before any worktree change)
    let (out, _) = w.run(
        if creator_is_a { &w.cfg_b } else { &w.cfg_a },
        &["backups", "org/r0"],
    );
    let saved = out
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(_, n)| n.to_string())
        .filter(|n| n.contains("/backup/"))
        .any(|n| {
            Command::new("git")
                .arg("-C")
                .arg(p.dir())
                .args(["show", &format!("{n}:note.md")])
                .output()
                .map(|o| o.stdout == b"first, edited on the peer\n")
                .unwrap_or(false)
        });
    assert!(
        saved,
        "no backup holds the peer's last version of the deleted note:\n{out}"
    );
    assert_converged_clean(&w, &s, &p, &head);
}
#[test]
fn create_edit_delete_converges_to_clean_creator_a() {
    create_edit_delete(true);
}
#[test]
fn create_edit_delete_converges_to_clean_creator_b() {
    create_edit_delete(false);
}

/// The mirror image: the OTHER side deletes what the creator made (and the creator edited in between).
fn create_edit_then_peer_deletes(creator_is_a: bool) {
    let w = World::new(1);
    let (s, p) = pair(&w, creator_is_a);
    let head = s.head();
    s.put("note.md", "v1\n");
    w.settle();
    s.put("note.md", "v2 by the creator\n");
    w.settle();
    assert_eq!(p.text("note.md"), "v2 by the creator\n");
    p.rm("note.md");
    w.settle();
    assert!(
        !s.has("note.md"),
        "peer's deletion never reached the creator"
    );
    assert_converged_clean(&w, &s, &p, &head);
}
#[test]
fn peer_deletes_what_the_creator_made_creator_a() {
    create_edit_then_peer_deletes(true);
}
#[test]
fn peer_deletes_what_the_creator_made_creator_b() {
    create_edit_then_peer_deletes(false);
}

#[test]
fn tracked_edit_reverted_on_the_other_side_after_a_further_edit_converges() {
    let w = World::new(1);
    let (s, p) = pair(&w, true);
    let head = s.head();
    s.put("a.txt", "edit 1\n");
    w.settle();
    p.put("a.txt", "edit 2\n");
    w.settle();
    git(&s.dir(), &["checkout", "-q", "--", "a.txt"]); // back to HEAD on the first side
    w.settle();
    assert_eq!(p.text("a.txt"), "one\n", "revert never reached the peer");
    assert_converged_clean(&w, &s, &p, &head);
}

#[test]
fn created_and_deleted_before_the_peer_ever_saw_it_leaves_no_trace_and_no_conflict() {
    let w = World::new(1);
    let (s, p) = pair(&w, true);
    let head = s.head();
    s.put("note.md", "short-lived\n");
    s.sync(); // published, the peer has not fetched yet
    s.rm("note.md");
    s.sync(); // clean marker replaces it
    w.settle();
    assert!(!p.has("note.md"));
    // the peer is not stuck: its own edit flows back and nothing reports a conflict
    p.put("a.txt", "peer edit\n");
    w.settle();
    assert_eq!(s.text("a.txt"), "peer edit\n");
    assert!(
        !s.status().to_string().contains("conflict")
            && !p.status().to_string().contains("conflict")
    );
    git(&p.dir(), &["checkout", "-q", "--", "a.txt"]);
    w.settle();
    assert_converged_clean(&w, &s, &p, &head);
}

#[test]
fn peer_offline_edit_is_not_a_conflict_with_a_clean_marker_it_never_applied() {
    let w = World::new(1);
    let (s, p) = pair(&w, true);
    let head = s.head();
    s.put("note.md", "x\n");
    s.sync();
    s.rm("note.md");
    s.sync(); // marker; the peer has been offline for all of it
    p.put("b.txt", "offline edit on the peer\n");
    w.settle();
    assert_eq!(
        s.text("b.txt"),
        "offline edit on the peer\n",
        "the offline edit was blocked by a marker it had nothing to revert"
    );
    for x in [&s, &p] {
        assert_ne!(x.status()["state"], "conflict", "{}", x.status());
    }
    s.rm("b.txt");
    w.settle();
    assert!(!p.has("b.txt"));
    assert_converged_clean(&w, &s, &p, &head);
}

/// Concurrent delete and edit of the same file, the creator deletes: its worktree is clean (the file only ever existed as
/// uncommitted work), so it yields to the peer's edit like any clean worktree does. The edit wins, nothing is lost.
fn creator_deletes_while_peer_edits(creator_is_a: bool) {
    let w = World::new(1);
    let (s, p) = pair(&w, creator_is_a);
    s.put("note.md", "v1\n");
    w.settle();
    s.rm("note.md");
    p.put("note.md", "v2 from the peer\n"); // neither has synced yet
    s.sync();
    p.sync();
    s.sync();
    p.sync();
    assert_eq!(
        p.text("note.md"),
        "v2 from the peer\n",
        "the peer's edit was overwritten"
    );
    w.settle();
    assert_eq!(
        s.text("note.md"),
        "v2 from the peer\n",
        "the edit did not win over the concurrent delete"
    );
    for x in [&s, &p] {
        assert_eq!(x.status()["state"], "in_sync", "{}", x.status());
    }
    let refs = |w: &World| {
        (
            git(&w.ra(0), &["for-each-ref"]),
            git(&w.rb(0), &["for-each-ref"]),
        )
    };
    let r0 = refs(&w);
    for _ in 0..3 {
        w.settle();
    }
    assert_eq!(r0, refs(&w), "refs kept changing: ping-pong");
}
#[test]
fn concurrent_delete_by_the_creator_and_edit_by_the_peer_keeps_the_edit_a() {
    creator_deletes_while_peer_edits(true);
}
#[test]
fn concurrent_delete_by_the_creator_and_edit_by_the_peer_keeps_the_edit_b() {
    creator_deletes_while_peer_edits(false);
}

/// The peer deletes (it applied the creator's state first, so its deletion is a real local change) while the creator edits
/// further: a true conflict. Nothing is overwritten on either side and both states stay as refs.
fn peer_deletes_while_creator_edits(creator_is_a: bool) {
    let w = World::new(1);
    let (s, p) = pair(&w, creator_is_a);
    s.put("note.md", "v1\n");
    w.settle();
    p.rm("note.md");
    s.put("note.md", "v2 from the creator\n"); // neither has synced yet
    p.sync();
    s.sync();
    p.sync();
    s.sync();
    assert_eq!(
        s.text("note.md"),
        "v2 from the creator\n",
        "the creator's edit was overwritten"
    );
    assert!(
        !p.has("note.md"),
        "the peer's deletion was undone behind its back"
    );
    assert_eq!(p.status()["state"], "conflict", "{}", p.status());
    let creator = if s.a_side { "alpha" } else { "beta" };
    assert_eq!(
        git(
            &p.dir(),
            &["show", &format!("refs/sync/{creator}/wip/main:note.md")]
        ),
        "v2 from the creator"
    );
    // and the conflict is stable: more passes change neither worktree
    for _ in 0..2 {
        w.settle();
    }
    assert_eq!(s.text("note.md"), "v2 from the creator\n");
    assert!(!p.has("note.md"));
}
#[test]
fn concurrent_delete_by_the_peer_and_edit_by_the_creator_is_a_conflict_nothing_lost_a() {
    peer_deletes_while_creator_edits(true);
}
#[test]
fn concurrent_delete_by_the_peer_and_edit_by_the_creator_is_a_conflict_nothing_lost_b() {
    peer_deletes_while_creator_edits(false);
}

#[test]
fn delete_then_recreate_with_new_content_converges() {
    let w = World::new(1);
    let (s, p) = pair(&w, true);
    let head = s.head();
    s.put("note.md", "one\n");
    w.settle();
    s.rm("note.md");
    w.settle();
    assert!(!p.has("note.md"));
    s.put("note.md", "two\n");
    w.settle();
    assert_eq!(p.text("note.md"), "two\n");
    p.rm("note.md");
    w.settle();
    assert!(!s.has("note.md"));
    assert_converged_clean(&w, &s, &p, &head);
}

#[test]
fn a_commit_after_going_clean_withdraws_the_marker_and_carries_the_head() {
    let w = World::new(1);
    let (s, p) = pair(&w, true);
    s.put("note.md", "x\n");
    w.settle();
    s.rm("note.md");
    w.settle();
    assert!(
        git(&s.dir(), &["for-each-ref", "refs/sync/alpha/wip"]).contains("wip/main"),
        "marker expected while clean at the same HEAD"
    );
    s.put("new.md", "committed\n");
    commit_all(&s.dir(), "a real commit");
    w.settle();
    assert_eq!(p.head(), s.head());
    assert_eq!(p.text("new.md"), "committed\n");
    assert_eq!(
        git(
            &s.dir(),
            &["for-each-ref", "refs/sync/alpha/wip", "refs/sync/beta/wip"]
        ),
        "",
        "stale markers must be withdrawn once HEAD moved"
    );
    assert_eq!(
        git(
            &p.dir(),
            &["for-each-ref", "refs/sync/alpha/wip", "refs/sync/beta/wip"]
        ),
        ""
    );
    for x in [&s, &p] {
        assert_eq!(x.porcelain(), "");
        assert_eq!(x.status()["state"], "in_sync", "{}", x.status());
    }
}

#[test]
fn deleting_a_note_and_committing_something_else_in_one_go_follows_on_the_peer() {
    let w = World::new(1);
    let (s, p) = pair(&w, true);
    s.put("note.md", "scratch\n");
    w.settle();
    s.rm("note.md");
    s.put("other.md", "kept\n");
    commit_all(&s.dir(), "commit other, the scratch note is gone");
    w.settle();
    assert!(!p.has("note.md") && p.text("other.md") == "kept\n");
    for x in [&s, &p] {
        assert_eq!(x.porcelain(), "");
        assert_eq!(x.status()["state"], "in_sync", "{}", x.status());
    }
}

#[test]
fn both_going_clean_at_the_same_moment_settles_without_ping_pong() {
    let w = World::new(1);
    let (s, p) = pair(&w, true);
    let head = s.head();
    s.put("note.md", "x\n");
    w.settle();
    s.rm("note.md");
    p.rm("note.md"); // both delete before either synced
    s.sync();
    p.sync(); // two different markers now
    assert_converged_clean(&w, &s, &p, &head);
    // both ends hold the same snapshot commit afterwards
    assert_eq!(
        git(
            &s.dir(),
            &[
                "rev-parse",
                &format!(
                    "refs/sync/{}/wip/main",
                    if s.a_side { "alpha" } else { "beta" }
                )
            ]
        ),
        git(
            &p.dir(),
            &[
                "rev-parse",
                &format!(
                    "refs/sync/{}/wip/main",
                    if p.a_side { "alpha" } else { "beta" }
                )
            ]
        )
    );
}
