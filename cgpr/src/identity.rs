//! Repository identity: the normalised `origin` URL, read straight from .git/config (no git process).
//! Pairing between the two machines is by identity, not by path, because the two trees use different layouts.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// Hosts that name the same forge.
const HOST_ALIASES: [&str; 2] = ["git.corbet.ch", "forge.corbet.ch"];

pub fn normalize(url: &str) -> Option<String> {
    let mut s = url.trim().to_string();
    if s.is_empty() {
        return None;
    }
    if let Some(i) = s.find("://") {
        s = s[i + 3..].to_string();
    } else if let Some(c) = s.find(':')
        && s.find('/').is_none_or(|sl| sl > c)
    {
        s.replace_range(c..c + 1, "/");
    } // scp-like host:path
    if let Some(at) = s.find('@')
        && s[..at].find('/').is_none()
    {
        s = s[at + 1..].to_string();
    }
    let (host, path) = match s.find('/') {
        Some(i) => (s[..i].to_string(), s[i..].to_string()),
        None => (s.clone(), String::new()),
    };
    let host = match host.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h.to_string(),
        _ => host,
    };
    let mut host = host.to_lowercase();
    if HOST_ALIASES.contains(&host.as_str()) {
        host = HOST_ALIASES[1].to_string();
    }
    let mut out = format!("{host}{path}").to_lowercase();
    while out.ends_with('/') {
        out.pop();
    }
    if let Some(p) = out.strip_suffix(".git") {
        out = p.to_string();
    }
    while out.ends_with('/') {
        out.pop();
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Identity of a clone: normalised URL of remote "origin".
pub fn origin_of(repo: &Path) -> Option<String> {
    let t = std::fs::read_to_string(repo.join(".git/config")).ok()?;
    let mut in_origin = false;
    for l in t.lines() {
        let l = l.trim();
        if l.starts_with('[') {
            in_origin = l
                .replace(' ', "")
                .eq_ignore_ascii_case("[remote\"origin\"]");
        } else if in_origin
            && let Some((k, v)) = l.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
        {
            return normalize(v.trim());
        }
    }
    None
}

/// rel -> identity (None = no origin) for every discovered clone.
pub type Table = BTreeMap<String, Option<String>>;

pub fn table_of(root: &Path, rels: &[String]) -> Table {
    rels.iter()
        .map(|r| (r.clone(), origin_of(&root.join(r))))
        .collect()
}

fn unique_ids(t: &Table) -> (HashMap<String, String>, BTreeSet<String>) {
    let mut count: HashMap<&str, Vec<&str>> = HashMap::new();
    for (rel, id) in t {
        if let Some(id) = id {
            count.entry(id).or_default().push(rel);
        }
    }
    let mut uniq = HashMap::new();
    let mut dup = BTreeSet::new();
    for (id, rels) in count {
        if rels.len() == 1 {
            uniq.insert(id.to_string(), rels[0].to_string());
        } else {
            dup.insert(id.to_string());
        }
    }
    (uniq, dup)
}

#[derive(Default, Debug, Clone, PartialEq)]
pub struct Pairing {
    /// local rel -> peer rel
    pub l2p: BTreeMap<String, String>,
    pub p2l: BTreeMap<String, String>,
    /// local rel -> why it has no twin
    pub unpaired: BTreeMap<String, String>,
    /// repos on the peer without a local twin
    pub peer_only: Vec<String>,
}

/// Symmetric: pair(a, b) and pair(b, a) agree. Identity wins when it is unique on both sides; the identical rel path is the
/// fallback only when an identity is duplicated or missing on at least one side. `only`: identity allowlist (empty = all).
pub fn pair(local: &Table, peer: &Table, only: &[String]) -> Pairing {
    let (lu, ld) = unique_ids(local);
    let (pu, pd) = unique_ids(peer);
    let mut p = Pairing::default();
    let allowed =
        |id: &Option<String>| only.is_empty() || id.as_ref().is_some_and(|i| only.contains(i));
    for (id, lrel) in &lu {
        if let Some(prel) = pu.get(id)
            && allowed(&Some(id.clone()))
        {
            p.l2p.insert(lrel.clone(), prel.clone());
            p.p2l.insert(prel.clone(), lrel.clone());
        }
    }
    for (lrel, lid) in local {
        if p.l2p.contains_key(lrel) {
            continue;
        }
        let reason = if !allowed(lid) {
            continue;
        } else if let Some(pid) = peer.get(lrel) {
            let l_loose = lid.as_ref().is_none_or(|i| ld.contains(i));
            let p_loose = pid.as_ref().is_none_or(|i| pd.contains(i));
            if p.p2l.contains_key(lrel) {
                format!("the same path on the peer is paired with {}", p.p2l[lrel])
            } else if l_loose || p_loose {
                if allowed(pid) || only.is_empty() {
                    p.l2p.insert(lrel.clone(), lrel.clone());
                    p.p2l.insert(lrel.clone(), lrel.clone());
                    continue;
                }
                "outside the allowlist on the peer".to_string()
            } else {
                "a different repository lives at the same path on the peer".to_string()
            }
        } else {
            match lid {
                None => "no origin and no twin at the same path".to_string(),
                Some(i) if ld.contains(i) => {
                    "duplicate origin identity here and no twin at the same path".to_string()
                }
                Some(_) => "no twin on the peer".to_string(),
            }
        };
        p.unpaired.insert(lrel.clone(), reason);
    }
    p.peer_only = peer
        .keys()
        .filter(|r| !p.p2l.contains_key(*r))
        .cloned()
        .collect();
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    fn t(v: &[(&str, Option<&str>)]) -> Table {
        v.iter()
            .map(|(r, i)| (r.to_string(), i.map(String::from)))
            .collect()
    }

    #[test]
    fn urls_normalise_to_one_identity() {
        let want = Some("forge.corbet.ch/corbet-libre/dotkeeper".to_string());
        for u in [
            "https://git.corbet.ch/corbet-libre/dotkeeper.git",
            "ssh://git@forge.corbet.ch:2222/corbet-libre/dotkeeper/",
            "git@git.corbet.ch:corbet-libre/dotkeeper.git",
            "https://user:tok@FORGE.corbet.ch/Corbet-Libre/DotKeeper.git/",
            "forge.corbet.ch:corbet-libre/dotkeeper",
        ] {
            assert_eq!(normalize(u), want, "{u}");
        }
        assert_eq!(
            normalize("/tmp/x/origin/org/r0.git"),
            Some("/tmp/x/origin/org/r0".into())
        );
        assert_eq!(
            normalize("git@github.com:alice/x.git"),
            Some("github.com/alice/x".into())
        );
        assert_eq!(normalize("  "), None);
    }
    #[test]
    fn origin_is_read_from_config_without_git() {
        let d = std::env::temp_dir().join(format!("cgpr-id-{}", std::process::id()));
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::write(d.join(".git/config"), "[core]\n\turl = nope\n[remote \"upstream\"]\n\turl = https://x/u.git\n[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\turl = https://git.corbet.ch/a/b.git\n").unwrap();
        assert_eq!(origin_of(&d), Some("forge.corbet.ch/a/b".into()));
        std::fs::remove_file(d.join(".git/config")).unwrap();
        assert_eq!(origin_of(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn identity_pairs_different_layouts() {
        let a = t(&[
            ("foss/dotkeeper", Some("h/corbet-libre/dotkeeper")),
            ("nix/x", Some("h/corbet-nix/x")),
        ]);
        let b = t(&[
            ("corbet-libre/dotkeeper", Some("h/corbet-libre/dotkeeper")),
            ("corbet-nix/y", Some("h/corbet-nix/y")),
        ]);
        let p = pair(&a, &b, &[]);
        assert_eq!(p.l2p["foss/dotkeeper"], "corbet-libre/dotkeeper");
        assert_eq!(p.p2l["corbet-libre/dotkeeper"], "foss/dotkeeper");
        assert_eq!(p.unpaired["nix/x"], "no twin on the peer");
        assert_eq!(p.peer_only, vec!["corbet-nix/y".to_string()]);
        assert_eq!(pair(&b, &a, &[]).l2p, p.p2l); // symmetric
    }
    #[test]
    fn duplicates_and_missing_origin_fall_back_to_the_same_path_else_unpaired() {
        let a = t(&[
            ("o/d1", Some("h/d")),
            ("o/d2", Some("h/d")),
            ("o/none", None),
            ("o/lone", None),
        ]);
        let b = t(&[("o/d1", Some("h/d")), ("o/none", None), ("o/other", None)]);
        let p = pair(&a, &b, &[]);
        assert_eq!(p.l2p.get("o/d1"), Some(&"o/d1".to_string())); // dup identity here: same-path fallback
        assert_eq!(p.l2p.get("o/none"), Some(&"o/none".to_string()));
        assert!(p.unpaired["o/d2"].contains("duplicate"));
        assert!(p.unpaired["o/lone"].contains("no origin"));
        assert_eq!(pair(&b, &a, &[]).l2p, p.p2l);
    }
    #[test]
    fn unique_but_different_repos_at_the_same_path_are_not_mixed() {
        let a = t(&[("o/x", Some("h/one"))]);
        let b = t(&[("o/x", Some("h/two"))]);
        let p = pair(&a, &b, &[]);
        assert!(p.l2p.is_empty());
        assert!(p.unpaired["o/x"].contains("different repository"));
    }
    #[test]
    fn allowlist_limits_the_pairs() {
        let a = t(&[("a/1", Some("h/1")), ("a/2", Some("h/2")), ("a/n", None)]);
        let b = t(&[("b/1", Some("h/1")), ("b/2", Some("h/2")), ("a/n", None)]);
        let p = pair(&a, &b, &["h/2".to_string()]);
        assert_eq!(p.l2p.len(), 1);
        assert_eq!(p.l2p["a/2"], "b/2");
        assert!(!p.unpaired.contains_key("a/1")); // outside the allowlist: not even reported
    }
}
