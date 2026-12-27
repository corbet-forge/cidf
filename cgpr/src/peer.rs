//! Calls to the peer's copy of this tool, over one multiplexed SSH connection (or a local binary in tests).
use crate::config::Config;
use crate::refs::Refs;
use std::collections::BTreeMap;
use std::process::{Command, Stdio};

pub fn exec(cfg: &Config, args: &[&str]) -> Result<String, String> {
    let Some((prog, pre)) = cfg.peer_exec.split_first() else {
        return Err("no peer_exec configured".into());
    };
    let mut c = Command::new(prog);
    c.args(pre)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let o = c.output().map_err(|e| format!("{prog}: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).to_string())
    } else {
        Err(format!(
            "peer exited {}: {}",
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// Tell the peer's daemon that this one is there. A peer without a running daemon (exit 3) has nothing to be told: it
/// looks here itself when it starts, and the machine is reachable.
pub fn hello(cfg: &Config) -> Result<(), String> {
    match exec(cfg, &["hello"]) {
        Err(e) if !e.starts_with("peer exited 3:") => Err(e),
        _ => Ok(()),
    }
}

pub fn ping(cfg: &Config) -> Result<(), String> {
    let o = exec(cfg, &["ping"])?;
    if o.trim() == "ok" {
        Ok(())
    } else {
        Err(format!("unexpected ping answer: {}", o.trim()))
    }
}

/// The peer's answer to `list`: refs per repo (keys "heads/<branch>", "wip/<branch>") and its identity table.
#[derive(Default)]
pub struct Listing {
    pub refs: BTreeMap<String, Refs>,
    pub ids: crate::identity::Table,
}

pub fn list(cfg: &Config, rel: Option<&str>) -> Result<Listing, String> {
    let out = match rel {
        Some(r) => exec(cfg, &["list", r])?,
        None => exec(cfg, &["list"])?,
    };
    Ok(parse_listing(&out))
}

pub fn parse_listing(t: &str) -> Listing {
    let mut m = Listing::default();
    let mut cur: Option<String> = None;
    for l in t.lines() {
        if let Some(r) = l.strip_prefix("R ") {
            let (rel, id) = r.split_once(' ').unwrap_or((r, "-"));
            m.refs.entry(rel.to_string()).or_default();
            m.ids.insert(
                rel.to_string(),
                if id == "-" {
                    None
                } else {
                    Some(id.to_string())
                },
            );
            cur = Some(rel.to_string());
        } else if let (Some(c), Some((o, n))) = (&cur, l.split_once(' ')) {
            m.refs
                .get_mut(c)
                .unwrap()
                .insert(n.to_string(), o.to_string());
        }
    }
    m
}

pub fn notify(cfg: &Config, rel: &str) -> Result<(), String> {
    exec(cfg, &["notify", rel]).map(|_| ())
}
