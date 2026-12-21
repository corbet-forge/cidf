//! Thin git runner. Every call: no prompts, no hooks, no LFS filters, no gc, explicit -c options only.
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

pub static PROCS: AtomicU64 = AtomicU64::new(0);
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// Prefix of errors that mean "skip this repo" rather than "something broke".
pub const SKIP: &str = "SKIP: ";
pub const ZERO: &str = "0000000000000000000000000000000000000000";

pub struct Git {
    pub dir: PathBuf,
    pub gitdir: PathBuf,
    pub ssh_command: Option<String>,
    pub identity: String,
    pub max_untracked: u64,
    pub max_big: usize,
}

pub struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Git {
    pub fn new(dir: &Path, ssh_command: Option<String>, identity: &str) -> Git {
        let gitdir = crate::refs::plain_gitdir(dir).unwrap_or_else(|| dir.join(".git"));
        Git {
            dir: dir.to_path_buf(),
            gitdir,
            ssh_command,
            identity: identity.to_string(),
            max_untracked: u64::MAX,
            max_big: usize::MAX,
        }
    }

    pub fn limits(mut self, max_untracked: u64, max_big: usize) -> Git {
        self.max_untracked = max_untracked;
        self.max_big = max_big;
        self
    }

    pub fn cmd(&self, args: &[&str], envs: &[(&str, &OsStr)]) -> Command {
        let mut c = Command::new("git");
        c.arg("-C")
            .arg(&self.dir)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.quotepath=off",
                "-c",
                "filter.lfs.clean=cat",
                "-c",
                "filter.lfs.smudge=cat",
                "-c",
                "filter.lfs.process=",
                "-c",
                "filter.lfs.required=false",
                "-c",
                "submodule.recurse=false",
                "-c",
                "advice.detachedHead=false",
            ])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_NAME", &self.identity)
            .env("GIT_AUTHOR_EMAIL", format!("{}@localhost", self.identity))
            .env("GIT_COMMITTER_NAME", &self.identity)
            .env(
                "GIT_COMMITTER_EMAIL",
                format!("{}@localhost", self.identity),
            )
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(Stdio::null());
        if let Some(s) = &self.ssh_command {
            c.env("GIT_SSH_COMMAND", s);
        }
        for (k, v) in envs {
            c.env(k, v);
        }
        c
    }

    pub fn run(&self, args: &[&str], envs: &[(&str, &OsStr)], stdin: Option<&str>) -> Out {
        PROCS.fetch_add(1, Ordering::Relaxed);
        let mut c = self.cmd(args, envs);
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        if stdin.is_some() {
            c.stdin(Stdio::piped());
        }
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => {
                return Out {
                    ok: false,
                    stdout: String::new(),
                    stderr: format!("spawn git: {e}"),
                };
            }
        };
        if let (Some(s), Some(mut i)) = (stdin, child.stdin.take()) {
            let _ = i.write_all(s.as_bytes());
        }
        match child.wait_with_output() {
            Ok(o) => Out {
                ok: o.status.success(),
                stdout: String::from_utf8_lossy(&o.stdout).to_string(),
                stderr: String::from_utf8_lossy(&o.stderr).trim().to_string(),
            },
            Err(e) => Out {
                ok: false,
                stdout: String::new(),
                stderr: e.to_string(),
            },
        }
    }

    pub fn ok(&self, args: &[&str]) -> Result<String, String> {
        let o = self.run(args, &[], None);
        if o.ok {
            Ok(o.stdout.trim().to_string())
        } else {
            Err(format!("git {}: {}", args.join(" "), o.stderr))
        }
    }

    pub fn rev_tree(&self, rev: &str) -> Result<String, String> {
        self.ok(&["rev-parse", "--verify", "-q", &format!("{rev}^{{tree}}")])
    }

    pub fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.run(&["merge-base", "--is-ancestor", a, b], &[], None)
            .ok
    }

    fn tmp_index(&self) -> PathBuf {
        self.gitdir
            .join(format!("{}-index.{}", crate::NAME, std::process::id()))
    }

    /// Build the full worktree tree (tracked + untracked, .gitignore honoured, LFS-tracked paths excluded)
    /// through a temporary index. Returns (tree, index path); caller removes the index with `drop_index`.
    pub fn snapshot_index(&self) -> Result<(String, PathBuf, Vec<String>), String> {
        let idx = self.tmp_index();
        let _ = std::fs::remove_file(&idx);
        let shared = std::fs::read_dir(&self.gitdir)
            .map(|d| {
                d.flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with("sharedindex."))
            })
            .unwrap_or(false);
        let copied = !shared && std::fs::copy(self.gitdir.join("index"), &idx).is_ok(); // keeps the stat cache: cheap when idle
        let env = [("GIT_INDEX_FILE", idx.as_os_str())];
        if !copied {
            let _ = std::fs::remove_file(&idx);
            if self
                .run(&["rev-parse", "--verify", "-q", "HEAD"], &[], None)
                .ok
            {
                let o = self.run(&["read-tree", "HEAD"], &env, None);
                if !o.ok {
                    return Err(format!("read-tree HEAD: {}", o.stderr));
                }
            }
        }
        let big = self.big_untracked();
        if big.len() > self.max_big {
            let _ = std::fs::remove_file(&idx);
            return Err(format!(
                "{SKIP}{} untracked files above {} bytes (limit {}); snapshot skipped",
                big.len(),
                self.max_untracked,
                self.max_big
            ));
        }
        let mut specs = String::from(".\0:(exclude,attr:filter=lfs)\0");
        for f in &big {
            specs.push_str(&format!(":(exclude,literal){f}\0"));
        }
        let o = self.run(
            &["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"],
            &env,
            Some(&specs),
        );
        if !o.ok {
            let _ = std::fs::remove_file(&idx);
            return Err(format!("add -A: {}", o.stderr));
        }
        let o = self.run(&["write-tree"], &env, None);
        if !o.ok {
            let _ = std::fs::remove_file(&idx);
            return Err(format!("write-tree: {}", o.stderr));
        }
        Ok((o.stdout.trim().to_string(), idx, big))
    }

    /// Untracked, non-ignored files above the size limit (they are left out of snapshots).
    fn big_untracked(&self) -> Vec<String> {
        if self.max_untracked == u64::MAX {
            return vec![];
        }
        let o = self.run(&["ls-files", "-o", "--exclude-standard", "-z"], &[], None);
        o.stdout
            .split('\0')
            .filter(|p| !p.is_empty())
            .filter(|p| {
                std::fs::symlink_metadata(self.dir.join(p))
                    .map(|m| m.is_file() && m.len() > self.max_untracked)
                    .unwrap_or(false)
            })
            .map(String::from)
            .collect()
    }

    pub fn snapshot_tree(&self) -> Result<(String, Vec<String>), String> {
        let (t, idx, big) = self.snapshot_index()?;
        let _ = std::fs::remove_file(idx);
        Ok((t, big))
    }

    pub fn commit_tree(&self, tree: &str, parents: &[&str], msg: &str) -> Result<String, String> {
        let mut a = vec!["commit-tree", tree];
        for p in parents {
            a.push("-p");
            a.push(p);
        }
        a.push("-m");
        a.push(msg);
        self.ok(&a)
    }

    /// CAS ref update. `old` None = must not exist.
    pub fn update_ref(&self, name: &str, new: &str, old: Option<&str>) -> Result<(), String> {
        self.ok(&["update-ref", name, new, old.unwrap_or(ZERO)])
            .map(|_| ())
    }
    pub fn delete_ref(&self, name: &str, old: &str) -> Result<(), String> {
        self.ok(&["update-ref", "-d", name, old]).map(|_| ())
    }

    /// (commit, tree, first parent) for several commits in one call.
    pub fn metas(
        &self,
        commits: &[String],
    ) -> std::collections::HashMap<String, (String, Option<String>)> {
        let mut m = std::collections::HashMap::new();
        if commits.is_empty() {
            return m;
        }
        let mut a: Vec<&str> = vec!["log", "--no-walk=unsorted", "--format=%H %T %P"];
        for c in commits {
            a.push(c);
        }
        let o = self.run(&a, &[], None);
        for l in o.stdout.lines() {
            let mut it = l.split(' ');
            if let (Some(c), Some(t)) = (it.next(), it.next()) {
                m.insert(
                    c.to_string(),
                    (t.to_string(), it.next().map(|s| s.to_string())),
                );
            }
        }
        m
    }
}
