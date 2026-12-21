//! `mirrorrecv`: the pure logic of the git mirror forced command, std-only.
//!
//! This is the Rust twin of the shell helper `mirrorrecv/mirror-recv` beside
//! it: the same path rules, the same SSH-command shape, the same tagged
//! keys-file lines and the same words on stderr, so the two answer with the
//! same bytes for the same run. Transport and storage stay with `git` and
//! `systemctl`; this crate only decides what may run.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// `<owner>/<repo>`: lowercase ASCII, no component made of dots only, and
/// never ending in `.git` or `.wiki` (the shell's `valid_path`).
pub fn valid_path(p: &str) -> bool {
    let Some((owner, repo)) = p.split_once('/') else {
        return false;
    };
    if repo.contains('/') {
        return false;
    }
    let seg_ok = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
    };
    if !seg_ok(owner) || !seg_ok(repo) {
        return false;
    }
    for part in [owner, repo] {
        if part.bytes().all(|b| b == b'.') || part.ends_with(".git") || part.ends_with(".wiki") {
            return false;
        }
    }
    true
}

/// A branch name for `ensure`: the shell's `^[A-Za-z0-9._/-]+$`.
pub fn valid_branch(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

/// An ssh-ed25519 blob: the shell's `^[A-Za-z0-9+/]+={0,2}$`.
pub fn valid_ed25519_blob(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    let pad = s.len() - body.len();
    pad <= 2
        && !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
        && body == s.strip_suffix(&"=".repeat(pad)).unwrap_or("")
}

/// A Prometheus metric name: `[a-zA-Z_:][a-zA-Z0-9_:]*`.
pub fn valid_metric_name(s: &str) -> bool {
    let mut bytes = s.bytes();
    match bytes.next() {
        Some(b) if b.is_ascii_alphabetic() || matches!(b, b'_' | b':') => {}
        _ => return false,
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':'))
}

/// Parsed `SSH_ORIGINAL_COMMAND`: the verb (`receive`/`upload`) and the raw
/// directory inside the quotes, with the leading `/` already stripped when
/// present.
pub struct SshCommand {
    pub verb: String,
    pub dir: String,
}

/// Parse the exact shell shape `^git-(receive|upload)-pack '/?([^']+)'$`.
pub fn parse_ssh_command(cmd: &str) -> Option<SshCommand> {
    let rest = cmd.strip_prefix("git-")?;
    let (verb, rest) = if let Some(r) = rest.strip_prefix("receive-pack ") {
        ("receive", r)
    } else {
        let r = rest.strip_prefix("upload-pack ")?;
        ("upload", r)
    };
    let inner = rest.strip_prefix('\'')?.strip_suffix('\'')?;
    if inner.is_empty() || inner.contains('\'') {
        return None;
    }
    let dir = inner.strip_prefix('/').unwrap_or(inner);
    if dir.is_empty() {
        return None;
    }
    Some(SshCommand {
        verb: verb.to_string(),
        dir: dir.to_string(),
    })
}

/// Lines of `keys` that are not tagged `cfrg-mirror <path>`: the shell's
/// `drop_tagged`, comparing the last two whitespace tokens exactly.
pub fn drop_tagged_lines(keys_content: &str, path: &str) -> Vec<String> {
    keys_content
        .lines()
        .filter(|line| {
            let toks: Vec<&str> = line.split_whitespace().collect();
            !(toks.len() >= 2
                && toks[toks.len() - 2] == "cfrg-mirror"
                && toks[toks.len() - 1] == path)
        })
        .map(str::to_string)
        .collect()
}

/// The declared unit to start for `path` from `MIRROR_NOTIFY_UNITS` (one
/// `repository=unit` mapping per line); empty when none is declared.
pub fn notify_unit_for(units: &str, path: &str) -> String {
    for row in units.lines() {
        if row.is_empty() {
            continue;
        }
        if let Some((k, v)) = row.split_once('=') {
            if k == path {
                return v.to_string();
            }
        }
    }
    String::new()
}

/// The keys-file line options for an admitted key, as the shell builds it:
/// `restrict[,from="<from>"],command="<self> rw <path>"`.
pub fn format_key_line(
    self_path: &str,
    from: &str,
    path: &str,
    key_type: &str,
    blob: &str,
) -> String {
    let mut options = String::from("restrict");
    if !from.is_empty() {
        options.push_str(",from=\"");
        options.push_str(from);
        options.push('"');
    }
    format!("{options},command=\"{self_path} rw {path}\" {key_type} {blob} cfrg-mirror {path}")
}

/// The node-exporter textfile content for the copy-head metric.
pub fn format_head_metric(name: &str, help: &str, ct: &str) -> String {
    format!("# HELP {name} {help}\n# TYPE {name} gauge\n{name} {ct}\n")
}

/// Write `content` to `path` atomically: sibling temp file with `mode`,
/// then rename over `path`. On failure the temp file is removed.
pub fn atomic_write(path: &Path, content: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for attempt in 0..1000u32 {
        let tmp_name = format!(".{name}.{:x}{attempt}", std::process::id());
        let tmp = dir.join(&tmp_name);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true).mode(mode);
        match opts.open(&tmp) {
            Ok(mut f) => {
                let result = f
                    .write_all(content)
                    .and_then(|()| f.flush())
                    .and_then(|()| {
                        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
                    });
                drop(f);
                if result.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                    return result;
                }
                return match std::fs::rename(&tmp, path) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many temp attempts",
    ))
}

/// A locked keys file: the `<MIRROR_KEYS>.lock` handle held for the whole
/// rewrite, as the shell's `flock 9`. Dropping it releases the lock.
pub struct KeysLock {
    _file: File,
}

/// Open `<keys>.lock` and take `File::lock()` on it.
pub fn lock_keys(keys_path: &Path) -> io::Result<KeysLock> {
    let mut lock_path = keys_path.as_os_str().to_owned();
    lock_path.push(".lock");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    file.lock()?;
    Ok(KeysLock { _file: file })
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn path_rules() {
        assert!(valid_path("org/repo"));
        assert!(valid_path("org/a.b"));
        assert!(valid_path("org/.github"));
        assert!(!valid_path("Org/repo"));
        assert!(!valid_path("org/repo.git"));
        assert!(!valid_path("org/repo.wiki"));
        assert!(!valid_path("org/.."));
        assert!(!valid_path("./x"));
        assert!(!valid_path("a/b/c"));
        assert!(!valid_path("/abs/x"));
        assert!(!valid_path("org/x;id"));
        assert!(!valid_path("org"));
        assert!(!valid_path(""));
    }

    #[test]
    fn branch_and_blob_rules() {
        assert!(valid_branch("main"));
        assert!(valid_branch("a/b-c.d_e"));
        assert!(!valid_branch("main;id"));
        assert!(!valid_branch(""));
        assert!(valid_ed25519_blob("AAAAC3NzaC1lZDI1NTE5AAAA"));
        assert!(valid_ed25519_blob("AAAA=="));
        assert!(!valid_ed25519_blob("AAAA==="));
        assert!(!valid_ed25519_blob(""));
        assert!(!valid_ed25519_blob("AAA\"A"));
    }

    #[test]
    fn metric_name_rules() {
        assert!(valid_metric_name("mirror_recv_copy_head_timestamp_seconds"));
        assert!(valid_metric_name("custom_copy_head_timestamp_seconds"));
        assert!(!valid_metric_name("1abc"));
        assert!(!valid_metric_name(""));
        assert!(!valid_metric_name("a-b"));
    }

    #[test]
    fn ssh_parse_shapes() {
        let c = parse_ssh_command("git-receive-pack '/org/repo.git'").unwrap();
        assert_eq!(c.verb, "receive");
        assert_eq!(c.dir, "org/repo.git");
        let c = parse_ssh_command("git-upload-pack 'org/repo.git'").unwrap();
        assert_eq!(c.verb, "upload");
        assert_eq!(c.dir, "org/repo.git");
        assert!(parse_ssh_command("sh -c id").is_none());
        assert!(parse_ssh_command("git-receive-pack '/org/repo.git' ; id").is_none());
        assert!(parse_ssh_command("git-receive-pack ''").is_none());
        assert!(parse_ssh_command("git-receive-pack '/org/repo.git'").is_some());
    }

    #[test]
    fn tagged_drop_is_exact() {
        let content =
            "restrict a cfrg-mirror org/a.b\nrestrict b cfrg-mirror org/axb\nplain line\n";
        let kept = drop_tagged_lines(content, "org/a.b");
        assert_eq!(kept.len(), 2);
        assert!(kept[0].contains("org/axb"));
        assert_eq!(kept[1], "plain line");
    }

    #[test]
    fn notify_and_formats() {
        let units = "org/notify=mirror-sync.service\norg/other=other.service\n";
        assert_eq!(notify_unit_for(units, "org/notify"), "mirror-sync.service");
        assert_eq!(notify_unit_for(units, "org/plain"), "");
        assert_eq!(notify_unit_for("", "org/notify"), "");
        let line = format_key_line("/run/x", "10.0.0.1", "org/repo", "ssh-ed25519", "BLOB");
        assert_eq!(
            line,
            "restrict,from=\"10.0.0.1\",command=\"/run/x rw org/repo\" ssh-ed25519 BLOB cfrg-mirror org/repo"
        );
        let line = format_key_line("/run/x", "", "org/repo", "ssh-ed25519", "BLOB");
        assert_eq!(
            line,
            "restrict,command=\"/run/x rw org/repo\" ssh-ed25519 BLOB cfrg-mirror org/repo"
        );
        assert_eq!(
            format_head_metric("m", "help text", "1700"),
            "# HELP m help text\n# TYPE m gauge\nm 1700\n"
        );
    }
}
