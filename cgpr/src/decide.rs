//! The decision table: a pure function from observed state to a plan of idempotent actions.
//! No I/O here; graph questions go through the `Graph` trait so tests can fake history.
use std::collections::{BTreeMap, BTreeSet};

pub type Oid = String;

#[derive(Clone, Debug, PartialEq)]
pub struct Wip {
    pub commit: Oid,
    pub tree: Oid,
    pub parent: Option<Oid>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Head {
    Branch { name: String, oid: Option<Oid> },
    Detached(Oid),
}

#[derive(Clone, Debug)]
pub struct Observed {
    pub busy: Option<String>,
    pub head: Head,
    pub head_tree: Oid,
    /// Tree of the whole working tree (tracked + untracked, ignore rules honoured).
    pub wt_tree: Oid,
    pub local: BTreeMap<String, Oid>,
    /// refs/sync/<peer>/heads/*
    pub peer: BTreeMap<String, Oid>,
    /// refs/sync/<peer>/wip/*
    pub peer_wip: BTreeMap<String, Wip>,
    /// refs/sync/<self>/wip/*
    pub own_wip: BTreeMap<String, Wip>,
    /// refs/sync/<peer>/applied/*
    pub applied: BTreeMap<String, Wip>,
    /// Peer branches that appeared in the peer mirror during this fetch (never seen before).
    pub peer_new: Vec<String>,
    /// Branches checked out in OTHER linked worktrees of this repo -> worktree path.
    pub other_wt: BTreeMap<String, String>,
    /// Newest backup commits of this host per branch: includes own snapshots deleted after the worktree went clean.
    pub own_past: BTreeMap<String, Vec<Oid>>,
    /// Branches that vanished on the peer since the last fetch.
    pub peer_gone: Vec<String>,
    /// refs/sync/<self>/base/*: per branch, the tip both sides last agreed on (as seen here).
    pub own_base: BTreeMap<String, Oid>,
    /// refs/sync/<peer>/base/*: the peer's record of the same.
    pub peer_base: BTreeMap<String, Oid>,
    /// The peer mirrors match a listing from the reachable peer, taken in this pass. Only then may an absent peer branch mean
    /// "deleted there"; a stale mirror (peer offline, fetch failed) only ever feeds the pre-base rules.
    pub peer_fresh: bool,
}

pub trait Graph {
    fn is_ancestor(&self, a: &str, b: &str) -> bool; // a == b counts as ancestor
    fn tree(&self, commit: &str) -> Oid;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Create (old None), fast-forward, or follow the peer's reset of a branch that is not checked out.
    UpdateBranch {
        branch: String,
        old: Option<Oid>,
        new: Oid,
    },
    /// Fast-forward the checked-out branch, or follow the peer's reset of it. `from_tree`: tree the worktree is moved from
    /// (None = worktree already equals the target tree, only branch + index move).
    MoveCheckedOut {
        branch: String,
        old: Oid,
        new: Oid,
        from_tree: Option<Oid>,
    },
    /// The peer deleted a branch this side still holds at the agreed tip: backup ref of the tip, then delete the branch.
    DeleteBranch {
        branch: String,
        old: Oid,
    },
    /// Both tips are `new`: record it as the branch's sync base (and publish it).
    SetBase {
        branch: String,
        old: Option<Oid>,
        new: Oid,
    },
    /// The branch is gone on both sides: forget its sync base.
    DropBase {
        branch: String,
        old: Oid,
    },
    /// Apply the peer's uncommitted state: two-tree move from `from_tree` to `wip.tree`, then applied := wip.
    ApplyWip {
        branch: String,
        from_tree: Oid,
        wip: Wip,
    },
    /// Worktree already equals the peer snapshot: only record it (no-op on both sides).
    SetApplied {
        branch: String,
        wip: Wip,
    },
    /// Peer went back to a clean HEAD: move the worktree from the applied state to HEAD.
    RevertToHead {
        branch: String,
        from_tree: Oid,
        to_tree: Oid,
    },
    ClearApplied {
        branch: String,
    },
    SnapshotSet {
        branch: String,
        parents: Vec<Oid>,
        tree: Oid,
        old: Option<Oid>,
    },
    /// The worktree is back at a clean HEAD after this host published (or adopted) uncommitted state for that HEAD: publish a
    /// "clean marker" (a snapshot whose tree is HEAD's own tree, chained to the previous snapshot) instead of withdrawing the
    /// snapshot, so the peer learns that the uncommitted state is gone and converges to clean.
    SnapshotClean {
        branch: String,
        parents: Vec<Oid>,
        tree: Oid,
        old: Oid,
    },
    /// Withdraw a snapshot whose HEAD has moved on (a commit carries that state to the peer by itself).
    SnapshotDelete {
        branch: String,
        old: Oid,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Finding {
    Skipped(String),
    Diverged {
        branch: String,
    },
    Conflict {
        branch: String,
    },
    Blocked {
        branch: String,
        reason: String,
    },
    Waiting {
        branch: String,
        reason: String,
    },
    PeerBranchGone {
        branch: String,
    },
    /// Exists only on the peer and was not created by this fetch (deleted here, or never created): kept on the peer.
    PeerOnly {
        branch: String,
    },
    /// The two sides recorded different sync bases on forks (neither descends from the other, or the graph cannot tell) and
    /// neither side alone left its own record (both still at their own records, or both moved off them): neither is used
    /// (pre-base rules), so a deletion or reset is not followed. Records on one line resolve to the descendant instead.
    BaseDisagrees {
        branch: String,
        own: Oid,
        peer: Oid,
    },
    /// Deleted here, moved on the peer since: recreated from the peer (a move beats a delete).
    Recreated {
        branch: String,
    },
}

impl Finding {
    /// Reports something done in this pass rather than a standing state: the engine keeps it from every round, not only the last.
    pub fn is_event(&self) -> bool {
        matches!(self, Finding::Recreated { .. })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub actions: Vec<Action>,
    pub findings: Vec<Finding>,
}

impl Plan {
    fn touches_worktree_or_wip(&self) -> bool {
        self.actions.iter().any(|a| {
            matches!(
                a,
                Action::MoveCheckedOut { .. }
                    | Action::ApplyWip { .. }
                    | Action::SetApplied { .. }
                    | Action::RevertToHead { .. }
                    | Action::ClearApplied { .. }
            )
        })
    }
}

pub fn decide(o: &Observed, g: &dyn Graph) -> Plan {
    let mut p = Plan::default();
    if let Some(b) = &o.busy {
        p.findings.push(Finding::Skipped(b.clone()));
        return p;
    }
    let (cur, cur_oid): (Option<&str>, Option<&str>) = match &o.head {
        Head::Branch { name, oid: Some(h) } => (Some(name), Some(h)),
        Head::Branch { oid: None, .. } => {
            p.findings.push(Finding::Skipped("unborn branch".into()));
            return p;
        }
        Head::Detached(_) => (None, None),
    };

    // Branches (checked-out branch handled with its worktree rules). A listing without a single branch is broken or partial,
    // never "everything was deleted": the base rules need a fresh listing from a peer that has branches.
    let fresh = o.peer_fresh && !o.peer.is_empty();
    let mut names: BTreeSet<&str> = o
        .local
        .keys()
        .chain(o.peer.keys())
        .map(String::as_str)
        .collect();
    if fresh {
        names.extend(
            o.own_base
                .keys()
                .chain(o.peer_base.keys())
                .map(String::as_str),
        );
    }
    for b in names {
        branch_rules(o, g, b, fresh, &mut p);
    }

    // Worktree rules for the checked-out branch.
    if let (Some(b), Some(h)) = (cur, cur_oid) {
        // Only findings about the checked-out branch itself hold back its worktree rules; a diverged side branch must not.
        let moving = p.actions.iter().any(|a| matches!(a, Action::MoveCheckedOut { .. }))
            || p.findings.iter().any(|f| matches!(f, Finding::Blocked { branch, .. } | Finding::Diverged { branch } if branch == b));
        if !moving {
            worktree_rules(o, g, b, h, &mut p);
        }
        if !p.touches_worktree_or_wip()
            && !p
                .actions
                .iter()
                .any(|a| matches!(a, Action::MoveCheckedOut { .. }))
        {
            snapshot_rules(o, b, h, &mut p);
        }
    }
    p
}

const AHEAD: &str = "peer is ahead but the worktree has local edits";

/// One branch. With a fresh peer listing and a sync base (the tip both sides last agreed on) the base says who moved: the side
/// still at the base follows the other, a deletion or a reset included; the side that moved waits for the peer to follow;
/// both moved -> diverged. The two records can differ: one side followed the other's move and recorded the new tip, and the
/// other moved again (rewrote, deleted, reset, amended it) before it saw that record. On one line the newer record is the base,
/// read as the DESCENDANT of the two (the later agreement descends from the earlier one with forward history). On forks (an
/// amend; or a graph that cannot tell) each side is judged against its OWN record: still at ours while the peer left its own ->
/// follow the peer from our record; we left ours while the peer sits at its own -> nothing (the peer follows); both at their
/// own records, or both moved off them -> `BaseDisagrees`. Both views are mirror images: at most one side acts per round.
/// Known failures, safe (backup ref first), accepted: (1) a later agreement that is an ANCESTOR of the earlier one (a reset
/// backwards that one side followed and recorded, left again by the other side before it saw that record) is misread as the
/// earlier one: both moved -> `diverged` until resolved by hand (a deletion is recreated), and a side back at exactly the
/// earlier tip (an undo undone) reads as "the peer reset it" and is reset again. (2) An amend undone back to exactly the older
/// fork record while the other side moves or deletes the branch before it sees that: the move or deletion wins. Without a base
/// (first contact, a 0.1.1 peer) and for `BaseDisagrees` the pre-base rules apply.
fn branch_rules(o: &Observed, g: &dyn Graph, b: &str, fresh: bool, p: &mut Plan) {
    let (l, pe) = (o.local.get(b), o.peer.get(b));
    if fresh {
        if l == pe {
            return agreed(o, b, l, p);
        }
        // A side without a single base ref in this repo has no memory to judge by (a fresh clone, a wiped refs/sync, a 0.1.1
        // peer). Read through the other side's records, everything it lacks would look deleted: a re-clone would delete every
        // in-sync branch on the other side. Both fall back to the pre-base rules instead (the clone recreates, the other keeps).
        let memory = !o.own_base.is_empty() && !o.peer_base.is_empty();
        match (o.own_base.get(b), o.peer_base.get(b)) {
            _ if !memory => {}
            // Each side records only what it saw, so the records differ when one side recorded a move the other made again before
            // it saw that record. Each record is a tip the other side held at that moment.
            (Some(own), Some(peer)) if own != peer => {
                // On one line the later agreement descends from the earlier one: the descendant is the base. Both sides read the
                // same two refs and the same graph and resolve the same base, so `based` keeps its single actor.
                if g.is_ancestor(own, peer) {
                    return based(o, g, b, l, pe, peer, p);
                }
                if g.is_ancestor(peer, own) {
                    return based(o, g, b, l, pe, own, p);
                }
                // Forks (amends), or a graph that cannot tell: each side is judged against its OWN record. The two views are mirror
                // images (our tip and record are the peer's view of its peer, and the other way round), so at most one side acts
                // on the branch per round.
                match (l == Some(own), pe == Some(peer)) {
                    // Still at ours, the peer left its own: follow it from our record (a deletion or reset included).
                    (true, false) => return based(o, g, b, l, pe, own, p),
                    // We left ours, the peer is still at its own: it follows us by the arm above.
                    (false, true) => return,
                    // Both still at their own records, or both moved off them: trust neither.
                    _ => p.findings.push(Finding::BaseDisagrees {
                        branch: b.into(),
                        own: own.clone(),
                        peer: peer.clone(),
                    }),
                }
            }
            // The peer's record counts as well: a side that lost a branch's refs/sync refs must not see its deletion as "new there".
            (Some(base), _) | (None, Some(base)) => return based(o, g, b, l, pe, base, p),
            (None, None) => {}
        }
    }
    match (l, pe) {
        (Some(_), None) => gone_report(o, b, p),
        (None, Some(pe)) if !is_current(o, b) => {
            if o.peer_new.iter().any(|x| x == b) {
                p.actions.push(Action::UpdateBranch {
                    branch: b.into(),
                    old: None,
                    new: pe.clone(),
                });
            } else {
                p.findings.push(Finding::PeerOnly { branch: b.into() });
            }
        }
        (Some(l), Some(pe)) if l != pe => {
            if g.is_ancestor(l, pe) {
                follow(o, g, b, l, pe, AHEAD, p);
            } else if !g.is_ancestor(pe, l) {
                p.findings.push(Finding::Diverged { branch: b.into() });
            }
        }
        _ => {}
    }
}

/// Both tips equal: record the agreement. Both absent: the branch is gone on both sides; forget its base and this side's
/// leftover bookkeeping for it (own snapshot, with a backup ref as for any withdrawn snapshot; the applied record).
fn agreed(o: &Observed, b: &str, tip: Option<&Oid>, p: &mut Plan) {
    let own = o.own_base.get(b);
    match tip {
        Some(t) if own != Some(t) => p.actions.push(Action::SetBase {
            branch: b.into(),
            old: own.cloned(),
            new: t.clone(),
        }),
        Some(_) => {}
        None => {
            if let Some(ob) = own {
                p.actions.push(Action::DropBase {
                    branch: b.into(),
                    old: ob.clone(),
                });
            }
            if let Some(w) = o.own_wip.get(b) {
                p.actions.push(Action::SnapshotDelete {
                    branch: b.into(),
                    old: w.commit.clone(),
                });
            }
            if o.applied.contains_key(b) {
                p.actions.push(Action::ClearApplied { branch: b.into() });
            }
        }
    }
}

/// The rules with a sync base; `l` != `pe` (at most one of them absent).
fn based(
    o: &Observed,
    g: &dyn Graph,
    b: &str,
    l: Option<&Oid>,
    pe: Option<&Oid>,
    base: &str,
    p: &mut Plan,
) {
    match (l, pe) {
        // The peer deleted it and we hold exactly the agreed tip: delete it here too, never a checked-out branch.
        (Some(l), None) if l == base => {
            if is_current(o, b) {
                p.findings.push(Finding::Blocked {
                    branch: b.into(),
                    reason: "deleted on the peer; kept here because it is checked out".into(),
                });
            } else if let Some(w) = o.other_wt.get(b) {
                p.findings.push(Finding::Blocked {
                    branch: b.into(),
                    reason: format!(
                        "deleted on the peer; kept here because it is checked out in worktree {w}"
                    ),
                });
            } else {
                p.actions.push(Action::DeleteBranch {
                    branch: b.into(),
                    old: l.clone(),
                });
            }
        }
        // The peer moved from the agreed tip: follow it, a fast-forward and a reset alike.
        (Some(l), Some(pe)) if l == base => {
            let why = if g.is_ancestor(l, pe) {
                AHEAD
            } else {
                "peer reset the branch but the worktree has local edits"
            };
            follow(o, g, b, l, pe, why, p);
        }
        // We moved or deleted it, the peer still holds the agreed tip: nothing here, the peer follows us.
        (_, Some(pe)) if pe == base => {}
        // We moved it, the peer deleted it: ours stays and the peer recreates it (a move beats a delete).
        (Some(_), None) => gone_report(o, b, p),
        // We deleted it, the peer moved it since: the move wins, the branch comes back.
        (None, Some(pe)) => {
            p.actions.push(Action::UpdateBranch {
                branch: b.into(),
                old: None,
                new: pe.clone(),
            });
            p.findings.push(Finding::Recreated { branch: b.into() });
        }
        // Both moved: only one forward line is safe to follow; a reset or a fork on either side is a divergence.
        (Some(l), Some(pe)) => {
            if g.is_ancestor(base, l) && g.is_ancestor(l, pe) {
                follow(o, g, b, l, pe, AHEAD, p);
            } else if !(g.is_ancestor(base, pe) && g.is_ancestor(pe, l)) {
                p.findings.push(Finding::Diverged { branch: b.into() });
            }
        }
        (None, None) => {}
    }
}

/// Move a branch to the peer's tip (a fast-forward, or a reset the peer made from the agreed tip). The checked-out branch moves
/// only when its worktree holds no local edits: clean, already at the target tree, or exactly the peer state applied here.
fn follow(o: &Observed, g: &dyn Graph, b: &str, l: &Oid, pe: &Oid, why: &str, p: &mut Plan) {
    if let Some(w) = o.other_wt.get(b) {
        p.findings.push(Finding::Blocked {
            branch: b.into(),
            reason: format!("checked out in worktree {w}"),
        });
    } else if is_current(o, b) {
        let tp = g.tree(pe);
        let ap = valid_applied(o, b, Some(l));
        let from = if o.wt_tree == o.head_tree {
            Some(Some(o.head_tree.clone()))
        } else if o.wt_tree == tp {
            Some(None)
        } else {
            ap.filter(|a| a.tree == o.wt_tree)
                .map(|a| Some(a.tree.clone()))
        };
        match from {
            Some(f) => p.actions.push(Action::MoveCheckedOut {
                branch: b.into(),
                old: l.clone(),
                new: pe.clone(),
                from_tree: f,
            }),
            None => p.findings.push(Finding::Blocked {
                branch: b.into(),
                reason: why.into(),
            }),
        }
    } else {
        p.actions.push(Action::UpdateBranch {
            branch: b.into(),
            old: Some(l.clone()),
            new: pe.clone(),
        });
    }
}

fn is_current(o: &Observed, b: &str) -> bool {
    matches!(&o.head, Head::Branch { name, .. } if name == b)
}

fn gone_report(o: &Observed, b: &str, p: &mut Plan) {
    if o.peer_gone.iter().any(|x| x == b) {
        p.findings
            .push(Finding::PeerBranchGone { branch: b.into() });
    }
}

fn valid_applied<'a>(o: &'a Observed, b: &str, head: Option<&str>) -> Option<&'a Wip> {
    o.applied.get(b).filter(|a| a.parent.as_deref() == head)
}

fn worktree_rules(o: &Observed, g: &dyn Graph, b: &str, h: &str, p: &mut Plan) {
    let ap = valid_applied(o, b, Some(h));
    let x = ap
        .map(|a| a.tree.clone())
        .unwrap_or_else(|| o.head_tree.clone());
    let own = o.own_wip.get(b);
    match o.peer_wip.get(b) {
        Some(w) => {
            if w.parent.as_deref() != Some(h) {
                p.findings.push(Finding::Waiting {
                    branch: b.into(),
                    reason: "peer snapshot is based on a different commit".into(),
                });
            } else if own.is_some_and(|ow| g.is_ancestor(&w.commit, &ow.commit))
                || o.own_past
                    .get(b)
                    .is_some_and(|v| v.iter().any(|c| g.is_ancestor(&w.commit, c)))
            {
                // echo of a state we already hold or superseded: nothing to do
            } else if w.tree == o.wt_tree {
                // Both sides hold the same state, possibly under different commits (two identical edits, two clean markers made
                // at the same moment). Adopt the peer's commit only when it sorts lower: both sides settle on the lowest id
                // instead of adopting each other's commit in turn for ever.
                let held = own.is_some_and(|ow| ow.tree == w.tree && ow.parent == w.parent);
                let adopt = !held || own.is_some_and(|ow| w.commit < ow.commit);
                if adopt && ap.map(|a| &a.commit) != Some(&w.commit) {
                    p.actions.push(Action::SetApplied {
                        branch: b.into(),
                        wip: w.clone(),
                    });
                }
            } else if ap.is_some_and(|a| a.commit == w.commit) {
                // already applied; the worktree moved on locally since
            } else if o.wt_tree == x {
                p.actions.push(Action::ApplyWip {
                    branch: b.into(),
                    from_tree: x,
                    wip: w.clone(),
                });
            } else if own
                .is_some_and(|ow| ow.tree == o.wt_tree && g.is_ancestor(&ow.commit, &w.commit))
            {
                p.actions.push(Action::ApplyWip {
                    branch: b.into(),
                    from_tree: o.wt_tree.clone(),
                    wip: w.clone(),
                });
            } else if ap.is_none() && w.tree == o.head_tree {
                // The peer is clean at our HEAD and we never took uncommitted state from it: our edits are ours alone, the marker
                // has nothing to revert and nothing to conflict with (the peer will apply our snapshot).
            } else {
                p.findings.push(Finding::Conflict { branch: b.into() });
            }
        }
        None => {
            if let Some(a) = ap
                && o.peer.get(b).map(String::as_str) == Some(h)
            {
                if o.wt_tree == a.tree && o.wt_tree != o.head_tree {
                    p.actions.push(Action::RevertToHead {
                        branch: b.into(),
                        from_tree: a.tree.clone(),
                        to_tree: o.head_tree.clone(),
                    });
                } else {
                    p.actions.push(Action::ClearApplied { branch: b.into() });
                }
            }
        }
    }
}

fn snapshot_rules(o: &Observed, b: &str, h: &str, p: &mut Plan) {
    let own = o.own_wip.get(b);
    if o.wt_tree == o.head_tree {
        match own {
            None => {}
            // Uncommitted state was published (or adopted from the peer) for exactly this HEAD and the worktree is clean again:
            // say so explicitly, or the peer keeps its copy and both sides report in_sync. Already a marker -> nothing to do.
            Some(ow) if ow.parent.as_deref() == Some(h) => {
                if ow.tree != o.head_tree {
                    p.actions.push(Action::SnapshotClean {
                        branch: b.into(),
                        parents: vec![h.to_string(), ow.commit.clone()],
                        tree: o.head_tree.clone(),
                        old: ow.commit.clone(),
                    });
                }
            }
            // The snapshot belongs to an older HEAD: the commit that moved HEAD carries its content to the peer.
            Some(ow) => p.actions.push(Action::SnapshotDelete {
                branch: b.into(),
                old: ow.commit.clone(),
            }),
        }
        return;
    }
    let stale = own.is_none_or(|ow| ow.tree != o.wt_tree || ow.parent.as_deref() != Some(h));
    if stale {
        let mut parents = vec![h.to_string()];
        if let Some(ow) = own
            && ow.parent.as_deref() == Some(h)
        {
            parents.push(ow.commit.clone());
        } // keeps echoes recognisable
        p.actions.push(Action::SnapshotSet {
            branch: b.into(),
            parents,
            tree: o.wt_tree.clone(),
            old: own.map(|w| w.commit.clone()),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    /// Fake history: edges child -> parents, tree name = "t_<commit>" unless overridden.
    #[derive(Default)]
    struct G {
        parents: BTreeMap<String, Vec<String>>,
        trees: BTreeMap<String, String>,
    }
    impl G {
        fn c(mut self, c: &str, ps: &[&str]) -> G {
            self.parents
                .insert(c.into(), ps.iter().map(|s| s.to_string()).collect());
            self
        }
        fn t(mut self, c: &str, t: &str) -> G {
            self.trees.insert(c.into(), t.into());
            self
        }
    }
    impl Graph for G {
        fn is_ancestor(&self, a: &str, b: &str) -> bool {
            let mut seen = BTreeSet::new();
            let mut st = vec![b.to_string()];
            while let Some(x) = st.pop() {
                if x == a {
                    return true;
                }
                if seen.insert(x.clone())
                    && let Some(ps) = self.parents.get(&x)
                {
                    st.extend(ps.clone());
                }
            }
            false
        }
        fn tree(&self, c: &str) -> Oid {
            self.trees
                .get(c)
                .cloned()
                .unwrap_or_else(|| format!("t_{c}"))
        }
    }
    fn wip(c: &str, t: &str, p: &str) -> Wip {
        Wip {
            commit: c.into(),
            tree: t.into(),
            parent: Some(p.into()),
        }
    }
    fn base() -> Observed {
        Observed {
            busy: None,
            head: Head::Branch {
                name: "main".into(),
                oid: Some("h1".into()),
            },
            head_tree: "t_h1".into(),
            wt_tree: "t_h1".into(),
            local: [("main".to_string(), "h1".to_string())].into(),
            peer: [("main".to_string(), "h1".to_string())].into(),
            peer_wip: BTreeMap::new(),
            own_wip: BTreeMap::new(),
            applied: BTreeMap::new(),
            own_past: BTreeMap::new(),
            peer_new: vec!["new".into()],
            other_wt: BTreeMap::new(),
            peer_gone: vec![],
            own_base: BTreeMap::new(),
            peer_base: BTreeMap::new(),
            peer_fresh: false,
        }
    }
    fn g() -> G {
        G::default()
            .c("h1", &[])
            .c("h2", &["h1"])
            .c("h3", &["h1"])
            .c("w1", &["h1"])
            .c("w2", &["h1", "w1"])
    }

    #[test]
    fn idle_clean_is_empty() {
        assert_eq!(decide(&base(), &g()), Plan::default());
    }
    #[test]
    fn busy_skips_everything() {
        let mut o = base();
        o.busy = Some("rebase".into());
        o.wt_tree = "dirty".into();
        let p = decide(&o, &g());
        assert!(p.actions.is_empty());
        assert_eq!(p.findings, vec![Finding::Skipped("rebase".into())]);
    }
    #[test]
    fn dirty_worktree_snapshots_once() {
        let mut o = base();
        o.wt_tree = "tw".into();
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::SnapshotSet {
                branch: "main".into(),
                parents: vec!["h1".into()],
                tree: "tw".into(),
                old: None
            }]
        );
        o.own_wip.insert("main".into(), wip("w1", "tw", "h1"));
        assert!(decide(&o, &g()).actions.is_empty());
        o.wt_tree = "tw2".into();
        let p = decide(&o, &g());
        assert!(
            matches!(&p.actions[0], Action::SnapshotSet { parents, old: Some(_), .. } if parents == &vec!["h1".to_string(), "w1".to_string()])
        );
    }
    #[test]
    fn clean_again_publishes_a_clean_marker_chained_to_the_snapshot() {
        let mut o = base();
        o.own_wip.insert("main".into(), wip("w1", "tw", "h1"));
        assert_eq!(
            decide(&o, &g()).actions,
            vec![Action::SnapshotClean {
                branch: "main".into(),
                parents: vec!["h1".into(), "w1".into()],
                tree: "t_h1".into(),
                old: "w1".into()
            }]
        );
        // once published, nothing more happens (the marker is a snapshot whose tree is HEAD's tree)
        o.own_wip.insert("main".into(), wip("m1", "t_h1", "h1"));
        assert!(decide(&o, &g()).actions.is_empty());
    }
    #[test]
    fn clean_again_after_head_moved_withdraws_the_stale_snapshot() {
        // the snapshot belongs to h0; HEAD is h1 now (a commit carried the state), so there is nothing left to say
        let mut o = base();
        o.own_wip.insert("main".into(), wip("w0", "tw", "h0"));
        assert_eq!(
            decide(&o, &g()).actions,
            vec![Action::SnapshotDelete {
                branch: "main".into(),
                old: "w0".into()
            }]
        );
        o.own_wip.insert("main".into(), wip("m0", "t_h0", "h0")); // a stale marker goes the same way
        assert_eq!(
            decide(&o, &g()).actions,
            vec![Action::SnapshotDelete {
                branch: "main".into(),
                old: "m0".into()
            }]
        );
    }
    #[test]
    fn never_dirty_clean_publishes_nothing() {
        assert!(decide(&base(), &g()).actions.is_empty());
    }
    #[test]
    fn peer_ahead_clean_fast_forwards_checked_out() {
        let mut o = base();
        o.peer.insert("main".into(), "h2".into());
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::MoveCheckedOut {
                branch: "main".into(),
                old: "h1".into(),
                new: "h2".into(),
                from_tree: Some("t_h1".into())
            }]
        );
    }
    #[test]
    fn peer_ahead_with_local_edits_is_blocked_not_overwritten() {
        let mut o = base();
        o.peer.insert("main".into(), "h2".into());
        o.wt_tree = "mine".into();
        let p = decide(&o, &g());
        assert!(
            p.findings
                .iter()
                .any(|f| matches!(f, Finding::Blocked { .. }))
        );
        assert!(
            !p.actions
                .iter()
                .any(|a| matches!(a, Action::MoveCheckedOut { .. }))
        );
    }
    #[test]
    fn deadlock_commit_of_applied_state_adopts_without_touching_worktree() {
        // B holds applied snapshot (tree tS), A committed exactly that tree as h2.
        let gr = g().t("h2", "tS");
        let mut o = base();
        o.peer.insert("main".into(), "h2".into());
        o.wt_tree = "tS".into();
        o.applied.insert("main".into(), wip("w1", "tS", "h1"));
        let p = decide(&o, &gr);
        assert_eq!(
            p.actions,
            vec![Action::MoveCheckedOut {
                branch: "main".into(),
                old: "h1".into(),
                new: "h2".into(),
                from_tree: None
            }]
        );
    }
    #[test]
    fn peer_commit_differs_from_applied_but_no_local_edits_moves_from_applied() {
        let mut o = base();
        o.peer.insert("main".into(), "h2".into());
        o.wt_tree = "tS".into();
        o.applied.insert("main".into(), wip("w1", "tS", "h1"));
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::MoveCheckedOut {
                branch: "main".into(),
                old: "h1".into(),
                new: "h2".into(),
                from_tree: Some("tS".into())
            }]
        );
    }
    #[test]
    fn non_checked_out_branch_ff_create_diverge_and_behind() {
        let mut o = base();
        o.local.insert("f".into(), "h1".into());
        o.peer.insert("f".into(), "h2".into());
        o.peer.insert("new".into(), "h2".into());
        o.local.insert("d".into(), "h2".into());
        o.peer.insert("d".into(), "h3".into());
        o.local.insert("b".into(), "h2".into());
        o.peer.insert("b".into(), "h1".into());
        let p = decide(&o, &g());
        assert!(p.actions.contains(&Action::UpdateBranch {
            branch: "f".into(),
            old: Some("h1".into()),
            new: "h2".into()
        }));
        assert!(p.actions.contains(&Action::UpdateBranch {
            branch: "new".into(),
            old: None,
            new: "h2".into()
        }));
        assert!(
            p.findings
                .contains(&Finding::Diverged { branch: "d".into() })
        );
        assert_eq!(p.actions.len(), 2); // "b" (peer behind) does nothing
    }
    #[test]
    fn diverged_checked_out_branch_never_merges() {
        let mut o = base();
        o.local.insert("main".into(), "h2".into());
        o.head = Head::Branch {
            name: "main".into(),
            oid: Some("h2".into()),
        };
        o.head_tree = "t_h2".into();
        o.wt_tree = "t_h2".into();
        o.peer.insert("main".into(), "h3".into());
        let p = decide(&o, &g());
        assert!(p.findings.contains(&Finding::Diverged {
            branch: "main".into()
        }));
        assert!(p.actions.is_empty());
    }
    #[test]
    fn branch_gone_on_peer_is_kept_and_reported() {
        let mut o = base();
        o.local.insert("old".into(), "h1".into());
        o.peer_gone = vec!["old".into()];
        let p = decide(&o, &g());
        assert_eq!(
            p.findings,
            vec![Finding::PeerBranchGone {
                branch: "old".into()
            }]
        );
        assert!(p.actions.is_empty());
    }
    #[test]
    fn peer_snapshot_applies_when_unchanged_since_head() {
        let mut o = base();
        o.peer_wip.insert("main".into(), wip("w1", "tS", "h1"));
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::ApplyWip {
                branch: "main".into(),
                from_tree: "t_h1".into(),
                wip: wip("w1", "tS", "h1")
            }]
        );
    }
    #[test]
    fn peer_snapshot_applies_from_applied_base() {
        let mut o = base();
        o.wt_tree = "tS".into();
        o.applied.insert("main".into(), wip("w1", "tS", "h1"));
        o.peer_wip.insert("main".into(), wip("w3", "tS2", "h1"));
        let gr = g().c("w3", &["h1"]);
        assert_eq!(
            decide(&o, &gr).actions,
            vec![Action::ApplyWip {
                branch: "main".into(),
                from_tree: "tS".into(),
                wip: wip("w3", "tS2", "h1")
            }]
        );
    }
    #[test]
    fn both_edited_is_conflict_nothing_applied() {
        let mut o = base();
        o.wt_tree = "mine".into();
        o.peer_wip.insert("main".into(), wip("w1", "tS", "h1"));
        let p = decide(&o, &g());
        assert_eq!(
            p.findings,
            vec![Finding::Conflict {
                branch: "main".into()
            }]
        );
        // our own state is still published, theirs is kept in refs
        assert!(matches!(p.actions[0], Action::SnapshotSet { .. }) && p.actions.len() == 1);
    }
    #[test]
    fn equal_trees_are_a_noop_no_ping_pong() {
        let mut o = base();
        o.wt_tree = "tS".into();
        o.peer_wip.insert("main".into(), wip("w1", "tS", "h1"));
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::SetApplied {
                branch: "main".into(),
                wip: wip("w1", "tS", "h1")
            }]
        );
        // after recording, nothing more (own wip adopted = same commit, so no new snapshot either)
        o.applied.insert("main".into(), wip("w1", "tS", "h1"));
        o.own_wip.insert("main".into(), wip("w1", "tS", "h1"));
        assert!(decide(&o, &g()).actions.is_empty());
    }
    #[test]
    fn echo_of_our_own_older_snapshot_is_ignored() {
        // peer returns w1 (which we applied and superseded by w2 built on top of it)
        let mut o = base();
        o.wt_tree = "t2".into();
        o.own_wip.insert("main".into(), wip("w2", "t2", "h1"));
        o.peer_wip.insert("main".into(), wip("w1", "t1", "h1"));
        let p = decide(&o, &g());
        assert!(p.findings.is_empty() && p.actions.is_empty());
    }
    #[test]
    fn descendant_of_our_snapshot_fast_forwards_wip_chain() {
        let mut o = base();
        o.wt_tree = "t1".into();
        o.own_wip.insert("main".into(), wip("w1", "t1", "h1"));
        o.peer_wip.insert("main".into(), wip("w2", "t2", "h1"));
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::ApplyWip {
                branch: "main".into(),
                from_tree: "t1".into(),
                wip: wip("w2", "t2", "h1")
            }]
        );
    }
    #[test]
    fn peer_copy_of_our_deleted_snapshot_is_not_reapplied() {
        // we published w1, the worktree went clean (w1 is now only in our backups); the peer still holds its adopted copy of w1
        let mut o = base();
        o.peer_wip.insert("main".into(), wip("w1", "tS", "h1"));
        o.own_past.insert("main".into(), vec!["w1".into()]);
        let p = decide(&o, &g());
        assert!(p.actions.is_empty() && p.findings.is_empty());
    }
    #[test]
    fn diverged_side_branch_does_not_stop_uncommitted_sync() {
        let mut o = base();
        o.local.insert("d".into(), "h2".into());
        o.peer.insert("d".into(), "h3".into());
        o.wt_tree = "tw".into();
        o.peer_wip.insert("main".into(), wip("w1", "tw2", "h1"));
        o.wt_tree = "t_h1".into(); // clean here, peer has uncommitted work on main
        let p = decide(&o, &g());
        assert!(
            p.findings
                .contains(&Finding::Diverged { branch: "d".into() })
        );
        assert!(matches!(p.actions[0], Action::ApplyWip { .. }));
        // and our own edits are still published
        let mut o = base();
        o.local.insert("d".into(), "h2".into());
        o.peer.insert("d".into(), "h3".into());
        o.wt_tree = "tw".into();
        assert!(
            decide(&o, &g())
                .actions
                .iter()
                .any(|a| matches!(a, Action::SnapshotSet { .. }))
        );
    }
    #[test]
    fn locally_missing_branch_is_recreated_only_when_new_on_the_peer() {
        let mut o = base();
        o.peer.insert("gone".into(), "h2".into());
        let p = decide(&o, &g());
        assert!(p.actions.is_empty());
        assert_eq!(
            p.findings,
            vec![Finding::PeerOnly {
                branch: "gone".into()
            }]
        );
        o.peer_new.push("gone".into());
        assert_eq!(
            decide(&o, &g()).actions,
            vec![Action::UpdateBranch {
                branch: "gone".into(),
                old: None,
                new: "h2".into()
            }]
        );
    }
    #[test]
    fn branch_checked_out_in_another_worktree_is_never_moved() {
        let mut o = base();
        o.local.insert("lane".into(), "h1".into());
        o.peer.insert("lane".into(), "h2".into());
        o.other_wt.insert("lane".into(), "/r/org/lane-wt".into());
        let p = decide(&o, &g());
        assert!(p.actions.is_empty());
        assert!(
            matches!(&p.findings[0], Finding::Blocked { reason, .. } if reason.contains("/r/org/lane-wt"))
        );
    }
    #[test]
    fn peer_snapshot_for_other_commit_waits() {
        let mut o = base();
        o.peer_wip.insert("main".into(), wip("w1", "tS", "h2"));
        let p = decide(&o, &g());
        assert!(matches!(p.findings[0], Finding::Waiting { .. }));
        assert!(p.actions.is_empty());
    }
    #[test]
    fn peer_reverted_to_clean_head_reverts_applied_state() {
        let mut o = base();
        o.wt_tree = "tS".into();
        o.applied.insert("main".into(), wip("w1", "tS", "h1"));
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::RevertToHead {
                branch: "main".into(),
                from_tree: "tS".into(),
                to_tree: "t_h1".into()
            }]
        );
    }
    #[test]
    fn peer_reverted_but_local_edits_kept() {
        let mut o = base();
        o.wt_tree = "mine".into();
        o.applied.insert("main".into(), wip("w1", "tS", "h1"));
        let p = decide(&o, &g());
        assert!(p.actions.contains(&Action::ClearApplied {
            branch: "main".into()
        }));
        assert!(
            !p.actions
                .iter()
                .any(|a| matches!(a, Action::RevertToHead { .. }))
        );
    }
    #[test]
    fn detached_head_snapshots_nothing_but_syncs_other_branches() {
        let mut o = base();
        o.head = Head::Detached("h1".into());
        o.wt_tree = "dirty".into();
        o.peer.insert("main".into(), "h2".into());
        let p = decide(&o, &g());
        assert_eq!(
            p.actions,
            vec![Action::UpdateBranch {
                branch: "main".into(),
                old: Some("h1".into()),
                new: "h2".into()
            }]
        );
    }
    #[test]
    fn unborn_is_skipped() {
        let mut o = base();
        o.head = Head::Branch {
            name: "main".into(),
            oid: None,
        };
        assert!(matches!(decide(&o, &g()).findings[0], Finding::Skipped(_)));
    }

    // ---- clean markers: laptop creates F -> server edits F -> laptop deletes F (and everything around it) ----
    // Naming: this host is "server". It applied the laptop's w1 (tree T1: HEAD + F), edited F (tree T2, snapshot w2 = [h1, w1]).
    // The laptop saw w2, applied it (own = w2) and deleted F: marker m (tree t_h1, parents [h1, w2]).
    fn gm() -> G {
        g().c("w2", &["h1", "w1"])
            .c("w3", &["h1", "w2"])
            .c("m", &["h1", "w2"])
            .c("m2", &["h1", "w3"])
            .t("w1", "T1")
            .t("w2", "T2")
            .t("w3", "T3")
            .t("m", "t_h1")
            .t("m2", "t_h1")
    }
    fn server_edited_after_apply() -> Observed {
        let mut o = base();
        o.wt_tree = "T2".into();
        o.applied.insert("main".into(), wip("w1", "T1", "h1"));
        o.own_wip.insert("main".into(), wip("w2", "T2", "h1"));
        o
    }
    #[test]
    fn peer_clean_marker_reverts_state_that_was_edited_since_applying_when_it_descends_from_our_snapshot()
     {
        let mut o = server_edited_after_apply();
        o.peer_wip.insert("main".into(), wip("m", "t_h1", "h1"));
        let p = decide(&o, &gm());
        assert_eq!(
            p.actions,
            vec![Action::ApplyWip {
                branch: "main".into(),
                from_tree: "T2".into(),
                wip: wip("m", "t_h1", "h1")
            }]
        );
        assert!(p.findings.is_empty());
    }
    #[test]
    fn peer_clean_marker_against_edits_it_never_saw_is_a_conflict_and_both_are_kept() {
        let mut o = server_edited_after_apply();
        o.wt_tree = "T3".into();
        o.own_wip.insert("main".into(), wip("w3", "T3", "h1"));
        o.peer_wip.insert("main".into(), wip("m", "t_h1", "h1")); // m descends from w2, not from w3
        let p = decide(&o, &gm());
        assert_eq!(
            p.findings,
            vec![Finding::Conflict {
                branch: "main".into()
            }]
        );
        assert!(
            p.actions
                .iter()
                .all(|a| matches!(a, Action::SnapshotSet { .. }))
        ); // nothing applied, no worktree change
    }
    #[test]
    fn peer_clean_marker_from_a_peer_we_never_took_anything_from_is_not_a_conflict() {
        let mut o = base();
        o.wt_tree = "T3".into(); // our own offline edit on top of HEAD
        o.peer_wip.insert("main".into(), wip("m", "t_h1", "h1"));
        let p = decide(&o, &gm());
        assert!(p.findings.is_empty(), "{:?}", p.findings);
        assert_eq!(
            p.actions,
            vec![Action::SnapshotSet {
                branch: "main".into(),
                parents: vec!["h1".into()],
                tree: "T3".into(),
                old: None
            }]
        );
    }
    #[test]
    fn peer_clean_marker_on_a_clean_worktree_is_only_recorded() {
        let mut o = base();
        o.peer_wip.insert("main".into(), wip("m", "t_h1", "h1"));
        assert_eq!(
            decide(&o, &gm()).actions,
            vec![Action::SetApplied {
                branch: "main".into(),
                wip: wip("m", "t_h1", "h1")
            }]
        );
    }
    #[test]
    fn peer_clean_marker_reverts_an_untouched_applied_state() {
        // server applied w1 and did not touch it; the laptop went clean: back to HEAD, backup first (ApplyWip does it)
        let mut o = base();
        o.wt_tree = "T1".into();
        o.applied.insert("main".into(), wip("w1", "T1", "h1"));
        o.own_wip.insert("main".into(), wip("w1", "T1", "h1"));
        o.peer_wip.insert("main".into(), wip("m", "t_h1", "h1"));
        let gr = g().c("m", &["h1", "w1"]).t("w1", "T1").t("m", "t_h1");
        assert_eq!(
            decide(&o, &gr).actions,
            vec![Action::ApplyWip {
                branch: "main".into(),
                from_tree: "T1".into(),
                wip: wip("m", "t_h1", "h1")
            }]
        );
    }
    #[test]
    fn marker_applied_everything_is_quiet_and_the_next_edit_chains_on_it() {
        // both sides hold the marker (applied = own = peer's wip = m): a fixed point
        let mut o = base();
        o.applied.insert("main".into(), wip("m", "t_h1", "h1"));
        o.own_wip.insert("main".into(), wip("m", "t_h1", "h1"));
        o.peer_wip.insert("main".into(), wip("m", "t_h1", "h1"));
        let p = decide(&o, &gm());
        assert!(p.actions.is_empty() && p.findings.is_empty(), "{p:?}");
        // the next local edit chains on the marker and does not conflict with it
        o.wt_tree = "T4".into();
        assert_eq!(
            decide(&o, &gm()).actions,
            vec![Action::SnapshotSet {
                branch: "main".into(),
                parents: vec!["h1".into(), "m".into()],
                tree: "T4".into(),
                old: Some("m".into())
            }]
        );
    }
    #[test]
    fn marker_after_our_own_snapshot_was_adopted_by_the_peer_and_we_went_clean() {
        // mirror image: we hold w1 as our own (adopted from the peer) and delete F ourselves -> we publish the marker
        let mut o = base();
        o.applied.insert("main".into(), wip("w1", "T1", "h1"));
        o.own_wip.insert("main".into(), wip("w1", "T1", "h1"));
        o.peer_wip.insert("main".into(), wip("w1", "T1", "h1"));
        assert_eq!(
            decide(&o, &gm()).actions,
            vec![Action::SnapshotClean {
                branch: "main".into(),
                parents: vec!["h1".into(), "w1".into()],
                tree: "t_h1".into(),
                old: "w1".into()
            }]
        );
    }
    #[test]
    fn peer_edit_after_our_marker_applies_on_top_of_it() {
        let mut o = base();
        o.own_wip.insert("main".into(), wip("m", "t_h1", "h1"));
        o.peer_wip.insert("main".into(), wip("w3", "T3", "h1"));
        let gr = g()
            .c("w3", &["h1", "m"])
            .c("m", &["h1", "w1"])
            .t("m", "t_h1");
        assert_eq!(
            decide(&o, &gr).actions,
            vec![Action::ApplyWip {
                branch: "main".into(),
                from_tree: "t_h1".into(),
                wip: wip("w3", "T3", "h1")
            }]
        );
    }
    #[test]
    fn two_equal_states_under_different_commits_settle_on_the_lowest_commit() {
        // both sides went clean at the same moment: markers "ma" (ours) and "mb" (theirs), same tree, same parent
        let gr = g()
            .c("ma", &["h1", "w1"])
            .c("mb", &["h1", "w1"])
            .t("ma", "t_h1")
            .t("mb", "t_h1");
        let mut o = base();
        o.own_wip.insert("main".into(), wip("mb", "t_h1", "h1"));
        o.peer_wip.insert("main".into(), wip("ma", "t_h1", "h1"));
        assert_eq!(
            decide(&o, &gr).actions,
            vec![Action::SetApplied {
                branch: "main".into(),
                wip: wip("ma", "t_h1", "h1")
            }]
        ); // theirs is lower: adopt
        o.own_wip.insert("main".into(), wip("ma", "t_h1", "h1"));
        o.peer_wip.insert("main".into(), wip("mb", "t_h1", "h1"));
        let p = decide(&o, &gr);
        assert!(p.actions.is_empty() && p.findings.is_empty(), "{p:?}"); // theirs is higher: keep ours, no swap
    }

    // ---- sync base: who moved since both sides last agreed on a branch (refs/sync/<self>/base/<branch>) ----
    /// A fresh listing from the reachable peer; main in sync, its base recorded on both sides (quiet on its own).
    fn agreed_main() -> Observed {
        let mut o = base();
        o.peer_fresh = true;
        for m in [&mut o.own_base, &mut o.peer_base] {
            m.insert("main".into(), "h1".into());
        }
        o
    }
    /// `agreed_main()` plus side branch "f": local tip, peer tip, own base (None = absent).
    fn side(l: Option<&str>, pe: Option<&str>, b: Option<&str>) -> Observed {
        let mut o = agreed_main();
        if let Some(x) = l {
            o.local.insert("f".into(), x.into());
        }
        if let Some(x) = pe {
            o.peer.insert("f".into(), x.into());
        }
        if let Some(x) = b {
            o.own_base.insert("f".into(), x.into());
        }
        o
    }
    /// h1 <- h2 <- h4, and h1 <- h3 <- h6 (a fork, e.g. origin/main), h1 <- h5 (h2, h3, h5: one commit amended twice)
    fn gb() -> G {
        g().c("h4", &["h2"]).c("h5", &["h1"]).c("h6", &["h3"])
    }
    fn ff(b: &str, old: Option<&str>, new: &str) -> Action {
        Action::UpdateBranch {
            branch: b.into(),
            old: old.map(String::from),
            new: new.into(),
        }
    }

    #[test]
    fn in_sync_branch_records_its_base_once() {
        assert_eq!(
            decide(&side(Some("h2"), Some("h2"), None), &gb()).actions,
            vec![Action::SetBase {
                branch: "f".into(),
                old: None,
                new: "h2".into()
            }]
        );
        assert_eq!(
            decide(&side(Some("h2"), Some("h2"), Some("h1")), &gb()).actions,
            vec![Action::SetBase {
                branch: "f".into(),
                old: Some("h1".into()),
                new: "h2".into()
            }]
        );
        let p = decide(&side(Some("h2"), Some("h2"), Some("h2")), &gb());
        assert!(p.actions.is_empty() && p.findings.is_empty(), "{p:?}");
        // equal tips settle a disagreement too, silently
        let mut o = side(Some("h2"), Some("h2"), Some("h1"));
        o.peer_base.insert("f".into(), "h3".into());
        let p = decide(&o, &gb());
        assert_eq!(p.actions.len(), 1);
        assert!(p.findings.is_empty());
        // nothing is recorded from a stale mirror
        let mut o = side(Some("h2"), Some("h2"), None);
        o.peer_fresh = false;
        assert!(decide(&o, &gb()).actions.is_empty());
    }
    #[test]
    fn branch_gone_on_both_sides_drops_its_base_and_leftover_bookkeeping() {
        let mut o = side(None, None, Some("h2"));
        o.own_wip.insert("f".into(), wip("w1", "tw", "h2"));
        o.applied.insert("f".into(), wip("x1", "tx", "h2"));
        assert_eq!(
            decide(&o, &gb()).actions,
            vec![
                Action::DropBase {
                    branch: "f".into(),
                    old: "h2".into()
                },
                Action::SnapshotDelete {
                    branch: "f".into(),
                    old: "w1".into()
                },
                Action::ClearApplied { branch: "f".into() }
            ]
        );
        // only the peer's record is left: that one is the peer's to drop
        let mut o = side(None, None, None);
        o.peer_base.insert("f".into(), "h2".into());
        assert_eq!(decide(&o, &gb()), Plan::default());
    }
    #[test]
    fn without_a_base_the_pre_base_rules_apply() {
        // fresh listing, no record on either side (first contact, a 0.1.1 peer): exactly the old table
        let mut o = side(Some("h2"), None, None);
        o.peer_gone = vec!["f".into()];
        let p = decide(&o, &gb());
        assert!(p.actions.is_empty());
        assert_eq!(
            p.findings,
            vec![Finding::PeerBranchGone { branch: "f".into() }]
        );
        let p = decide(&side(None, Some("h2"), None), &gb());
        assert!(p.actions.is_empty());
        assert_eq!(p.findings, vec![Finding::PeerOnly { branch: "f".into() }]);
        let mut o = side(None, Some("h2"), None);
        o.peer_new = vec!["f".into()];
        assert_eq!(decide(&o, &gb()).actions, vec![ff("f", None, "h2")]);
        assert_eq!(
            decide(&side(Some("h1"), Some("h2"), None), &gb()).actions,
            vec![ff("f", Some("h1"), "h2")]
        );
        assert_eq!(
            decide(&side(Some("h2"), Some("h1"), None), &gb()),
            Plan::default()
        ); // a reset looks like "peer behind"
        assert_eq!(
            decide(&side(Some("h2"), Some("h3"), None), &gb()).findings,
            vec![Finding::Diverged { branch: "f".into() }]
        );
    }
    #[test]
    fn peer_deleted_branch_at_the_base_is_deleted_here() {
        let mut o = side(Some("h2"), None, Some("h2"));
        o.peer_gone = vec!["f".into()];
        let p = decide(&o, &gb());
        assert_eq!(
            p.actions,
            vec![Action::DeleteBranch {
                branch: "f".into(),
                old: "h2".into()
            }]
        );
        assert!(p.findings.is_empty(), "{p:?}"); // not "kept locally"
    }
    #[test]
    fn peer_base_counts_when_own_base_refs_were_deleted() {
        // the follower lost its own record: the peer's decides
        let mut o = side(Some("h2"), None, None);
        o.peer_base.insert("f".into(), "h2".into());
        assert_eq!(
            decide(&o, &gb()).actions,
            vec![Action::DeleteBranch {
                branch: "f".into(),
                old: "h2".into()
            }]
        );
        // the deleter lost its refs/sync refs as well, so the mirror came back as new: its deletion is not undone
        let mut o = side(None, Some("h2"), None);
        o.peer_base.insert("f".into(), "h2".into());
        o.peer_new = vec!["f".into()];
        let p = decide(&o, &gb());
        assert!(p.actions.is_empty() && p.findings.is_empty(), "{p:?}");
    }
    // ---- two sync bases that differ: the descendant of the two records is the last agreement ----
    // The race: both record h1; server commits h2 on h1; the laptop fast-forwards to h2 and records h2; server rewrites, deletes or
    // resets the branch before its own pass sees the laptop at h2, so server's record stays h1. (h1 <- h2 <- h4, h3 a fork of h1)
    /// Both sides' views of branch "f" in the same round, each as (tip, own base); main agreed. Returns (server view, laptop view).
    fn race(server: (Option<&str>, &str), lap: (Option<&str>, &str)) -> (Observed, Observed) {
        let view = |me: (Option<&str>, &str), them: (Option<&str>, &str)| {
            let mut o = side(me.0, them.0, Some(me.1));
            o.peer_base.insert("f".into(), them.1.into());
            o
        };
        (view(server, lap), view(lap, server))
    }
    /// The plans of both sides for the same round: (server, laptop).
    fn plans(server: (Option<&str>, &str), lap: (Option<&str>, &str)) -> (Plan, Plan) {
        let (s, l) = race(server, lap);
        (decide(&s, &gb()), decide(&l, &gb()))
    }
    fn diverged() -> Plan {
        Plan {
            actions: vec![],
            findings: vec![Finding::Diverged { branch: "f".into() }],
        }
    }

    #[test]
    fn differing_bases_rewrite_and_deletion_are_followed_from_the_newer_base() {
        // rewrite after a race: server base h1, laptop base and tip h2, server rewritten to h3
        let (s, l) = plans((Some("h3"), "h1"), (Some("h2"), "h2"));
        assert_eq!(s, Plan::default());
        assert_eq!(
            l,
            Plan {
                actions: vec![ff("f", Some("h2"), "h3")],
                findings: vec![]
            }
        );
        // the laptop's follow is the usual one: checked out in another worktree -> blocked, server still does nothing
        let (_, mut lap) = race((Some("h3"), "h1"), (Some("h2"), "h2"));
        lap.other_wt.insert("f".into(), "/r/org/f-wt".into());
        let p = decide(&lap, &gb());
        assert!(
            p.actions.is_empty() && matches!(&p.findings[..], [Finding::Blocked { .. }]),
            "{p:?}"
        );
        // deletion after a race: deleted on server (base h1); laptop base and tip h2
        let (s, l) = plans((None, "h1"), (Some("h2"), "h2"));
        assert_eq!(s, Plan::default());
        assert_eq!(
            l.actions,
            vec![Action::DeleteBranch {
                branch: "f".into(),
                old: "h2".into()
            }]
        );
        assert!(l.findings.is_empty());
        // server does not recreate it either when the laptop's branch was refetched as new
        let (mut server, _) = race((None, "h1"), (Some("h2"), "h2"));
        server.peer_new = vec!["f".into()];
        assert_eq!(decide(&server, &gb()), Plan::default());
    }
    #[test]
    fn differing_bases_reset_back_to_the_older_base_is_followed() {
        // server committed h2, the laptop followed and recorded h2, server reset back to exactly h1:
        // server stays, the laptop follows the reset (UpdateBranch writes the backup ref)
        let (s, l) = plans((Some("h1"), "h1"), (Some("h2"), "h2"));
        assert_eq!(s, Plan::default());
        assert_eq!(
            l,
            Plan {
                actions: vec![ff("f", Some("h2"), "h1")],
                findings: vec![]
            }
        );
    }
    #[test]
    fn differing_bases_both_moved_since_the_newer_base() {
        // the laptop reset back to its own record h1 after server had recorded h2; server moved on to h4: both moved
        assert_eq!(
            plans((Some("h4"), "h2"), (Some("h1"), "h1")),
            (diverged(), diverged())
        );
        // the same with server deleting instead: the move beats the delete (server recreates it, the laptop keeps it)
        let (s, l) = plans((None, "h2"), (Some("h1"), "h1"));
        assert_eq!(
            s,
            Plan {
                actions: vec![ff("f", None, "h1")],
                findings: vec![Finding::Recreated { branch: "f".into() }]
            }
        );
        assert_eq!(l, Plan::default());
        // both moved on forks from the newer base h2: diverged on both sides, nothing moves, no BaseDisagrees (it resolved)
        assert_eq!(
            plans((Some("h3"), "h1"), (Some("h4"), "h2")),
            (diverged(), diverged())
        );
        // both moved, server deleted it: server recreates it from the laptop's h4, the laptop keeps it
        let (s, l) = plans((None, "h1"), (Some("h4"), "h2"));
        assert_eq!(
            s,
            Plan {
                actions: vec![ff("f", None, "h4")],
                findings: vec![Finding::Recreated { branch: "f".into() }]
            }
        );
        assert_eq!(l, Plan::default());
        // one forward line (server still at the newer base h2, the laptop moved on to h4): server fast-forwards, the laptop waits
        let (s, l) = plans((Some("h2"), "h1"), (Some("h4"), "h2"));
        assert_eq!(
            s,
            Plan {
                actions: vec![ff("f", Some("h2"), "h4")],
                findings: vec![]
            }
        );
        assert_eq!(l, Plan::default());
    }
    // Records on forks: one commit amended (h2 -> h3 -> h5, all on h1). Each side is judged against its own record.
    fn disagree_diverged(own: &str, peer: &str) -> Plan {
        Plan {
            actions: vec![],
            findings: vec![
                Finding::BaseDisagrees {
                    branch: "f".into(),
                    own: own.into(),
                    peer: peer.into(),
                },
                Finding::Diverged { branch: "f".into() },
            ],
        }
    }
    #[test]
    fn differing_bases_on_forks_amend_twice_is_followed() {
        // both at h2; server amends to h3; the laptop follows and records h3; server amends again to h5 before its own pass saw that
        let (s, l) = plans((Some("h5"), "h2"), (Some("h3"), "h3"));
        assert_eq!(s, Plan::default());
        assert_eq!(
            l,
            Plan {
                actions: vec![ff("f", Some("h3"), "h5")],
                findings: vec![]
            }
        );
        // and deleted instead of amended again: the laptop deletes it, server does nothing
        let (s, l) = plans((None, "h2"), (Some("h3"), "h3"));
        assert_eq!(s, Plan::default());
        assert_eq!(
            l.actions,
            vec![Action::DeleteBranch {
                branch: "f".into(),
                old: "h3".into()
            }]
        );
    }
    #[test]
    fn differing_bases_on_forks_undone_amend_is_reported_and_changes_nothing() {
        // server amends h2 to h3; the laptop follows and records h3; server resets back to h2: both sit at their own fork records
        let (s, l) = plans((Some("h2"), "h2"), (Some("h3"), "h3"));
        assert_eq!(
            (s, l),
            (disagree_diverged("h2", "h3"), disagree_diverged("h3", "h2"))
        );
        // both moved off their fork records (server h2 -> h4, the laptop h3 -> h6): the same, nothing moves
        let (s, l) = plans((Some("h4"), "h2"), (Some("h6"), "h3"));
        assert_eq!(
            (s, l),
            (disagree_diverged("h2", "h3"), disagree_diverged("h3", "h2"))
        );
    }
    #[test]
    fn differing_bases_on_forks_known_corner_undone_amend_and_a_peer_move() {
        // server amends h2 to h3, the laptop follows and records h3, server resets back to h2 (its own record) and the laptop moves on
        // to h6 before either saw the other: server reads "not moved since my record" and follows h6, over its undo (backup ref first)
        let (s, l) = plans((Some("h2"), "h2"), (Some("h6"), "h3"));
        assert_eq!(
            s,
            Plan {
                actions: vec![ff("f", Some("h2"), "h6")],
                findings: vec![]
            }
        );
        assert_eq!(l, Plan::default());
        // the laptop deleted it instead: server deletes it too (backup ref first)
        let (s, l) = plans((Some("h2"), "h2"), (None, "h3"));
        assert_eq!(
            s.actions,
            vec![Action::DeleteBranch {
                branch: "f".into(),
                old: "h2".into()
            }]
        );
        assert_eq!(l, Plan::default());
    }
    #[test]
    fn differing_bases_known_failure_a_later_agreement_below_the_earlier_one() {
        // both agreed on h2; server reset it to h1, the laptop followed and recorded h1; server moved to h3 before it saw that record.
        // The real last agreement h1 is an ancestor of server's h2, so h2 is taken: both moved -> diverged (the laptop could
        // have fast-forwarded to h3). Stuck until resolved by hand, nothing changed.
        assert_eq!(
            plans((Some("h3"), "h2"), (Some("h1"), "h1")),
            (diverged(), diverged())
        );
        // server went back to exactly h2 instead (an undo undone): the same observation as a reset back to the older base, so server
        // is reset to h1 again (backup ref first) and the laptop stays
        let (s, l) = plans((Some("h2"), "h2"), (Some("h1"), "h1"));
        assert_eq!(
            s,
            Plan {
                actions: vec![ff("f", Some("h2"), "h1")],
                findings: vec![]
            }
        );
        assert_eq!(l, Plan::default());
    }
    #[test]
    fn deletion_of_a_checked_out_branch_is_blocked() {
        // main is checked out here and deleted on the peer (which still has another branch: the listing is not empty)
        let mut o = agreed_main();
        o.peer.remove("main");
        for m in [&mut o.local, &mut o.peer, &mut o.own_base] {
            m.insert("other".into(), "h1".into());
        }
        o.peer_wip.insert("main".into(), wip("w1", "tS", "h1")); // a stale peer snapshot is not applied meanwhile
        let p = decide(&o, &gb());
        assert!(p.actions.is_empty(), "{p:?}");
        assert!(
            matches!(&p.findings[..], [Finding::Blocked { branch, reason }] if branch == "main" && reason.contains("checked out")),
            "{p:?}"
        );
        // checked out in another worktree of this repo
        let mut o = side(Some("h2"), None, Some("h2"));
        o.other_wt.insert("f".into(), "/r/org/f-wt".into());
        let p = decide(&o, &gb());
        assert!(p.actions.is_empty());
        assert!(
            matches!(&p.findings[..], [Finding::Blocked { reason, .. }] if reason.contains("/r/org/f-wt"))
        );
    }
    #[test]
    fn peer_fast_forward_from_the_base_is_followed() {
        assert_eq!(
            decide(&side(Some("h2"), Some("h4"), Some("h2")), &gb()).actions,
            vec![ff("f", Some("h2"), "h4")]
        );
    }
    #[test]
    fn peer_reset_from_the_base_is_followed() {
        // back to an ancestor, and over to a fork (a reset to origin/main): UpdateBranch writes the backup ref first
        for to in ["h1", "h3"] {
            let p = decide(&side(Some("h4"), Some(to), Some("h4")), &gb());
            assert_eq!(p.actions, vec![ff("f", Some("h4"), to)]);
            assert!(p.findings.is_empty());
        }
    }
    /// main checked out at h2, both sides agreed on h2; the peer reset main to h1.
    fn reset_main() -> Observed {
        let mut o = agreed_main();
        o.head = Head::Branch {
            name: "main".into(),
            oid: Some("h2".into()),
        };
        o.head_tree = "t_h2".into();
        o.wt_tree = "t_h2".into();
        for m in [&mut o.local, &mut o.own_base, &mut o.peer_base] {
            m.insert("main".into(), "h2".into());
        }
        o.peer.insert("main".into(), "h1".into());
        o
    }
    #[test]
    fn peer_reset_of_the_checked_out_branch_moves_a_clean_worktree() {
        assert_eq!(
            decide(&reset_main(), &gb()).actions,
            vec![Action::MoveCheckedOut {
                branch: "main".into(),
                old: "h2".into(),
                new: "h1".into(),
                from_tree: Some("t_h2".into())
            }]
        );
    }
    #[test]
    fn peer_reset_with_local_edits_is_blocked() {
        let mut o = reset_main();
        o.wt_tree = "mine".into();
        let p = decide(&o, &gb());
        assert!(
            !p.actions
                .iter()
                .any(|a| matches!(a, Action::MoveCheckedOut { .. })),
            "{p:?}"
        );
        assert!(
            matches!(&p.findings[..], [Finding::Blocked { reason, .. }] if reason.contains("reset")),
            "{p:?}"
        );
    }
    #[test]
    fn our_move_or_deletion_waits_for_the_peer() {
        // forward, back (the old rules would fast-forward us back to h2), deleted; even when the mirror was refetched as new
        for l in [Some("h4"), Some("h1"), None] {
            let mut o = side(l, Some("h2"), Some("h2"));
            o.peer_new = vec!["f".into()];
            let p = decide(&o, &gb());
            assert!(
                p.actions.is_empty() && p.findings.is_empty(),
                "{l:?}: {p:?}"
            );
        }
        // moved here, deleted there: ours stays (the peer recreates it)
        let mut o = side(Some("h4"), None, Some("h2"));
        o.peer_gone = vec!["f".into()];
        let p = decide(&o, &gb());
        assert!(p.actions.is_empty());
        assert_eq!(
            p.findings,
            vec![Finding::PeerBranchGone { branch: "f".into() }]
        );
    }
    #[test]
    fn both_moved_is_diverged_unless_on_one_forward_line() {
        // base h2: the peer reset to h1 while we moved on, we reset while the peer moved on, both moved on to different forks
        for (l, pe) in [("h4", "h1"), ("h1", "h4"), ("h4", "h3")] {
            let p = decide(&side(Some(l), Some(pe), Some("h2")), &gb());
            assert!(p.actions.is_empty(), "{l} {pe}: {p:?}");
            assert_eq!(p.findings, vec![Finding::Diverged { branch: "f".into() }]);
        }
        // both went forward on one line (a record that lagged behind): fast-forward / peer behind, as without a base
        assert_eq!(
            decide(&side(Some("h2"), Some("h4"), Some("h1")), &gb()).actions,
            vec![ff("f", Some("h2"), "h4")]
        );
        assert_eq!(
            decide(&side(Some("h4"), Some("h2"), Some("h1")), &gb()),
            Plan::default()
        );
    }
    #[test]
    fn deleted_here_moved_on_the_peer_is_recreated_and_reported() {
        let p = decide(&side(None, Some("h4"), Some("h2")), &gb());
        assert_eq!(p.actions, vec![ff("f", None, "h4")]);
        assert_eq!(p.findings, vec![Finding::Recreated { branch: "f".into() }]);
        assert!(p.findings[0].is_event());
    }
    #[test]
    fn a_side_without_any_base_gets_the_pre_base_rules() {
        // the peer publishes no base at all (0.1.1, a fresh clone, a wiped refs/sync): what it lacks is not a deletion
        let mut o = side(Some("h2"), None, Some("h2"));
        o.peer_base.clear();
        o.peer_gone = vec!["f".into()];
        let p = decide(&o, &gb());
        assert!(p.actions.is_empty());
        assert_eq!(
            p.findings,
            vec![Finding::PeerBranchGone { branch: "f".into() }]
        );
        let mut o = side(Some("h4"), Some("h1"), Some("h4"));
        o.peer_base.clear();
        assert_eq!(decide(&o, &gb()), Plan::default()); // its reset looks like "peer behind", as in 0.1.1
        // we are the fresh clone: the peer's branches are recreated, not read as deleted here
        let mut o = side(None, Some("h2"), None);
        o.own_base.clear();
        o.peer_base.insert("f".into(), "h2".into());
        o.peer_new = vec!["f".into()];
        assert_eq!(
            decide(&o, &gb()).actions,
            vec![
                ff("f", None, "h2"),
                Action::SetBase {
                    branch: "main".into(),
                    old: None,
                    new: "h1".into()
                }
            ]
        );
        // agreement is recorded from the first pass on (the migration)
        let mut o = side(Some("h2"), Some("h2"), None);
        o.own_base.clear();
        o.peer_base.clear();
        assert_eq!(decide(&o, &gb()).actions.len(), 2); // main and f
    }
    #[test]
    fn unreachable_or_partial_peer_never_deletes_or_resets() {
        // stale mirror (peer offline, fetch failed): the old rules only
        for pe in [None, Some("h1")] {
            let mut o = side(Some("h2"), pe, Some("h2"));
            o.peer_fresh = false;
            assert_eq!(decide(&o, &gb()), Plan::default());
        }
        // a listing without a single branch is broken, not a mass deletion
        let mut o = side(Some("h2"), None, Some("h2"));
        o.peer.clear();
        o.peer_gone = vec!["f".into(), "main".into()];
        let p = decide(&o, &gb());
        assert!(p.actions.is_empty(), "{p:?}");
        assert_eq!(
            p.findings,
            vec![
                Finding::PeerBranchGone { branch: "f".into() },
                Finding::PeerBranchGone {
                    branch: "main".into()
                }
            ]
        );
    }
}
