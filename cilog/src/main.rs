//! `cilog`: print the log of a Forgejo Actions run — the Rust twin of `cilog/ci-log`.
//!
//! ```text
//! cilog [--forge URL] <owner/repo> <run number | task id> [--job NAME] [--tail N] [--raw]
//! ```
//!
//! The forge comes from `--forge` or `CI_LOG_FORGE`; the token from `CI_LOG_TOKEN`, then
//! `CI_LOG_TOKEN_FILE`, then `CI_LOG_SECRET` (decrypted by `sops`). Missing either one exits `2` before
//! anything is sent.

use cidf::http::{Client, Settings};
use cilog::{fetch_logs, is_owner_repo, parse_want, render_logs_bytes};
use clap::Parser;
use std::io::Write as _;
use std::process::ExitCode;
use std::time::Duration;

/// Print the log of a Forgejo Actions run.
#[derive(Parser, Debug)]
#[command(name = "ci-log", bin_name = "cilog", version, about, long_about = None)]
struct Args {
    /// Base URL of the Forgejo instance (or set CI_LOG_FORGE).
    #[arg(long, env = "CI_LOG_FORGE")]
    forge: Option<String>,
    /// Repository slug: owner/repo.
    repo: String,
    /// Run number (the number in the run's URL) or task id (>= 10000000).
    want: String,
    /// Only the log of this job (the zip holds one file per job).
    #[arg(long)]
    job: Option<String>,
    /// Only the last N lines (per job when several are printed).
    #[arg(long)]
    tail: Option<usize>,
    /// Keep the colour codes and the timestamps.
    #[arg(long)]
    raw: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err((message, code)) => {
            if !message.is_empty() {
                let _ = writeln!(std::io::stderr(), "{message}");
            }
            ExitCode::from(code)
        }
    }
}

fn fail(message: String, code: u8) -> (String, u8) {
    (message, code)
}

fn run(args: &Args) -> Result<(), (String, u8)> {
    if !is_owner_repo(&args.repo) {
        return Err(fail(
            format!("ci-log: '{}' is not owner/repo", args.repo),
            2,
        ));
    }
    let Some(want) = parse_want(&args.want) else {
        return Err(fail(format!("ci-log: '{}' is not a number", args.want), 2));
    };
    let forge = args
        .forge
        .as_deref()
        .map(|f| f.trim_end_matches('/'))
        .filter(|f| !f.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            fail(
                "ci-log: forge URL required (set CI_LOG_FORGE or pass --forge URL)".into(),
                2,
            )
        })?;
    let token = resolve_token()?;
    let client = Client::with(Settings {
        timeout: Duration::from_secs(90),
        ..Settings::default()
    });
    let (run_number, run_id, entries) = match fetch_logs(&client, &forge, &args.repo, want, &token)
    {
        Ok(v) => v,
        Err(e) => {
            if let Some(line) = &e.before {
                let _ = writeln!(std::io::stderr(), "{line}");
            }
            return Err((e.message, e.code as u8));
        }
    };
    let _ = writeln!(
        std::io::stderr(),
        "ci-log: {} run {} (id {})",
        args.repo,
        run_number,
        run_id
    );
    let out = render_logs_bytes(&entries, args.job.as_deref(), args.tail, args.raw);
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&out);
    Ok(())
}

/// The credential, the shell helper's order and words: `CI_LOG_TOKEN`, then the first line of
/// `CI_LOG_TOKEN_FILE` (unreadable: the shell's "cannot read" line, exit 2), then `CI_LOG_SECRET`
/// decrypted by `sops` (a failing `sops` keeps its own exit status, as command substitution
/// under `set -e` does). An empty token from any source is "credentials required". Never printed.
fn resolve_token() -> Result<String, (String, u8)> {
    let credentials = || {
        fail(
            "ci-log: credentials required (set CI_LOG_TOKEN, CI_LOG_TOKEN_FILE, or CI_LOG_SECRET)"
                .into(),
            2,
        )
    };
    if let Ok(token) = std::env::var("CI_LOG_TOKEN") {
        if !token.is_empty() {
            return Ok(token);
        }
    }
    if let Ok(path) = std::env::var("CI_LOG_TOKEN_FILE") {
        if !path.is_empty() {
            let text = std::fs::read_to_string(&path)
                .map_err(|_| fail(format!("ci-log: cannot read CI_LOG_TOKEN_FILE: {path}"), 2))?;
            let first = text.lines().next().unwrap_or("");
            let trimmed = first.strip_suffix('\r').unwrap_or(first);
            if !trimmed.is_empty() {
                return Ok(trimmed.to_owned());
            }
            return Err(credentials());
        }
    }
    if let Ok(secret) = std::env::var("CI_LOG_SECRET") {
        if !secret.is_empty() {
            let output = std::process::Command::new("sops")
                .args(["--decrypt", "--extract", r#"["api_token"]"#, &secret])
                .output()
                .map_err(|_| credentials())?;
            if !output.status.success() {
                let code = output.status.code().filter(|&c| c != 0).unwrap_or(1) as u8;
                // sops's own stderr already went to our stderr (inherited); exit with its status.
                return Err((String::new(), code));
            }
            let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !token.is_empty() {
                return Ok(token);
            }
        }
    }
    Err(credentials())
}
