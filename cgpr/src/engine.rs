//! Observe -> decide -> execute for one repository. All actions are idempotent; the loop re-observes until quiet.
use crate::config::Config;
use crate::decide::{self, Action, Finding, Graph, Head, Observed, Oid, Wip};
use crate::git::{EMPTY_TREE, Git};
use crate::refs::{self, Refs};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct RepoReport {
    pub rel: String,
    /// in_sync | diverged | conflict | blocked | waiting | skipped | error
    pub state: String,
    pub detail: Vec<String>,
    pub notes: Vec<String>,
    /// Signature of the refs this host owns (branches + own snapshots); changes mean the peer should be told.
    pub sig: String,
    pub peer_error: Option<String>,
    pub actions: usize,
    /// True when this run changed refs this host owns.
    pub changed: bool,
}

#[derive(Default)]
struct FetchInfo {
    gone: Vec<String>,
    new: Vec<String>,
    /// The mirrors equal what the reachable peer listed in this pass (fetched now, or already equal).
    fresh: bool,
}

pub struct Engine {
    pub cfg: Config,
}

struct GitGraph<'a> {
    g: &'a Git,
    trees: RefCell<HashMap<String, String>>,
}
impl Graph for GitGraph<'_> {
    fn is_ancestor(&self, a: &str, b: &str) -> bool {
        a == b || self.g.is_ancestor(a, b)
    }
    fn tree(&self, c: &str) -> Oid {
        if let Some(t) = self.trees.borrow().get(c) {
            return t.clone();
        }
        let t = self.g.rev_tree(c).unwrap_or_default();
        self.trees.borrow_mut().insert(c.to_string(), t.clone());
        t
    }
}

fn all_refs(g: &Git) -> Refs {
    if g.gitdir.join("HEAD").exists() && refs::plain_gitdir(&g.dir).is_some() {
        return refs::read_refs(&g.gitdir);
    }
    let mut m = Refs::new();
    let o = g.run(
        &["for-each-ref", "--format=%(objectname) %(refname)"],
        &[],
        None,
    );
    for l in o.stdout.lines() {
        if let Some((o, n)) = l.split_once(' ') {
            m.insert(n.to_string(), o.to_string());
        }
    }
    m
}

fn sub<'a>(r: &'a Refs, prefix: &'a str) -> impl Iterator<Item = (String, String)> + 'a {
    r.iter()
        .filter_map(move |(k, v)| k.strip_prefix(prefix).map(|b| (b.to_string(), v.clone())))
}

impl Engine {
    fn prefix(&self, who: &str, what: &str) -> String {
        format!("refs/sync/{who}/{what}/")
    }

    pub fn repo_dir(&self, rel: &str) -> std::path::PathBuf {
        self.cfg.root.join(rel)
    }

    /// Output of `list`: heads and own snapshots for each repo, read straight from the ref files.
    pub fn list_text(&self, rels: &[String]) -> String {
        let mut out = String::new();
        for rel in rels {
            let g = Git::new(&self.repo_dir(rel), None, crate::SYNC_IDENTITY);
            if !g.dir.join(".git").exists() {
                continue;
            }
            let r = all_refs(&g);
            let id = crate::identity::origin_of(&g.dir)
                .map(|i| i.replace(' ', "%20"))
                .unwrap_or_else(|| "-".into());
            out.push_str(&format!("R {rel} {id}\n"));
            for (b, o) in sub(&r, "refs/heads/") {
                out.push_str(&format!("{o} heads/{b}\n"));
            }
            for (b, o) in sub(&r, &self.prefix(&self.cfg.self_name, "wip")) {
                out.push_str(&format!("{o} wip/{b}\n"));
            }
            for (b, o) in sub(&r, &self.prefix(&self.cfg.self_name, "base")) {
                out.push_str(&format!("{o} base/{b}\n"));
            }
        }
        out
    }

    fn own_sig(&self, r: &Refs) -> String {
        let mut s = String::new();
        for (b, o) in sub(r, "refs/heads/") {
            s.push_str(&format!("h {b} {o}\n"));
        }
        for (b, o) in sub(r, &self.prefix(&self.cfg.self_name, "wip")) {
            s.push_str(&format!("w {b} {o}\n"));
        }
        // A new base is news for the peer too: its mirror of our record must not lag behind (a stale record reads as a disagreement).
        for (b, o) in sub(r, &self.prefix(&self.cfg.self_name, "base")) {
            s.push_str(&format!("b {b} {o}\n"));
        }
        s
    }

    /// The local mirror of the peer's published refs, keyed as `list` prints them (heads/<b>, wip/<b>, base/<b>).
    fn mirror(&self, r: &Refs) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        for k in ["heads", "wip", "base"] {
            let pfx = self.prefix(&self.cfg.peer, k);
            m.extend(sub(r, &pfx).map(|(b, o)| (format!("{k}/{b}"), o)));
        }
        m
    }

    /// Reconcile one repo. `listing`: the peer's refs for this repo (None = peer not consulted this time).
    pub fn sync_repo(&self, rel: &str, peer_rel: &str, peer_refs: Option<&Refs>) -> RepoReport {
        let mut rep = RepoReport {
            rel: rel.to_string(),
            state: "in_sync".into(),
            ..Default::default()
        };
        let dir = self.repo_dir(rel);
        let g = Git::new(&dir, self.cfg.ssh_command.clone(), crate::SYNC_IDENTITY)
            .limits(self.cfg.max_untracked_bytes, self.cfg.max_big_files);
        if !dir.join(".git").is_dir() {
            rep.state = "skipped".into();
            rep.detail.push("not a git clone".into());
            return rep;
        }
        if let Some(why) = refs::in_progress(&g.gitdir) {
            rep.state = "skipped".into();
            rep.detail.push(why.into());
            return rep;
        }
        let before = self.own_sig(&all_refs(&g));
        rep.sig = before.clone();

        if let Err(e) = self.repair_index(&g) {
            rep.state = "error".into();
            rep.detail.push(e);
            return rep;
        }
        let mut fi = FetchInfo::default();
        if let Some(pr) = peer_refs {
            match self.fetch_if_needed(&g, peer_rel, pr) {
                Ok(f) => fi = f,
                // Only a dead connection means "peer offline"; a git-level fetch error is this repo's problem alone.
                Err(e) => {
                    if crate::peer::ping(&self.cfg).is_err() {
                        rep.peer_error = Some(e)
                    } else {
                        rep.state = "error".into();
                        rep.detail.push(e)
                    }
                }
            }
        }
        self.notes(&g, &mut rep);

        let mut findings: Vec<Finding> = vec![];
        let mut events: Vec<Finding> = vec![];
        for round in 0..5 {
            let (obs, big) = match self.observe(&g, &fi) {
                Ok(o) => o,
                Err(e) => {
                    if let Some(why) = e.strip_prefix(crate::git::SKIP) {
                        rep.state = "skipped".into();
                        rep.detail.push(why.to_string());
                    } else {
                        rep.state = "error".into();
                        rep.detail.push(e);
                    }
                    break;
                }
            };
            if !big.is_empty() {
                rep.notes.retain(|n| !n.starts_with("large untracked"));
                rep.notes.push(format!(
                    "large untracked files not carried (> {} bytes): {}",
                    self.cfg.max_untracked_bytes,
                    big.join(", ")
                ));
            }
            let gg = GitGraph {
                g: &g,
                trees: RefCell::new(HashMap::new()),
            };
            let plan = decide::decide(&obs, &gg);
            findings = plan.findings.clone();
            for f in plan.findings.iter().filter(|f| f.is_event()) {
                if !events.contains(f) {
                    events.push(f.clone());
                }
            }
            if plan.actions.is_empty() {
                break;
            }
            let mut failed = false;
            for a in &plan.actions {
                match self.execute(&g, &obs, a) {
                    Ok(()) => rep.actions += 1,
                    Err(e) => {
                        rep.state = "error".into();
                        rep.detail.push(format!("{a:?}: {e}"));
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                break;
            }
            if round == 4 {
                rep.detail.push("did not settle in 5 rounds".into());
            }
        }
        for e in events {
            if !findings.contains(&e) {
                findings.push(e);
            }
        }
        for f in &findings {
            let (st, d) = match f {
                Finding::Skipped(r) => ("skipped", r.clone()),
                Finding::Diverged { branch } => (
                    "diverged",
                    format!(
                        "branch {branch} diverged from the peer; both kept (refs/sync/{}/heads/{branch})",
                        self.cfg.peer
                    ),
                ),
                Finding::Conflict { branch } => (
                    "conflict",
                    format!(
                        "both sides edited {branch}; peer state kept at refs/sync/{}/wip/{branch}",
                        self.cfg.peer
                    ),
                ),
                Finding::Blocked { branch, reason } => ("blocked", format!("{branch}: {reason}")),
                Finding::Waiting { branch, reason } => ("waiting", format!("{branch}: {reason}")),
                Finding::PeerBranchGone { branch } => (
                    "in_sync",
                    format!("branch {branch} no longer exists on the peer; kept locally"),
                ),
                Finding::PeerOnly { branch } => (
                    "in_sync",
                    format!(
                        "branch {branch} only on the peer (deleted here or never created); kept on the peer"
                    ),
                ),
                Finding::BaseDisagrees { branch, own, peer } => (
                    "in_sync",
                    format!(
                        "branch {branch}: sync bases differ ({} here, {} on the peer); a deletion or reset of it is not followed until both tips meet again",
                        short(own),
                        short(peer)
                    ),
                ),
                Finding::Recreated { branch } => (
                    "in_sync",
                    format!(
                        "branch {branch} was deleted here but moved on the peer since; recreated from the peer"
                    ),
                ),
            };
            if rep.state == "in_sync" || (rep.state != "error" && rank(st) > rank(&rep.state)) {
                rep.state = st.into();
            }
            rep.detail.push(d);
        }
        rep.sig = self.own_sig(&all_refs(&g));
        rep.changed = rep.sig != before;
        rep
    }

    fn notes(&self, g: &Git, rep: &mut RepoReport) {
        if let Ok(t) = std::fs::read_to_string(g.dir.join(".gitattributes"))
            && t.contains("filter=lfs")
        {
            rep.notes
                .push("LFS-tracked paths are skipped (not carried in v1)".into());
        }
        if g.dir.join(".gitmodules").exists() {
            rep.notes
                .push("submodule contents are not carried in v1".into());
        }
    }

    fn fetch_if_needed(&self, g: &Git, rel: &str, pr: &Refs) -> Result<FetchInfo, String> {
        let r = all_refs(g);
        if self.mirror(&r) == *pr {
            return Ok(FetchInfo {
                fresh: true,
                ..Default::default()
            });
        }
        let mh = self.prefix(&self.cfg.peer, "heads");
        let url = format!(
            "{}{}/{}",
            self.cfg.peer_url_base,
            self.cfg.peer_root.trim_end_matches('/'),
            rel
        );
        let hs = format!("+refs/heads/*:{mh}*");
        // The peer's own refs keep their names here (refs/sync/<peer>/...); a 0.1.1 peer has no base refs, which matches nothing.
        let [ws, bs] = ["wip", "base"].map(|k| {
            format!(
                "+refs/sync/{p}/{k}/*:refs/sync/{p}/{k}/*",
                p = self.cfg.peer
            )
        });
        // Explicit URL, explicit refspecs, never a configured remote; never push.
        let o = g.run(
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--prune",
                "--no-write-fetch-head",
                "--no-recurse-submodules",
                &url,
                &hs,
                &ws,
                &bs,
            ],
            &[],
            None,
        );
        if !o.ok {
            return Err(format!("fetch: {}", o.stderr.lines().next().unwrap_or("")));
        }
        let after = all_refs(g);
        let gone = sub(&r, &mh)
            .filter(|(b, _)| !after.contains_key(&format!("{mh}{b}")))
            .map(|(b, _)| b)
            .collect();
        let new = sub(&after, &mh)
            .filter(|(b, _)| !r.contains_key(&format!("{mh}{b}")))
            .map(|(b, _)| b)
            .collect();
        Ok(FetchInfo {
            gone,
            new,
            fresh: true,
        })
    }

    fn observe(&self, g: &Git, fi: &FetchInfo) -> Result<(Observed, Vec<String>), String> {
        let r = all_refs(g);
        let busy = refs::in_progress(&g.gitdir).map(|s| s.to_string());
        let head = if refs::plain_gitdir(&g.dir).is_some() {
            match refs::read_head(&g.gitdir) {
                refs::HeadRef::Branch(n) => {
                    let oid = r.get(&format!("refs/heads/{n}")).cloned();
                    Head::Branch { name: n, oid }
                }
                refs::HeadRef::Detached(o) => Head::Detached(o),
                refs::HeadRef::Unknown => return Err("cannot read HEAD".into()),
            }
        } else {
            match g.run(&["symbolic-ref", "-q", "--short", "HEAD"], &[], None) {
                o if o.ok => {
                    let n = o.stdout.trim().to_string();
                    let oid = r.get(&format!("refs/heads/{n}")).cloned();
                    Head::Branch { name: n, oid }
                }
                _ => Head::Detached(g.ok(&["rev-parse", "HEAD"])?),
            }
        };
        let unborn = matches!(&head, Head::Branch { oid: None, .. });
        let (head_tree, wt_tree, big) = if busy.is_some() || unborn {
            (EMPTY_TREE.to_string(), EMPTY_TREE.to_string(), vec![])
        } else {
            let (t, big) = g.snapshot_tree()?;
            (g.rev_tree("HEAD")?, t, big)
        };
        let mut other_wt = BTreeMap::new();
        if g.gitdir.join("worktrees").is_dir() {
            // Only repos that actually have linked worktrees pay for this process.
            let o = g.run(&["worktree", "list", "--porcelain"], &[], None);
            let (mut path, mut first) = (String::new(), true);
            for l in o.stdout.lines() {
                if let Some(p) = l.strip_prefix("worktree ") {
                    if !path.is_empty() {
                        first = false;
                    }
                    path = p.to_string();
                } else if let Some(b) = l.strip_prefix("branch refs/heads/")
                    && !first
                {
                    other_wt.insert(b.to_string(), path.clone());
                }
            }
        }
        let local: BTreeMap<_, _> = sub(&r, "refs/heads/").collect();
        let peer: BTreeMap<_, _> = sub(&r, &self.prefix(&self.cfg.peer, "heads")).collect();
        let pw: BTreeMap<_, _> = sub(&r, &self.prefix(&self.cfg.peer, "wip")).collect();
        let ow: BTreeMap<_, _> = sub(&r, &self.prefix(&self.cfg.self_name, "wip")).collect();
        let ap: BTreeMap<_, _> = sub(&r, &self.prefix(&self.cfg.peer, "applied")).collect();
        let own_base: BTreeMap<_, _> = sub(&r, &self.prefix(&self.cfg.self_name, "base")).collect();
        let peer_base: BTreeMap<_, _> = sub(&r, &self.prefix(&self.cfg.peer, "base")).collect();
        let mut past: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
        for (k, v) in sub(&r, &self.prefix(&self.cfg.self_name, "backup")) {
            if let Some((stamp, br)) = k.split_once('/') {
                let ts = stamp
                    .split('-')
                    .next()
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0);
                past.entry(br.to_string()).or_default().push((ts, v));
            }
        }
        let own_past: BTreeMap<String, Vec<String>> = past
            .into_iter()
            .map(|(b, mut v)| {
                v.sort_by_key(|x| std::cmp::Reverse(x.0));
                v.truncate(5);
                (b, v.into_iter().map(|x| x.1).collect())
            })
            .collect();
        let mut commits: Vec<String> = pw
            .values()
            .chain(ow.values())
            .chain(ap.values())
            .cloned()
            .collect();
        commits.sort();
        commits.dedup();
        let metas = g.metas(&commits);
        let conv = |m: BTreeMap<String, String>| -> BTreeMap<String, Wip> {
            m.into_iter()
                .filter_map(|(b, c)| {
                    metas.get(&c).map(|(t, p)| {
                        (
                            b,
                            Wip {
                                commit: c.clone(),
                                tree: t.clone(),
                                parent: p.clone(),
                            },
                        )
                    })
                })
                .collect()
        };
        Ok((
            Observed {
                own_past,
                busy,
                head,
                head_tree,
                wt_tree,
                local,
                peer,
                peer_wip: conv(pw),
                own_wip: conv(ow),
                applied: conv(ap),
                peer_gone: fi.gone.clone(),
                peer_new: fi.new.clone(),
                other_wt,
                own_base,
                peer_base,
                peer_fresh: fi.fresh,
            },
            big,
        ))
    }

    fn set_ref(&self, g: &Git, name: &str, new: &str) -> Result<(), String> {
        g.ok(&["update-ref", name, new]).map(|_| ())
    }
    fn del_ref(&self, g: &Git, name: &str) -> Result<(), String> {
        g.ok(&["update-ref", "-d", name]).map(|_| ())
    }

    /// Finish an interrupted checked-out fast-forward: HEAD == marker but the real index still holds the old tree.
    fn repair_index(&self, g: &Git) -> Result<(), String> {
        let pfx = self.prefix(&self.cfg.self_name, "pending-index");
        let r = all_refs(g);
        let marks: Vec<(String, String)> = sub(&r, &pfx).collect();
        if marks.is_empty() {
            return Ok(());
        }
        let head = match refs::read_head(&g.gitdir) {
            refs::HeadRef::Branch(n) => r.get(&format!("refs/heads/{n}")).cloned().map(|o| (n, o)),
            _ => None,
        };
        for (b, new) in marks {
            let name = format!("{pfx}{b}");
            if head.as_ref().is_some_and(|(hb, ho)| *hb == b && *ho == new) {
                g.ok(&["read-tree", &new])?;
            }
            self.del_ref(g, &name)?;
        }
        Ok(())
    }

    /// True when the peer's refs for this repo equal the local mirrors (nothing to fetch). Reads ref files only.
    pub fn mirror_equal(&self, rel: &str, pr: &Refs) -> bool {
        let g = Git::new(&self.repo_dir(rel), None, crate::SYNC_IDENTITY);
        self.mirror(&all_refs(&g)) == *pr
    }

    /// A recoverable backup ref of what is about to be replaced: the old branch tip, or a commit of the
    /// whole working tree (tracked + untracked) on top of it.
    fn backup(
        &self,
        g: &Git,
        branch: &str,
        head_commit: &str,
        wt_tree: Option<&str>,
    ) -> Result<(), String> {
        let ts = now();
        let target = match wt_tree {
            Some(t) if g.rev_tree(head_commit).ok().as_deref() != Some(t) => {
                g.commit_tree(t, &[head_commit], "backup")?
            }
            _ => head_commit.to_string(),
        };
        let mut last = String::new();
        for seq in 0..100 {
            let name = format!(
                "refs/sync/{}/backup/{ts}-{seq}/{branch}",
                self.cfg.self_name
            );
            match g.update_ref(&name, &target, None) {
                Ok(()) => return Ok(()),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Two-tree move of the working tree from `from` to `to` through a temporary index; the real index is untouched.
    fn move_worktree(&self, g: &Git, from: &str, to: &str) -> Result<(), String> {
        if from == to {
            return Ok(());
        }
        let (cur, idx, _) = g.snapshot_index()?;
        let res = if cur != from {
            Err("worktree changed while syncing; retry next round".to_string())
        } else {
            let o = g.run(
                &["read-tree", "-m", "-u", from, to],
                &[("GIT_INDEX_FILE", idx.as_os_str())],
                None,
            );
            if o.ok {
                Ok(())
            } else {
                Err(format!("read-tree -m -u: {}", o.stderr))
            }
        };
        let _ = std::fs::remove_file(idx);
        res
    }

    fn execute(&self, g: &Git, o: &Observed, a: &Action) -> Result<(), String> {
        let me = &self.cfg.self_name;
        let peer = &self.cfg.peer;
        match a {
            Action::UpdateBranch { branch, old, new } => {
                if let Some(old) = old {
                    self.backup(g, branch, old, None)?;
                }
                g.update_ref(&format!("refs/heads/{branch}"), new, old.as_deref())
            }
            Action::DeleteBranch { branch, old } => {
                // decide() saw it checked out nowhere; a checkout since then must not leave a worktree on a deleted branch.
                if refs::checked_out(&g.gitdir, branch) {
                    return Err("checked out meanwhile; retried next pass".into());
                }
                self.backup(g, branch, old, None)?;
                g.delete_ref(&format!("refs/heads/{branch}"), old)
            }
            Action::SetBase { branch, old, new } => g.update_ref(
                &format!("refs/sync/{me}/base/{branch}"),
                new,
                old.as_deref(),
            ),
            Action::DropBase { branch, old } => {
                g.delete_ref(&format!("refs/sync/{me}/base/{branch}"), old)
            }
            Action::MoveCheckedOut {
                branch,
                old,
                new,
                from_tree,
            } => {
                self.backup(g, branch, old, Some(&o.wt_tree))?;
                if let Some(f) = from_tree {
                    let to = g.rev_tree(new)?;
                    self.move_worktree(g, f, &to)?;
                }
                // Marker first: if the index reset below fails (user's git holds index.lock), observe() redoes it.
                let marker = format!("refs/sync/{me}/pending-index/{branch}");
                self.set_ref(g, &marker, new)?;
                g.update_ref(&format!("refs/heads/{branch}"), new, Some(old))?;
                g.ok(&["read-tree", new])?;
                self.del_ref(g, &marker)
            }
            Action::ApplyWip {
                branch,
                from_tree,
                wip,
            } => {
                let head = o.local.get(branch).ok_or("branch vanished")?;
                self.backup(g, branch, head, Some(&o.wt_tree))?;
                self.move_worktree(g, from_tree, &wip.tree)?;
                self.set_ref(
                    g,
                    &format!("refs/sync/{peer}/applied/{branch}"),
                    &wip.commit,
                )?;
                self.set_ref(g, &format!("refs/sync/{me}/wip/{branch}"), &wip.commit)
            }
            Action::SetApplied { branch, wip } => {
                self.set_ref(
                    g,
                    &format!("refs/sync/{peer}/applied/{branch}"),
                    &wip.commit,
                )?;
                self.set_ref(g, &format!("refs/sync/{me}/wip/{branch}"), &wip.commit)
            }
            Action::RevertToHead {
                branch,
                from_tree,
                to_tree,
            } => {
                let head = o.local.get(branch).ok_or("branch vanished")?;
                self.backup(g, branch, head, Some(&o.wt_tree))?;
                self.move_worktree(g, from_tree, to_tree)?;
                self.del_ref(g, &format!("refs/sync/{peer}/applied/{branch}"))
            }
            Action::ClearApplied { branch } => {
                self.del_ref(g, &format!("refs/sync/{peer}/applied/{branch}"))
            }
            Action::SnapshotSet {
                branch,
                parents,
                tree,
                old,
            } => {
                let ps: Vec<&str> = parents.iter().map(String::as_str).collect();
                let c = g.commit_tree(tree, &ps, "wip")?;
                g.update_ref(&format!("refs/sync/{me}/wip/{branch}"), &c, old.as_deref())
            }
            Action::SnapshotClean {
                branch,
                parents,
                tree,
                old,
            } => {
                // No worktree change, so no backup: the previous snapshot stays reachable as the marker's parent.
                let ps: Vec<&str> = parents.iter().map(String::as_str).collect();
                let c = g.commit_tree(tree, &ps, "clean")?;
                g.update_ref(&format!("refs/sync/{me}/wip/{branch}"), &c, Some(old))
            }
            Action::SnapshotDelete { branch, old } => {
                self.backup(g, branch, old, None)?; // keeps the published state recoverable and recognisable as ours
                g.delete_ref(&format!("refs/sync/{me}/wip/{branch}"), old)
            }
        }
    }

    /// Delete backup refs older than `backup_days`. Reads refs directly.
    pub fn prune_backups(&self, rel: &str) -> usize {
        let g = Git::new(&self.repo_dir(rel), None, crate::SYNC_IDENTITY);
        let r = all_refs(&g);
        let pfx = self.prefix(&self.cfg.self_name, "backup");
        let cutoff = now().saturating_sub(self.cfg.backup_days * 86400);
        let mut n = 0;
        for (k, v) in &r {
            let Some(rest) = k.strip_prefix(&pfx) else {
                continue;
            };
            let ts: u64 = rest
                .split('/')
                .next()
                .and_then(|s| s.split('-').next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(u64::MAX);
            if ts < cutoff && g.delete_ref(k, v).is_ok() {
                n += 1;
            }
        }
        n
    }

    pub fn list_backups(&self, rel: &str) -> Vec<(String, String)> {
        let g = Git::new(&self.repo_dir(rel), None, crate::SYNC_IDENTITY);
        let pfx = self.prefix(&self.cfg.self_name, "backup");
        all_refs(&g)
            .into_iter()
            .filter(|(k, _)| k.starts_with(&pfx))
            .collect()
    }
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(10)]
}

fn rank(s: &str) -> u8 {
    match s {
        "in_sync" => 0,
        "waiting" => 1,
        "blocked" => 2,
        "skipped" => 3,
        "diverged" => 4,
        "conflict" => 5,
        _ => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mirror_equal_compares_peer_listing_with_local_mirrors_without_git() {
        let base = std::env::temp_dir().join(format!("cgpr-unit-{}", std::process::id()));
        let repo = base.join("org/r");
        std::fs::create_dir_all(repo.join(".git/refs/sync/beta/heads")).unwrap();
        std::fs::create_dir_all(repo.join(".git/refs/sync/beta/wip")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let oid = "a".repeat(40);
        std::fs::write(
            repo.join(".git/refs/sync/beta/heads/main"),
            format!("{oid}\n"),
        )
        .unwrap();
        let cfg: Config = serde_json::from_value(serde_json::json!({"self":"alpha","peer":"beta","root":base,"peer_root":"/x","runtime_dir":base})).unwrap();
        let eng = Engine { cfg };
        let mut pr = Refs::new();
        pr.insert("heads/main".into(), oid.clone());
        assert!(eng.mirror_equal("org/r", &pr));
        pr.insert("wip/main".into(), "b".repeat(40));
        assert!(!eng.mirror_equal("org/r", &pr));
        let _ = std::fs::remove_dir_all(&base);
    }
}
