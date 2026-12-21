//! `cilog`: the log of a Forgejo Actions run, fetched through [`cidf::http::Http`] and unpacked in pure Rust.
//!
//! This is the Rust twin of the shell helper `cilog/ci-log` beside it: the same API sequence, the same
//! bounded-listing guard, the same filtering and the same words on stderr, so the two print the same bytes for
//! the same run. The logic here is transport-free apart from the [`Http`] it is handed: tests drive it with a
//! fake, and the binary drives it with [`cidf::http::Client`].

use cidf::http::{Http, Method, Request, Response};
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

/// The digits of the first whole `name=<digits>` query parameter, the shell guard's
/// `(^|[?&])name=[0-9]+` (anything after the digits is ignored, as the regex does).
/// Saturates above 100 so a long digit run cannot overflow.
fn query_param_digits(query: &str, name: &str) -> Option<u64> {
    // Scan every whole-parameter start (`^` or `&`) and take the first with digits.
    let mut offsets: Vec<usize> = vec![0];
    offsets.extend(query.match_indices('&').map(|(i, _)| i + 1));
    for at in offsets {
        let Some(value) = query[at..].strip_prefix(name) else {
            continue;
        };
        if value.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
            let mut n: u64 = 0;
            for b in value.bytes() {
                if !b.is_ascii_digit() {
                    break;
                }
                n = (n * 10 + u64::from(b - b'0')).min(10_000);
            }
            return Some(n);
        }
    }
    None
}

/// A whole `page=<digits>` query parameter.
fn query_has_page(query: &str) -> bool {
    query_param_digits(query, "page=").is_some()
}

/// A whole `limit=<n>` query parameter with `1 <= n <= 100`.
fn query_limit_ok(query: &str) -> bool {
    query_param_digits(query, "limit=").is_some_and(|n| (1..=100).contains(&n))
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

/// Strip ANSI SGR sequences (`ESC [ .. m`) from one line's bytes, the shell
/// `sed -e 's/\x1b\[[0-9;]*m//g'`. Bytes are preserved verbatim otherwise (no UTF-8 loss).
pub fn filter_bytes(line: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(line.len());
    let mut i = 0;
    while i < line.len() {
        if line[i] == 0x1b && line.get(i + 1) == Some(&b'[') {
            let mut j = i + 2;
            while j < line.len() && (line[j].is_ascii_digit() || line[j] == b';') {
                j += 1;
            }
            if j < line.len() && line[j] == b'm' {
                i = j + 1;
                continue;
            }
        }
        out.push(line[i]);
        i += 1;
    }
    out
}

/// Drop a leading `YYYY-...T...Z ` timestamp, the shell sed expression
/// `s/^[0-9]\{4\}-[0-9-]*T[0-9:.]*Z //`.
pub fn strip_timestamp(line: &[u8]) -> &[u8] {
    let is_digit = |i: usize| line.get(i).is_some_and(u8::is_ascii_digit);
    if line.len() < 11 || !(0..4).all(is_digit) || line[4] != b'-' {
        return line;
    }
    let mut i = 5;
    while line
        .get(i)
        .is_some_and(|&b| b.is_ascii_digit() || b == b'-')
    {
        i += 1;
    }
    if line.get(i) != Some(&b'T') {
        return line;
    }
    i += 1;
    while line
        .get(i)
        .is_some_and(|&b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
    {
        i += 1;
    }
    if line.get(i) == Some(&b'Z') && line.get(i + 1) == Some(&b' ') {
        &line[i + 2..]
    } else {
        line
    }
}

/// One log line after filtering (unless `raw`): SGR strip, then timestamp strip, as `sed` does.
/// `\r` is never removed — the shell `sed`/`cat` pass it through.
pub fn filter_line(line: &[u8]) -> Vec<u8> {
    strip_timestamp(&filter_bytes(line)).to_vec()
}

/// One log line and whether it ended with `\n` in the source. The shell streams bytes
/// verbatim (`cat`/`sed`/`tail` never add a trailing newline), so termination is preserved:
/// a final unterminated line stays unterminated, and in the no-`--job` loop the next
/// `=== job:` header glues onto it, exactly as the shell's `echo` after `unzip -p | filter`
/// does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub text: Vec<u8>,
    pub terminated: bool,
}

/// The lines of one log entry: split on `\n` keeping a trailing unterminated piece, each line
/// filtered unless `raw`. No `\r` stripping, no forced final newline, bytes preserved.
pub fn entry_lines(data: &[u8], raw: bool) -> Vec<LogLine> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<LogLine> = Vec::new();
    let mut start = 0;
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' {
            let line = &data[start..i];
            lines.push(LogLine {
                text: if raw {
                    line.to_vec()
                } else {
                    filter_line(line)
                },
                terminated: true,
            });
            start = i + 1;
        }
    }
    if start < data.len() {
        let line = &data[start..];
        lines.push(LogLine {
            text: if raw {
                line.to_vec()
            } else {
                filter_line(line)
            },
            terminated: false,
        });
    }
    lines
}

/// The last `n` lines, as `tail -n n` keeps them: a final partial line counts as a line.
fn tail_lines(lines: Vec<LogLine>, tail: Option<usize>) -> Vec<LogLine> {
    match tail {
        Some(n) if lines.len() > n => lines[lines.len() - n..].to_vec(),
        _ => lines,
    }
}

/// Write lines with their termination: `\n` after each terminated line, none after a final
/// unterminated one (the shell's `cat`/`sed`/`tail` behaviour).
fn write_lines(out: &mut Vec<u8>, lines: Vec<LogLine>) {
    for line in lines {
        out.extend_from_slice(&line.text);
        if line.terminated {
            out.push(b'\n');
        }
    }
}

/// Whether one path component matches an `unzip` glob segment (`*`, `?`, `[...]`, `[^...]`, `\\` escape),
/// as in `unzip -p "$zip" "*$job*"`. Classic wildcard match with backtracking.
pub fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    fn inner(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            b'*' => {
                let rest = &p[1..];
                // collapse consecutive stars
                let rest = {
                    let mut r = rest;
                    while r.first() == Some(&b'*') {
                        r = &r[1..];
                    }
                    r
                };
                if rest.is_empty() {
                    return true;
                }
                (0..=t.len()).any(|k| inner(rest, &t[k..]))
            }
            b'?' => !t.is_empty() && inner(&p[1..], &t[1..]),
            b'\\' => p.len() > 1 && !t.is_empty() && p[1] == t[0] && inner(&p[2..], &t[1..]),
            b'[' => {
                if t.is_empty() {
                    return false;
                }
                let mut i = 1;
                let negated = matches!(p.get(1), Some(b'^') | Some(b'!'));
                if negated {
                    i = 2;
                }
                let mut matched = false;
                let mut first = true;
                while i < p.len() && (first || p[i] != b']') {
                    first = false;
                    if p[i] == b'\\' && i + 1 < p.len() {
                        if p[i + 1] == t[0] {
                            matched = true;
                        }
                        i += 2;
                    } else if i + 2 < p.len() && p[i + 1] == b'-' && p[i + 2] != b']' {
                        if p[i] <= t[0] && t[0] <= p[i + 2] {
                            matched = true;
                        }
                        i += 3;
                    } else {
                        if p[i] == t[0] {
                            matched = true;
                        }
                        i += 1;
                    }
                }
                if i >= p.len() {
                    // unterminated class: literal '['
                    return t[0] == b'[' && inner(&p[1..], &t[1..]);
                }
                (matched != negated) && inner(&p[i + 1..], &t[1..])
            }
            c => !t.is_empty() && t[0] == c && inner(&p[1..], &t[1..]),
        }
    }
    inner(pattern, text)
}

/// Match `text` against the shell's `*$job*` whole-name glob: the job pattern may match
/// anywhere in the name (`*` at both ends makes it a substring-with-glob match).
pub fn job_matches(job: &str, name: &str) -> bool {
    let mut pat: Vec<u8> = Vec::with_capacity(job.len() + 2);
    pat.push(b'*');
    pat.extend_from_slice(job.as_bytes());
    pat.push(b'*');
    glob_match(&pat, name.as_bytes())
}

/// Render the selected entries the way the shell helper does, as bytes:
/// with `--job`, matching entries are concatenated (no headers) and `--tail` applies once to
/// the whole stream; without it, a `=== job: <name>` header precedes each entry when there is
/// more than one, and `--tail` applies per entry. A final line without `\n` gains none
/// (matching `cat`/`sed`/`tail` pass-through).
pub fn render_logs_bytes(
    entries: &[ZipEntry],
    job: Option<&str>,
    tail: Option<usize>,
    raw: bool,
) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    match job {
        Some(name) => {
            let mut lines: Vec<LogLine> = Vec::new();
            for e in entries.iter().filter(|e| job_matches(name, &e.name)) {
                lines.extend(entry_lines(&e.data, raw));
            }
            write_lines(&mut out, tail_lines(lines, tail));
        }
        None => {
            let headed = entries.len() > 1;
            for e in entries {
                if headed {
                    out.extend_from_slice(b"=== job: ");
                    out.extend_from_slice(e.name.as_bytes());
                    out.push(b'\n');
                }
                write_lines(&mut out, tail_lines(entry_lines(&e.data, raw), tail));
            }
        }
    }
    out
}

/// String form of [`render_logs_bytes`] for UTF-8 logs (tests); lossy for other bytes.
pub fn render_logs(
    entries: &[ZipEntry],
    job: Option<&str>,
    tail: Option<usize>,
    raw: bool,
) -> String {
    String::from_utf8_lossy(&render_logs_bytes(entries, job, tail, raw)).into_owned()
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
