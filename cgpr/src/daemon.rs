//! The daemon: one thread, poll() over the fanotify fd and a unix socket; the poll timeout is the next deadline.
//! Nothing runs while idle except the safety net (30 min, doubled on battery) and, when the peer is down, the backoff retry.
use crate::config::Config;
use crate::engine::{Engine, RepoReport};
use crate::identity::{self, Pairing};
use crate::peer;
use crate::status::Status;
use crate::watch::Watcher;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// At most one overflow-triggered full pass per this interval.
const OVERFLOW_MIN_GAP: Duration = Duration::from_secs(600);

struct Pending {
    first: Instant,
    last: Instant,
    now: bool,
}

struct Peer {
    online: bool,
    fails: u32,
    next_try: Instant,
}

/// A requested reconcile. `light`: only repos with local events since the last pass or whose peer refs differ from
/// the mirrors (valid only while the watcher is healthy; otherwise everything is scanned).
#[derive(Clone, Copy)]
struct FullReq {
    hello: bool,
    light: bool,
}

pub struct Daemon {
    eng: Engine,
    cfg: Config,
    pending: BTreeMap<String, Pending>,
    peer: Peer,
    status: Status,
    last_sent: HashMap<String, String>,
    touched: HashSet<String>,
    next_full: Instant,
    full: Option<FullReq>,
    overflow_at: Option<Instant>,
    last_full: Option<Instant>,
    watch_ok: bool,
    last_prune: u64,
    /// Repo pairing from the last full peer listing (None until the peer was reached once).
    pairing: Option<Pairing>,
}

/// A repo name from a peer or the command line is accepted only if discovery knows it (no path traversal).
pub fn accept_rel(known: &[String], rel: &str) -> bool {
    known.iter().any(|k| k == rel)
}

impl Daemon {
    pub fn new(cfg: Config) -> Daemon {
        Daemon {
            eng: Engine { cfg: cfg.clone() },
            cfg: cfg.clone(),
            pending: BTreeMap::new(),
            peer: Peer {
                online: true,
                fails: 0,
                next_try: Instant::now(),
            },
            status: Status::default(),
            last_sent: HashMap::new(),
            touched: HashSet::new(),
            next_full: Instant::now(),
            full: Some(FullReq {
                hello: true,
                light: false,
            }),
            overflow_at: None,
            last_full: None,
            watch_ok: false,
            last_prune: 0,
            pairing: None,
        }
    }

    fn offline(&mut self, why: &str) {
        self.peer.fails += 1;
        let back = (15u64 << (self.peer.fails - 1).min(8)).min(self.cfg.backoff_max_secs);
        if self.peer.online {
            eprintln!(
                "{}: peer unreachable ({why}); backing off, local snapshots continue",
                crate::NAME
            );
        }
        self.peer.online = false;
        // Uneven by up to a quarter, so that two daemons that failed to reach each other do not come back in step.
        let back_ms = back * 1000;
        let cut = RandomState::new().build_hasher().finish() % (back_ms / 4 + 1);
        self.peer.next_try = Instant::now() + Duration::from_millis(back_ms - cut);
        self.status.peer_reachable = false;
        self.status.peer_error = Some(why.to_string());
    }

    fn online(&mut self) {
        if !self.peer.online {
            eprintln!("{}: peer reachable again", crate::NAME);
        }
        self.peer.online = true;
        self.peer.fails = 0;
        self.status.peer_reachable = true;
        self.status.peer_error = None;
    }

    fn mark(&mut self, rel: String, now_flag: bool) {
        let t = Instant::now();
        self.touched.insert(rel.clone());
        let p = self.pending.entry(rel).or_insert(Pending {
            first: t,
            last: t,
            now: false,
        });
        p.last = t;
        p.now |= now_flag;
    }

    fn due(&self, p: &Pending) -> Instant {
        if p.now {
            return p.last;
        }
        let deb = if on_battery() {
            self.cfg.battery_debounce_secs.max(self.cfg.debounce_secs)
        } else {
            self.cfg.debounce_secs
        };
        (p.last + Duration::from_secs(deb))
            .min(p.first + Duration::from_secs(self.cfg.debounce_max_secs))
    }

    fn safety_interval(&self) -> Duration {
        Duration::from_secs(self.cfg.safety_secs * if on_battery() { 2 } else { 1 })
    }

    /// One line of a client, already answered.
    fn handle(&mut self, line: &str) {
        let light = self.watch_ok;
        match line.split_once(' ').unwrap_or((line, "")) {
            ("notify", prel) => {
                // `prel` is the sender's rel; only repos that are a known pair are accepted.
                let mut local = self.pairing.as_ref().and_then(|p| p.p2l.get(prel)).cloned();
                if local.is_none()
                    && self.peer.online
                    && let Ok(l) = peer::list(&self.cfg, None)
                {
                    self.refresh_pairing(&l);
                    local = self.pairing.as_ref().and_then(|p| p.p2l.get(prel)).cloned();
                }
                if let Some(l) = local {
                    self.mark(l, true);
                }
            }
            ("hello", _) => {
                self.full = Some(FullReq {
                    hello: false,
                    light,
                })
            }
            ("netup", _) => {
                self.peer.next_try = Instant::now();
                self.peer.fails = 0;
                self.full = Some(FullReq { hello: true, light });
            }
            _ => {}
        }
    }

    fn refresh_pairing(&mut self, l: &peer::Listing) {
        let rels = self.cfg.discover();
        let local = identity::table_of(&self.cfg.root, &rels);
        self.pairing = Some(identity::pair(&local, &l.ids, &self.cfg.only_ids()));
    }

    /// Peer-side rel for a local repo: Ok(Some(rel)) paired, Ok(None) pairing unknown (local-only work), Err = leave it alone.
    fn peer_rel(&self, rel: &str) -> Result<Option<String>, ()> {
        match &self.pairing {
            None => {
                let only = self.cfg.only_ids();
                if only.is_empty()
                    || identity::origin_of(&self.cfg.root.join(rel))
                        .is_some_and(|i| only.contains(&i))
                {
                    Ok(None)
                } else {
                    Err(())
                }
            }
            Some(p) => p.l2p.get(rel).cloned().map(Some).ok_or(()),
        }
    }

    fn full_reconcile(&mut self, req: FullReq) {
        let rels = self.cfg.discover();
        let mut listing = None;
        if self.peer.online || Instant::now() >= self.peer.next_try {
            match peer::ping(&self.cfg).and_then(|_| peer::list(&self.cfg, None)) {
                Ok(l) => {
                    self.online();
                    self.refresh_pairing(&l);
                    listing = Some(l);
                }
                Err(e) => self.offline(&e),
            }
        }
        let light = req.light && self.watch_ok;
        let mut changed = vec![];
        for rel in &rels {
            let prel = match self.peer_rel(rel) {
                Ok(p) => p,
                Err(()) => {
                    match self.pairing.as_ref().and_then(|p| p.unpaired.get(rel)) {
                        Some(why) => self.status.record(&RepoReport {
                            rel: rel.clone(),
                            state: "unpaired".into(),
                            detail: vec![why.clone()],
                            ..Default::default()
                        }),
                        None => {
                            self.status.repos.remove(rel);
                        }
                    }
                    continue;
                }
            };
            let pr = prel
                .as_ref()
                .and_then(|p| listing.as_ref().and_then(|l| l.refs.get(p)));
            if light {
                // Healthy watcher: idle repos are not touched (no `git add -A` over everything).
                let differs = pr.is_some_and(|p| !self.eng.mirror_equal(rel, p));
                if !self.touched.contains(rel) && !differs && self.status.repos.contains_key(rel) {
                    continue;
                }
            }
            let pnm = prel.clone().unwrap_or_default();
            let mut r = self.eng.sync_repo(rel, &pnm, pr);
            if let Some(e) = r.peer_error.clone() {
                self.offline(&e);
                listing = None;
                r = self.eng.sync_repo(rel, &pnm, None);
            }
            self.status.record(&r);
            let first = !self.last_sent.contains_key(rel);
            if r.changed || (!first && self.last_sent.get(rel) != Some(&r.sig)) {
                changed.push(rel.clone());
            }
            self.last_sent.insert(rel.clone(), r.sig.clone());
        }
        self.touched.clear();
        self.status.repos.retain(|k, _| rels.contains(k));
        self.status.peer_only = self
            .pairing
            .as_ref()
            .map(|p| p.peer_only.len())
            .unwrap_or(0);
        if self.peer.online {
            if req.hello {
                if let Err(e) = peer::hello(&self.cfg) {
                    self.offline(&e);
                }
            } else {
                for rel in changed {
                    if let Err(e) = peer::notify(&self.cfg, &rel) {
                        self.offline(&e);
                        break;
                    }
                }
            }
        }
        if crate::engine::now().saturating_sub(self.last_prune) > 86400 {
            for rel in &rels {
                self.eng.prune_backups(rel);
            }
            self.last_prune = crate::engine::now();
        }
        self.status.last_reconcile = crate::engine::now();
        self.last_full = Some(Instant::now());
        self.next_full = Instant::now() + self.safety_interval();
        self.status.save(&self.cfg.status_file());
    }

    fn process(&mut self, rel: &str) {
        let Ok(prel) = self.peer_rel(rel) else { return }; // unpaired or outside the allowlist: nothing to do
        let pnm = prel.clone().unwrap_or_default();
        let mut pr = None;
        if self.peer.online && prel.is_some() {
            match peer::list(&self.cfg, Some(&pnm)) {
                Ok(l) => {
                    self.online();
                    pr = Some(l.refs.get(&pnm).cloned().unwrap_or_default());
                }
                Err(e) => self.offline(&e),
            }
        }
        let mut r: RepoReport = self.eng.sync_repo(rel, &pnm, pr.as_ref());
        if let Some(e) = r.peer_error.clone() {
            self.offline(&e);
            r = self.eng.sync_repo(rel, &pnm, None);
        }
        if self.peer.online && self.last_sent.get(rel) != Some(&r.sig) {
            match peer::notify(&self.cfg, rel) {
                Ok(()) => {}
                Err(e) => self.offline(&e),
            }
        }
        self.last_sent.insert(rel.to_string(), r.sig.clone());
        self.touched.remove(rel);
        self.status.record(&r);
        self.status.save(&self.cfg.status_file());
    }

    pub fn run(mut self) -> Result<(), String> {
        std::fs::create_dir_all(&self.cfg.runtime_dir).map_err(|e| e.to_string())?;
        let sock = self.cfg.socket();
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
        let mut watcher = if self.cfg.watch {
            match Watcher::new(
                &self.cfg.root,
                self.cfg.ignore_components.clone(),
                self.cfg.depth,
                &self.cfg.skip_prefixes,
            ) {
                Ok((w, warns)) => {
                    for x in warns {
                        eprintln!("{}: {x}", crate::NAME);
                    }
                    self.status.watch = "fanotify".into();
                    self.watch_ok = true;
                    Some(w)
                }
                Err(e) => {
                    eprintln!(
                        "{}: change watch unavailable ({e}); only the {} s safety net runs",
                        crate::NAME,
                        self.cfg.safety_secs
                    );
                    self.status.watch = format!("off ({e})");
                    None
                }
            }
        } else {
            self.status.watch = "off (disabled)".into();
            None
        };
        // Marks are in place: git/ssh children must start with no capabilities at all.
        crate::watch::drop_caps(watcher.is_some());
        // After the drop: a thread starts with the capabilities of the one that starts it.
        let (lines, mut wake_rx) = answer_clients(listener).map_err(|e| e.to_string())?;
        loop {
            let now = Instant::now();
            let mut wake = self.next_full;
            for p in self.pending.values() {
                wake = wake.min(self.due(p));
            }
            if !self.peer.online {
                wake = wake.min(self.peer.next_try);
            }
            if let Some(o) = self.overflow_at {
                wake = wake.min(o);
            }
            if self.full.is_some() {
                wake = now;
            }
            let ms = wake
                .saturating_duration_since(now)
                .as_millis()
                .min(i32::MAX as u128) as i32;
            let (client, events) = readable(&wake_rx, watcher.as_ref(), ms);
            if client {
                let _ = wake_rx.read(&mut [0u8; 64]);
                for line in lines.try_iter() {
                    self.handle(&line);
                }
            }
            if events {
                let ev = watcher.as_mut().unwrap().read();
                if ev.overflow && self.overflow_at.is_none() {
                    // Events were lost: one full pass, but never more than one per OVERFLOW_MIN_GAP.
                    let earliest = self
                        .last_full
                        .map(|t| t + OVERFLOW_MIN_GAP)
                        .unwrap_or_else(Instant::now);
                    self.overflow_at = Some(earliest.max(Instant::now()));
                }
                for p in ev.paths {
                    if let Some(rel) = watcher.as_ref().unwrap().repo_of(&p) {
                        self.mark(rel, false);
                    }
                }
            }
            let now = Instant::now();
            if let Some(h) = self.full.take() {
                self.full_reconcile(h);
                continue;
            }
            if self.overflow_at.is_some_and(|o| now >= o) {
                self.overflow_at = None;
                self.full_reconcile(FullReq {
                    hello: false,
                    light: false,
                });
                continue;
            }
            if now >= self.next_full {
                self.full_reconcile(FullReq {
                    hello: false,
                    light: self.watch_ok,
                });
                continue;
            }
            if !self.peer.online && now >= self.peer.next_try {
                match peer::ping(&self.cfg) {
                    Ok(()) => {
                        self.online();
                        self.full = Some(FullReq {
                            hello: true,
                            light: self.watch_ok,
                        });
                    }
                    Err(e) => self.offline(&e),
                }
            }
            let due: Vec<String> = self
                .pending
                .iter()
                .filter(|(_, p)| self.due(p) <= now)
                .map(|(k, _)| k.clone())
                .collect();
            for rel in due {
                self.pending.remove(&rel);
                self.process(&rel);
            }
        }
    }
}

/// Answers every client at once, on a thread of its own, also while the daemon works or waits for the other daemon
/// (which may be waiting for this one). Returns the lines and the stream that becomes readable with them.
fn answer_clients(listener: UnixListener) -> std::io::Result<(mpsc::Receiver<String>, UnixStream)> {
    let (tx, rx) = mpsc::channel();
    let (mut wake_tx, wake_rx) = UnixStream::pair()?;
    // a full wake buffer already wakes: never wait on it
    wake_tx.set_nonblocking(true)?;
    wake_rx.set_nonblocking(true)?;
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
            let mut buf = [0u8; 512];
            let n = s.read(&mut buf).unwrap_or(0);
            let line = String::from_utf8_lossy(&buf[..n]).trim().to_string();
            let _ = s.write_all(b"ok\n");
            if tx.send(line).is_err() {
                return;
            }
            let _ = wake_tx.write(&[1]);
        }
    });
    Ok((rx, wake_rx))
}

/// Send one command line to the local daemon.
pub fn send(cfg: &Config, line: &str) -> Result<(), String> {
    let mut s = std::os::unix::net::UnixStream::connect(cfg.socket())
        .map_err(|e| format!("daemon socket {}: {e}", cfg.socket().display()))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    s.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut o = String::new();
    s.read_to_string(&mut o).map_err(|e| e.to_string())?;
    if o.trim() == "ok" {
        Ok(())
    } else {
        Err(format!("daemon answered: {o}"))
    }
}

/// True when a mains supply exists and none is online (a laptop on battery). Desktops/servers: false.
fn on_battery() -> bool {
    let Ok(rd) = std::fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    let mut mains = false;
    for e in rd.flatten() {
        let ty = std::fs::read_to_string(e.path().join("type")).unwrap_or_default();
        if ty.trim() == "Mains" {
            mains = true;
            if std::fs::read_to_string(e.path().join("online"))
                .map(|o| o.trim() == "1")
                .unwrap_or(false)
            {
                return false;
            }
        }
    }
    mains
}

/// Waits at most `ms` milliseconds; says whether a client and whether the watcher have something to read.
fn readable(clients: &UnixStream, watcher: Option<&Watcher>, ms: i32) -> (bool, bool) {
    let mut fds = vec![PollFd::new(clients, PollFlags::IN)];
    if let Some(watcher) = watcher {
        fds.push(PollFd::new(watcher, PollFlags::IN));
    }
    let wait = Timespec {
        tv_sec: i64::from(ms / 1000),
        tv_nsec: i64::from(ms % 1000) * 1_000_000,
    };
    // An interrupted wait reports nothing readable, and the loop comes round again.
    let _ = poll(&mut fds, Some(&wait));
    let ready = |i: usize| {
        fds.get(i)
            .is_some_and(|f| f.revents().contains(PollFlags::IN))
    };
    (ready(0), ready(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_discovered_repos_are_accepted() {
        let known = vec!["org/a".to_string(), "org/b".to_string()];
        assert!(accept_rel(&known, "org/a"));
        for bad in [
            "../..",
            "org/../../etc",
            "/etc",
            "org/a/../b",
            "org",
            "",
            "org/c",
        ] {
            assert!(!accept_rel(&known, bad), "{bad}");
        }
    }

    /// Nothing reads the lines here, as when the daemon is busy: the client has its answer all the same.
    #[test]
    fn a_client_is_answered_while_the_daemon_is_busy() {
        let path = std::env::temp_dir().join(format!("cgpr-answer-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let (lines, _wake) = answer_clients(UnixListener::bind(&path).unwrap()).unwrap();
        for line in ["hello", "notify org/a"] {
            let mut s = UnixStream::connect(&path).unwrap();
            s.write_all(line.as_bytes()).unwrap();
            let mut answer = String::new();
            s.read_to_string(&mut answer).unwrap();
            assert_eq!(answer, "ok\n");
            assert_eq!(lines.recv().unwrap(), line);
        }
        let _ = std::fs::remove_file(&path);
    }
}
