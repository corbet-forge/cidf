//! `cfrg forwards render`: the forwards of the name tree, rendered for the Frankfurt edge.
//!
//! Every name below a service answers on the edge only after single sign-on, with a redirect to its page on the forge:
//!
//! ```text
//! <service>.<domain>                        the service level      issues.example.org             -> forge/issues
//! <family>.<service>.<domain>               the family level       cat.issues.example.org         -> forge/org/acme-tools/issues
//! <repository>.<family>.<service>.<domain>  the repository level   catw.cat.issues.example.org    -> forge/acme-tools/catw/issues
//! ```
//!
//! A family has two forms, its key and its word; a repository has its name and, if it is a lettered piece, its word.
//! The path of the request is kept. `git.corbet.ch` itself stays the Worker pointer for git clients: the git service
//! has no service level here.
//!
//! Inputs, all read and nothing fetched: the names directory (`families.tsv`, `pieces.tsv`, `forge.tsv` and the optional
//! `moved.tsv`, read through [`read_names`] only) and the configuration (JSON: the forge, the services with a switch per
//! domain, the families, the sign-on upstream). Outputs, in `--out`: `forwards.conf`, `certificates.yaml`, `names.json`.
//!
//! The wiki forward is flat on purpose: `<repository>.wiki.<domain>` and the readable
//! `<letter word>.<family word>.wiki.<domain>` lead to the repository's wiki, nothing else: no service level (`wiki.<domain>` stays
//! free), no family level, no keys. A repository name that two organisations hold answers nothing (listed in `names.json`).
//!
//! `skip_organisations` of the configuration names organisations that get no name at all (an archive kept whole but fed into
//! nothing): their families, repositories and pieces are left out, and `names.json` counts what was skipped.
//!
//! `moved.tsv` (optional, absent like empty) records a tool that moved into a letter repository as a folder, its own
//! repository archived: `former`, `org`, `repository`, `path`, `date`. Every forward of the former name — the repository
//! level and its letter word in all its family forms, and the flat and readable wiki, releases, packages and knowledge
//! names — keeps its name but leads to the new home: for `git` to `<forge>/{org}/{repository}/src/branch/main/{path}` (letter
//! repositories' default branch is `main`), for issues, prs, milestones, wiki, releases, packages and knowledge to the same
//! page of the new repository (those pages have no folder). The family level is unchanged (a family is not a tool). If the
//! home repository is itself a moved tool, the chain is followed to its end (the folders joined by `/`, only the end checked
//! against the gates; a loop refuses the set). A moved tool whose repository is gone from `forge.tsv` stays a name: it is
//! named as a repository of its new home's organisation, so deleting the former repository needs no other change here.
//! `forge.tsv` may carry an `archived` column: `yes` or `no`, lowercase — any
//! other value refuses the set, and without the column every repository is not archived.
//!
//! THE GATE: the set is refused (exit 1, nothing written) when a name resolves to two different targets, when a
//! family form names two organisations, or when an input is unreadable. Left out and listed in `names.json`, never
//! refused: a piece whose repository is not on the forge and a repository whose name is no host label.
use cfrgl::Result;
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

#[derive(Args)]
pub struct Options {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Render forwards.conf, certificates.yaml and names.json; refuses the whole set on any problem and writes nothing.
    Render {
        /// The names directory: families.tsv, pieces.tsv, forge.tsv and the optional moved.tsv.
        #[arg(long)]
        names: PathBuf,
        /// The configuration (JSON): forge, services per domain, families, sign-on.
        #[arg(long)]
        config: PathBuf,
        /// The output directory (created when missing).
        #[arg(long)]
        out: PathBuf,
    },
}

/// The forge page of each service, per level: the repository path, the organisation (None: the service has no family level, a family
/// name answers 404 after sign-in), nothing (the service level).
struct Page {
    service: &'static str,
    repository: &'static str,
    family: Option<&'static str>,
    service_level: Option<&'static str>,
}

const PAGES: [Page; 4] = [
    Page {
        service: "git",
        repository: "/{repo}",
        family: Some("/{org}"),
        service_level: None,
    },
    Page {
        service: "issues",
        repository: "/{repo}/issues",
        family: Some("/org/{org}/issues"),
        service_level: Some("/issues"),
    },
    Page {
        service: "prs",
        repository: "/{repo}/pulls",
        family: Some("/org/{org}/pulls"),
        service_level: Some("/pulls"),
    },
    Page {
        service: "milestones",
        repository: "/{repo}/milestones",
        family: Some("/org/{org}/milestones"),
        service_level: Some("/milestones"),
    },
];
const DOMAINS: [&str; 2] = ["corbet.ch", "corbet.internal"];
/// The wiki forward: its own names (flat and readable), its own page.
const WIKI: &str = "wiki";
/// The knowledge forward: the wiki's names, its page by `services.knowledge.target`: `repository` (the repository itself) or `yard`
/// (the yard of the repository's family).
const KNOWLEDGE: &str = "knowledge";
/// The services with names of their own (flat and readable below the service): never the bare name, never a family level.
const OWN: [&str; 4] = [WIKI, KNOWLEDGE, RELEASES, PACKAGES];
/// The releases forward: the wiki's names (flat and readable), to the repository's releases page.
const RELEASES: &str = "releases";
/// The packages forward: the wiki's names to the repository's packages, and the family level (key and word) to
/// the organisation's packages page; a family form wins over a repository name of the same spelling.
const PACKAGES: &str = "packages";
/// The services on the wiki's names, each with its page below the repository.
const NAMED: [(&str, &str); 3] = [
    (WIKI, "/wiki"),
    (RELEASES, "/releases"),
    (PACKAGES, "/packages"),
];
/// The most names one certificate holds.
const CERTIFICATE_NAMES: usize = 100;

/// The files of the names repository, parsed. The only place that knows where they are. `moved.tsv` is optional.
/// `forge.tsv` may carry an `archived` column (`yes` or `no`, lowercase); without it every repository is not archived.
pub struct Names {
    families: Vec<Row>,
    pieces: Vec<Row>,
    forge: Vec<Row>,
    moved: Vec<Row>,
    /// Whether `forge.tsv` has an `archived` column at all.
    forge_has_archived: bool,
}

type Row = HashMap<String, String>;

fn col<'a>(row: &'a Row, name: &str) -> &'a str {
    row.get(name).map(String::as_str).unwrap_or("")
}

/// A `YYYY-MM-DD` date: ten bytes, digits and dashes at fixed places, month 01-12, day 01-31
/// (a calendar day such as February 30 is not caught).
fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && (1..=12).contains(&s[5..7].parse::<u32>().unwrap_or(0))
        && (1..=31).contains(&s[8..10].parse::<u32>().unwrap_or(0))
}

/// One TSV: a header row, then rows; comment (`#`) and blank lines skipped, short rows padded with empty cells.
fn read_table(path: &Path, required: &[&str]) -> std::result::Result<Vec<Row>, String> {
    let label = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let text =
        fs::read_to_string(path).map_err(|e| format!("{}: cannot read: {e}", path.display()))?;
    // Python-style universal newlines: CRLF and a lone CR end a line too.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut rows = text
        .split('\n')
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| line.split('\t').map(str::to_owned).collect::<Vec<_>>());
    let head = rows
        .next()
        .ok_or_else(|| format!("{label}: no header row"))?;
    for name in required {
        if !head.iter().any(|h| h == name) {
            return Err(format!("{label}: no column {name}"));
        }
    }
    Ok(rows
        .map(|mut row| {
            row.resize(row.len().max(head.len()), String::new());
            head.iter().cloned().zip(row).collect()
        })
        .collect())
}

/// Read the names repository: the one place of the path to the tables. `moved.tsv` is optional:
/// an absent file is the same as an empty one.
pub fn read_names(dir: &Path) -> std::result::Result<Names, Vec<String>> {
    let tables = [
        ("families.tsv", &["key", "organisation"][..]),
        ("pieces.tsv", &["key", "repository"][..]),
        ("forge.tsv", &["org", "name"][..]),
    ]
    .map(|(file, required)| read_table(&dir.join(file), required));
    let moved_path = dir.join("moved.tsv");
    let moved = if moved_path.exists() {
        Some(read_table(
            &moved_path,
            &["former", "org", "repository", "path", "date"],
        ))
    } else {
        None
    };
    let mut problems: Vec<String> = tables
        .iter()
        .filter_map(|t| t.as_ref().err().cloned())
        .collect();
    if let Some(Err(problem)) = &moved {
        problems.push(problem.clone());
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    let [families, pieces, forge] = tables.map(|t| t.unwrap_or_default());
    let moved_rows = match moved {
        Some(Ok(rows)) => rows,
        _ => Vec::new(),
    };
    let forge_has_archived = forge.iter().all(|r| r.contains_key("archived"));
    Ok(Names {
        families,
        pieces,
        forge,
        moved: moved_rows,
        forge_has_archived,
    })
}

/// A host label: `[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?`.
fn is_label(s: &str) -> bool {
    let b = s.as_bytes();
    let edge = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty()
        && b.len() <= 63
        && edge(b[0])
        && edge(b[b.len() - 1])
        && b.iter().all(|&c| edge(c) || c == b'-')
}

/// Python's `repr` of a string, for the one message that quotes a form.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python 3.7+ `re.escape`: a backslash before each regular-expression special character.
fn re_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A moved tool's new home: `org`, `repository`, `path` in the new repository, and the `date` of the move.
type Home = (String, String, String, String);

struct Built {
    /// Family form -> organisation, in the order the forms were found.
    family_forms: Vec<(String, String)>,
    /// `<repository form>.<family form>` -> `org/repository`.
    repo_names: BTreeMap<String, String>,
    left_out: Vec<(String, String)>,
    /// The families taken in (their keys).
    families: usize,
    /// The words of the families taken in (the readable wiki names end in one).
    family_words: Vec<String>,
    /// The wiki names below `wiki.<domain>`: `<repository>` and `<letter word>.<family word>` -> `org/repository`.
    wiki_names: BTreeMap<String, String>,
    /// Repository names that more than one organisation holds: no flat wiki name (name -> `org/repository` of each).
    wiki_duplicates: Vec<(String, Vec<String>)>,
    /// `services.knowledge.target`, when the configuration sets one.
    knowledge_target: Option<String>,
    /// The knowledge names (the wiki names that have a page for the target) -> `org/repository` of the page.
    knowledge_names: BTreeMap<String, String>,
    /// The organisations skipped by the configuration and how many repositories they hold.
    skipped: (Vec<String>, usize),
    /// Former name -> its new home, from `moved.tsv`, for `names.json`.
    moved: BTreeMap<String, Home>,
    /// Repository level names that lead to a moved home: `<repository form>.<family form>` -> the new home,
    /// whose `git` rule is per name (the other services follow the flattened maps to the new repository).
    moved_repo_leads: BTreeMap<String, Home>,
}

fn build(names: &Names, config: &Value) -> std::result::Result<Built, Vec<String>> {
    let wanted: Option<Vec<&str>> = match config.get("families") {
        None => None,
        Some(Value::String(s)) if s == "all" => None,
        Some(Value::Array(list)) => Some(list.iter().filter_map(Value::as_str).collect()),
        Some(_) => {
            return Err(vec![
                "the configuration: families is neither \"all\" nor a list".into(),
            ])
        }
    };
    let skip: BTreeSet<String> = match config.get("skip_organisations") {
        None => BTreeSet::new(),
        Some(Value::Array(list)) if list.iter().all(Value::is_string) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_lowercase)
            .collect(),
        Some(_) => {
            return Err(vec![
                "the configuration: skip_organisations is no list of organisations".into(),
            ])
        }
    };
    let skipped_repositories = names
        .forge
        .iter()
        .filter(|r| skip.contains(&col(r, "org").to_lowercase()))
        .count();
    let mut repos_of: HashMap<String, BTreeSet<String>> = HashMap::new();
    for r in names
        .forge
        .iter()
        .filter(|r| !skip.contains(&col(r, "org").to_lowercase()))
    {
        repos_of
            .entry(col(r, "org").to_lowercase())
            .or_default()
            .insert(col(r, "name").to_lowercase());
    }

    let (mut problems, mut left_out) = (Vec::new(), Vec::new());
    let mut order: Vec<String> = Vec::new();
    let mut form_org: HashMap<String, String> = HashMap::new();
    let mut keys_of_form: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut included: BTreeSet<String> = BTreeSet::new();
    for f in &names.families {
        let (key, org, word) = (
            col(f, "key").to_lowercase(),
            col(f, "organisation").to_lowercase(),
            col(f, "word").to_lowercase(),
        );
        if wanted.as_ref().is_some_and(|w| !w.contains(&key.as_str())) || skip.contains(&org) {
            continue;
        }
        if !repos_of.contains_key(&org) {
            problems.push(format!(
                "family {key}: its organisation {org} has no repository on the forge"
            ));
            continue;
        }
        included.insert(key.clone());
        let forms = std::iter::once(key.clone()).chain((!word.is_empty()).then(|| word.clone()));
        for form in forms {
            if !is_label(&form) {
                problems.push(format!(
                    "family {key}: the form {} is no host label",
                    py_repr(&form)
                ));
                continue;
            }
            match form_org.get(&form) {
                Some(other) if *other != org => {
                    problems.push(format!(
                        "the family form {form} names two organisations: {other} and {org}"
                    ));
                    continue;
                }
                Some(_) => {}
                None => {
                    form_org.insert(form.clone(), org.clone());
                    order.push(form.clone());
                }
            }
            keys_of_form.entry(form).or_default().insert(key.clone());
        }
    }

    // The moved tools whose own repository is gone: named as if it stood in the organisation of its new home.
    let gone = gone_tools(names, &repos_of, &included);
    let mut named_repos = repos_of.clone();
    for (former, org) in &gone {
        if let Some(repos) = named_repos.get_mut(org) {
            repos.insert(former.clone());
        }
    }

    let mut repo_names = BTreeMap::new();
    for form in &order {
        let org = &form_org[form];
        let mut named: HashMap<String, String> = HashMap::new();
        for name in &named_repos[org] {
            if name.starts_with('.') {
                continue;
            }
            if !is_label(name) {
                left_out.push((
                    format!("{org}/{name}"),
                    "the repository name is no host label".to_owned(),
                ));
                continue;
            }
            named.insert(name.clone(), format!("{org}/{name}"));
        }
        for key in &keys_of_form[form] {
            for p in &names.pieces {
                if col(p, "key").to_lowercase() != *key || col(p, "word").is_empty() {
                    continue;
                }
                let (repo, word) = (
                    col(p, "repository").to_lowercase(),
                    col(p, "word").to_lowercase(),
                );
                if !named_repos[org].contains(&repo) {
                    left_out.push((
                        format!("{word}.{form}"),
                        format!("the piece {repo} is not on the forge in {org}"),
                    ));
                    continue;
                }
                if !is_label(&word) {
                    left_out.push((
                        format!("{word}.{form}"),
                        "the word is no host label".to_owned(),
                    ));
                    continue;
                }
                let target = format!("{org}/{repo}");
                if named.get(&word).is_some_and(|t| *t != target) {
                    problems.push(format!(
                        "{word}.{form} names two repositories: {} and {target}",
                        named[&word]
                    ));
                    continue;
                }
                named.insert(word, target);
            }
        }
        for (name, target) in named {
            repo_names.insert(format!("{name}.{form}"), target);
        }
    }
    // The wiki names: flat from every repository of the families taken in, readable from the pieces with words. The flat name is a
    // repository's name only (a name like a family's word is that repository, never the family); one held by two organisations
    // anywhere on the forge is ambiguous and gets no name.
    let family_orgs: BTreeSet<&String> = form_org.values().collect();
    let mut orgs_of_name: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in names
        .forge
        .iter()
        .filter(|r| !skip.contains(&col(r, "org").to_lowercase()))
    {
        let name = col(r, "name").to_lowercase();
        if !name.starts_with('.') {
            orgs_of_name
                .entry(name)
                .or_default()
                .insert(col(r, "org").to_lowercase());
        }
    }
    for (former, org) in &gone {
        orgs_of_name
            .entry(former.clone())
            .or_default()
            .insert(org.clone());
    }
    let mut wiki_names = BTreeMap::new();
    let mut wiki_duplicates = Vec::new();
    for (name, orgs) in &orgs_of_name {
        if !orgs.iter().any(|o| family_orgs.contains(o)) || !is_label(name) {
            continue;
        }
        if orgs.len() > 1 {
            wiki_duplicates.push((
                name.clone(),
                orgs.iter().map(|o| format!("{o}/{name}")).collect(),
            ));
        } else {
            wiki_names.insert(
                name.clone(),
                format!("{}/{name}", orgs.iter().next().unwrap()),
            );
        }
    }
    let mut family_words = BTreeSet::new();
    for f in &names.families {
        let (key, org, word) = (
            col(f, "key").to_lowercase(),
            col(f, "organisation").to_lowercase(),
            col(f, "word").to_lowercase(),
        );
        if !included.contains(&key) || !is_label(&word) {
            continue;
        }
        family_words.insert(word.clone());
        for p in &names.pieces {
            let (repo, pword) = (
                col(p, "repository").to_lowercase(),
                col(p, "word").to_lowercase(),
            );
            if col(p, "key").to_lowercase() != key
                || !is_label(&pword)
                || !named_repos[&org].contains(&repo)
            {
                continue;
            }
            let (name, target) = (format!("{pword}.{word}"), format!("{org}/{repo}"));
            match wiki_names.get(&name) {
                Some(other) if *other != target => problems.push(format!(
                    "the wiki name {name} names two repositories: {other} and {target}"
                )),
                _ => {
                    wiki_names.insert(name, target);
                }
            }
        }
    }
    let knowledge_target = match config.pointer(&format!("/services/{KNOWLEDGE}/target")) {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) if t == "repository" || t == "yard" => Some(t.clone()),
        Some(_) => {
            problems.push(format!(
                "the configuration: services.{KNOWLEDGE}.target is neither \"repository\" nor \"yard\""
            ));
            None
        }
    };
    let mut knowledge_names = match knowledge_target.as_deref() {
        Some("repository") => wiki_names.clone(),
        Some("yard") => yard_pages(names, &included, &named_repos, &wiki_names),
        _ => BTreeMap::new(),
    };
    // Only the repository level: `<family>.knowledge.<domain>` is the family's own view (its design open), so a
    // flat name equal to any family's key or word is no knowledge name, even where that repository has a wiki name.
    for f in &names.families {
        for form in [col(f, "key"), col(f, "word")] {
            knowledge_names.remove(&form.to_lowercase());
        }
    }
    // The moved names: every generated name of a moved tool keeps its name but leads to the new home.
    let (moved, home_of) = moved_homes(
        names,
        &repos_of,
        &gone,
        &repo_names,
        &wiki_names,
        &mut left_out,
        &mut problems,
    );
    if !problems.is_empty() {
        return Err(problems);
    }
    // The `git` folder rule is per repository-level name (the flat maps alone cannot carry the folder).
    // The other services need no per-name rule: the values of the moved names in `wiki_names` (their names)
    // and, for the target `repository`, in `knowledge_names` are overwritten with the new repository, so
    // the flat rules of wiki, releases, packages and knowledge all lead to the new home. Only the
    // `repository` knowledge target follows the tool: target `yard` names the family's yard, not the tool.
    let moved_repo_leads: BTreeMap<String, Home> = repo_names
        .iter()
        .filter_map(|(name, target)| home_of.get(target).map(|home| (name.clone(), home.clone())))
        .collect();
    for (name, target) in wiki_names.clone() {
        if let Some(home) = home_of.get(&target) {
            wiki_names.insert(name, format!("{}/{}", home.0, home.1));
        }
    }
    if knowledge_target.as_deref() == Some("repository") {
        for (name, target) in knowledge_names.clone() {
            if let Some(home) = home_of.get(&target) {
                knowledge_names.insert(name, format!("{}/{}", home.0, home.1));
            }
        }
    }
    // one entry per name and reason (a repository is seen once per form of its family)
    left_out.sort();
    left_out.dedup();
    Ok(Built {
        family_forms: order
            .into_iter()
            .map(|f| (f.clone(), form_org[&f].clone()))
            .collect(),
        repo_names,
        left_out,
        families: included.len(),
        family_words: family_words.into_iter().collect(),
        wiki_names,
        wiki_duplicates,
        knowledge_target,
        knowledge_names,
        skipped: (skip.into_iter().collect(), skipped_repositories),
        moved,
        moved_repo_leads,
    })
}

/// The moved tools whose own repository is no longer on the forge, by former name -> the organisation of their first
/// row's home. Such a tool is still a name: its forwards are those of a repository of that organisation. A `former`
/// that a repository of any organisation still carries, or that is the word of a piece with a name, is not gone.
fn gone_tools(
    names: &Names,
    repos_of: &HashMap<String, BTreeSet<String>>,
    included: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let on_forge: BTreeSet<String> = names
        .forge
        .iter()
        .map(|r| col(r, "name").to_lowercase())
        .collect();
    let org_of: HashMap<String, String> = names
        .families
        .iter()
        .map(|f| {
            (
                col(f, "key").to_lowercase(),
                col(f, "organisation").to_lowercase(),
            )
        })
        .filter(|(key, _)| included.contains(key))
        .collect();
    let words: BTreeSet<String> = names
        .pieces
        .iter()
        .filter(|p| {
            org_of
                .get(&col(p, "key").to_lowercase())
                .and_then(|org| repos_of.get(org))
                .is_some_and(|repos| repos.contains(&col(p, "repository").to_lowercase()))
        })
        .map(|p| col(p, "word").to_lowercase())
        .collect();
    let mut gone = BTreeMap::new();
    for row in &names.moved {
        let former = col(row, "former").to_lowercase();
        if is_label(&former) && !on_forge.contains(&former) && !words.contains(&former) {
            gone.entry(former)
                .or_insert_with(|| col(row, "org").to_lowercase());
        }
    }
    gone
}

/// The rows of `moved.tsv` and the homes they name, against what the render knows. THE GATE for moved names:
/// a row whose chain end is no row of `forge.tsv`, is archived there, or is the moved tool itself; a `former`
/// that a repository or a piece word carries and that still gets no name here (a skipped organisation, no family), that names more
/// than one tool, or that is listed twice; a target given two different homes; a `date` that is no
/// `YYYY-MM-DD` date; an empty `path`; moves forming a loop; or a `forge.tsv` row whose `archived` value
/// (when the column exists) is neither `yes` nor `no` — each refused with the row in the message, exit 1 and
/// nothing written. A home that is itself a moved tool is followed to the end of the chain (the folders
/// joined by `/`); only the end is checked against the forge, archived and self gates, so an archived
/// intermediate (a moved tool's own repository) is expected, and one that is gone from the forge is followed by its
/// name. A tool that is `gone` and whose new organisation has no family here gets no name: left out, not refused.
/// `former` and the new home match
/// case-insensitively (like every other name here); the path keeps its case. The `archived` column is read
/// exactly: `yes` or `no`, lowercase. Returns the `names.json` map (former -> its own row's home) and the
/// `org/repository` of each moved tool -> the end of its chain, for the flattening and the `git` rules.
fn moved_homes(
    names: &Names,
    repos_of: &HashMap<String, BTreeSet<String>>,
    gone: &BTreeMap<String, String>,
    repo_names: &BTreeMap<String, String>,
    wiki_names: &BTreeMap<String, String>,
    left_out: &mut Vec<(String, String)>,
    problems: &mut Vec<String>,
) -> (BTreeMap<String, Home>, BTreeMap<String, Home>) {
    // A `former` the render knows is a left label of a generated name (`<former>.<family form>`, the flat
    // `<former>`, or the letter word of a readable name), so the gate resolves it from the generated maps
    // themselves: a name that is no generated name (excluded family, skipped organisation, left-out piece) is
    // refused as unknown.
    let known: BTreeSet<String> = repo_names
        .keys()
        .chain(wiki_names.keys())
        .filter_map(|name| name.split('.').next().filter(|b| !b.is_empty()))
        .map(str::to_owned)
        .collect();
    if names.forge_has_archived {
        for r in &names.forge {
            let value = col(r, "archived");
            if value != "yes" && value != "no" {
                problems.push(format!(
                    "forge.tsv: {}/{}: the archived value {} is neither yes nor no",
                    col(r, "org").to_lowercase(),
                    col(r, "name").to_lowercase(),
                    py_repr(value)
                ));
            }
        }
    }
    let archived: BTreeSet<String> = names
        .forge
        .iter()
        .filter(|r| col(r, "archived") == "yes")
        .map(|r| {
            format!(
                "{}/{}",
                col(r, "org").to_lowercase(),
                col(r, "name").to_lowercase()
            )
        })
        .collect();
    let mut moved: BTreeMap<String, Home> = BTreeMap::new();
    // The rows that passed the per-row gates, in order.
    let mut rows_accepted: Vec<(String, String, String, String, String, String, String)> =
        Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for row in &names.moved {
        let former = col(row, "former").to_lowercase();
        let org = col(row, "org").to_lowercase();
        let repository = col(row, "repository").to_lowercase();
        let path = col(row, "path").to_owned();
        let date = col(row, "date").to_owned();
        let shown = format!("{former} -> {org}/{repository}/{path}");
        if !is_date(&date) {
            problems.push(format!(
                "moved.tsv: {shown}: the date {date} is no YYYY-MM-DD date"
            ));
            continue;
        }
        if path.is_empty() {
            problems.push(format!("moved.tsv: {shown}: the path is empty"));
            continue;
        }
        // The path goes verbatim into a redirect target of the server configuration: only folder names of
        // letters, digits, `.`, `_` and `-`, joined by single `/`, never `.` or `..`, are taken.
        let plain = path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        });
        if !plain {
            problems.push(format!(
                "moved.tsv: {shown}: the path must be folder names of letters, digits, '.', '_' and '-' joined by '/'"
            ));
            continue;
        }
        if !known.contains(&former) && gone.contains_key(&former) && repos_of.contains_key(&org) {
            left_out.push((
                former,
                format!("the moved tool's new organisation {org} has no family here"),
            ));
            continue;
        }
        if !known.contains(&former) {
            problems.push(format!(
                "moved.tsv: {shown}: {former} is no name the render knows"
            ));
            continue;
        }
        if !seen.insert(former.clone()) {
            problems.push(format!("moved.tsv: {shown}: {former} is listed twice"));
            continue;
        }
        // every generated name whose left label is `former` must name one tool.
        let mut targets: BTreeSet<String> = BTreeSet::new();
        for (name, target) in repo_names.iter().chain(wiki_names.iter()) {
            if name.split('.').next() == Some(former.as_str()) {
                targets.insert(target.clone());
            }
        }
        if targets.len() > 1 {
            problems.push(format!(
                "moved.tsv: {shown}: {former} names more than one target: {}",
                targets.into_iter().collect::<Vec<_>>().join(", ")
            ));
            continue;
        }
        let target = targets.iter().next().cloned().unwrap_or_default();
        rows_accepted.push((former, org, repository, path, date, shown, target));
    }
    // tool (`org/repository`) -> its own row's home, for following a chain. The first row naming a tool
    // wins (a tool with two rows is caught by the two-different-homes refusal below).
    let mut raw_by_tool: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for (_former, org, repository, path, _date, _shown, target) in &rows_accepted {
        if !target.is_empty() {
            raw_by_tool
                .entry(target.clone())
                .or_insert_with(|| (org.clone(), repository.clone(), path.clone()));
        }
    }
    let on_forge = |org: &str, repo: &str| repos_of.get(org).is_some_and(|r| r.contains(repo));
    let mut home_of: BTreeMap<String, Home> = BTreeMap::new();
    let mut loop_reported: BTreeSet<String> = BTreeSet::new();
    for (former, org, repository, path, date, shown, target) in &rows_accepted {
        // Follow the chain from this row's home to its end, collecting the steps in order.
        // `visited` holds the chain elements already named: the former, then each home `org/repository`.
        let mut chain: Vec<String> = vec![former.clone()];
        let mut visited: BTreeSet<String> = BTreeSet::new();
        visited.insert(former.clone());
        let mut end_org = org.clone();
        let mut end_repo = repository.clone();
        let mut end_path = path.clone();
        let mut looped = false;
        loop {
            let home_tool = format!("{end_org}/{end_repo}");
            if chain.len() == 1 && !target.is_empty() && *target == home_tool {
                // The immediate home is the moved tool itself: the self gate, checked before
                // following the chain (a one-step self-move is not reported as a loop).
                problems.push(format!(
                    "moved.tsv: {shown}: {end_org}/{end_repo} is the moved tool itself"
                ));
                looped = true;
                break;
            }
            if !visited.insert(home_tool.clone()) {
                // A loop: report the whole chain in order, once per loop. The cycle elements are
                // `chain[1..]` plus the repeated closing element; two rotations of the same cycle
                // (the rows that start at different points of one loop) share one key: the sorted
                // cycle elements joined.
                chain.push(home_tool);
                let cycle: Vec<String> = chain[1..].to_vec();
                let mut key_parts = cycle.clone();
                key_parts.sort();
                key_parts.dedup();
                let key = key_parts.join(" -> ");
                if loop_reported.insert(key) {
                    problems.push(format!(
                        "moved.tsv: {}: the moves form a loop",
                        chain.join(" -> ")
                    ));
                }
                looped = true;
                break;
            }
            chain.push(home_tool.clone());
            // A home that is gone from the forge is a moved tool itself, now named in its new organisation.
            let next = raw_by_tool.get(&home_tool).or_else(|| {
                let org = gone
                    .get(&end_repo)
                    .filter(|_| !on_forge(&end_org, &end_repo))?;
                raw_by_tool.get(&format!("{org}/{end_repo}"))
            });
            match next {
                Some((next_org, next_repo, next_path)) => {
                    end_path = format!("{next_path}/{end_path}");
                    end_org = next_org.clone();
                    end_repo = next_repo.clone();
                }
                None => break,
            }
        }
        if looped {
            continue;
        }
        let end_tool = format!("{end_org}/{end_repo}");
        if !on_forge(&end_org, &end_repo) {
            problems.push(format!(
                "moved.tsv: {shown}: {end_org}/{end_repo} is no repository on the forge"
            ));
            continue;
        }
        if !target.is_empty() && *target == end_tool {
            problems.push(format!(
                "moved.tsv: {shown}: {end_org}/{end_repo} is the moved tool itself"
            ));
            continue;
        }
        if archived.contains(&end_tool) {
            problems.push(format!(
                "moved.tsv: {shown}: {end_org}/{end_repo} is archived on the forge"
            ));
            continue;
        }
        let own_home = (org.clone(), repository.clone(), path.clone(), date.clone());
        let end_home = (
            end_org.clone(),
            end_repo.clone(),
            end_path.clone(),
            date.clone(),
        );
        if !target.is_empty() {
            if let Some(other) = home_of.get(target) {
                if *other != end_home {
                    problems.push(format!(
                        "moved.tsv: {shown}: {target} is given two different homes: {}/{} and {}/{}",
                        other.0, other.1, end_org, end_repo
                    ));
                    continue;
                }
            }
            home_of.insert(target.clone(), end_home);
        }
        moved.insert(former.clone(), own_home);
    }
    (moved, home_of)
}

/// The knowledge pages for the target `yard`: each wiki name -> the yard of its repository's family (the family's piece with the word
/// `yard`). A repository's family is the family it is a piece of, else the one family of its organisation; a name whose repository
/// has no single family, or whose family has no yard on the forge, gets no knowledge name.
fn yard_pages(
    names: &Names,
    included: &BTreeSet<String>,
    repos_of: &HashMap<String, BTreeSet<String>>,
    wiki_names: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut org_of: HashMap<String, String> = HashMap::new();
    let mut families_of_org: HashMap<String, BTreeSet<String>> = HashMap::new();
    for f in &names.families {
        let (key, org) = (
            col(f, "key").to_lowercase(),
            col(f, "organisation").to_lowercase(),
        );
        if included.contains(&key) {
            families_of_org
                .entry(org.clone())
                .or_default()
                .insert(key.clone());
            org_of.insert(key, org);
        }
    }
    let mut family_of: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut yard_of: HashMap<String, String> = HashMap::new();
    for p in &names.pieces {
        let (key, repo) = (
            col(p, "key").to_lowercase(),
            col(p, "repository").to_lowercase(),
        );
        let Some(org) = org_of.get(&key) else {
            continue;
        };
        if !repos_of.get(org).is_some_and(|r| r.contains(&repo)) {
            continue;
        }
        let path = format!("{org}/{repo}");
        family_of
            .entry(path.clone())
            .or_default()
            .insert(key.clone());
        if col(p, "word").to_lowercase() == "yard" {
            yard_of.insert(key, path);
        }
    }
    let mut out = BTreeMap::new();
    for (name, path) in wiki_names {
        let keys = family_of.get(path).cloned().unwrap_or_else(|| {
            let org = path.split('/').next().unwrap_or("");
            families_of_org.get(org).cloned().unwrap_or_default()
        });
        if keys.len() != 1 {
            continue;
        }
        if let Some(yard) = keys.iter().next().and_then(|k| yard_of.get(k)) {
            out.insert(name.clone(), yard.clone());
        }
    }
    out
}

/// The enabled (service, domain) pairs, service-major.
fn enabled(config: &Value) -> Vec<(&'static str, &'static str)> {
    let truthy = |v: &Value| match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    };
    let mut out = Vec::new();
    for page in &PAGES {
        for domain in DOMAINS {
            let on = config
                .pointer(&format!("/services/{}/{domain}", page.service))
                .is_some_and(truthy);
            if on {
                out.push((page.service, domain));
            }
        }
    }
    for service in OWN {
        for domain in DOMAINS {
            if config
                .pointer(&format!("/services/{service}/{domain}"))
                .is_some_and(truthy)
            {
                out.push((service, domain));
            }
        }
    }
    out
}

fn text<'a>(config: &'a Value, pointer: &str) -> std::result::Result<&'a str, String> {
    config
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| {
            format!(
                "the configuration: {} is missing or no text",
                pointer.trim_start_matches('/').replace('/', ".")
            )
        })
}

fn render_conf(
    config: &Value,
    built: &Built,
    on: &[(&str, &str)],
) -> std::result::Result<String, String> {
    if on.is_empty() {
        // The maps name variables only the server defines: with every service switched off there is nothing at all.
        return Ok("# GENERATED by `cfrg forwards render`; do not edit.\n# every service is switched off: no forwards\n".to_owned());
    }
    let forge = text(config, "/forge")?.trim_end_matches('/');
    let upstream = text(config, "/signon/upstream")?;
    let resolver = text(config, "/signon/resolver")?;
    let mut l: Vec<String> = Vec::new();
    l.extend([
        "# GENERATED by `cfrg forwards render` from the names repository and the forwards configuration; do not edit.",
        "# The forwards of the name tree: every name answers only after single sign-on, then with a redirect to its forge page.",
        "",
        "# the part of the host before the service, as the server below captures it -> the repository or the organisation",
        "map $fwd_sub $fwd_repo {",
        "    default \"\";",
    ].map(str::to_owned));
    for (k, v) in &built.repo_names {
        l.push(format!("    {} {};", quote(k), quote(v)));
    }
    l.push("}".to_owned());
    l.push("map $fwd_sub $fwd_org {".to_owned());
    l.push("    default \"\";".to_owned());
    let mut forms = built.family_forms.clone();
    forms.sort();
    for (k, v) in &forms {
        l.push(format!("    {} {};", quote(k), quote(v)));
    }
    l.push("}".to_owned());
    // the services on the wiki's names: any of them switched on writes the map of those names
    let named_on: Vec<(&str, &str)> = NAMED
        .into_iter()
        .filter(|(n, _)| on.iter().any(|(s, _)| s == n))
        .collect();
    let packages_on = on.iter().any(|(s, _)| *s == PACKAGES);
    let knowledge_on = on.iter().any(|(s, _)| *s == KNOWLEDGE);
    if knowledge_on {
        let target = built.knowledge_target.as_deref().unwrap_or("");
        l.extend(
            [
                "",
                &format!("# the knowledge forward (target: {target}): the captured part (a repository, or <letter word>.<family word>) -> the"),
                "# repository of its page; its own map, so a knowledge name is never a family",
                "map $fwd_sub $fwd_knowledge {",
                "    default \"\";",
            ]
            .map(str::to_owned),
        );
        for (k, v) in &built.knowledge_names {
            l.push(format!("    {} {};", quote(k), quote(v)));
        }
        l.push("}".to_owned());
        l.push("map \"$fwd_svc|$fwd_knowledge\" $fwd_kbase {".to_owned());
        l.push("    default \"\";".to_owned());
        l.push(format!(
            "    \"~^{KNOWLEDGE}\\|(?<fwd_r_{KNOWLEDGE}>.+)$\" \"{forge}/$fwd_r_{KNOWLEDGE}\";"
        ));
        l.push("}".to_owned());
    }
    if !named_on.is_empty() {
        l.extend(
            [
                "",
                "# the wiki forward: the captured part (a repository, or <letter word>.<family word>) -> the repository; its own map, so a",
                "# wiki name is never a family",
                "map $fwd_sub $fwd_wiki {",
                "    default \"\";",
            ]
            .map(str::to_owned),
        );
        for (k, v) in &built.wiki_names {
            l.push(format!("    {} {};", quote(k), quote(v)));
        }
        l.push("}".to_owned());
        l.push("map \"$fwd_svc|$fwd_wiki\" $fwd_wbase {".to_owned());
        l.push(
            if knowledge_on {
                "    default $fwd_kbase;"
            } else {
                "    default \"\";"
            }
            .to_owned(),
        );
        // releases and packages take the same names (the wiki's map), each to its own page below the repository
        for (service, page) in &named_on {
            l.push(format!(
                "    \"~^{service}\\|(?<fwd_r_{service}>.+)$\" \"{forge}/$fwd_r_{service}{page}\";"
            ));
        }
        l.push("}".to_owned());
    }
    l.extend(
        [
            "",
            "# service, repository, organisation, the captured part -> the forge page (empty: no such name, 404 after sign-in)",
            "map \"$fwd_svc|$fwd_repo|$fwd_org|$fwd_sub\" $fwd_base {",
        ]
        .map(str::to_owned),
    );
    // wiki and knowledge have no rule here: their pages come from their own maps
    l.push(
        if !named_on.is_empty() {
            "    default $fwd_wbase;"
        } else if knowledge_on {
            "    default $fwd_kbase;"
        } else {
            "    default \"\";"
        }
        .to_owned(),
    );
    // only the services switched on in some domain: a switched-off service renders nothing
    for page in PAGES
        .iter()
        .filter(|p| on.iter().any(|(s, _)| *s == p.service))
    {
        let s = page.service;
        // a moved name keeps its name but leads to the new home: per name, before the flat rule (`git` to the
        // folder in the new repository; the other services to the same page of the new repository)
        for (name, home) in &built.moved_repo_leads {
            let (org, repository, path, _) = home;
            if s == "git" {
                l.push(format!(
                    "    \"~^{s}\\|[^|]+\\|\\|{}$\" \"{forge}/{org}/{repository}/src/branch/main/{path}\";",
                    re_escape(name)
                ));
            } else {
                let suffix = page.repository.trim_start_matches("/{repo}");
                l.push(format!(
                    "    \"~^{s}\\|[^|]+\\|\\|{}$\" \"{forge}/{org}/{repository}{suffix}\";",
                    re_escape(name)
                ));
            }
        }
        let repo = page.repository.replace("{repo}", &format!("$fwd_r_{s}"));
        l.push(format!(
            "    \"~^{s}\\|(?<fwd_r_{s}>[^|]+)\\|\" \"{forge}{repo}\";"
        ));
        if let Some(family) = page.family {
            let org = family.replace("{org}", &format!("$fwd_o_{s}"));
            l.push(format!(
                "    \"~^{s}\\|\\|(?<fwd_o_{s}>[^|]+)\\|\" \"{forge}{org}\";"
            ));
        }
        if let Some(level) = page.service_level {
            l.push(format!("    \"{s}|||\" \"{forge}{level}\";"));
        }
    }
    if packages_on {
        // the family level of packages (a family key or word): the organisation's packages page; before the wiki's names (the default)
        l.push(format!(
            "    \"~^{PACKAGES}\\|[^|]*\\|(?<fwd_o_{PACKAGES}>[^|]+)\\|\" \"{forge}/$fwd_o_{PACKAGES}/-/packages\";"
        ));
    }
    l.extend(
        [
            "}",
            "map $request_uri $fwd_rest {",
            "    \"/\" \"\";",
            "    default $request_uri;",
            "}",
            "",
            "map $ssl_server_name $fwd_cert {",
            "    default \"none\";",
        ]
        .map(str::to_owned),
    );
    for (service, domain) in on {
        let d = re_escape(domain);
        // wiki and knowledge: a name below the service only, never the bare name
        let below = if OWN.contains(service) {
            "[a-z0-9.-]+\\."
        } else {
            "(?:[a-z0-9.-]+\\.)?"
        };
        l.push(format!(
            "    \"~^{below}{service}\\.{d}$\" \"{}\";",
            certificate_name(service, domain)
        ));
    }
    l.push("}".to_owned());
    l.push(String::new());
    let mut alternatives: Vec<(&str, Vec<&str>)> = Vec::new();
    for (service, domain) in on.iter().filter(|(s, _)| !OWN.contains(s)) {
        match alternatives.iter_mut().find(|(d, _)| d == domain) {
            Some((_, services)) => services.push(service),
            None => alternatives.push((domain, vec![service])),
        }
    }
    let mut names: Vec<String> = alternatives
        .iter()
        .map(|(domain, services)| {
            format!(
                "    server_name \"~^(?:(?<fwd_sub>[a-z0-9.-]+)\\.)?(?<fwd_svc>{})\\.{}$\";",
                services.join("|"),
                re_escape(domain)
            )
        })
        .collect();
    // wiki and knowledge: one label (a repository) or two (letter word, family word) below it, and nothing at the service itself
    names.extend(on.iter().filter(|(s, _)| OWN.contains(s)).map(|(service, domain)| {
        format!(
            "    server_name \"~^(?<fwd_sub>[a-z0-9-]+(?:\\.[a-z0-9-]+)?)\\.(?<fwd_svc>{service})\\.{}$\";",
            re_escape(domain)
        )
    }));
    // Plain HTTP: to HTTPS, as every other name of the edge.
    l.extend(["server {", "    listen 80;", "    listen [::]:80;"].map(str::to_owned));
    l.extend(names.iter().cloned());
    l.extend(
        [
            "    location / { return 301 https://$host$request_uri; }",
            "}",
            "",
            "server {",
            "    listen 127.0.0.1:8443 ssl proxy_protocol;",
            "    set_real_ip_from 127.0.0.1;",
            "    real_ip_header proxy_protocol;",
            "    http2 on;",
        ]
        .map(str::to_owned),
    );
    l.extend(names);
    l.push("    ssl_certificate /tls-fwd/$fwd_cert/tls.crt;".to_owned());
    l.push("    ssl_certificate_key /tls-fwd/$fwd_cert/tls.key;".to_owned());
    l.push(format!("    resolver {resolver} valid=300s ipv6=off;"));
    l.push(format!("    set $fwd_signon {upstream};"));
    l.extend(
        [
            "    root /var/empty;",
            "    # the check of the gate: 202 with a session, 401 without; never reachable from outside",
            "    location = /oauth2/auth {",
            "        internal;",
            "        proxy_pass $fwd_signon;",
            "        proxy_pass_request_body off;",
            "        proxy_set_header Content-Length \"\";",
            "        proxy_set_header Host $host;",
            "        proxy_set_header X-Forwarded-Host $host;",
            "        proxy_set_header X-Forwarded-Proto https;",
            "        proxy_set_header X-Forwarded-Uri $request_uri;",
            "    }",
            "    # sign-in start, callback, sign-out: the sign-on helper itself",
            "    location ^~ /oauth2/ {",
            "        proxy_pass $fwd_signon;",
            "        proxy_set_header Host $host;",
            "        proxy_set_header X-Forwarded-Host $host;",
            "        proxy_set_header X-Forwarded-Proto https;",
            "        proxy_set_header X-Real-IP $remote_addr;",
            "    }",
            "    location @fwd_signin {",
            "        return 302 https://$host/oauth2/start?rd=https://$host$request_uri;",
            "    }",
            "    # every other path: the gate first (access phase), then the redirect in a named location (after it), so a known and an",
            "    # unknown name answer the same until signed in",
            "    location / {",
            "        auth_request /oauth2/auth;",
            "        error_page 401 = @fwd_signin;",
            "        try_files /.fwd-never-a-file @fwd_go;",
            "    }",
            "    location @fwd_go {",
            "        if ($fwd_base = \"\") { return 404; }",
            "        return 302 $fwd_base$fwd_rest;",
            "    }",
            "}",
        ]
        .map(str::to_owned),
    );
    Ok(l.join("\n") + "\n")
}

/// What a service's certificate on a domain is called, here (`fwd-<this>`), in the map of the server and in the folder the edge mounts it at
/// (`/tls-fwd/<this>`): the service alone on corbet.ch, any other domain behind it. The owner, 2027-01-01: nothing of ours ends in the public
/// domain's name any more. An installation that changes these names mounts the new ones beside the old first: the map follows at once, the
/// certificates do not.
fn certificate_name(service: &str, domain: &str) -> String {
    if domain == "corbet.ch" {
        service.to_owned()
    } else {
        format!("{service}-{}", domain.replace('.', "-"))
    }
}

/// The ClusterIssuer of each domain's certificates: `issuers` of the configuration, else Let's Encrypt (DNS-01) for corbet.ch and none
/// for corbet.internal. A domain without an issuer gets no certificate (its server needs one from elsewhere).
fn issuer<'a>(config: &'a Value, domain: &str) -> std::result::Result<Option<&'a str>, String> {
    match config.pointer(&format!(
        "/issuers/{}",
        domain.replace('~', "~0").replace('/', "~1")
    )) {
        Some(Value::String(name)) if !name.is_empty() => Ok(Some(name)),
        Some(_) => Err(format!(
            "the configuration: issuers.{domain} is no issuer name"
        )),
        None if domain == "corbet.ch" => Ok(Some("letsencrypt-dns01")),
        None => Ok(None),
    }
}

fn render_certificates(
    config: &Value,
    built: &Built,
    on: &[(&str, &str)],
) -> std::result::Result<String, String> {
    let mut docs = vec![
        "# GENERATED by `cfrg forwards render`; do not edit. One certificate per service and domain that has an issuer: the service, its family level and the repository level of every family form (a wildcard per family form)."
            .to_owned(),
    ];
    let mut forms: Vec<&str> = built.family_forms.iter().map(|(f, _)| f.as_str()).collect();
    forms.sort_unstable();
    for (service, domain) in on {
        let Some(issuer) = issuer(config, domain)? else {
            continue;
        };
        let mut names = Vec::new();
        // the bare service name only where it has a page (issues, prs, milestones; not git, releases, packages, wiki, knowledge)
        if PAGES
            .iter()
            .any(|p| p.service == *service && p.service_level.is_some())
        {
            names.push(format!("{service}.{domain}"));
        }
        names.push(format!("*.{service}.{domain}"));
        if OWN.contains(service) {
            // the readable names end in a family's word; the keys and the family level have no wiki or knowledge name
            names.extend(
                built
                    .family_words
                    .iter()
                    .map(|w| format!("*.{w}.{service}.{domain}")),
            );
        } else {
            names.extend(forms.iter().map(|f| format!("*.{f}.{service}.{domain}")));
        }
        if names.len() > CERTIFICATE_NAMES {
            return Err(format!(
                "{service}.{domain}: {} names, more than one certificate holds ({CERTIFICATE_NAMES})",
                names.len()
            ));
        }
        let name = format!("fwd-{}", certificate_name(service, domain));
        let mut doc = vec![
            "apiVersion: cert-manager.io/v1".to_owned(),
            "kind: Certificate".to_owned(),
            "metadata:".to_owned(),
            format!("  name: {name}"),
            "spec:".to_owned(),
            format!("  secretName: {name}-tls"),
        ];
        // An issuer of the configuration is a private CA whose signing roles require a common name (OpenBao: "the common_name
        // field is required"); the first name is it. The default public issuer needs none, so its certificates stay as they are.
        if config
            .pointer(&format!(
                "/issuers/{}",
                domain.replace('~', "~0").replace('/', "~1")
            ))
            .is_some()
        {
            if names[0].len() > 64 {
                return Err(format!("{}: too long for a common name (64)", names[0]));
            }
            doc.push(format!("  commonName: {}", quote(&names[0])));
        }
        doc.push("  dnsNames:".to_owned());
        doc.extend(names.iter().map(|n| format!("    - {}", quote(n))));
        doc.push(format!(
            "  issuerRef: {{name: {issuer}, kind: ClusterIssuer}}"
        ));
        docs.push(doc.join("\n"));
    }
    Ok(docs.join("\n---\n") + "\n")
}

/// `names.json` as Python's `json.dump(indent=2, sort_keys=True)` writes it: ASCII only, a final newline.
fn render_summary(built: &Built, on: &[(&str, &str)]) -> std::result::Result<String, String> {
    let mut forms: Vec<&str> = built.family_forms.iter().map(|(f, _)| f.as_str()).collect();
    forms.sort_unstable();
    // Keys are written in sorted order, so the layout holds with or without serde_json's preserve_order.
    let mut summary = json!({
        "enabled": on.iter().map(|(s, d)| format!("{s}.{d}")).collect::<Vec<_>>(),
        "families": built.families,
        "family_forms": forms,
        "left_out": built.left_out.iter().map(|(n, w)| json!({"name": n, "why": w})).collect::<Vec<_>>(),
        "repository_names": built.repo_names.len(),
    });
    if !built.skipped.0.is_empty() {
        summary["skipped"] =
            json!({"organisations": built.skipped.0, "repositories": built.skipped.1});
    }
    if !built.moved.is_empty() {
        summary["moved"] = json!(built
            .moved
            .iter()
            .map(|(former, (org, repository, path, date))| json!({
                "former": former,
                "org": org,
                "repository": repository,
                "path": path,
                "date": date,
            }))
            .collect::<Vec<_>>());
    }
    if on.iter().any(|(s, _)| NAMED.iter().any(|(n, _)| s == n)) {
        // the names below wiki.<domain> (and releases, packages) (the resolver answers exactly these) and the ambiguous ones
        summary["wiki_names"] = json!(built.wiki_names.keys().collect::<Vec<_>>());
        summary["wiki_duplicates"] = json!(built
            .wiki_duplicates
            .iter()
            .map(|(n, r)| json!({"name": n, "repositories": r}))
            .collect::<Vec<_>>());
    }
    if on.iter().any(|(s, _)| *s == KNOWLEDGE) {
        // the names below knowledge.<domain> (the resolver answers exactly these) and the page they lead to
        summary["knowledge_names"] = json!(built.knowledge_names.keys().collect::<Vec<_>>());
        summary["knowledge_target"] = json!(built.knowledge_target);
    }
    let pretty = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
    let mut out = String::with_capacity(pretty.len() + 1);
    for c in pretty.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out.push('\n');
    Ok(out)
}

/// The three rendered files.
pub struct Rendered {
    conf: String,
    certificates: String,
    names_json: String,
}

/// Everything, or the list of problems: nothing is written here.
pub fn render(names_dir: &Path, config: &Value) -> std::result::Result<Rendered, Vec<String>> {
    let names = read_names(names_dir)?;
    let built = build(&names, config)?;
    let on = enabled(config);
    if on.iter().any(|(s, _)| *s == KNOWLEDGE) && built.knowledge_target.is_none() {
        return Err(vec![format!(
            "the configuration: services.{KNOWLEDGE} is switched on without a target (\"repository\" or \"yard\")"
        )]);
    }
    let one = |r: std::result::Result<String, String>| r.map_err(|e| vec![e]);
    Ok(Rendered {
        conf: one(render_conf(config, &built, &on))?,
        certificates: one(render_certificates(config, &built, &on))?,
        names_json: one(render_summary(&built, &on))?,
    })
}

/// The exit code: 0 written, 1 refused (stderr names every problem, nothing written).
pub fn run(options: Options) -> Result<u8> {
    let Action::Render { names, config, out } = options.action;
    let refused = |problems: Vec<String>| {
        eprintln!("forwards: the set is refused:\n{}", problems.join("\n"));
        1
    };
    let config: Value = match fs::read(&config)
        .map_err(|e| format!("{}: cannot read: {e}", config.display()))
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", config.display())))
    {
        Ok(value) => value,
        Err(problem) => return Ok(refused(vec![problem])),
    };
    let rendered = match render(&names, &config) {
        Ok(rendered) => rendered,
        Err(problems) => return Ok(refused(problems)),
    };
    fs::create_dir_all(&out)?;
    fs::write(out.join("forwards.conf"), rendered.conf)?;
    fs::write(out.join("certificates.yaml"), rendered.certificates)?;
    fs::write(out.join("names.json"), rendered.names_json)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn fixture(families: &str, pieces: &str, forge: &str) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        let put = |file: &str, head: &str, body: &str| {
            fs::write(dir.path().join(file), format!("{head}\n{body}")).unwrap();
        };
        put("families.tsv", "key\torganisation\tword", families);
        put("pieces.tsv", "key\tletter\trepository\tword", pieces);
        put("forge.tsv", "org\tname\tnote", forge);
        dir
    }

    fn config() -> Value {
        json!({
            "forge": "https://forge.example/",
            "services": {
                "git": {"corbet.ch": true, "corbet.internal": true},
                "issues": {"corbet.ch": true, "corbet.internal": true},
                "prs": {"corbet.ch": true, "corbet.internal": true},
                "milestones": {"corbet.ch": true, "corbet.internal": true},
            },
            "families": "all",
            "signon": {"upstream": "http://signon:4180", "resolver": "10.0.0.1"},
        })
    }

    fn refused(dir: &TempDir, config: &Value) -> Vec<String> {
        render(dir.path(), config)
            .err()
            .expect("the set is refused")
    }

    #[test]
    fn releases_and_packages_take_the_wiki_names_and_packages_its_family_level() {
        // family x (organisation acme, word widgets); repository app, piece a with the letter word agent: flat `app`, readable `agent.widgets`
        let dir = fixture("x\tacme\twidgets\n", "x\ta\tapp\tagent\n", "acme\tapp\t\n");
        let mut c = config();
        c["services"]["releases"] = json!({"corbet.ch": true, "corbet.internal": false});
        c["services"]["packages"] = json!({"corbet.ch": true, "corbet.internal": false});
        let out = render(dir.path(), &c).unwrap();
        let conf = &out.conf;
        assert!(
            conf.contains("map $fwd_sub $fwd_wiki {"),
            "the wiki's names, though the wiki is off"
        );
        assert!(conf.contains("    \"app\" \"acme/app\";"));
        assert!(conf.contains("    \"agent.widgets\" \"acme/app\";"));
        assert!(conf.contains("\"~^releases\\|(?<fwd_r_releases>.+)$\" \"https://forge.example/$fwd_r_releases/releases\";"));
        assert!(conf.contains("\"~^packages\\|(?<fwd_r_packages>.+)$\" \"https://forge.example/$fwd_r_packages/packages\";"));
        assert!(conf.contains("\"~^packages\\|[^|]*\\|(?<fwd_o_packages>[^|]+)\\|\" \"https://forge.example/$fwd_o_packages/-/packages\";"));
        assert!(!conf.contains("~^wiki\\|"), "the wiki itself stays off");
        assert!(
            !conf.contains("fwd_o_releases"),
            "a family has no releases page"
        );
        assert!(conf.contains("(?<fwd_svc>releases)\\.corbet\\.ch$"));
        assert!(
            !conf.contains("(?<fwd_svc>releases)\\.corbet\\.internal$"),
            "a switched-off domain has no server name"
        );
        let certs = &out.certificates;
        assert!(
            certs.contains("  name: fwd-releases\n")
                && certs.contains("  secretName: fwd-packages-tls\n")
        );
        assert!(
            certs.contains("\"*.widgets.releases.corbet.ch\""),
            "the readable names end in the family word"
        );
        assert!(
            !certs.contains("\"releases.corbet.ch\"") && !certs.contains("\"packages.corbet.ch\""),
            "nothing at the bare name"
        );
        assert!(!certs.contains("fwd-releases-corbet-internal"));
        assert!(
            out.names_json.contains("\"wiki_names\""),
            "the resolver's list of names"
        );
    }

    #[test]
    fn a_word_that_is_another_repository_is_refused() {
        let dir = fixture("x\tacme\tword\n", "x\ta\tc\tb\n", "acme\tb\t\nacme\tc\t\n");
        // the piece word "b" names repository c, but acme/b exists under its own name
        assert_eq!(
            refused(&dir, &config()),
            [
                "b.x names two repositories: acme/b and acme/c",
                "b.word names two repositories: acme/b and acme/c",
            ]
        );
    }

    #[test]
    fn a_family_form_naming_two_organisations_is_refused() {
        let dir = fixture("x\tone\tw\ny\ttwo\tw\n", "", "one\ta\t\ntwo\tb\t\n");
        assert_eq!(
            refused(&dir, &config()),
            ["the family form w names two organisations: one and two"]
        );
    }

    #[test]
    fn an_organisation_without_repositories_is_refused() {
        let dir = fixture("x\tghost\t\n", "", "one\ta\t\n");
        assert_eq!(
            refused(&dir, &config()),
            ["family x: its organisation ghost has no repository on the forge"]
        );
    }

    #[test]
    fn a_piece_without_its_repository_is_left_out() {
        let dir = fixture("x\tacme\tword\n", "x\ta\tmissing\tnew\n", "acme\tapp\t\n");
        let out = render(dir.path(), &config()).unwrap();
        assert!(out.names_json.contains("\"name\": \"new.x\""));
        assert!(out
            .names_json
            .contains("the piece missing is not on the forge in acme"));
        assert!(out.conf.contains("\"app.x\" \"acme/app\";"));
        assert!(!out.conf.contains("\"new.x\""));
    }

    #[test]
    fn the_path_is_kept() {
        let dir = fixture("x\tacme\t\n", "", "acme\tapp\t\n");
        let conf = render(dir.path(), &config()).unwrap().conf;
        assert!(conf.contains(
            "map $request_uri $fwd_rest {\n    \"/\" \"\";\n    default $request_uri;\n}"
        ));
        assert!(conf.contains("return 302 $fwd_base$fwd_rest;"));
        assert!(conf.contains("\"~^issues\\|(?<fwd_r_issues>[^|]+)\\|\" \"https://forge.example/$fwd_r_issues/issues\";"));
    }

    #[test]
    fn a_switched_off_service_leaves_server_name_and_certificates() {
        let dir = fixture("x\tacme\t\n", "", "acme\tapp\t\n");
        let mut c = config();
        c["services"]["issues"]["corbet.internal"] = json!(false);
        c["services"]["prs"]["corbet.ch"] = json!(false);
        let out = render(dir.path(), &c).unwrap();
        assert!(out
            .conf
            .contains("(?<fwd_svc>git|prs|milestones)\\.corbet\\.internal$"));
        assert!(out
            .conf
            .contains("(?<fwd_svc>git|issues|milestones)\\.corbet\\.ch$"));
        assert!(!out.conf.contains("issues-corbet-internal"));
        assert!(!out.conf.contains("\"prs\";"));
        assert!(out.conf.contains("\"issues\";"));
        assert!(!out.certificates.contains("fwd-prs"));
        assert!(out.certificates.contains("name: fwd-issues\n"));
        assert!(out.names_json.contains("\"issues.corbet.ch\""));
        assert!(!out.names_json.contains("prs.corbet.ch"));
    }

    #[test]
    fn a_domain_gets_certificates_only_from_its_issuer() {
        let dir = fixture("x\tacme\t\n", "", "acme\tapp\t\n");
        let out = render(dir.path(), &config()).unwrap();
        assert!(out
            .certificates
            .contains("issuerRef: {name: letsencrypt-dns01, kind: ClusterIssuer}"));
        assert!(!out.certificates.contains("corbet-internal"));
        let mut c = config();
        c["issuers"] = json!({"corbet.internal": "inside-ca"});
        let out = render(dir.path(), &c).unwrap();
        assert!(out
            .certificates
            .contains("name: fwd-issues-corbet-internal\n"));
        assert!(out
            .certificates
            .contains("- \"*.x.issues.corbet.internal\""));
        assert!(out
            .certificates
            .contains("issuerRef: {name: inside-ca, kind: ClusterIssuer}"));
        // the private CA's certificates carry a common name, the public ones none
        assert!(out
            .certificates
            .contains("secretName: fwd-issues-corbet-internal-tls\n  commonName: \"issues.corbet.internal\"\n"));
        assert!(out.certificates.contains(
            "secretName: fwd-git-corbet-internal-tls\n  commonName: \"*.git.corbet.internal\"\n"
        ));
        assert!(!out
            .certificates
            .contains("commonName: \"issues.corbet.ch\""));
        assert!(out
            .certificates
            .contains("issuerRef: {name: letsencrypt-dns01, kind: ClusterIssuer}"));
        assert!(!out.certificates.contains("- \"git.corbet.internal\""));
        c["issuers"] = json!({"corbet.internal": 7});
        assert!(refused(&dir, &c)
            .iter()
            .any(|p| p.contains("issuers.corbet.internal")));
    }

    #[test]
    fn the_wiki_is_flat_and_readable_never_a_family() {
        let dir = fixture(
            "x\tacme\tdesign\ny\tother\tlibre\n",
            "x\tw\tacmew\tweb\n",
            "acme\tacmew\t\nacme\tdesign\t\nacme\tcqlt\t\nother\tcqlt\t\nother\tsolo\t\nacme\t.github\t\nnone\tstray\t\n",
        );
        let mut c = config();
        c["services"]["wiki"] = json!({"corbet.ch": true, "corbet.internal": true});
        let out = render(dir.path(), &c).unwrap();
        let wiki_map = out
            .conf
            .split("map $fwd_sub $fwd_wiki {")
            .nth(1)
            .unwrap()
            .split('}')
            .next()
            .unwrap();
        // flat: a repository; a repository named like a family's word is that repository; readable: letter word, family word
        for line in [
            "\"acmew\" \"acme/acmew\";",
            "\"design\" \"acme/design\";",
            "\"solo\" \"other/solo\";",
            "\"web.design\" \"acme/acmew\";",
        ] {
            assert!(wiki_map.contains(line), "{line}");
        }
        // no family level, no keys, no duplicate, no profile, nothing outside the families
        for absent in [
            "\"x\"",
            "\"y\"",
            "\"libre\"",
            "\"web.x\"",
            "cqlt",
            ".github",
            "stray",
        ] {
            assert!(!wiki_map.contains(absent), "{absent}");
        }
        assert!(out.names_json.contains("\"name\": \"cqlt\""));
        assert!(out.names_json.contains("\"acme/cqlt\""));
        assert!(out.names_json.contains("\"other/cqlt\""));
        assert!(out.conf.contains(
            "\"~^wiki\\|(?<fwd_r_wiki>.+)$\" \"https://forge.example/$fwd_r_wiki/wiki\";"
        ));
        assert!(out.conf.contains("    default $fwd_wbase;"));
        // the bare name answers nothing: the server and the certificate need a label below wiki
        assert!(out.conf.contains("server_name \"~^(?<fwd_sub>[a-z0-9-]+(?:\\.[a-z0-9-]+)?)\\.(?<fwd_svc>wiki)\\.corbet\\.ch$\";"));
        assert!(out
            .conf
            .contains("\"~^[a-z0-9.-]+\\.wiki\\.corbet\\.ch$\" \"wiki\";"));
        assert!(!out.conf.contains("|wiki)"));
        assert!(out.certificates.contains("- \"*.wiki.corbet.ch\""));
        assert!(out.certificates.contains("- \"*.design.wiki.corbet.ch\""));
        assert!(out.certificates.contains("- \"*.libre.wiki.corbet.ch\""));
        assert!(!out.certificates.contains("- \"wiki.corbet.ch\""));
        assert!(!out.certificates.contains("*.x.wiki"));
        // switched off: nothing of it
        let off = render(dir.path(), &config()).unwrap();
        assert!(!off.conf.contains("fwd_wiki") && !off.names_json.contains("wiki"));
    }

    #[test]
    fn knowledge_has_the_wiki_names_and_a_page_by_its_target() {
        // two families in one organisation (dev, ops) and one alone (x); yards: dev's and x's, ops has none
        let dir = fixture(
            "x\tacme\tdesign\ndev\tshared\tbuild\nops\tshared\trun\n",
            "x\tw\tacmew\tweb\nx\ty\tacmey\tyard\ndev\tt\tdevt\ttool\ndev\ty\tdevy\tyard\nops\tb\topsb\tbook\n",
            "acme\tacmew\t\nacme\tacmey\t\nacme\tloose\t\nacme\tdesign\t\nshared\tdevt\t\nshared\tdevy\t\nshared\topsb\t\nshared\tloose2\t\n",
        );
        let mut c = config();
        c["services"]["knowledge"] = json!({"corbet.ch": true, "corbet.internal": true});
        // switched on without a target: refused
        assert_eq!(
            refused(&dir, &c),
            ["the configuration: services.knowledge is switched on without a target (\"repository\" or \"yard\")"]
        );
        c["services"]["knowledge"]["target"] = json!("elsewhere");
        assert!(refused(&dir, &c)[0].contains("is neither \"repository\" nor \"yard\""));
        let map = |conf: &str| {
            conf.split("map $fwd_sub $fwd_knowledge {")
                .nth(1)
                .unwrap()
                .split('}')
                .next()
                .unwrap()
                .to_owned()
        };
        // repository: each name leads to its repository
        c["services"]["knowledge"]["target"] = json!("repository");
        let out = render(dir.path(), &c).unwrap();
        let m = map(&out.conf);
        for line in [
            "\"acmew\" \"acme/acmew\";",
            "\"web.design\" \"acme/acmew\";",
            "\"loose2\" \"shared/loose2\";",
        ] {
            assert!(m.contains(line), "{line}");
        }
        // the family level is the family's view: a repository named like a family's word has no knowledge name
        assert!(!m.contains("\"design\""));
        assert!(out.conf.contains(
            "\"~^knowledge\\|(?<fwd_r_knowledge>.+)$\" \"https://forge.example/$fwd_r_knowledge\";"
        ));
        assert!(out.conf.contains("    default $fwd_kbase;"));
        assert!(out.conf.contains("server_name \"~^(?<fwd_sub>[a-z0-9-]+(?:\\.[a-z0-9-]+)?)\\.(?<fwd_svc>knowledge)\\.corbet\\.ch$\";"));
        assert!(out.certificates.contains("- \"*.knowledge.corbet.ch\""));
        assert!(out
            .certificates
            .contains("- \"*.design.knowledge.corbet.ch\""));
        assert!(!out.certificates.contains("- \"knowledge.corbet.ch\""));
        assert!(out
            .names_json
            .contains("\"knowledge_target\": \"repository\""));
        // yard: each name leads to its family's yard; a repository of an organisation of two families leads nowhere unless it
        // is a piece; a family without a yard has no knowledge name
        c["services"]["knowledge"]["target"] = json!("yard");
        let out = render(dir.path(), &c).unwrap();
        let m = map(&out.conf);
        for line in [
            "\"acmew\" \"acme/acmey\";",
            "\"loose\" \"acme/acmey\";",
            "\"web.design\" \"acme/acmey\";",
            "\"devt\" \"shared/devy\";",
            "\"tool.build\" \"shared/devy\";",
        ] {
            assert!(m.contains(line), "{line}");
        }
        for absent in ["loose2", "opsb", "book.run", "\"design\""] {
            assert!(!m.contains(absent), "{absent}");
        }
        // beside the wiki: the wiki keeps its page, knowledge comes after it
        c["services"]["wiki"] = json!({"corbet.ch": true});
        let both = render(dir.path(), &c).unwrap();
        assert!(both.conf.contains("    default $fwd_wbase;"));
        assert!(both
            .conf
            .split("$fwd_wbase {")
            .nth(1)
            .unwrap()
            .starts_with("\n    default $fwd_kbase;"));
        // switched off, a target alone changes nothing
        let mut off = config();
        off["services"]["knowledge"] =
            json!({"corbet.ch": false, "corbet.internal": false, "target": "yard"});
        let plain = render(dir.path(), &config()).unwrap();
        let off = render(dir.path(), &off).unwrap();
        assert_eq!(
            (off.conf, off.certificates, off.names_json),
            (plain.conf, plain.certificates, plain.names_json)
        );
    }

    #[test]
    fn a_readable_wiki_name_for_two_repositories_is_refused() {
        let dir = fixture(
            "x\tacme\tdesign\n",
            "x\tw\tacmew\tweb\n",
            "acme\tacmew\t\nacme\tweb.design\t\n",
        );
        let mut c = config();
        c["services"]["wiki"] = json!({"corbet.ch": true});
        // a repository name is one label, so web.design is no repository: this stays one name; the check is for two pieces
        assert!(render(dir.path(), &c).is_ok());
        let dir = fixture(
            "x\tacme\tdesign\n",
            "x\tw\tacmew\tweb\nx\tv\tacmev\tweb\n",
            "acme\tacmew\t\nacme\tacmev\t\n",
        );
        assert!(refused(&dir, &c)
            .iter()
            .any(|p| p.contains("the wiki name web.design names two repositories")));
    }

    #[test]
    fn a_skipped_organisation_gets_no_name_anywhere() {
        let dir = fixture(
            "x\tacme\tdesign\na\tvault\tarchive\n",
            "a\tw\told\twork\n",
            "acme\tapp\t\nvault\told\t\nvault\tapp\t\nvault\tgone\t\n",
        );
        let mut c = config();
        c["services"]["wiki"] = json!({"corbet.ch": true});
        c["skip_organisations"] = json!(["vault"]);
        let out = render(dir.path(), &c).unwrap();
        for absent in ["vault/", "\"archive\"", "\"a\"", "work", "gone"] {
            assert!(!out.conf.contains(absent), "{absent}");
        }
        // the skipped twin makes no duplicate: app is acme's alone
        assert!(out.conf.contains("\"app\" \"acme/app\";"));
        assert!(!out.certificates.contains("archive"));
        assert!(out
            .names_json
            .contains("\"organisations\": [\n      \"vault\"\n    ]"));
        assert!(out.names_json.contains("\"repositories\": 3"));
        c["skip_organisations"] = json!("vault");
        assert!(refused(&dir, &c)
            .iter()
            .any(|p| p.contains("skip_organisations")));
    }

    #[test]
    fn every_service_off_writes_the_short_file() {
        let dir = fixture("x\tacme\t\n", "", "acme\tapp\t\n");
        let mut c = config();
        c["services"] = json!({});
        let out = render(dir.path(), &c).unwrap();
        assert_eq!(
            out.conf,
            "# GENERATED by `cfrg forwards render`; do not edit.\n# every service is switched off: no forwards\n"
        );
        assert_eq!(out.certificates.lines().count(), 1);
        assert!(out.names_json.contains("\"enabled\": []"));
    }

    #[test]
    fn the_python_helpers_agree() {
        assert_eq!(re_escape("corbet.ch"), "corbet\\.ch");
        assert_eq!(re_escape("a-b_c"), "a\\-b_c");
        assert!(
            is_label("a-b") && !is_label("-a") && !is_label("a_b") && !is_label(&"a".repeat(64))
        );
        assert_eq!(py_repr("a'b"), "\"a'b\"");
    }

    fn put_moved(dir: &TempDir, body: &str) {
        fs::write(
            dir.path().join("moved.tsv"),
            format!("former\torg\trepository\tpath\tdate\n{body}"),
        )
        .unwrap();
    }

    // Evaluating the emitted maps with nginx semantics (exact keys first, then the `~` regexes in
    // order), so a test can say where a name actually leads instead of that a rule string exists.
    #[derive(Clone, Debug)]
    enum Ast {
        Literal(char),
        Any,
        Class(bool, Vec<(char, char)>),
        Start,
        End,
        Group(Option<String>, Vec<Vec<Ast>>),
        Repeat(Box<Ast>, u32, Option<u32>),
    }

    type Caps = std::collections::BTreeMap<String, String>;

    struct Rx {
        chars: Vec<char>,
        pos: usize,
    }

    impl Rx {
        fn peek(&self) -> Option<char> {
            self.chars.get(self.pos).copied()
        }

        fn parse_alt(&mut self) -> Vec<Vec<Ast>> {
            let mut alts = vec![self.parse_seq()];
            while self.peek() == Some('|') {
                self.pos += 1;
                alts.push(self.parse_seq());
            }
            alts
        }

        fn parse_seq(&mut self) -> Vec<Ast> {
            let mut seq = Vec::new();
            while let Some(c) = self.peek() {
                if c == '|' || c == ')' {
                    break;
                }
                let atom = self.parse_atom();
                let atom = match self.peek() {
                    Some('*') => {
                        self.pos += 1;
                        Ast::Repeat(Box::new(atom), 0, None)
                    }
                    Some('+') => {
                        self.pos += 1;
                        Ast::Repeat(Box::new(atom), 1, None)
                    }
                    Some('?') => {
                        self.pos += 1;
                        Ast::Repeat(Box::new(atom), 0, Some(1))
                    }
                    Some('{') => self.parse_repeat(atom),
                    _ => atom,
                };
                seq.push(atom);
            }
            seq
        }

        fn parse_repeat(&mut self, atom: Ast) -> Ast {
            let save = self.pos;
            self.pos += 1;
            let number = |rx: &mut Rx| -> Option<u32> {
                let mut text = String::new();
                while rx.peek().is_some_and(|c| c.is_ascii_digit()) {
                    text.push(rx.chars[rx.pos]);
                    rx.pos += 1;
                }
                text.parse().ok()
            };
            let Some(min) = number(self) else {
                self.pos = save;
                return atom;
            };
            let max = match self.peek() {
                Some('}') => Some(min),
                Some(',') => {
                    self.pos += 1;
                    if self.peek() == Some('}') {
                        None
                    } else {
                        number(self)
                    }
                }
                _ => {
                    self.pos = save;
                    return atom;
                }
            };
            if self.peek() == Some('}') {
                self.pos += 1;
                Ast::Repeat(Box::new(atom), min, max)
            } else {
                self.pos = save;
                atom
            }
        }

        fn class_char(&mut self) -> char {
            match self.peek() {
                Some('\\') => {
                    self.pos += 1;
                    match self.bump_literal() {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        c => c,
                    }
                }
                _ => self.bump_literal(),
            }
        }

        fn bump_literal(&mut self) -> char {
            let c = self.peek().unwrap_or('\0');
            if c != '\0' {
                self.pos += 1;
            }
            c
        }

        fn parse_atom(&mut self) -> Ast {
            match self.bump_literal() {
                '^' => Ast::Start,
                '$' => Ast::End,
                '.' => Ast::Any,
                '(' => {
                    let mut capture = None;
                    if self.peek() == Some('?') {
                        let named = self.chars.get(self.pos + 1) == Some(&'<');
                        let pnamed = self.chars.get(self.pos + 1) == Some(&'P')
                            && self.chars.get(self.pos + 2) == Some(&'<');
                        if named || pnamed {
                            let start = self.pos + if named { 2 } else { 3 };
                            let mut end = start;
                            while self.chars.get(end).is_some_and(|&c| c != '>') {
                                end += 1;
                            }
                            capture = Some(self.chars[start..end].iter().collect());
                            self.pos = end + 1;
                        } else {
                            self.pos += 2;
                        }
                    }
                    let alts = self.parse_alt();
                    if self.peek() == Some(')') {
                        self.pos += 1;
                    }
                    Ast::Group(capture, alts)
                }
                '[' => {
                    let negated = if self.peek() == Some('^') {
                        self.pos += 1;
                        true
                    } else {
                        false
                    };
                    let mut items = Vec::new();
                    let mut first = true;
                    while let Some(c) = self.peek() {
                        if c == ']' && !first {
                            self.pos += 1;
                            break;
                        }
                        first = false;
                        let lo = self.class_char();
                        if self.peek() == Some('-')
                            && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']')
                        {
                            self.pos += 1;
                            items.push((lo, self.class_char()));
                        } else {
                            items.push((lo, lo));
                        }
                    }
                    Ast::Class(negated, items)
                }
                '\\' => match self.bump_literal() {
                    'd' => Ast::Class(false, vec![('0', '9')]),
                    'w' => Ast::Class(false, vec![('0', '9'), ('A', 'Z'), ('a', 'z'), ('_', '_')]),
                    's' => Ast::Class(false, vec![(' ', ' '), ('\t', '\t'), ('\n', '\n')]),
                    'n' => Ast::Literal('\n'),
                    'r' => Ast::Literal('\r'),
                    't' => Ast::Literal('\t'),
                    c => Ast::Literal(c),
                },
                c => Ast::Literal(c),
            }
        }
    }

    fn m_seq(seq: &[Ast], idx: usize, text: &[char], pos: usize, caps: Caps) -> Vec<(usize, Caps)> {
        if idx >= seq.len() {
            return vec![(pos, caps)];
        }
        match &seq[idx] {
            Ast::Literal(c) => {
                if text.get(pos) == Some(c) {
                    m_seq(seq, idx + 1, text, pos + 1, caps)
                } else {
                    Vec::new()
                }
            }
            Ast::Any => {
                if pos < text.len() && text[pos] != '\n' {
                    m_seq(seq, idx + 1, text, pos + 1, caps)
                } else {
                    Vec::new()
                }
            }
            Ast::Class(negated, items) => {
                let inside = pos < text.len()
                    && items
                        .iter()
                        .any(|(lo, hi)| text[pos] >= *lo && text[pos] <= *hi);
                if inside != *negated {
                    m_seq(seq, idx + 1, text, pos + 1, caps)
                } else {
                    Vec::new()
                }
            }
            Ast::Start => {
                if pos == 0 {
                    m_seq(seq, idx + 1, text, pos, caps)
                } else {
                    Vec::new()
                }
            }
            Ast::End => {
                if pos == text.len() {
                    m_seq(seq, idx + 1, text, pos, caps)
                } else {
                    Vec::new()
                }
            }
            Ast::Group(name, alts) => {
                let mut out = Vec::new();
                for alt in alts {
                    for (end, mut inner) in m_seq(alt, 0, text, pos, caps.clone()) {
                        if let Some(name) = name {
                            inner.insert(name.clone(), text[pos..end].iter().collect());
                        }
                        out.extend(m_seq(seq, idx + 1, text, end, inner));
                    }
                }
                out
            }
            Ast::Repeat(inner, min, max) => {
                m_rep_cont(inner, *min, *max, seq, idx, text, pos, caps, 0)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn m_rep_cont(
        inner: &Ast,
        min: u32,
        max: Option<u32>,
        seq: &[Ast],
        idx: usize,
        text: &[char],
        pos: usize,
        caps: Caps,
        count: u32,
    ) -> Vec<(usize, Caps)> {
        let mut out = Vec::new();
        if max.is_none_or(|m| count < m) {
            for (end, inner_caps) in m_seq(std::slice::from_ref(inner), 0, text, pos, caps.clone())
            {
                if end == pos {
                    if count + 1 >= min {
                        out.extend(m_seq(seq, idx + 1, text, end, inner_caps));
                    }
                } else {
                    out.extend(m_rep_cont(
                        inner,
                        min,
                        max,
                        seq,
                        idx,
                        text,
                        end,
                        inner_caps,
                        count + 1,
                    ));
                }
            }
        }
        if count >= min {
            out.extend(m_seq(seq, idx + 1, text, pos, caps));
        }
        out
    }

    /// nginx tries every start position and takes the first match (leftmost, then the first
    /// alternative that reaches the end of its sequence); the captures of a named group keep the
    /// text of the alternative that the whole pattern continued with, so sequence matching is
    /// backtracking. A greedy repeat tries its longest run first, then shorter ones.
    fn rx_match(pattern: &str, text: &str) -> Option<Caps> {
        let mut parser = Rx {
            chars: pattern.chars().collect(),
            pos: 0,
        };
        let alts = parser.parse_alt();
        let text: Vec<char> = text.chars().collect();
        for start in 0..=text.len() {
            for alt in &alts {
                if let Some((_, caps)) = m_seq(alt, 0, &text, start, Caps::new()).into_iter().next()
                {
                    return Some(caps);
                }
            }
        }
        None
    }

    struct MapEntry {
        key: String,
        value: String,
        regex: bool,
        default: bool,
    }

    struct MapBlock {
        var: String,
        entries: Vec<MapEntry>,
    }

    fn config_token(text: &str) -> (String, String) {
        let text = text.trim();
        if let Some(rest) = text.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = rest.chars().peekable();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => match chars.peek() {
                        Some('"') | Some('\\') => {
                            out.push(chars.next().unwrap());
                        }
                        _ => out.push('\\'),
                    },
                    c => out.push(c),
                }
            }
            let remaining: String = chars.collect();
            (out, remaining.trim().to_owned())
        } else {
            match text.split_once(char::is_whitespace) {
                Some((head, tail)) => (head.to_owned(), tail.trim().to_owned()),
                None => (text.to_owned(), String::new()),
            }
        }
    }

    fn config_value(token: &str) -> String {
        let token = token.trim();
        if token.starts_with('"') {
            config_token(token).0
        } else {
            token.to_owned()
        }
    }

    fn parse_maps(conf: &str) -> Vec<MapBlock> {
        let mut maps = Vec::new();
        let mut lines = conf.lines().peekable();
        while let Some(line) = lines.next() {
            let Some(header) = line.strip_prefix("map ") else {
                continue;
            };
            let header = header.trim().trim_end_matches('{').trim();
            let (_, var_token) = if header.starts_with('"') {
                config_token(header)
            } else {
                match header.split_once(char::is_whitespace) {
                    Some((key, rest)) => (key.to_owned(), rest.trim().to_owned()),
                    None => (header.to_owned(), String::new()),
                }
            };
            let var = var_token.trim_start_matches('$').to_owned();
            let mut entries = Vec::new();
            for entry_line in lines.by_ref() {
                let trimmed = entry_line.trim();
                if trimmed == "}" {
                    break;
                }
                let Some(body) = trimmed.strip_suffix(';') else {
                    continue;
                };
                let (key, value_token) = config_token(body);
                let regex = key.starts_with('~');
                entries.push(MapEntry {
                    key: if regex {
                        key[1..].to_owned()
                    } else {
                        key.clone()
                    },
                    value: config_value(&value_token),
                    regex,
                    default: key == "default",
                });
            }
            maps.push(MapBlock { var, entries });
        }
        maps
    }

    fn subst(value: &str, env: &Caps, caps: &Caps) -> String {
        let mut out = String::new();
        let mut chars = value.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '$' {
                out.push(c);
                continue;
            }
            let mut name = String::new();
            while chars
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                name.push(chars.next().unwrap());
            }
            match caps.get(&name).or_else(|| env.get(&name)) {
                Some(replacement) => out.push_str(replacement),
                None => {
                    out.push('$');
                    out.push_str(&name);
                }
            }
        }
        out
    }

    fn eval_map(block: &MapBlock, key: &str, env: &Caps) -> String {
        for entry in &block.entries {
            if !entry.regex && !entry.default && entry.key == key {
                return subst(&entry.value, env, &Caps::new());
            }
        }
        for entry in &block.entries {
            if entry.regex {
                if let Some(caps) = rx_match(&entry.key, key) {
                    return subst(&entry.value, env, &caps);
                }
            }
        }
        for entry in &block.entries {
            if entry.default {
                return subst(&entry.value, env, &Caps::new());
            }
        }
        String::new()
    }

    fn resolve(conf: &str, svc: &str, sub: &str) -> String {
        let maps = parse_maps(conf);
        let find = |var: &str| maps.iter().find(|m| m.var == var);
        let mut env = Caps::new();
        env.insert("fwd_svc".to_owned(), svc.to_owned());
        env.insert("fwd_sub".to_owned(), sub.to_owned());
        for var in ["fwd_repo", "fwd_org", "fwd_wiki", "fwd_knowledge"] {
            if let Some(block) = find(var) {
                let value = eval_map(block, sub, &env);
                env.insert(var.to_owned(), value);
            }
        }
        for (var, source) in [("fwd_kbase", "fwd_knowledge"), ("fwd_wbase", "fwd_wiki")] {
            if let Some(block) = find(var) {
                let key = format!("{svc}|{}", env.get(source).cloned().unwrap_or_default());
                let value = eval_map(block, &key, &env);
                env.insert(var.to_owned(), value);
            }
        }
        if let Some(block) = find("fwd_base") {
            let key = format!(
                "{svc}|{}|{}|{sub}",
                env.get("fwd_repo").cloned().unwrap_or_default(),
                env.get("fwd_org").cloned().unwrap_or_default()
            );
            let value = eval_map(block, &key, &env);
            env.insert("fwd_base".to_owned(), value);
        }
        env.get("fwd_base").cloned().unwrap_or_default()
    }

    #[test]
    fn moved_names_evaluate_to_the_new_home() {
        // `agent` is the piece word of `app`; moving by the word moves the flat name `app`, the
        // repository forms and the readable name `agent.widgets`. `solo` (word `lone`) and the
        // home `home` itself do not move.
        let dir = fixture(
            "x\tacme\twidgets\n",
            "x\ta\tapp\tagent\nx\tb\tsolo\tlone\n",
            "acme\tapp\t\nacme\thome\t\nacme\tsolo\t\n",
        );
        put_moved(&dir, "agent\tacme\thome\ttools/app\t2026-12-20\n");
        let mut c = config();
        c["services"]["wiki"] = json!({"corbet.ch": true});
        c["services"]["releases"] = json!({"corbet.ch": true});
        c["services"]["packages"] = json!({"corbet.ch": true});
        c["services"]["knowledge"] = json!({"corbet.ch": true, "target": "repository"});
        let conf = render(dir.path(), &c).unwrap().conf;
        let base = "https://forge.example/acme/home";
        let folder = "https://forge.example/acme/home/src/branch/main/tools/app";
        // git, issues, prs and milestones of every repository form of the moved tool
        for sub in ["app.x", "app.widgets", "agent.x", "agent.widgets"] {
            assert_eq!(resolve(&conf, "git", sub), folder, "git {sub}");
            assert_eq!(
                resolve(&conf, "issues", sub),
                format!("{base}/issues"),
                "issues {sub}"
            );
            assert_eq!(
                resolve(&conf, "prs", sub),
                format!("{base}/pulls"),
                "prs {sub}"
            );
            assert_eq!(
                resolve(&conf, "milestones", sub),
                format!("{base}/milestones"),
                "milestones {sub}"
            );
        }
        // wiki, releases, packages and knowledge of the flat and the readable moved name
        for sub in ["app", "agent.widgets"] {
            assert_eq!(
                resolve(&conf, "wiki", sub),
                format!("{base}/wiki"),
                "wiki {sub}"
            );
            assert_eq!(
                resolve(&conf, "releases", sub),
                format!("{base}/releases"),
                "releases {sub}"
            );
            assert_eq!(
                resolve(&conf, "packages", sub),
                format!("{base}/packages"),
                "packages {sub}"
            );
            assert_eq!(resolve(&conf, "knowledge", sub), base, "knowledge {sub}");
        }
        // the flat name has no repository-level form, moved or not (as the unmoved `solo` below git)
        assert_eq!(resolve(&conf, "git", "app"), "");
        assert_eq!(resolve(&conf, "issues", "app"), "");
        // unmoved names resolve as before: repository forms, readable form and flat form
        for sub in ["solo.x", "solo.widgets", "lone.x", "lone.widgets"] {
            assert_eq!(
                resolve(&conf, "git", sub),
                "https://forge.example/acme/solo",
                "git {sub}"
            );
            assert_eq!(
                resolve(&conf, "issues", sub),
                "https://forge.example/acme/solo/issues",
                "issues {sub}"
            );
        }
        for sub in ["solo", "lone.widgets"] {
            assert_eq!(
                resolve(&conf, "wiki", sub),
                "https://forge.example/acme/solo/wiki",
                "wiki {sub}"
            );
            assert_eq!(
                resolve(&conf, "knowledge", sub),
                "https://forge.example/acme/solo",
                "knowledge {sub}"
            );
        }
        // the home repository itself forwards as before (no folder), and the family level is unchanged
        assert_eq!(
            resolve(&conf, "git", "home.x"),
            "https://forge.example/acme/home"
        );
        assert_eq!(
            resolve(&conf, "wiki", "home"),
            "https://forge.example/acme/home/wiki"
        );
        assert_eq!(
            resolve(&conf, "issues", "x"),
            "https://forge.example/org/acme/issues"
        );
        assert_eq!(
            resolve(&conf, "packages", "widgets"),
            "https://forge.example/acme/-/packages"
        );
    }

    #[test]
    fn a_moved_piece_word_leads_to_the_folder_and_the_new_pages() {
        // family x (acme, word widgets); app is a piece with the letter word agent. Moving by the word `agent`
        // moves every generated name of app: `app.x`, `app.widgets`, `agent.x`, `agent.widgets`, flat `app`
        // and readable `agent.widgets` below wiki. The family level is unchanged.
        let dir = fixture(
            "x\tacme\twidgets\n",
            "x\ta\tapp\tagent\n",
            "acme\tapp\t\nacme\thome\t\n",
        );
        put_moved(&dir, "agent\tacme\thome\ttools/app\t2026-12-20\n");
        let mut c = config();
        c["services"]["wiki"] = json!({"corbet.ch": true});
        c["services"]["releases"] = json!({"corbet.ch": true});
        c["services"]["packages"] = json!({"corbet.ch": true});
        c["services"]["knowledge"] = json!({"corbet.ch": true, "target": "repository"});
        let out = render(dir.path(), &c).unwrap();
        let conf = &out.conf;
        for name in ["app\\.x", "app\\.widgets", "agent\\.x", "agent\\.widgets"] {
            assert!(
                conf.contains(&format!(
                    "\"~^git\\|[^|]+\\|\\|{name}$\" \"https://forge.example/acme/home/src/branch/main/tools/app\";"
                )),
                "git to the folder for {name}"
            );
            assert!(
                conf.contains(&format!(
                    "\"~^issues\\|[^|]+\\|\\|{name}$\" \"https://forge.example/acme/home/issues\";"
                )),
                "issues to the new repository for {name}"
            );
        }
        // the flat and readable names lead to the new repository through their map values
        for line in [
            "    \"app\" \"acme/home\";",
            "    \"agent.widgets\" \"acme/home\";",
        ] {
            assert!(conf.contains(line), "the wiki map flattens {line}");
        }
        assert!(conf.contains("    \"agent.widgets\" \"acme/home\";"));
        // the names are kept, the moved target itself forwards as before, and the family level is unchanged
        assert!(conf.contains("    \"app.x\" \"acme/app\";"));
        assert!(conf.contains("    \"app\" \"acme/home\";"));
        assert!(
            !conf.contains("acme/app/src/branch"),
            "nothing leads to the archived repository's folder"
        );
        assert!(out.names_json.contains("\"former\": \"agent\""));
        assert!(out.names_json.contains("\"path\": \"tools/app\""));
        assert!(out.names_json.contains("\"date\": \"2026-12-20\""));
        // the `yard` knowledge target names the family's yard, not the tool, so it is unchanged by a move
        // (app is no yard here, so under `yard` its names simply have no knowledge page, as without the move)
        let mut yard = c.clone();
        yard["services"]["knowledge"]["target"] = json!("yard");
        let out = render(dir.path(), &yard).unwrap();
        let knowledge_map = out
            .conf
            .split("map $fwd_sub $fwd_knowledge {")
            .nth(1)
            .unwrap()
            .split('}')
            .next()
            .unwrap();
        assert!(
            !knowledge_map.contains("\"app\""),
            "the yard target does not flatten a knowledge name"
        );
        assert!(
            out.conf.contains("    \"app\" \"acme/home\";"),
            "the wiki name still leads to the new repository"
        );
    }

    #[test]
    fn a_target_with_two_homes_and_a_former_with_two_targets_are_refused() {
        // the name `app` and its piece word `agent` name the same tool: two different homes refuse
        let dir = fixture(
            "x\tacme\twidgets\n",
            "x\ta\tapp\tagent\n",
            "acme\tapp\tno\nacme\thome\tno\nacme\tother\tno\n",
        );
        put_moved(
            &dir,
            "app\tacme\thome\ttools/app\t2026-12-20\nagent\tacme\tother\ttools/app\t2026-12-20\n",
        );
        assert_eq!(
            refused(&dir, &config()),
            ["moved.tsv: agent -> acme/other/tools/app: acme/app is given two different homes: acme/home and acme/other"]
        );
        // `web` is a repository name in org one and the piece word of org two's `catw`: it names two tools
        let dir = fixture(
            "x\tacme\twidgets\ny\tother\ttools\n",
            "y\tw\tcatw\tweb\n",
            "acme\tweb\tno\nother\tcatw\tno\nother\thome\tno\n",
        );
        put_moved(&dir, "web\tother\thome\ttools/web\t2026-12-20\n");
        assert!(refused(&dir, &config())
            .iter()
            .any(|p| p.contains("web names more than one target")));
    }

    #[test]
    fn an_archived_or_self_home_is_refused() {
        // the archived flag lives in forge.tsv's `archived` column, not in the fixture's note column
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [
            (
                "families.tsv",
                "key\torganisation\tword\nx\tacme\twidgets\n",
            ),
            (
                "pieces.tsv",
                "key\tletter\trepository\tword\nx\ta\tapp\tagent\n",
            ),
            (
                "forge.tsv",
                "org\tname\tarchived\nacme\tapp\tno\nacme\thome\tyes\n",
            ),
        ] {
            fs::write(dir.path().join(file), body).unwrap();
        }
        put_moved(&dir, "agent\tacme\thome\ttools/app\t2026-12-20\n");
        assert_eq!(
            refused(&dir, &config()),
            ["moved.tsv: agent -> acme/home/tools/app: acme/home is archived on the forge"]
        );
        put_moved(&dir, "agent\tacme\tapp\ttools/app\t2026-12-20\n");
        assert_eq!(
            refused(&dir, &config()),
            ["moved.tsv: agent -> acme/app/tools/app: acme/app is the moved tool itself"]
        );
    }

    #[test]
    fn a_bad_date_is_refused() {
        let dir = fixture(
            "x\tacme\twidgets\n",
            "x\ta\tapp\tagent\n",
            "acme\tapp\tno\nacme\thome\tno\n",
        );
        for date in [
            "",
            "2026-12-2",
            "2026-13-01",
            "2026-12-32",
            "2026/12/20",
            "soon",
        ] {
            put_moved(&dir, &format!("agent\tacme\thome\ttools/app\t{date}\n"));
            assert!(
                refused(&dir, &config())
                    .iter()
                    .any(|p| p.contains("is no YYYY-MM-DD date")),
                "date {date:?}"
            );
        }
        // the column itself is required
        fs::write(
            dir.path().join("moved.tsv"),
            "former\torg\trepository\tpath\nagent\tacme\thome\ttools/app\n",
        )
        .unwrap();
        assert!(refused(&dir, &config())
            .iter()
            .any(|p| p.contains("no column date")));
    }

    /// The three files with every service on.
    fn set_of(dir: &TempDir) -> (String, String, Value) {
        let mut c = config();
        for service in ["wiki", "releases", "packages", "knowledge"] {
            c["services"][service] = json!({"corbet.ch": true, "corbet.internal": true});
        }
        c["services"]["knowledge"]["target"] = json!("repository");
        let out = render(dir.path(), &c).unwrap_or_else(|p| panic!("the set is refused: {p:?}"));
        let names = serde_json::from_str(&out.names_json).unwrap();
        (out.conf, out.certificates, names)
    }

    #[test]
    fn a_snapshot_without_the_deleted_repositories_renders_the_same_forwards() {
        let (families, pieces) = ("x\tacme\twidgets\ny\tother\tmore\n", "x\ta\thome\tagent\n");
        let kept = "acme\thome\t\nacme\tsolo\t\nother\tdest\t\n";
        // two tools that stayed in their organisation
        let rows = "app\tacme\thome\tapp\t2026-12-20\nold\tacme\thome\ttools/old\t2026-12-20\n";
        let before = fixture(
            families,
            pieces,
            &format!("{kept}acme\tapp\t\nacme\told\t\n"),
        );
        let after = fixture(families, pieces, kept);
        put_moved(&before, rows);
        put_moved(&after, rows);
        let (one, two) = (set_of(&before), set_of(&after));
        assert!(one.0 == two.0, "forwards.conf is the same");
        assert!(one.1 == two.1, "certificates.yaml is the same");
        assert_eq!(one.2, two.2, "names.json is the same");
        assert!(two.0.contains("\"app\" \"acme/home\";"));
        assert!(two
            .0
            .contains("\"https://forge.example/acme/home/src/branch/main/tools/old\";"));
    }

    #[test]
    fn a_gone_tool_is_named_in_the_organisation_it_moved_to() {
        let dir = fixture(
            "x\tacme\twidgets\ny\tother\tmore\n",
            "",
            "acme\thome\t\nother\tdest\t\nnofamily\tplace\t\n",
        );
        // first moved into `mid`, which moved on into the other organisation; both repositories are gone
        put_moved(
            &dir,
            "app\tacme\tmid\tapp\t2026-12-20\nmid\tother\tdest\ttools/mid\t2026-12-21\nlost\tnofamily\tplace\tlost\t2026-12-21\n",
        );
        let (conf, _, names) = set_of(&dir);
        for (name, folder) in [
            ("app.x", "tools/mid/app"),
            ("app.widgets", "tools/mid/app"),
            ("mid.y", "tools/mid"),
            ("mid.more", "tools/mid"),
        ] {
            let rule = format!(
                "\"~^git\\|[^|]+\\|\\|{}$\" \"https://forge.example/other/dest/src/branch/main/{folder}\";",
                re_escape(name)
            );
            assert!(conf.contains(&rule), "git of {name}");
        }
        assert!(
            conf.contains("\"app\" \"other/dest\";") && conf.contains("\"mid\" \"other/dest\";")
        );
        assert!(
            !conf.contains("mid.x"),
            "the former organisation's form is gone with the repository"
        );
        assert!(!conf.contains("lost"));
        assert!(names["left_out"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["name"] == "lost"
                && l["why"] == "the moved tool's new organisation nofamily has no family here"));
    }

    #[test]
    fn a_gone_tool_whose_new_home_is_missing_is_refused() {
        let dir = fixture("x\tacme\twidgets\n", "", "acme\thome\t\n");
        put_moved(&dir, "app\tacme\tmissing\ttools/app\t2026-12-20\n");
        assert_eq!(
            refused(&dir, &config()),
            ["moved.tsv: app -> acme/missing/tools/app: acme/missing is no repository on the forge"]
        );
        put_moved(&dir, "app\tnobody\tplace\ttools/app\t2026-12-20\n");
        assert!(
            render(dir.path(), &config()).is_err(),
            "an organisation the forge does not have is no home"
        );
    }

    #[test]
    fn a_gone_tool_whose_moves_form_a_loop_is_refused() {
        let dir = fixture("x\tacme\twidgets\n", "", "acme\thome\t\n");
        put_moved(
            &dir,
            "app\tacme\tmid\tapp\t2026-12-20\nmid\tacme\tapp\tmid\t2026-12-21\n",
        );
        assert_eq!(
            refused(&dir, &config()),
            ["moved.tsv: app -> acme/mid -> acme/app -> acme/mid: the moves form a loop"]
        );
    }

    #[test]
    fn a_moved_row_is_refused_with_the_row_in_the_message() {
        let dir = fixture(
            "x\tacme\twidgets\n",
            "x\ta\tapp\tagent\n",
            "acme\tapp\t\nacme\thome\t\nnofamily\tghost\t\n",
        );
        for (body, problem) in [
            (
                "app\tacme\tmissing\ttools/app\t2026-12-20\n",
                "moved.tsv: app -> acme/missing/tools/app: acme/missing is no repository on the forge",
            ),
            (
                "ghost\tacme\thome\ttools/app\t2026-12-20\n",
                "moved.tsv: ghost -> acme/home/tools/app: ghost is no name the render knows",
            ),
            (
                "app\tacme\thome\ttools/app\t2026-12-20\napp\tacme\thome\ttools/other\t2026-12-20\n",
                "moved.tsv: app -> acme/home/tools/other: app is listed twice",
            ),
            (
                "app\tacme\thome\t\t2026-12-20\n",
                "moved.tsv: app -> acme/home/: the path is empty",
            ),
        ] {
            put_moved(&dir, body);
            assert_eq!(refused(&dir, &config()), [problem], "{body}");
        }
        for path in [
            "tools/a\"b",
            "tools/a;b",
            "tools/a b",
            "tools//app",
            "/tools",
            "tools/../x",
            "tools/",
        ] {
            let body = format!("app\tacme\thome\t{path}\t2026-12-20\n");
            let problem = format!(
                "moved.tsv: app -> acme/home/{path}: the path must be folder names of letters, digits, '.', '_' and '-' joined by '/'"
            );
            put_moved(&dir, &body);
            assert_eq!(refused(&dir, &config()), [problem], "{body}");
        }
    }

    #[test]
    fn a_two_step_chain_leads_every_service_to_the_end() {
        // A (`app`, piece word `agent`) moved into H (`home`) as `p`; H itself moved into K (`dest`) as `q`.
        // H is archived (H's own repository), but the chain is followed to K/q/p. H's own names lead to K/q.
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [
            (
                "families.tsv",
                "key\torganisation\tword\nx\tacme\twidgets\n",
            ),
            (
                "pieces.tsv",
                "key\tletter\trepository\tword\nx\ta\tapp\tagent\nx\tb\thome\tlodge\n",
            ),
            (
                "forge.tsv",
                "org\tname\tarchived\nacme\tapp\tyes\nacme\thome\tyes\nacme\tdest\tno\n",
            ),
        ] {
            fs::write(dir.path().join(file), body).unwrap();
        }
        put_moved(
            &dir,
            "agent\tacme\thome\tp\t2026-12-20\nhome\tacme\tdest\tq\t2026-12-21\n",
        );
        let mut c = config();
        c["services"]["wiki"] = json!({"corbet.ch": true});
        c["services"]["releases"] = json!({"corbet.ch": true});
        c["services"]["packages"] = json!({"corbet.ch": true});
        c["services"]["knowledge"] = json!({"corbet.ch": true, "target": "repository"});
        let out = render(dir.path(), &c).unwrap();
        let conf = &out.conf;
        // A leads to K/q/p (git to the folder, the other services to the end repository)
        assert!(conf.contains(
            "\"~^git\\|[^|]+\\|\\|agent\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/q/p\";"
        ));
        assert!(conf.contains(
            "\"~^git\\|[^|]+\\|\\|app\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/q/p\";"
        ));
        assert!(conf.contains(
            "\"~^issues\\|[^|]+\\|\\|agent\\.widgets$\" \"https://forge.example/acme/dest/issues\";"
        ));
        assert!(conf.contains(
            "\"~^prs\\|[^|]+\\|\\|agent\\.widgets$\" \"https://forge.example/acme/dest/pulls\";"
        ));
        assert!(conf.contains(
            "\"~^milestones\\|[^|]+\\|\\|agent\\.widgets$\" \"https://forge.example/acme/dest/milestones\";"
        ));
        for line in [
            "    \"app\" \"acme/dest\";",
            "    \"agent.widgets\" \"acme/dest\";",
        ] {
            assert!(conf.contains(line), "the wiki map flattens {line}");
        }
        assert_eq!(
            resolve(conf, "wiki", "agent.widgets"),
            "https://forge.example/acme/dest/wiki"
        );
        assert_eq!(
            resolve(conf, "wiki", "app"),
            "https://forge.example/acme/dest/wiki"
        );
        assert_eq!(
            resolve(conf, "knowledge", "app"),
            "https://forge.example/acme/dest"
        );
        assert_eq!(
            resolve(conf, "knowledge", "agent.widgets"),
            "https://forge.example/acme/dest"
        );
        // H's own names lead to K/q
        assert!(conf.contains(
            "\"~^git\\|[^|]+\\|\\|home\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/q\";"
        ));
        assert!(conf.contains(
            "\"~^git\\|[^|]+\\|\\|lodge\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/q\";"
        ));
        assert!(conf.contains(
            "\"~^issues\\|[^|]+\\|\\|home\\.widgets$\" \"https://forge.example/acme/dest/issues\";"
        ));
        assert_eq!(
            resolve(conf, "git", "home.widgets"),
            "https://forge.example/acme/dest/src/branch/main/q"
        );
        assert_eq!(
            resolve(conf, "wiki", "home"),
            "https://forge.example/acme/dest/wiki"
        );
        // A's date in names.json stays A's own row's date; H's row keeps its own date and its immediate home
        let summary: serde_json::Value = serde_json::from_str(&out.names_json).unwrap();
        assert_eq!(
            summary["moved"],
            json!([
                {"former": "agent", "org": "acme", "repository": "home", "path": "p", "date": "2026-12-20"},
                {"former": "home", "org": "acme", "repository": "dest", "path": "q", "date": "2026-12-21"},
            ]),
            "{}",
            out.names_json
        );
    }

    #[test]
    fn a_three_step_chain_leads_to_the_end() {
        // A -> H (p), H -> M (q), M -> K (r): A leads to K/r/q/p
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [
            ("families.tsv", "key\torganisation\tword\nx\tacme\twidgets\n"),
            (
                "pieces.tsv",
                "key\tletter\trepository\tword\nx\ta\tapp\tagent\nx\tb\thome\tlodge\nx\tc\tmid\tmidword\n",
            ),
            (
                "forge.tsv",
                "org\tname\tarchived\nacme\tapp\tyes\nacme\thome\tyes\nacme\tmid\tyes\nacme\tdest\tno\n",
            ),
        ] {
            fs::write(dir.path().join(file), body).unwrap();
        }
        put_moved(
            &dir,
            "agent\tacme\thome\tp\t2026-12-20\nhome\tacme\tmid\tq\t2026-12-21\nmid\tacme\tdest\tr\t2026-12-22\n",
        );
        let out = render(dir.path(), &config()).unwrap();
        let conf = &out.conf;
        assert!(conf.contains(
            "\"~^git\\|[^|]+\\|\\|agent\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/r/q/p\";"
        ));
        assert!(conf.contains(
            "\"~^git\\|[^|]+\\|\\|home\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/r/q\";"
        ));
        assert!(conf.contains(
            "\"~^git\\|[^|]+\\|\\|mid\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/r\";"
        ));
        assert!(conf.contains(
            "\"~^issues\\|[^|]+\\|\\|agent\\.widgets$\" \"https://forge.example/acme/dest/issues\";"
        ));
    }

    #[test]
    fn a_two_row_loop_is_refused_with_the_loop_line() {
        // app -> home, home -> app: a two-row loop
        let dir = fixture(
            "x\tacme\twidgets\n",
            "x\ta\tapp\tagent\nx\tb\thome\tlodge\n",
            "acme\tapp\tyes\nacme\thome\tyes\n",
        );
        put_moved(
            &dir,
            "agent\tacme\thome\tp\t2026-12-20\nhome\tacme\tapp\tq\t2026-12-21\n",
        );
        let problems = refused(&dir, &config());
        assert!(
            problems.iter().any(|p| p.contains("the moves form a loop")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.contains("agent -> acme/home -> acme/app")),
            "{problems:?}"
        );
        assert_eq!(
            problems
                .iter()
                .filter(|p| p.contains("the moves form a loop"))
                .count(),
            1,
            "{problems:?}"
        );
    }

    #[test]
    fn a_three_row_loop_is_refused_with_the_loop_line() {
        // app -> home -> mid -> app: a three-row loop
        let dir = fixture(
            "x\tacme\twidgets\n",
            "x\ta\tapp\tagent\nx\tb\thome\tlodge\nx\tc\tmid\tmidword\n",
            "acme\tapp\tyes\nacme\thome\tyes\nacme\tmid\tyes\n",
        );
        put_moved(
            &dir,
            "agent\tacme\thome\tp\t2026-12-20\nhome\tacme\tmid\tq\t2026-12-21\nmid\tacme\tapp\tr\t2026-12-22\n",
        );
        let problems = refused(&dir, &config());
        assert!(
            problems.iter().any(|p| p.contains("the moves form a loop")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("moved.tsv: agent -> acme/home -> acme/mid -> acme/app")),
            "{problems:?}"
        );
        assert_eq!(
            problems
                .iter()
                .filter(|p| p.starts_with("moved.tsv: agent"))
                .count(),
            1,
            "{problems:?}"
        );
    }

    #[test]
    fn a_chain_whose_end_is_archived_is_refused_naming_the_end() {
        // A -> H (archived), H -> K (archived end): the end is refused, naming K
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [
            (
                "families.tsv",
                "key\torganisation\tword\nx\tacme\twidgets\n",
            ),
            (
                "pieces.tsv",
                "key\tletter\trepository\tword\nx\ta\tapp\tagent\nx\tb\thome\tlodge\n",
            ),
            (
                "forge.tsv",
                "org\tname\tarchived\nacme\tapp\tyes\nacme\thome\tyes\nacme\tdest\tyes\n",
            ),
        ] {
            fs::write(dir.path().join(file), body).unwrap();
        }
        put_moved(
            &dir,
            "agent\tacme\thome\tp\t2026-12-20\nhome\tacme\tdest\tq\t2026-12-21\n",
        );
        let problems = refused(&dir, &config());
        assert!(
            problems.iter().any(|p| p
                == "moved.tsv: agent -> acme/home/p: acme/dest is archived on the forge"),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p == "moved.tsv: home -> acme/dest/q: acme/dest is archived on the forge"),
            "{problems:?}"
        );
    }

    #[test]
    fn an_archived_intermediate_is_accepted() {
        // A -> H (archived intermediate), H -> K (live end): accepted, A leads to K/q/p
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [
            (
                "families.tsv",
                "key\torganisation\tword\nx\tacme\twidgets\n",
            ),
            (
                "pieces.tsv",
                "key\tletter\trepository\tword\nx\ta\tapp\tagent\nx\tb\thome\tlodge\n",
            ),
            (
                "forge.tsv",
                "org\tname\tarchived\nacme\tapp\tyes\nacme\thome\tyes\nacme\tdest\tno\n",
            ),
        ] {
            fs::write(dir.path().join(file), body).unwrap();
        }
        put_moved(
            &dir,
            "agent\tacme\thome\tp\t2026-12-20\nhome\tacme\tdest\tq\t2026-12-21\n",
        );
        let out = render(dir.path(), &config()).unwrap();
        assert!(out.conf.contains(
            "\"~^git\\|[^|]+\\|\\|agent\\.widgets$\" \"https://forge.example/acme/dest/src/branch/main/q/p\";"
        ));
    }

    #[test]
    fn an_archived_value_other_than_yes_or_no_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for (file, body) in [
            (
                "families.tsv",
                "key\torganisation\tword\nx\tacme\twidgets\n",
            ),
            ("pieces.tsv", "key\tletter\trepository\tword\n"),
        ] {
            fs::write(dir.path().join(file), body).unwrap();
        }
        for value in ["Yes", "true", "", "YES", "1"] {
            fs::write(
                dir.path().join("forge.tsv"),
                format!("org\tname\tarchived\nacme\tapp\t{value}\n"),
            )
            .unwrap();
            let problems = refused(&dir, &config());
            assert_eq!(
                problems,
                [format!(
                    "forge.tsv: acme/app: the archived value {} is neither yes nor no",
                    py_repr(value)
                )],
                "value {value:?}"
            );
        }
        // yes and no are the only values, and a forge.tsv without the column stays valid
        fs::write(
            dir.path().join("forge.tsv"),
            "org\tname\tarchived\nacme\tapp\tyes\n",
        )
        .unwrap();
        assert!(render(dir.path(), &config()).is_ok());
        fs::write(dir.path().join("forge.tsv"), "org\tname\nacme\tapp\n").unwrap();
        assert!(render(dir.path(), &config()).is_ok());
        // a short row (missing the archived cell) under a header with the column is the empty value
        fs::write(
            dir.path().join("forge.tsv"),
            "org\tname\tarchived\nacme\tapp\n",
        )
        .unwrap();
        assert_eq!(
            refused(&dir, &config()),
            ["forge.tsv: acme/app: the archived value '' is neither yes nor no"]
        );
    }

    #[test]
    fn a_refusal_writes_nothing() {
        let dir = fixture("x\tghost\t\n", "", "one\ta\t\n");
        let out = tempfile::tempdir().unwrap();
        let target = out.path().join("fresh");
        let cfg = out.path().join("c.json");
        fs::write(&cfg, config().to_string()).unwrap();
        let code = run(Options {
            action: Action::Render {
                names: dir.path().to_owned(),
                config: cfg,
                out: target.clone(),
            },
        })
        .unwrap();
        assert_eq!(code, 1);
        assert!(!target.exists());
    }
}
