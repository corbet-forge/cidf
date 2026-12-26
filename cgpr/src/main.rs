//! cgpr: keeps identical clone trees on two machines in step without ever committing, merging or pushing.
//! See README.md for the model. The name appears in exactly one Rust constant: NAME.
mod config;
mod daemon;
mod decide;
mod engine;
mod git;
mod identity;
mod peer;
mod refs;
mod status;
mod sys;
mod watch;

use config::Config;
use engine::Engine;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

/// The tool's name: binary, unit, runtime dir and option path derive from it. Nothing in the repos uses it.
pub const NAME: &str = "cgpr";
/// Identity of hidden snapshot/backup commits (name-free on purpose).
pub const SYNC_IDENTITY: &str = "sync";

fn usage() -> ! {
    eprintln!(
        "usage: {NAME} [--config FILE] <daemon | sync [--notify] [repo..] | list [repo..] | ping | notify <repo> | hello | netup |\n       status [--json] | prune | backups <repo> | watch-probe <dir> [secs] | --version>"
    );
    std::process::exit(2)
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg_path: Option<PathBuf> =
        std::env::var_os(format!("{}_CONFIG", NAME.to_uppercase())).map(PathBuf::from);
    if let Some(i) = args.iter().position(|a| a == "--config") {
        if i + 1 >= args.len() {
            usage();
        }
        cfg_path = Some(PathBuf::from(args.remove(i + 1)));
        args.remove(i);
    }
    if args.is_empty() {
        usage();
    }
    let cmd = args.remove(0);
    if cmd == "--version" {
        println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if cmd == "ping" {
        println!("ok");
        return;
    }
    if cmd == "watch-probe" {
        return probe(&args);
    }
    let path = cfg_path.unwrap_or_else(|| PathBuf::from(format!("/etc/{NAME}/config.json")));
    let cfg = match Config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{NAME}: {e}");
            std::process::exit(2)
        }
    };
    let eng = Engine { cfg: cfg.clone() };
    let code = match cmd.as_str() {
        "daemon" => match daemon::Daemon::new(cfg).run() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{NAME}: {e}");
                1
            }
        },
        "list" => {
            let rels = match select(&cfg, args) {
                Some(r) => r,
                None => std::process::exit(2),
            };
            print!("{}", eng.list_text(&rels));
            0
        }
        "notify" | "hello" | "netup" => {
            // The argument is the sender's rel; the daemon maps it through the pairing table. Syntax check only here.
            if cmd == "notify"
                && args.first().is_none_or(|r| {
                    r.is_empty()
                        || r.starts_with('/')
                        || r.split('/').any(|c| c == ".." || c == ".")
                })
            {
                eprintln!("{NAME}: bad repository name");
                std::process::exit(2);
            }
            let line = if args.is_empty() {
                cmd.clone()
            } else {
                format!("{cmd} {}", args[0])
            };
            match daemon::send(&cfg, &line) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{NAME}: {e}");
                    3
                }
            }
        }
        "status" => {
            let st = status::Status::load(&cfg.status_file());
            if args.iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
            } else {
                print!("{}", st.human());
            }
            0
        }
        "pair-report" => pair_report(&cfg, &args),
        "prune" => {
            let n: usize = cfg.discover().iter().map(|r| eng.prune_backups(r)).sum();
            println!("pruned {n} backup refs");
            0
        }
        "backups" => {
            if args.is_empty() || !daemon::accept_rel(&cfg.discover(), &args[0]) {
                usage();
            }
            for (k, v) in eng.list_backups(&args[0]) {
                println!("{v} {k}");
            }
            0
        }
        "sync" => one_shot(&cfg, &eng, args),
        _ => usage(),
    };
    std::process::exit(code);
}

fn one_shot(cfg: &Config, eng: &Engine, args: Vec<String>) -> i32 {
    let t0 = std::time::Instant::now();
    let mut args = args;
    let notify = if let Some(i) = args.iter().position(|a| a == "--notify") {
        args.remove(i);
        true
    } else {
        false
    };
    let Some(rels) = select(cfg, args) else {
        return 2;
    };
    let mut st = status::Status::load(&cfg.status_file());
    let listing = match peer::ping(cfg).and_then(|_| peer::list(cfg, None)) {
        Ok(l) => {
            st.peer_reachable = true;
            st.peer_error = None;
            Some(l)
        }
        Err(e) => {
            st.peer_reachable = false;
            st.peer_error = Some(e.clone());
            eprintln!("{NAME}: peer unreachable ({e}); local snapshots only");
            None
        }
    };
    let all = cfg.discover();
    let pairing = listing.as_ref().map(|l| {
        identity::pair(
            &identity::table_of(&cfg.root, &all),
            &l.ids,
            &cfg.only_ids(),
        )
    });
    let only = cfg.only_ids();
    let (mut actions, mut bad, mut unpaired) = (0, 0, 0);
    for rel in &rels {
        let prel = match &pairing {
            Some(p) => match p.l2p.get(rel) {
                Some(x) => x.clone(),
                None => {
                    if let Some(why) = p.unpaired.get(rel) {
                        unpaired += 1;
                        st.record(&engine::RepoReport {
                            rel: rel.clone(),
                            state: "unpaired".into(),
                            detail: vec![why.clone()],
                            ..Default::default()
                        });
                    }
                    continue;
                }
            },
            None => {
                if !only.is_empty()
                    && !identity::origin_of(&cfg.root.join(rel)).is_some_and(|i| only.contains(&i))
                {
                    continue;
                }
                String::new()
            }
        };
        let pr = listing.as_ref().and_then(|l| l.refs.get(&prel));
        let mut r = eng.sync_repo(rel, &prel, pr);
        if let Some(e) = &r.peer_error {
            eprintln!("{NAME}: {rel}: peer: {e}");
            st.peer_reachable = false;
            r = eng.sync_repo(rel, &prel, None);
        }
        actions += r.actions;
        if r.state != "in_sync" {
            bad += 1;
        }
        if notify
            && r.changed
            && st.peer_reachable
            && let Err(e) = peer::notify(cfg, rel)
        {
            eprintln!("{NAME}: {rel}: notify: {e}");
        }
        st.record(&r);
    }
    st.peer_only = pairing.as_ref().map(|p| p.peer_only.len()).unwrap_or(0);
    st.last_reconcile = engine::now();
    st.save(&cfg.status_file());
    println!(
        "repos={} actions={actions} attention={bad} unpaired={unpaired} peer_only={} procs={} ms={}",
        rels.len(),
        st.peer_only,
        git::PROCS.load(Ordering::Relaxed),
        t0.elapsed().as_millis()
    );
    0
}

/// Repos named on the command line must be ones discovery knows (no path traversal); none named = all.
fn select(cfg: &Config, args: Vec<String>) -> Option<Vec<String>> {
    let known = cfg.discover();
    if args.is_empty() {
        return Some(known);
    }
    if let Some(bad) = args.iter().find(|a| !daemon::accept_rel(&known, a)) {
        eprintln!("{NAME}: unknown repository {bad}");
        return None;
    }
    Some(args)
}

/// Diagnostic: how many pairs would exist against a peer listing file (`list` output; with --raw the second column is a raw origin URL).
fn pair_report(cfg: &Config, args: &[String]) -> i32 {
    let raw = args.iter().any(|a| a == "--raw");
    let Some(file) = args.iter().find(|a| !a.starts_with("--")) else {
        usage()
    };
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut peer_t = identity::Table::new();
    for l in text.lines().filter_map(|l| l.strip_prefix("R ")) {
        let (rel, id) = l.split_once(' ').unwrap_or((l, "-"));
        let id = if id == "-" {
            None
        } else if raw {
            identity::normalize(id)
        } else {
            Some(id.to_string())
        };
        peer_t.insert(rel.to_string(), id);
    }
    let local_t = identity::table_of(&cfg.root, &cfg.discover());
    let count = |t: &identity::Table| {
        let mut c: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for id in t.values().flatten() {
            *c.entry(id).or_default() += 1;
        }
        let dup = t.values().flatten().filter(|i| c[i.as_str()] > 1).count();
        (
            t.len(),
            t.values().filter(|i| i.is_some()).count() - dup,
            dup,
            t.values().filter(|i| i.is_none()).count(),
        )
    };
    let (l, p) = (count(&local_t), count(&peer_t));
    println!(
        "local : {} clones: {} unique identity, {} in duplicate identities, {} without origin",
        l.0, l.1, l.2, l.3
    );
    println!(
        "peer  : {} clones: {} unique identity, {} in duplicate identities, {} without origin",
        p.0, p.1, p.2, p.3
    );
    let pr = identity::pair(&local_t, &peer_t, &cfg.only_ids());
    let by_id = pr.l2p.iter().filter(|(l, p)| l != p).count();
    println!(
        "pairs : {} ({} by identity with different paths, {} same path); local unpaired {}, peer only {}",
        pr.l2p.len(),
        by_id,
        pr.l2p.len() - by_id,
        pr.unpaired.len(),
        pr.peer_only.len()
    );
    let mut reasons: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for r in pr.unpaired.values() {
        *reasons.entry(r).or_default() += 1;
    }
    for (r, n) in reasons {
        println!("  unpaired locally ({n}): {r}");
    }
    0
}

fn probe(args: &[String]) {
    let Some(dir) = args.first() else { usage() };
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let root = PathBuf::from(dir);
    match watch::Watcher::new(&root, vec![], 2, &[]) {
        Ok((mut w, warns)) => {
            println!("fanotify ok on {dir}");
            for x in warns {
                println!("warning: {x}");
            }
            let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            let mut n = 0;
            while std::time::Instant::now() < end {
                let mut p = [rustix::event::PollFd::new(&w, rustix::event::PollFlags::IN)];
                let wait = rustix::event::Timespec {
                    tv_sec: 0,
                    tv_nsec: 200_000_000,
                };
                let _ = rustix::event::poll(&mut p, Some(&wait));
                for e in w.read().paths {
                    n += 1;
                    println!("event {}", e.display());
                }
            }
            println!("events resolved: {n}");
        }
        Err(e) => {
            println!("fanotify unavailable: {e}");
            std::process::exit(1)
        }
    }
}
