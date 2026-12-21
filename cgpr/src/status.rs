//! Status file (runtime data, not config): written by the daemon / one-shot sync, read by `status`.
use crate::engine::RepoReport;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct RepoStatus {
    pub state: String,
    pub detail: Vec<String>,
    pub notes: Vec<String>,
    pub updated: u64,
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Status {
    pub peer_reachable: bool,
    pub peer_error: Option<String>,
    pub last_reconcile: u64,
    /// Repos that exist on the peer without a local twin.
    #[serde(default)]
    pub peer_only: usize,
    pub watch: String,
    pub repos: BTreeMap<String, RepoStatus>,
}

impl Status {
    pub fn load(p: &Path) -> Status {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, p: &Path) {
        let tmp = p.with_extension("tmp");
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::write(&tmp, serde_json::to_vec(self).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }
    pub fn record(&mut self, r: &RepoReport) {
        self.repos.insert(
            r.rel.clone(),
            RepoStatus {
                state: r.state.clone(),
                detail: r.detail.clone(),
                notes: r.notes.clone(),
                updated: crate::engine::now(),
            },
        );
    }
    pub fn human(&self) -> String {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for r in self.repos.values() {
            *counts.entry(r.state.as_str()).or_default() += 1;
        }
        let mut s = format!(
            "peer: {}{}\nwatch: {}\nlast reconcile: {}\nrepos: {}\n",
            if self.peer_reachable {
                "reachable"
            } else {
                "unreachable"
            },
            self.peer_error
                .as_ref()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default(),
            self.watch,
            if self.last_reconcile == 0 {
                "never".to_string()
            } else {
                format!(
                    "{} s ago",
                    crate::engine::now().saturating_sub(self.last_reconcile)
                )
            },
            counts
                .iter()
                .map(|(k, v)| format!("{v} {}", k.replace('_', " ")))
                .collect::<Vec<_>>()
                .join(", ")
                + &if self.peer_only > 0 {
                    format!(", {} only on the peer", self.peer_only)
                } else {
                    String::new()
                }
        );
        for (rel, r) in &self.repos {
            if r.state == "unpaired" {
                continue;
            } // counted above; listed by `status --json`
            if r.state != "in_sync" || !r.detail.is_empty() {
                s.push_str(&format!("  {:9} {rel}: {}\n", r.state, r.detail.join("; ")));
            }
            for n in &r.notes {
                s.push_str(&format!("            {rel}: note: {n}\n"));
            }
        }
        s
    }
}
