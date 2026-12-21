//! `cilog`: the log of a Forgejo Actions run, fetched through [`cidf::http::Http`] and unpacked in pure Rust.
//!
//! This is the Rust twin of the shell helper `cilog/ci-log` beside it: the same API sequence, the same
//! bounded-listing guard, the same filtering and the same words on stderr, so the two print the same bytes for
//! the same run. The logic here is transport-free apart from the [`Http`] it is handed: tests drive it with a
//! fake, and the binary drives it with [`cidf::http::Client`].

use cidf::http::{Http, Method, Request, Response};
use std::fmt::Write as _;
use std::io::Read as _;

/// Does `path` pass the bounded-listing guard the shell `ci-log` enforces before it sends anything?
///
/// A path that is not an `actions/runs` or `actions/tasks` listing always passes. A listing passes when its
/// query carries `head_sha=` or `run_number=` (the forge's own filter), or when it carries both a whole
/// `page=<digits>` parameter and a whole `limit=<1..=100>` parameter. Anything else is refused: Forgejo
/// applies `limit` only together with `page` and otherwise answers the whole table.
pub fn is_bounded_listing(path: &str) -> bool {
    let is_listing = path == "actions/runs"
        || path == "actions/tasks"
        || path.starts_with("actions/runs?")
        || path.starts_with("actions/tasks?");
    if !is_listing {
        return true;
    }
    if path.contains("head_sha=") || path.contains("run_number=") {
        return true;
    }
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
    query_has_page(query) && query_limit_ok(query)
}

/// A whole `page=<digits>` query parameter.
fn query_has_page(query: &str) -> bool {
    query.split('&').any(|p| {
        p.strip_prefix("page=")
            .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// A whole `limit=<n>` query parameter with `1 <= n <= 100`.
fn query_limit_ok(query: &str) -> bool {
    query.split('&').any(|p| {
        p.strip_prefix("limit=")
            .and_then(|v| v.parse::<u64>().ok())
            .is_some_and(|n| (1..=100).contains(&n))
    })
}

/// Whether `repo` is `owner/repo`: the shell's `^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$`.
pub fn is_owner_repo(repo: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    !name.contains('/') && part(owner) && part(name)
}

/// Whether `want` is all ASCII digits (and fits a `u64`): the shell's `^[0-9]+$`.
pub fn parse_want(want: &str) -> Option<u64> {
    if want.is_empty() || !want.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    want.parse().ok()
}

/// One entry of a run's log zip: its name and its decompressed bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

fn le16(bytes: &[u8], at: usize) -> Option<u16> {
    bytes
        .get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn le32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The entries of a ZIP archive, in central-directory order (the shell's `unzip -Z1` order).
///
/// The central directory is read first, so an entry written with a data descriptor by a streaming server —
/// its local header carries no sizes — still decompresses reliably. Stored (method 0) and raw-deflate
/// (method 8) entries are supported; anything else is an error naming the method.
pub fn unzip_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>, String> {
    // End of central directory: search the last 64 KiB for its signature.
    let tail_start = bytes.len().saturating_sub(65_557);
    let eocd = (tail_start..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| "no end-of-central-directory record".to_owned())?;
    let count = usize::from(le16(bytes, eocd + 10).unwrap_or(0));
    let cd_offset =
        le32(bytes, eocd + 16).ok_or_else(|| "truncated central directory".to_owned())? as usize;
    let mut entries = Vec::with_capacity(count.min(1024));
    let mut at = cd_offset;
    for _ in 0..count {
        if bytes.get(at..at + 4) != Some(&[0x50, 0x4b, 0x01, 0x02]) {
            return Err("bad central directory".into());
        }
        let method = le16(bytes, at + 10).ok_or("truncated central directory")?;
        let compressed = le32(bytes, at + 20).ok_or("truncated central directory")? as usize;
        let name_len = le16(bytes, at + 28).ok_or("truncated central directory")? as usize;
        let extra_len = le16(bytes, at + 30).ok_or("truncated central directory")? as usize;
        let comment_len = le16(bytes, at + 32).ok_or("truncated central directory")? as usize;
        let local_offset = le32(bytes, at + 42).ok_or("truncated central directory")? as usize;
        let head = at + 46;
        let name_bytes = bytes
            .get(head..head + name_len)
            .ok_or("truncated central directory")?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        // Local header: the data starts after its name and extra fields.
        if bytes.get(local_offset..local_offset + 4) != Some(&[0x50, 0x4b, 0x03, 0x04]) {
            return Err(format!("bad local header for {name}"));
        }
        let l_name = le16(bytes, local_offset + 26).ok_or("truncated local header")? as usize;
        let l_extra = le16(bytes, local_offset + 28).ok_or("truncated local header")? as usize;
        let data_start = local_offset + 30 + l_name + l_extra;
        let compressed_bytes = bytes
            .get(data_start..data_start + compressed)
            .ok_or_else(|| format!("truncated data for {name}"))?;
        let data = match method {
            0 => compressed_bytes.to_vec(),
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(compressed_bytes)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("cannot inflate {name}: {e}"))?;
                out
            }
            other => return Err(format!("unsupported compression method {other} for {name}")),
        };
        entries.push(ZipEntry { name, data });
        at = head + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// Strip ANSI SGR sequences (`ESC [ .. m`) and a leading UTC timestamp from each line of `text`, the shell
/// `sed` filter: `s/\x1b\[[0-9;]*m//g` and `s/^[0-9]{4}-[0-9-]*T[0-9:.]*Z //`.
pub fn filter_line(line: &str) -> String {
    let mut stripped = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            let mut params = String::new();
            let mut closed = false;
            for p in chars.by_ref() {
                if p == 'm' {
                    closed = true;
                    break;
                }
                params.push(p);
            }
            if closed && params.bytes().all(|b| b.is_ascii_digit() || b == b';') {
                continue;
            }
            // Not an SGR sequence: put it back unchanged.
            stripped.push('\u{1b}');
            stripped.push('[');
            stripped.push_str(&params);
            if closed {
                stripped.push('m');
            }
        } else {
            stripped.push(c);
        }
    }
    strip_timestamp(&stripped).to_owned()
}

/// Drop a leading `YYYY-...T...Z ` timestamp, the shell sed expression above.
fn strip_timestamp(line: &str) -> &str {
    let bytes = line.as_bytes();
    let is_digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    if bytes.len() < 11 || !(0..4).all(is_digit) || bytes[4] != b'-' {
        return line;
    }
    let mut i = 5;
    while bytes
        .get(i)
        .is_some_and(|&b| b.is_ascii_digit() || b == b'-')
    {
        i += 1;
    }
    if bytes.get(i) != Some(&b'T') {
        return line;
    }
    i += 1;
    while bytes
        .get(i)
        .is_some_and(|&b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
    {
        i += 1;
    }
    if bytes.get(i) == Some(&b'Z') && bytes.get(i + 1) == Some(&b' ') {
        &line[i + 2..]
    } else {
        line
    }
}

/// The lines of one log entry after filtering (unless `raw`) and an optional `--tail`.
pub fn entry_lines(data: &[u8], raw: bool, tail: Option<usize>) -> Vec<String> {
    let text = String::from_utf8_lossy(data);
    let mut lines: Vec<String> = text
        .split_terminator('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if raw {
                line.to_owned()
            } else {
                filter_line(line)
            }
        })
        .collect();
    if let Some(n) = tail {
        if lines.len() > n {
            lines.drain(..lines.len() - n);
        }
    }
    lines
}

/// Render the selected entries the way the shell helper does: with `job`, only matching entries and no
/// headers; without it, a `=== job: <name>` header before each when there is more than one entry.
pub fn render_logs(
    entries: &[ZipEntry],
    job: Option<&str>,
    tail: Option<usize>,
    raw: bool,
) -> String {
    let mut out = String::new();
    let selected: Vec<&ZipEntry> = match job {
        Some(name) => entries.iter().filter(|e| e.name.contains(name)).collect(),
        None => entries.iter().collect(),
    };
    let headed = job.is_none() && selected.len() > 1;
    for entry in selected {
        if headed {
            let _ = writeln!(out, "=== job: {}", entry.name);
        }
        for line in entry_lines(&entry.data, raw, tail) {
            let _ = writeln!(out, "{line}");
        }
    }
    out
}

/// What fetching a run's log can answer instead of the log itself: the words for stderr and the exit code,
/// exactly as the shell helper prints and exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    pub message: String,
    pub code: i32,
    /// A line the shell helper writes to stderr before this failure (the run line, on a missing log).
    pub before: Option<String>,
}

/// Resolve `want` (a run number, or a task id `>= 10_000_000`) for `repo` on `forge` and fetch its log zip,
/// through `http` with `token`. On success the run is named on stderr by the caller and the entries are the
/// zip's; the guard refuses an unbounded listing before any request goes out.
pub fn fetch_logs(
    http: &dyn Http,
    forge: &str,
    repo: &str,
    want: u64,
    token: &str,
) -> Result<(u64, u64, Vec<ZipEntry>), FetchError> {
    let forge = forge.trim_end_matches('/');
    let get = |path: &str| -> Result<Response, FetchError> {
        if !is_bounded_listing(path) {
            return Err(FetchError {
                message: format!("ci-log: refusing an unbounded Actions listing: {path}"),
                code: 1,
                before: None,
            });
        }
        let url = format!("{forge}/api/v1/repos/{repo}/{path}");
        http.send(&Request::new(Method::Get, url).header("Authorization", format!("token {token}")))
            .map_err(|e| FetchError {
                message: format!("ci-log: {e}"),
                code: 1,
                before: None,
            })
    };
    let run_number = if want >= 10_000_000 {
        let tasks = get("actions/tasks?page=1&limit=100")?;
        let value: serde_json::Value =
            serde_json::from_slice(&tasks.body).unwrap_or(serde_json::Value::Null);
        let found = value
            .get("workflow_runs")
            .and_then(|runs| runs.as_array())
            .and_then(|runs| {
                runs.iter()
                    .find(|run| run.get("id").and_then(|id| id.as_u64()) == Some(want))
                    .and_then(|run| run.get("url").and_then(|url| url.as_str()))
                    .and_then(|url| url.rsplit("/runs/").next())
                    .and_then(|tail| tail.parse::<u64>().ok())
            });
        match found {
            Some(n) => n,
            None => {
                return Err(FetchError {
                    message: format!(
                        "ci-log: task {want} is not among the newest 100 tasks of {repo}; give the run number instead (the number in the run's URL)"
                    ),
                    code: 1,
                    before: None,
                });
            }
        }
    } else {
        want
    };
    let runs = get(&format!(
        "actions/runs?run_number={run_number}&page=1&limit=5"
    ))?;
    let value: serde_json::Value =
        serde_json::from_slice(&runs.body).unwrap_or(serde_json::Value::Null);
    let run_id = value
        .get("workflow_runs")
        .and_then(|runs| runs.as_array())
        .and_then(|runs| {
            runs.iter()
                .find(|run| run.get("index_in_repo").and_then(|n| n.as_u64()) == Some(run_number))
                .and_then(|run| run.get("id").and_then(|id| id.as_u64()))
        });
    let Some(run_id) = run_id else {
        return Err(FetchError {
            message: format!("ci-log: run {run_number} of {repo} not found"),
            code: 1,
            before: None,
        });
    };
    let logs = get(&format!("actions/runs/{run_id}/logs"))?;
    if logs.status != 200 {
        return Err(FetchError {
            message: format!(
                "ci-log: the forge has no log for run {run_id} (expired or not started)"
            ),
            code: 1,
            before: Some(format!("ci-log: {repo} run {run_number} (id {run_id})")),
        });
    }
    let entries = unzip_entries(&logs.body).map_err(|e| FetchError {
        message: format!("ci-log: {e}"),
        code: 1,
        before: Some(format!("ci-log: {repo} run {run_number} (id {run_id})")),
    })?;
    Ok((run_number, run_id, entries))
}
