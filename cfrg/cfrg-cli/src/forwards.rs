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
//! Inputs, all read and nothing fetched: the names directory (`families.tsv`, `pieces.tsv`, `forge.tsv`, read through
//! [`read_names`] only) and the configuration (JSON: the forge, the services with a switch per domain, the families,
//! the sign-on upstream). Outputs, in `--out`: `forwards.conf`, `certificates.yaml`, `names.json`.
//!
//! The wiki forward is flat on purpose: `<repository>.wiki.<domain>` and the readable
//! `<letter word>.<family word>.wiki.<domain>` lead to the repository's wiki, nothing else: no service level (`wiki.<domain>` stays
//! free), no family level, no keys. A repository name that two organisations hold answers nothing (listed in `names.json`).
//!
//! `skip_organisations` of the configuration names organisations that get no name at all (an archive kept whole but fed into
//! nothing): their families, repositories and pieces are left out, and `names.json` counts what was skipped.
//!
//! THE GATE: the set is refused (exit 1, nothing written) when a name resolves to two different targets, when a
//! family form names two organisations, or when an input is unreadable. Left out and listed in `names.json`, never
//! refused: a piece whose repository is not on the forge and a repository whose name is no host label.
use cfrg::Result;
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
        /// The names directory: families.tsv, pieces.tsv and forge.tsv.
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

/// The forge page of each service, per level: the repository path, the organisation, nothing (the service level).
struct Page {
    service: &'static str,
    repository: &'static str,
    family: &'static str,
    service_level: Option<&'static str>,
}

const PAGES: [Page; 4] = [
    Page {
        service: "git",
        repository: "/{repo}",
        family: "/{org}",
        service_level: None,
    },
    Page {
        service: "issues",
        repository: "/{repo}/issues",
        family: "/org/{org}/issues",
        service_level: Some("/issues"),
    },
    Page {
        service: "prs",
        repository: "/{repo}/pulls",
        family: "/org/{org}/pulls",
        service_level: Some("/pulls"),
    },
    Page {
        service: "milestones",
        repository: "/{repo}/milestones",
        family: "/org/{org}/milestones",
        service_level: Some("/milestones"),
    },
];
const DOMAINS: [&str; 2] = ["corbet.ch", "corbet.internal"];
/// The wiki forward: its own names (flat and readable), its own page.
const WIKI: &str = "wiki";
/// The most names one certificate holds.
const CERTIFICATE_NAMES: usize = 100;

/// The three files of the names repository, parsed. The only place that knows where they are.
pub struct Names {
    families: Vec<Row>,
    pieces: Vec<Row>,
    forge: Vec<Row>,
}

type Row = HashMap<String, String>;

fn col<'a>(row: &'a Row, name: &str) -> &'a str {
    row.get(name).map(String::as_str).unwrap_or("")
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

/// Read the names repository: the one place of the path to the three tables.
pub fn read_names(dir: &Path) -> std::result::Result<Names, Vec<String>> {
    let tables = [
        ("families.tsv", &["key", "organisation"][..]),
        ("pieces.tsv", &["key", "repository"][..]),
        ("forge.tsv", &["org", "name"][..]),
    ]
    .map(|(file, required)| read_table(&dir.join(file), required));
    let problems: Vec<String> = tables
        .iter()
        .filter_map(|t| t.as_ref().err().cloned())
        .collect();
    if !problems.is_empty() {
        return Err(problems);
    }
    let [families, pieces, forge] = tables.map(|t| t.unwrap_or_default());
    Ok(Names {
        families,
        pieces,
        forge,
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
    /// The organisations skipped by the configuration and how many repositories they hold.
    skipped: (Vec<String>, usize),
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

    let mut repo_names = BTreeMap::new();
    for form in &order {
        let org = &form_org[form];
        let mut named: HashMap<String, String> = HashMap::new();
        for name in &repos_of[org] {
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
                if !repos_of[org].contains(&repo) {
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
                || !repos_of[&org].contains(&repo)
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
    if !problems.is_empty() {
        return Err(problems);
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
        skipped: (skip.into_iter().collect(), skipped_repositories),
    })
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
    for domain in DOMAINS {
        if config
            .pointer(&format!("/services/{WIKI}/{domain}"))
            .is_some_and(truthy)
        {
            out.push((WIKI, domain));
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
    let wiki_on = on.iter().any(|(s, _)| *s == WIKI);
    if wiki_on {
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
        l.push("    default \"\";".to_owned());
        l.push(format!(
            "    \"~^{WIKI}\\|(?<fwd_r_{WIKI}>.+)$\" \"{forge}/$fwd_r_{WIKI}/wiki\";"
        ));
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
    // wiki has no rule here: its page comes from its own map
    l.push(
        if wiki_on {
            "    default $fwd_wbase;"
        } else {
            "    default \"\";"
        }
        .to_owned(),
    );
    for page in &PAGES {
        let s = page.service;
        let repo = page.repository.replace("{repo}", &format!("$fwd_r_{s}"));
        let org = page.family.replace("{org}", &format!("$fwd_o_{s}"));
        l.push(format!(
            "    \"~^{s}\\|(?<fwd_r_{s}>[^|]+)\\|\" \"{forge}{repo}\";"
        ));
        l.push(format!(
            "    \"~^{s}\\|\\|(?<fwd_o_{s}>[^|]+)\\|\" \"{forge}{org}\";"
        ));
        if let Some(level) = page.service_level {
            l.push(format!("    \"{s}|||\" \"{forge}{level}\";"));
        }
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
        // wiki: a name below wiki.<domain> only, never the bare name
        let below = if *service == WIKI {
            "[a-z0-9.-]+\\."
        } else {
            "(?:[a-z0-9.-]+\\.)?"
        };
        l.push(format!(
            "    \"~^{below}{service}\\.{d}$\" \"{service}-{}\";",
            domain.replace('.', "-")
        ));
    }
    l.push("}".to_owned());
    l.push(String::new());
    let mut alternatives: Vec<(&str, Vec<&str>)> = Vec::new();
    for (service, domain) in on.iter().filter(|(s, _)| *s != WIKI) {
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
    // wiki: one label (a repository) or two (letter word, family word) below it, and nothing at wiki.<domain> itself
    names.extend(on.iter().filter(|(s, _)| *s == WIKI).map(|(_, domain)| {
        format!(
            "    server_name \"~^(?<fwd_sub>[a-z0-9-]+(?:\\.[a-z0-9-]+)?)\\.(?<fwd_svc>{WIKI})\\.{}$\";",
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
        if *service != "git" && *service != WIKI {
            names.push(format!("{service}.{domain}"));
        }
        names.push(format!("*.{service}.{domain}"));
        if *service == WIKI {
            // the readable names end in a family's word; the keys and the family level have no wiki name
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
        let name = format!("fwd-{service}-{}", domain.replace('.', "-"));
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
    if on.iter().any(|(s, _)| *s == WIKI) {
        // the names below wiki.<domain> (the resolver answers exactly these) and the ambiguous ones
        summary["wiki_names"] = json!(built.wiki_names.keys().collect::<Vec<_>>());
        summary["wiki_duplicates"] = json!(built
            .wiki_duplicates
            .iter()
            .map(|(n, r)| json!({"name": n, "repositories": r}))
            .collect::<Vec<_>>());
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
        assert!(!out.conf.contains("prs-corbet-ch"));
        assert!(out.conf.contains("issues-corbet-ch"));
        assert!(!out.certificates.contains("fwd-prs-corbet-ch"));
        assert!(out.certificates.contains("fwd-issues-corbet-ch"));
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
            .contains("\"~^[a-z0-9.-]+\\.wiki\\.corbet\\.ch$\" \"wiki-corbet-ch\";"));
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
