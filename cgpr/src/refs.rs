//! Direct ref reader: parses packed-refs and loose refs without spawning git.
//! Falls back to `git for-each-ref` for exotic layouts (gitfile worktrees, reftable).
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub type Refs = BTreeMap<String, String>;

pub fn is_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The git directory if this is a plain clone with the files backend.
pub fn plain_gitdir(repo: &Path) -> Option<PathBuf> {
    let g = repo.join(".git");
    if g.is_dir() && !g.join("reftable").exists() {
        Some(g)
    } else {
        None
    }
}

pub fn read_refs(gitdir: &Path) -> Refs {
    let mut m = Refs::new();
    if let Ok(t) = fs::read_to_string(gitdir.join("packed-refs")) {
        for l in t.lines() {
            if l.starts_with('#') || l.starts_with('^') {
                continue;
            }
            if let Some((o, n)) = l.split_once(' ')
                && is_oid(o)
            {
                m.insert(n.to_string(), o.to_string());
            }
        }
    }
    walk(&gitdir.join("refs"), "refs", &mut m);
    m
}

fn walk(dir: &Path, name: &str, m: &mut Refs) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let fname = e.file_name();
        let Some(f) = fname.to_str() else { continue };
        if f.ends_with(".lock") {
            continue;
        }
        let n = format!("{name}/{f}");
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&e.path(), &n, m),
            Ok(t) if t.is_file() => {
                if let Ok(c) = fs::read_to_string(e.path()) {
                    let c = c.trim();
                    if is_oid(c) {
                        m.insert(n, c.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

pub enum HeadRef {
    Branch(String),
    Detached(String),
    Unknown,
}

pub fn read_head(gitdir: &Path) -> HeadRef {
    match fs::read_to_string(gitdir.join("HEAD")) {
        Ok(c) => {
            let c = c.trim();
            if let Some(r) = c.strip_prefix("ref: refs/heads/") {
                HeadRef::Branch(r.to_string())
            } else if is_oid(c) {
                HeadRef::Detached(c.to_string())
            } else {
                HeadRef::Unknown
            }
        }
        Err(_) => HeadRef::Unknown,
    }
}

/// True when `branch` is HEAD of the main worktree or of a linked one (file reads only, no git process).
pub fn checked_out(gitdir: &Path, branch: &str) -> bool {
    let want = format!("ref: refs/heads/{branch}");
    let linked = fs::read_dir(gitdir.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("HEAD"));
    std::iter::once(gitdir.join("HEAD"))
        .chain(linked)
        .any(|h| fs::read_to_string(h).is_ok_and(|t| t.trim() == want))
}

/// Reason a repository is mid-operation (must be skipped), if any.
pub fn in_progress(gitdir: &Path) -> Option<&'static str> {
    const MARKS: [(&str, &str); 9] = [
        ("index.lock", "index.lock present"),
        ("rebase-merge", "rebase in progress"),
        ("rebase-apply", "rebase/am in progress"),
        ("MERGE_HEAD", "merge in progress"),
        ("CHERRY_PICK_HEAD", "cherry-pick in progress"),
        ("REVERT_HEAD", "revert in progress"),
        ("BISECT_LOG", "bisect in progress"),
        (
            "sequencer",
            "sequencer (cherry-pick/revert series) in progress",
        ),
        ("HEAD.lock", "HEAD.lock present"),
    ];
    MARKS
        .iter()
        .find(|(f, _)| gitdir.join(f).exists())
        .map(|(_, r)| *r)
}

/// Discover clones exactly `depth` directory levels below root (2: <org>/<repo>; 3: <forge>/<org>/<repo>). `.git` must be a
/// directory (linked worktrees have a `.git` file and are skipped); directories above the clone level starting with `.` are skipped.
pub fn discover(root: &Path, depth: usize) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, left: usize, v: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let r = if rel.is_empty() {
                n.clone()
            } else {
                format!("{rel}/{n}")
            };
            if left == 1 {
                if e.path().join(".git").is_dir() {
                    v.push(r);
                }
            } else if !n.starts_with('.') && e.path().is_dir() {
                walk(&e.path(), &r, left - 1, v);
            }
        }
    }
    let mut v = Vec::new();
    if depth > 0 {
        walk(root, "", depth, &mut v);
    }
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discover_honours_depth() {
        let d = std::env::temp_dir().join(format!("cgpr-discover-{}", std::process::id()));
        for p in [
            "forge/org/repo/.git",
            "github/forks/scroll/.git",
            "worktrees/lane/x/.git",
            ".hidden/a/b/.git",
        ] {
            fs::create_dir_all(d.join(p)).unwrap();
        }
        fs::create_dir_all(d.join("forge/org/wt")).unwrap();
        fs::write(d.join("forge/org/wt/.git"), "gitdir: /elsewhere\n").unwrap();
        assert_eq!(
            discover(&d, 3),
            vec!["forge/org/repo", "github/forks/scroll", "worktrees/lane/x"]
        );
        assert_eq!(discover(&d.join("forge"), 2), vec!["org/repo"]);
        fs::remove_dir_all(&d).unwrap();
    }
    #[test]
    fn checked_out_sees_the_main_and_linked_worktrees() {
        let d = std::env::temp_dir().join(format!("cgpr-checked-out-{}", std::process::id()));
        fs::create_dir_all(d.join("worktrees/lane")).unwrap();
        fs::write(d.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(d.join("worktrees/lane/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        assert!(checked_out(&d, "main") && checked_out(&d, "feat/x"));
        assert!(!checked_out(&d, "feat") && !checked_out(&d, "other"));
        fs::remove_dir_all(&d).unwrap();
    }
}
