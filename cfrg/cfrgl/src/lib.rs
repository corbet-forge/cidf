//! cfrgl: the shared primitives of cfrg: the error and result types, the explicit environment, the one
//! interruption flag, bounded command execution (`process`) and the source revision this build carries.

#![forbid(unsafe_code)]

use std::{collections::BTreeMap, ffi::OsString, io, sync::atomic::AtomicBool};

pub const SOURCE_REVISION: &str = env!("CFRG_SOURCE_REVISION");
/// Target triple this binary was compiled for.
pub const TARGET: &str = env!("CFRG_TARGET");
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub type Environment = BTreeMap<OsString, OsString>;

pub mod hmac;
pub mod process;

pub fn failure(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message.into()).into()
}

pub fn event(value: serde_json::Value) {
    println!("{value}");
}

pub fn validate_command(argv: &[String]) -> Result<()> {
    if argv.first().is_none_or(String::is_empty) || argv.iter().any(|arg| arg.contains('\0')) {
        return Err(failure(
            "Commands require a nonempty executable and arguments without NUL bytes",
        ));
    }
    Ok(())
}

/// Canonical `host/owner/repo` identity for one forge URL, without credentials.
pub fn canonical_repository(url: &str) -> Result<String> {
    let location = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        rest.to_owned()
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        rest.rsplit_once('@')
            .map_or(rest, |(_, path)| path)
            .to_owned()
    } else if let Some((host, path)) = url.strip_prefix("git@").and_then(|v| v.split_once(':')) {
        format!("{host}/{path}")
    } else {
        return Err(failure(
            "Repository identity requires an HTTP(S) or SSH forge URL",
        ));
    };
    let location = location.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<_> = location.split('/').collect();
    if parts.len() < 3
        || parts.iter().any(|part| {
            part.is_empty()
                || *part == "."
                || *part == ".."
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
        })
    {
        return Err(failure("Repository identity must contain a plain forge host and repository path, without credentials"));
    }
    Ok(format!(
        "{}/{}",
        parts[0].to_ascii_lowercase(),
        parts[1..].join("/")
    ))
}

#[cfg(all(windows, feature = "windows-experimental"))]
mod windows;

/// The prefix of the one stderr line a step's command prints with its counts (a JSON object of numbers): `daily` collects them
/// so that the end of the log says in one line what is left.
pub const DIGEST: &str = "cfrg-digest ";

/// Print this step's counts for `daily` (`errors`, `declared`, `waiting_for_gate`, `archived`, `empty`; absent keys count 0).
pub fn emit_digest(counts: &serde_json::Value) {
    eprintln!("{DIGEST}{counts}");
}

pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if parts.len() == 1 {
        return pattern == text;
    }
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}
