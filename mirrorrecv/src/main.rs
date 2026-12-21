//! `mirrorrecv`: the git mirror forced command binary, the Rust twin of
//! `mirrorrecv/mirror-recv`. Modes: `rw`, `ro`, `admin`, `--help`.

use mirrorrecv::{
    atomic_write, drop_tagged_lines, format_head_metric, format_key_line, lock_keys,
    notify_unit_for, parse_ssh_command, valid_branch, valid_ed25519_blob, valid_metric_name,
    valid_path,
};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "\
Usage: mirror-recv MODE [PATH]

  rw <owner/repo>  a push mirror's key: git-receive-pack on that repository
                   or its wiki twin, nothing else
  ro               the probe key: git-upload-pack (ls-remote) on any
                   repository below the root
  admin            one command per line on stdin (ensure, admit, revoke),
                   one answer line each
  --help, -h       show this help and exit

Environment:
  MIRROR_ROOT            root of the bare repositories (required)
  MIRROR_KEYS            file of admitted mirror keys (required)
  MIRROR_COMMAND         this script's stable absolute path (required)
  MIRROR_FROM            sshd from= addresses, comma separated; empty: anywhere
  MIRROR_NOTIFY_UNITS    repository=unit mappings, one per line; empty: none
  MIRROR_HEAD_METRIC     node-exporter textfile for the copy-head metric;
                         empty: no metric is written
  MIRROR_HEAD_METRIC_NAME  copy-head metric name
                         (default: mirror_recv_copy_head_timestamp_seconds)
  MIRROR_HEAD_METRIC_HELP  copy-head metric help line
                         (default: Committer time of the repository copy
                                   main commit received by mirror-recv.)
";

const DEFAULT_METRIC_NAME: &str = "mirror_recv_copy_head_timestamp_seconds";
const DEFAULT_METRIC_HELP: &str =
    "Committer time of the repository copy main commit received by mirror-recv.";

struct Env {
    root: String,
    keys: String,
    self_path: String,
    from: String,
    notify_units: String,
    head_metric: String,
    head_metric_name: String,
    head_metric_help: String,
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn fail(msg: &str) -> ExitCode {
    let _ = io::Write::write_fmt(&mut io::stderr(), format_args!("mirror-recv: {msg}\n"));
    ExitCode::from(1)
}

fn run_git(args: &[&str]) -> io::Result<i32> {
    let status = Command::new("git").args(args).status()?;
    Ok(status.code().unwrap_or(1))
}

/// After a successful receive into a mapped repository, write the
/// copy-head metric into its node-exporter textfile.
fn write_head_metric(env: &Env, repo: &str) -> bool {
    if env.head_metric.is_empty() {
        return true;
    }
    if !valid_metric_name(&env.head_metric_name) {
        return false;
    }
    if env.head_metric_help.contains('\n') {
        return false;
    }
    let git_dir = format!("{}/{}.git", env.root, repo);
    let out = Command::new("git")
        .args([
            "--git-dir",
            &git_dir,
            "log",
            "-1",
            "--format=%H %ct",
            "refs/heads/main",
        ])
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(out) = out else { return false };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let value = text.trim();
    let mut it = value.split_whitespace();
    let (Some(rev), Some(ct)) = (it.next(), it.next()) else {
        return false;
    };
    let rev_ok = (40..=64).contains(&rev.len())
        && rev
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    let ct_ok = !ct.is_empty() && ct.bytes().all(|b| b.is_ascii_digit());
    if !rev_ok || !ct_ok {
        return false;
    }
    let content = format_head_metric(&env.head_metric_name, &env.head_metric_help, ct);
    atomic_write(Path::new(&env.head_metric), content.as_bytes(), 0o644).is_ok()
}

/// Configure one bare repository dir exactly as `ensure` does in the shell.
fn configure_repo(dir: &Path, existed: bool) -> i32 {
    if !existed {
        let target = dir.to_string_lossy().into_owned();
        let rc = run_git(&[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            "--template=",
            &target,
        ]);
        match rc {
            Ok(0) => {}
            Ok(code) => return code,
            Err(_) => return 1,
        }
    }
    let d = dir.to_string_lossy().into_owned();
    let configs: [(&str, &str); 6] = [
        ("uploadpack.allowReachableSHA1InWant", "true"),
        ("receive.denyNonFastForwards", "false"),
        ("receive.denyDeletes", "false"),
        ("receive.denyDeleteCurrent", "ignore"),
        ("gc.pruneExpire", "never"),
        ("repack.writeBitmaps", "true"),
    ];
    for (k, v) in configs {
        match run_git(&["-C", &d, "config", k, v]) {
            Ok(0) => {}
            Ok(code) => return code,
            Err(_) => return 1,
        }
    }
    0
}

/// Rewrite the keys file under the lock with `kept` plus an optional extra
/// line (mode 0600, atomic rename), as `admit`/`revoke` do in the shell.
fn rewrite_keys(env: &Env, path: &str, extra: Option<&str>) -> io::Result<()> {
    let keys_path = PathBuf::from(&env.keys);
    let _lock = lock_keys(&keys_path)?;
    let existing = std::fs::read_to_string(&keys_path).unwrap_or_default();
    // A missing keys file reads empty, like the shell's drop_tagged.
    let mut lines = drop_tagged_lines(&existing, path);
    if let Some(extra) = extra {
        lines.push(extra.to_string());
    }
    let mut content = String::new();
    for line in &lines {
        content.push_str(line);
        content.push('\n');
    }
    atomic_write(&keys_path, content.as_bytes(), 0o600)
}

fn serve_rw_ro(env: &Env, mode: &str, scoped: &str) -> ExitCode {
    let original = std::env::var("SSH_ORIGINAL_COMMAND").unwrap_or_default();
    let Some(parsed) = parse_ssh_command(&original) else {
        return fail("only git-receive-pack and git-upload-pack are served");
    };
    let (verb, dir) = (parsed.verb, parsed.dir);
    if !dir.ends_with(".git") {
        return fail("not a repository path");
    }
    let no_git = &dir[..dir.len() - ".git".len()];
    let path = no_git.strip_suffix(".wiki").unwrap_or(no_git).to_string();
    if !valid_path(&path) {
        return fail("invalid repository path");
    }
    if mode == "rw" {
        if verb != "receive" {
            return fail("this key only pushes");
        }
        if path != scoped {
            return fail("this key belongs to another repository");
        }
    } else if verb != "upload" {
        return fail("this key only reads");
    }
    let repo_dir = Path::new(&env.root).join(&dir);
    if !repo_dir.is_dir() {
        return fail("repository is not provisioned");
    }
    let program = format!("{verb}-pack");
    let target = repo_dir.to_string_lossy().into_owned();
    if mode == "ro" {
        return match Command::new("git").args([&program, &target]).status() {
            Ok(status) => ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8),
            Err(_) => ExitCode::from(1),
        };
    }
    // rw: stdin/stdout/stderr inherited by default.
    let status = Command::new("git").args([&program, &target]).status();
    let rc = match status {
        Ok(s) => s.code().unwrap_or(1),
        Err(_) => 1,
    };
    if rc == 0 {
        let unit = notify_unit_for(&env.notify_units, &path);
        if !unit.is_empty() {
            if !write_head_metric(env, &path) {
                let _ = writeln!(
                    io::stderr(),
                    "mirror-recv: failed to write the head metric of {path}"
                );
            }
            let started = Command::new("systemctl")
                .args(["start", "--no-block", &unit])
                .status();
            let ok = matches!(started, Ok(s) if s.success());
            if !ok {
                let _ = writeln!(io::stderr(), "mirror-recv: failed to start {unit}");
            }
        }
    }
    ExitCode::from(rc.clamp(0, 255) as u8)
}

fn serve_admin(env: &Env) -> ExitCode {
    let stdin = io::stdin();
    let mut reader = io::BufReader::new(stdin.lock());
    loop {
        let mut raw = String::new();
        match reader.read_line(&mut raw) {
            Ok(0) => return ExitCode::SUCCESS,
            Ok(_) => {}
            Err(_) => return ExitCode::from(1),
        }
        if raw.is_empty() {
            return ExitCode::SUCCESS;
        }
        // `read -r verb path rest`: split on IFS whitespace, rest keeps the
        // remainder with leading/trailing blanks trimmed by read semantics.
        let line = raw.trim_end_matches(['\n', '\r']);
        // Handle runs of blanks: collapse by splitting whitespace for first
        // two fields, keeping the rest verbatim after them.
        let trimmed = line.trim_start_matches([' ', '\t']);
        let mut first = trimmed.splitn(2, [' ', '\t']);
        let verb = first.next().unwrap_or("");
        let after_verb = first.next().unwrap_or("");
        let after_verb = after_verb.trim_start_matches([' ', '\t']);
        let mut second = after_verb.splitn(2, [' ', '\t']);
        let path = second.next().unwrap_or("");
        let rest_raw = second.next().unwrap_or("");
        let rest = rest_raw.trim_start_matches([' ', '\t']);

        if path.is_empty() || !valid_path(path) {
            println!("err invalid path");
            return ExitCode::from(1);
        }
        match verb {
            "ensure" => {
                let mut it = rest.split_whitespace();
                let branch = it.next().unwrap_or("");
                let wiki = it.next().unwrap_or("");
                if !valid_branch(branch) || !(wiki == "0" || wiki == "1") {
                    println!("err invalid ensure arguments");
                    return ExitCode::from(1);
                }
                let owner = path.split('/').next().unwrap_or("");
                let owner_dir = Path::new(&env.root).join(owner);
                if let Err(e) = std::fs::create_dir_all(&owner_dir) {
                    let _ = e;
                    println!("err invalid ensure arguments");
                    return ExitCode::from(1);
                }
                let main_dir = Path::new(&env.root).join(format!("{path}.git"));
                let wiki_dir = Path::new(&env.root).join(format!("{path}.wiki.git"));
                let mut created = "ok";
                for (dir, is_wiki) in [(&main_dir, false), (&wiki_dir, true)] {
                    if is_wiki && wiki == "0" {
                        continue;
                    }
                    let existed = dir.is_dir();
                    if !existed && is_wiki {
                        created = "ok wiki-created";
                    }
                    let rc = configure_repo(dir, existed);
                    if rc != 0 {
                        return ExitCode::from(rc.clamp(0, 255) as u8);
                    }
                }
                let main_str = main_dir.to_string_lossy().into_owned();
                let head_ref = format!("refs/heads/{branch}");
                match run_git(&["-C", &main_str, "symbolic-ref", "HEAD", &head_ref]) {
                    Ok(0) => {}
                    Ok(code) => return ExitCode::from(code.clamp(0, 255) as u8),
                    Err(_) => return ExitCode::from(1),
                }
                println!("{created}");
            }
            "admit" => {
                let mut it = rest.split_whitespace();
                let key_type = it.next().unwrap_or("");
                let blob = it.next().unwrap_or("");
                if key_type != "ssh-ed25519" || !valid_ed25519_blob(blob) {
                    println!("err only ssh-ed25519 keys are admitted");
                    return ExitCode::from(1);
                }
                let repo_dir = Path::new(&env.root).join(format!("{path}.git"));
                if !repo_dir.is_dir() {
                    println!("err repository is not provisioned");
                    return ExitCode::from(1);
                }
                let line = format_key_line(&env.self_path, &env.from, path, key_type, blob);
                if rewrite_keys(env, path, Some(&line)).is_err() {
                    return ExitCode::from(1);
                }
                println!("ok");
            }
            "revoke" => {
                if rewrite_keys(env, path, None).is_err() {
                    return ExitCode::from(1);
                }
                println!("ok");
            }
            _ => {
                println!("err unknown command");
                return ExitCode::from(1);
            }
        }
        let _ = io::stdout().flush();
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(String::as_str).unwrap_or("");
    match first {
        "--help" | "-h" => {
            print!("{USAGE}");
            let _ = io::stdout().flush();
            return ExitCode::SUCCESS;
        }
        "--version" | "-V" => {
            println!("mirrorrecv {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let (Some(root), Some(keys), Some(self_path)) = (
        env_nonempty("MIRROR_ROOT"),
        env_nonempty("MIRROR_KEYS"),
        env_nonempty("MIRROR_COMMAND"),
    ) else {
        // The shell dies on the missing `${VAR:?}` before any output beyond
        // its own parameter-expansion error; keep the exit status 1.
        let which = if env_nonempty("MIRROR_ROOT").is_none() {
            "MIRROR_ROOT"
        } else if env_nonempty("MIRROR_KEYS").is_none() {
            "MIRROR_KEYS"
        } else {
            "MIRROR_COMMAND"
        };
        return fail(&format!("{which}: parameter null or not set"));
    };
    let env = Env {
        root,
        keys,
        self_path,
        from: std::env::var("MIRROR_FROM").unwrap_or_default(),
        notify_units: std::env::var("MIRROR_NOTIFY_UNITS").unwrap_or_default(),
        head_metric: std::env::var("MIRROR_HEAD_METRIC").unwrap_or_default(),
        head_metric_name: env_nonempty("MIRROR_HEAD_METRIC_NAME")
            .unwrap_or_else(|| DEFAULT_METRIC_NAME.to_string()),
        head_metric_help: env_nonempty("MIRROR_HEAD_METRIC_HELP")
            .unwrap_or_else(|| DEFAULT_METRIC_HELP.to_string()),
    };
    let mode = first;
    let scoped = args.get(1).map(String::as_str).unwrap_or("");
    match mode {
        "rw" | "ro" => serve_rw_ro(&env, mode, scoped),
        "admin" => serve_admin(&env),
        _ => fail("unknown mode"),
    }
}
