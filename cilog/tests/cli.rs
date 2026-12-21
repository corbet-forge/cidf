//! Offline tests for the Rust `cilog`: the bounded-listing table, the API sequence over a fake transport and
//! over a loopback server, the ZIP reader, and the binary's argument and credential exits.

use cidf::http::{Client, Http, Method, Request, Response, Settings};
use cilog::{
    fetch_logs, is_bounded_listing, render_logs, render_logs_bytes, unzip_entries, ZipEntry,
};
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::process::Command;
use std::time::Duration;

// ---- a tiny ZIP writer for fixtures (stored and deflated, optionally with a data descriptor) ----

struct EntrySpec<'a> {
    name: &'a str,
    data: &'a [u8],
    deflate: bool,
    descriptor: bool,
}

fn make_zip(entries: &[EntrySpec<'_>]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for e in entries {
        let method: u16 = if e.deflate { 8 } else { 0 };
        let compressed: Vec<u8> = if e.deflate {
            use std::io::Write as _;
            let mut enc =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(e.data).expect("deflate fixture");
            enc.finish().expect("deflate fixture")
        } else {
            e.data.to_vec()
        };
        let flags: u16 = if e.descriptor { 0x08 } else { 0 };
        let offset = out.len() as u32;
        let (c_size, u_size) = if e.descriptor {
            (0u32, 0u32)
        } else {
            (compressed.len() as u32, e.data.len() as u32)
        };
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&c_size.to_le_bytes());
        out.extend_from_slice(&u_size.to_le_bytes());
        out.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(e.name.as_bytes());
        out.extend_from_slice(&compressed);
        if e.descriptor {
            out.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            out.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        }
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&flags.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        central.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(e.name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn one_line_zip() -> Vec<u8> {
    make_zip(&[EntrySpec {
        name: "job.log",
        data: b"2026-12-10T00:00:00.0000000Z one line\n",
        deflate: false,
        descriptor: false,
    }])
}

fn multi_zip() -> Vec<u8> {
    make_zip(&[
        EntrySpec {
            name: "alpha.log",
            data: b"2026-12-10T00:00:01.0000000Z \x1b[31malpha first\x1b[0m\n2026-12-10T00:00:02.0000000Z alpha second\n",
            deflate: false,
            descriptor: false,
        },
        EntrySpec {
            name: "beta.log",
            data: b"2026-12-10T00:00:03.0000000Z beta first\n2026-12-10T00:00:04.0000000Z \x1b[32mbeta second\x1b[0m\n",
            deflate: true,
            descriptor: true,
        },
    ])
}

// ---- bounded-listing table, every case from cilog/ci-log.test.sh ----

#[test]
fn bounded_listing_table() {
    let allowed = [
        "actions/runs?head_sha=abc",
        "actions/runs?run_number=3&page=1&limit=5",
        "actions/runs?page=1&limit=50",
        "actions/runs?limit=50&page=2",
        "actions/tasks?page=1&limit=100",
        "actions/runs/77",
        "actions/runs/77/logs",
        "commits/abc/statuses",
    ];
    for path in allowed {
        assert!(is_bounded_listing(path), "allowed: {path}");
    }
    let refused = [
        "actions/runs",
        "actions/runs?limit=5",
        "actions/tasks",
        "actions/tasks?limit=100",
        "actions/runs?page=1",
        "actions/runs?page=1&limit=101",
        "actions/runs?page=1&limit=0",
        "actions/runs?status=failure",
    ];
    for path in refused {
        assert!(!is_bounded_listing(path), "refused: {path}");
    }
}

// ---- fake transport answering like the shell test stub ----

struct Fake;

impl Http for Fake {
    fn send(&self, request: &Request) -> cidf::Result<Response> {
        let url = &request.url;
        let reply = |status: u16, body: Vec<u8>| Response {
            status,
            headers: Vec::new(),
            body,
            url: url.clone(),
        };
        assert_eq!(request.method, Method::Get);
        assert!(
            request
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "token tok"),
            "authorization header"
        );
        if url.contains("actions/tasks?") {
            Ok(reply(
                200,
                br#"{"workflow_runs":[{"id":10044390,"url":"https://forge.example/o/r/actions/runs/4"}]}"#.to_vec(),
            ))
        } else if url.contains("actions/runs?run_number=4&") {
            Ok(reply(
                200,
                br#"{"workflow_runs":[{"index_in_repo":4,"id":77}]}"#.to_vec(),
            ))
        } else if url.contains("actions/runs?run_number=8&") {
            Ok(reply(
                200,
                br#"{"workflow_runs":[{"index_in_repo":8,"id":88}]}"#.to_vec(),
            ))
        } else if url.contains("actions/runs?run_number=9&") {
            Ok(reply(
                200,
                br#"{"workflow_runs":[{"index_in_repo":9,"id":99}]}"#.to_vec(),
            ))
        } else if url.contains("actions/runs?") {
            Ok(reply(200, br#"{"workflow_runs":[]}"#.to_vec()))
        } else if url.ends_with("actions/runs/77/logs") {
            Ok(reply(200, one_line_zip()))
        } else if url.ends_with("actions/runs/88/logs") {
            Ok(reply(200, multi_zip()))
        } else if url.ends_with("actions/runs/99/logs") {
            Ok(reply(404, b"nope".to_vec()))
        } else {
            panic!("unexpected url {url}");
        }
    }
}

#[test]
fn fetch_by_run_number_and_task_id() {
    let (n, id, entries) =
        fetch_logs(&Fake, "https://forge.example/", "o/r", 4, "tok").expect("run 4");
    assert_eq!((n, id), (4, 77));
    assert_eq!(render_logs(&entries, None, None, false), "one line\n");

    let (n, id, entries) =
        fetch_logs(&Fake, "https://forge.example", "o/r", 10044390, "tok").expect("task id");
    assert_eq!((n, id), (4, 77));
    assert_eq!(render_logs(&entries, None, None, false), "one line\n");
}

#[test]
fn fetch_multi_job_job_tail_raw() {
    let (_, _, entries) =
        fetch_logs(&Fake, "https://forge.example", "o/r", 8, "tok").expect("run 8");
    assert_eq!(
        render_logs(&entries, None, None, false),
        "=== job: alpha.log\nalpha first\nalpha second\n=== job: beta.log\nbeta first\nbeta second\n"
    );
    assert_eq!(
        render_logs(&entries, Some("alpha"), None, false),
        "alpha first\nalpha second\n"
    );
    assert_eq!(
        render_logs(&entries, None, Some(1), false),
        "=== job: alpha.log\nalpha second\n=== job: beta.log\nbeta second\n"
    );
    assert_eq!(
        render_logs(&entries, Some("alpha"), Some(1), false),
        "alpha second\n"
    );
    assert_eq!(
        render_logs(&entries, Some("alpha"), None, true),
        "2026-12-10T00:00:01.0000000Z \u{1b}[31malpha first\u{1b}[0m\n2026-12-10T00:00:02.0000000Z alpha second\n"
    );
}

#[test]
fn fetch_unknown_run_task_and_expired() {
    let e = fetch_logs(&Fake, "https://forge.example", "o/r", 5, "tok").expect_err("run 5");
    assert_eq!(e.code, 1);
    assert_eq!(e.message, "ci-log: run 5 of o/r not found");

    let e = fetch_logs(&Fake, "https://forge.example", "o/r", 10099999, "tok").expect_err("task");
    assert_eq!(e.code, 1);
    assert_eq!(
        e.message,
        "ci-log: task 10099999 is not among the newest 100 tasks of o/r; give the run number instead (the number in the run's URL)"
    );

    let e = fetch_logs(&Fake, "https://forge.example", "o/r", 9, "tok").expect_err("expired");
    assert_eq!(e.code, 1);
    assert_eq!(
        e.message,
        "ci-log: the forge has no log for run 99 (expired or not started)"
    );
}

// ---- REVIEW-1 regressions: CR preserved, concatenated --job tail, glob, byte pass-through ----

fn entry(name: &str, data: &[u8]) -> ZipEntry {
    ZipEntry {
        name: name.to_owned(),
        data: data.to_vec(),
    }
}

#[test]
fn crlf_preserved_raw_and_filtered() {
    let entries = vec![entry("job.log", b"one\r\ntwo\r\n")];
    assert_eq!(render_logs(&entries, None, None, true), "one\r\ntwo\r\n");
    assert_eq!(render_logs(&entries, None, None, false), "one\r\ntwo\r\n");
    // a filtered CRLF line keeps its CR after timestamp/SGR stripping
    let entries = vec![entry(
        "job.log",
        b"2026-12-10T00:00:00Z \x1b[31mhi\x1b[0m\r\n",
    )];
    assert_eq!(render_logs(&entries, None, None, false), "hi\r\n");
}

#[test]
fn job_tail_tails_concatenation_once_zero() {
    // entries a1 / a2 / x; --job a --tail 1 must yield only "x" (shell: one tail over the stream)
    let entries = vec![
        entry("alpha.log", b"a1\n"),
        entry("beta.log", b"a2\n"),
        entry("gamma.log", b"x\n"),
    ];
    assert_eq!(render_logs(&entries, Some("a"), Some(1), false), "x\n");
    assert_eq!(render_logs(&entries, Some("a"), None, false), "a1\na2\nx\n");
}

#[test]
fn job_glob_matches_unzip_wildcards() {
    let entries = vec![
        entry("alpha.log", b"alpha first\nalpha second\n"),
        entry("beta.log", b"beta first\nbeta second\n"),
    ];
    assert_eq!(
        render_logs(&entries, Some("a?pha"), None, false),
        "alpha first\nalpha second\n"
    );
    assert_eq!(
        render_logs(&entries, Some("[ab]lpha"), None, false),
        "alpha first\nalpha second\n"
    );
    assert_eq!(
        render_logs(&entries, Some("*"), None, false),
        "alpha first\nalpha second\nbeta first\nbeta second\n"
    );
    assert_eq!(
        render_logs(&entries, Some("alpha"), None, false),
        "alpha first\nalpha second\n"
    );
    assert_eq!(render_logs(&entries, Some("nomatch"), None, false), "");
}

#[test]
fn missing_final_newline_and_non_utf8_pass_through() {
    // shell streams bytes verbatim: no newline is invented, the next header glues on
    let entries = vec![
        entry("noeol.log", b"no-newline"),
        entry("bin.log", b"a\xffb\nsecond\n"),
    ];
    assert_eq!(
        render_logs_bytes(&entries, None, None, false),
        b"=== job: noeol.log\nno-newline=== job: bin.log\na\xffb\nsecond\n".to_vec()
    );
    assert_eq!(
        render_logs_bytes(&entries, None, None, true),
        b"=== job: noeol.log\nno-newline=== job: bin.log\na\xffb\nsecond\n".to_vec()
    );
    // single entry, no final newline: unchanged
    let entries = vec![entry("one.log", b"tail-piece")];
    assert_eq!(
        render_logs_bytes(&entries, None, None, false),
        b"tail-piece".to_vec()
    );
}

#[test]
fn zip_stored_deflated_and_descriptor_entries() {
    let entries = unzip_entries(&multi_zip()).expect("zip");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "alpha.log");
    assert!(entries[0].data.starts_with(b"2026-12-10T00:00:01"));
    assert_eq!(entries[1].name, "beta.log");
    assert!(entries[1].data.starts_with(b"2026-12-10T00:00:03"));
    assert!(unzip_entries(b"not a zip").is_err());
}

// ---- loopback server ----

fn serve<F>(handler: F) -> String
where
    F: Fn(&str) -> (u16, Vec<u8>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = text.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let (status, body) = handler(&path);
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let mut resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            resp.extend_from_slice(&body);
            let _ = stream.write_all(&resp);
            let _ = stream.flush();
        }
    });
    format!("http://{addr}")
}

fn forge_route(path: &str) -> (u16, Vec<u8>) {
    if path.contains("actions/tasks?") {
        (
            200,
            br#"{"workflow_runs":[{"id":10044390,"url":"http://x/o/r/actions/runs/4"}]}"#.to_vec(),
        )
    } else if path.contains("actions/runs?run_number=4&") {
        (
            200,
            br#"{"workflow_runs":[{"index_in_repo":4,"id":77}]}"#.to_vec(),
        )
    } else if path.contains("actions/runs?run_number=8&") {
        (
            200,
            br#"{"workflow_runs":[{"index_in_repo":8,"id":88}]}"#.to_vec(),
        )
    } else if path.contains("actions/runs?run_number=9&") {
        (
            200,
            br#"{"workflow_runs":[{"index_in_repo":9,"id":99}]}"#.to_vec(),
        )
    } else if path.contains("actions/runs?") {
        (200, br#"{"workflow_runs":[]}"#.to_vec())
    } else if path.ends_with("actions/runs/77/logs") {
        (200, one_line_zip())
    } else if path.ends_with("actions/runs/88/logs") {
        (200, multi_zip())
    } else if path.ends_with("actions/runs/99/logs") {
        (404, b"nope".to_vec())
    } else {
        (404, b"?".to_vec())
    }
}

fn loopback_client() -> Client {
    Client::with(Settings {
        timeout: Duration::from_secs(10),
        ambient_proxy: false,
        https_only: false,
        ..Settings::default()
    })
}

#[test]
fn loopback_end_to_end() {
    let forge = serve(forge_route);
    let client = loopback_client();
    let (_, id, entries) =
        fetch_logs(&client, &forge, "o/r", 10044390, "tok").expect("task via loopback");
    assert_eq!(id, 77);
    assert_eq!(render_logs(&entries, None, None, false), "one line\n");
    let (_, _, entries) = fetch_logs(&client, &forge, "o/r", 8, "tok").expect("multi via loopback");
    assert_eq!(
        render_logs(&entries, Some("beta"), Some(1), false),
        "beta second\n"
    );
}

// ---- the binary ----

fn cilog_cmd() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cilog"));
    cmd.env_remove("CI_LOG_FORGE")
        .env_remove("CI_LOG_TOKEN")
        .env_remove("CI_LOG_TOKEN_FILE")
        .env_remove("CI_LOG_SECRET")
        .env_remove("HTTPS_PROXY")
        .env_remove("https_proxy")
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy");
    cmd
}

#[test]
fn binary_help_and_exits() {
    let out = cilog_cmd().arg("--help").output().expect("help");
    assert_eq!(
        out.status.code(),
        Some(0),
        "help: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = cilog_cmd()
        .env("CI_LOG_TOKEN", "tok")
        .args(["o/r", "4"])
        .output()
        .expect("no forge");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("forge URL required"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = cilog_cmd()
        .env("CI_LOG_FORGE", "https://forge.example")
        .args(["o/r", "4"])
        .output()
        .expect("no token");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("credentials required"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // unreadable token file: the shell's own words, exit 2
    let out = cilog_cmd()
        .env("CI_LOG_FORGE", "https://forge.example")
        .env("CI_LOG_TOKEN_FILE", "/nonexistent-cilog-token")
        .args(["o/r", "4"])
        .output()
        .expect("unreadable token file");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "ci-log: cannot read CI_LOG_TOKEN_FILE: /nonexistent-cilog-token"
    );

    let out = cilog_cmd()
        .env("CI_LOG_FORGE", "https://forge.example")
        .env("CI_LOG_TOKEN", "tok")
        .args(["nope", "4"])
        .output()
        .expect("bad repo");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("is not owner/repo"));

    let out = cilog_cmd()
        .env("CI_LOG_FORGE", "https://forge.example")
        .env("CI_LOG_TOKEN", "tok")
        .args(["o/r", "x"])
        .output()
        .expect("bad want");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("is not a number"));
}

#[test]
fn binary_loopback() {
    let forge = serve(forge_route);
    let run = |args: &[&str]| {
        cilog_cmd()
            .env("CI_LOG_FORGE", &forge)
            .env("CI_LOG_TOKEN", "tok")
            .args(args)
            .output()
            .expect("cilog")
    };
    let out = run(&["o/r", "4"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "one line\n");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "ci-log: o/r run 4 (id 77)\n"
    );

    let out = run(&["o/r", "10044390"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "one line\n");

    let out = run(&["o/r", "8", "--job", "alpha", "--tail", "1"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "alpha second\n");

    let out = run(&["o/r", "5"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "ci-log: run 5 of o/r not found\n"
    );

    let out = run(&["o/r", "9"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "ci-log: o/r run 9 (id 99)\nci-log: the forge has no log for run 99 (expired or not started)\n"
    );
}
