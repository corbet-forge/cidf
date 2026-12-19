//! The relay types the forge adapters read and write. Moved down from `cfrgi::relay`, which re-exports these
//! items; the procedures themselves stay there.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A person or machine account on one forge: the immutable id decides, the login is for humans.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Actor {
    pub id: String,
    pub login: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueState {
    Open,
    Closed,
}

/// The text and flags of one object as the router tracks them. Bodies are raw, as the forge shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snap {
    pub title: String,
    pub body: String,
    pub state: Option<IssueState>,
    pub labels: BTreeSet<String>,
    /// Handles on this forge.
    pub assignees: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentState {
    pub id: u64,
    pub url: String,
    pub body: String,
    pub author: Actor,
    pub created_at: u64,
}

/// One object as read: the answer to a hint (RD1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectState {
    pub number: u64,
    pub url: String,
    pub author: Actor,
    pub snap: Snap,
    /// Confidential issues are never relayed (RD12, R50).
    pub confidential: bool,
    pub comments: Vec<CommentState>,
    pub updated_at: u64,
}

/// What to change on a sibling. Empty = nothing to write (RD4(b)).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patch {
    pub title: Option<String>,
    pub body: Option<String>,
    pub state: Option<IssueState>,
    pub labels_add: BTreeSet<String>,
    pub labels_remove: BTreeSet<String>,
    pub assignees_add: BTreeSet<String>,
    pub assignees_remove: BTreeSet<String>,
}

impl Patch {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What the post-write state of `snap` is.
    pub fn apply(&self, snap: &mut Snap) {
        if let Some(title) = &self.title {
            snap.title.clone_from(title);
        }
        if let Some(body) = &self.body {
            snap.body.clone_from(body);
        }
        if self.state.is_some() {
            snap.state = self.state;
        }
        for l in &self.labels_remove {
            snap.labels.remove(l);
        }
        snap.labels.extend(self.labels_add.iter().cloned());
        for a in &self.assignees_remove {
            snap.assignees.remove(a);
        }
        snap.assignees.extend(self.assignees_add.iter().cloned());
    }
}

/// `2026-11-13T09:30:00Z` (also with fractions and numeric offsets) as seconds since the Unix epoch; 0 when it does
/// not parse. The forges' timestamps are all RFC 3339.
pub fn parse_rfc3339(text: &str) -> u64 {
    fn num(s: &str) -> Option<i64> {
        s.parse().ok()
    }
    let parse = || -> Option<i64> {
        let (date, rest) = text.split_once(['T', 't', ' '])?;
        let mut d = date.split('-');
        let (y, m, day) = (num(d.next()?)?, num(d.next()?)?, num(d.next()?)?);
        let split = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
        let (clock, zone) = rest.split_at(split);
        let mut c = clock.split(':');
        let (h, mi) = (num(c.next()?)?, num(c.next()?)?);
        let s = c
            .next()
            .map(|s| s.split('.').next().unwrap_or("0"))
            .and_then(num)
            .unwrap_or(0);
        let offset = match zone.chars().next() {
            Some(sign @ ('+' | '-')) => {
                let (oh, om) = zone[1..].split_once(':').unwrap_or((&zone[1..], "0"));
                let secs = num(oh)? * 3600 + num(om)? * 60;
                if sign == '+' {
                    secs
                } else {
                    -secs
                }
            }
            _ => 0,
        };
        // Days from civil (Howard Hinnant).
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        Some(days * 86_400 + h * 3600 + mi * 60 + s - offset)
    };
    parse().and_then(|v| u64::try_from(v).ok()).unwrap_or(0)
}

/// Is `marker` one whole line of `body` (the lost-response recovery of `RouterForge::find_by_marker`)?
pub fn has_marker_line(body: &str, marker: &str) -> bool {
    body.lines().any(|l| l.trim() == marker)
}
