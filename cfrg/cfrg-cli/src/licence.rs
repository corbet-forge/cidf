//! `cfrg licence check`: what the files of every repository say about its licence, beside what the declaration says
//! (`repositories.<owner>/<repo>.licence`). Reads the forge's API only and writes nothing.
//!
//! A licence is never guessed: a repository without the field is listed as not set. Compared are the licence texts at
//! the root (`LICENSE*`, `COPYING*`, `LICENSES/`) and the `license` of `Cargo.toml`, `package.json` and
//! `pyproject.toml`; with one value per folder, those of each folder. SPDX lines in source files are not read.

use crate::profile::Patient;
use cfrgl::Result;
use cidf::http::{Http, Method, Request};
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::PathBuf};

#[derive(clap::Args)]
pub struct Options {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// One line per repository of every declared organisation: visibility, declared, found, verdict.
    Check(Check),
}

#[derive(clap::Args)]
struct Check {
    /// The declaration file.
    #[arg(long)]
    source: PathBuf,
    /// The primary forge.
    #[arg(long)]
    forge: String,
    /// Read only these organisations.
    #[arg(long)]
    only: Vec<String>,
    /// Never read these organisations.
    #[arg(long)]
    skip: Vec<String>,
    /// Environment variable with a token, for the private repositories; public reads work without.
    #[arg(long, default_value = "FORGEJO_TOKEN")]
    token_env: String,
}

const NO_LICENCE: &str = "none: private, all rights reserved";
const MANIFESTS: [&str; 3] = ["Cargo.toml", "package.json", "pyproject.toml"];

pub fn run(options: Options) -> Result<()> {
    let Action::Check(options) = options.action;
    let token = std::env::var(&options.token_env)
        .ok()
        .filter(|t| !t.is_empty());
    // no paced host: everything is read from our own forge
    let client = Patient::new(cidf::http::Client::default(), "", std::thread::sleep);
    let forge = Forge {
        http: &client,
        base: options.forge.trim_end_matches('/').to_owned(),
        token: token.as_deref(),
    };
    let declaration: Value = serde_json::from_slice(&fs::read(&options.source)?)?;
    println!("repository\tvisibility\tdeclared\tfound\tverdict");
    let outcome = check(&forge, &declaration, &options, &mut |line| {
        println!("{line}")
    })?;
    println!("{outcome}");
    if outcome.differ > 0 {
        return Err(format!("licence: {} repositories differ", outcome.differ).into());
    }
    Ok(())
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Outcome {
    read: usize,
    unset: usize,
    differ: usize,
    unread: usize,
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} read, {} not set, {} differ, {} not read",
            self.read, self.unset, self.differ, self.unread
        )
    }
}

fn check(
    forge: &Forge,
    declaration: &Value,
    options: &Check,
    line: &mut dyn FnMut(String),
) -> Result<Outcome> {
    let organizations = declaration["organizations"]
        .as_object()
        .ok_or("licence: the declaration has no `organizations`")?;
    let mut outcome = Outcome::default();
    for org in organizations.keys() {
        if options.skip.contains(org) || (!options.only.is_empty() && !options.only.contains(org)) {
            continue;
        }
        let repositories = match forge.repositories(org) {
            Ok(repositories) => repositories,
            Err(e) => {
                outcome.unread += 1;
                line(format!("{org}\t\t\t\tnot read: {e}"));
                continue;
            }
        };
        for repository in repositories {
            let Some(name) = repository["name"].as_str() else {
                continue;
            };
            let key = format!("{org}/{name}");
            let visibility = if repository["private"] == true {
                "private"
            } else {
                "public"
            };
            let declared = &declaration["repositories"][&key]["licence"];
            let shown = match declared {
                Value::Null => String::new(),
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let (found, verdict) = if repository["empty"] == true {
                (
                    "empty".to_owned(),
                    if declared.is_null() {
                        "not set"
                    } else {
                        "empty"
                    }
                    .to_owned(),
                )
            } else {
                match forge.judge(&key, declared) {
                    Ok((found, verdict)) => {
                        line(format!("{key}\t{visibility}\t{shown}\t{found}\t{verdict}"));
                        outcome.read += 1;
                        outcome.unset += usize::from(verdict == "not set");
                        outcome.differ += usize::from(verdict.starts_with("differs"));
                    }
                    Err(e) => {
                        outcome.unread += 1;
                        line(format!("{key}\t{visibility}\t{shown}\t\tnot read: {e}"));
                    }
                }
                continue;
            };
            outcome.read += 1;
            outcome.unset += usize::from(verdict == "not set");
            line(format!("{key}\t{visibility}\t{shown}\t{found}\t{verdict}"));
        }
    }
    if outcome.read == 0 && outcome.unread > 0 {
        return Err("licence: nothing could be read".into());
    }
    Ok(outcome)
}

/// What one folder of a repository says.
#[derive(Default)]
struct Folder {
    /// The licences its licence texts hold, without `-only` and `-or-later`.
    texts: BTreeSet<String>,
    /// Those of the folder's own licence files. `LICENSES/` also holds the texts of what was taken in from others, so
    /// only these can be too many.
    own: BTreeSet<String>,
    has_text: bool,
    /// `(manifest, expression)`.
    manifests: Vec<(String, String)>,
    folders: Vec<String>,
}

impl Folder {
    fn says(&self) -> String {
        let mut said = Vec::new();
        if self.has_text {
            said.push(if self.texts.is_empty() {
                "own wording".to_owned()
            } else {
                self.texts.iter().cloned().collect::<Vec<_>>().join(", ")
            });
        } else {
            said.push("no licence file".to_owned());
        }
        said.extend(
            self.manifests
                .iter()
                .map(|(file, expression)| format!("{file}: {expression}")),
        );
        said.join("; ")
    }

    /// Where this folder differs from the declared value.
    fn differs(&self, declared: &str) -> Vec<String> {
        let mut wrong = Vec::new();
        if declared == "upstream" {
            return wrong;
        }
        if declared == NO_LICENCE {
            if self.has_text || !self.manifests.is_empty() {
                wrong.push("a licence is stated".to_owned());
            }
            return wrong;
        }
        let want = ids(declared);
        if !self.has_text {
            wrong.push("no licence file".to_owned());
        } else {
            let missing: Vec<_> = want.difference(&self.texts).cloned().collect();
            // the LGPL is written as additions to the GPL, so its text comes with it
            let extra: Vec<_> = self
                .own
                .difference(&want)
                .filter(|id| {
                    !(id.starts_with("GPL-") && want.iter().any(|w| w.starts_with("LGPL-")))
                })
                .cloned()
                .collect();
            if !missing.is_empty() {
                wrong.push(format!("no text of {}", missing.join(", ")));
            }
            if !extra.is_empty() {
                wrong.push(format!("also a text of {}", extra.join(", ")));
            }
        }
        for (file, expression) in &self.manifests {
            if words(expression) != words(declared) {
                wrong.push(format!("{file} says {expression}"));
            }
        }
        wrong
    }
}

fn base_id(id: &str) -> String {
    id.trim_end_matches("-only")
        .trim_end_matches("-or-later")
        .trim_end_matches('+')
        .to_owned()
}

/// The words of an expression in no particular order: `MIT OR Apache-2.0` is `Apache-2.0 OR MIT`, not `... AND ...`.
fn words(expression: &str) -> Vec<String> {
    let mut words: Vec<String> = expression
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    words.sort();
    words
}

fn ids(expression: &str) -> BTreeSet<String> {
    words(expression)
        .iter()
        .filter(|w| !matches!(w.as_str(), "AND" | "OR" | "WITH"))
        .map(|w| base_id(w))
        .collect()
}

/// The licences a licence text holds; a short file that only names them counts as well.
fn recognise(text: &str) -> BTreeSet<String> {
    let flat = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut found = BTreeSet::new();
    let mut add = |id: &str| {
        found.insert(id.to_owned());
    };
    // These two name the licence they turn into, which is not theirs today.
    if flat.contains("business source license") {
        add("BUSL-1.1");
    } else if flat.contains("functional source license") {
        add(if flat.contains("fsl-1.1-mit") {
            "FSL-1.1-MIT"
        } else {
            "FSL-1.1-ALv2"
        });
    } else if flat.contains("spdx-license-identifier:") {
        for word in text
            .split("SPDX-License-Identifier:")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .map(ids)
            .unwrap_or_default()
        {
            add(&word);
        }
    } else if flat.len() < 1000 && flat.contains("is licensed under") {
        for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || "-.+".contains(c))) {
            let word = word.trim_end_matches('.').trim_end_matches(".txt");
            if ["MIT", "Apache-2.0", "MPL-2.0"].contains(&word)
                || (word.starts_with("LGPL-")
                    || word.starts_with("GPL-")
                    || word.starts_with("AGPL-"))
            {
                add(&base_id(word));
            }
        }
    } else {
        let version = |name: &str| {
            let head = flat.split(name).nth(1).unwrap_or_default();
            if head
                .trim_start_matches([',', ' '])
                .starts_with("version 2.1")
            {
                "2.1"
            } else if head.trim_start_matches([',', ' ']).starts_with("version 2") {
                "2.0"
            } else {
                "3.0"
            }
        };
        // The title decides: each GNU text also names the others.
        let title: String = flat.chars().take(200).collect();
        if title.contains("gnu affero general public license") {
            add(&format!(
                "AGPL-{}",
                version("gnu affero general public license")
            ));
        } else if title.contains("gnu lesser general public license") {
            add(&format!(
                "LGPL-{}",
                version("gnu lesser general public license")
            ));
        } else if title.contains("gnu general public license") {
            add(&format!("GPL-{}", version("gnu general public license")));
        }
        if title.contains("linking exception") {
            add("LGPL-3.0-linking-exception");
        }
        if flat.contains("permission is hereby granted, free of charge") {
            add("MIT");
        }
        if title.contains("apache license") {
            add("Apache-2.0");
        }
        if title.contains("mozilla public license") {
            add("MPL-2.0");
        }
        if title.contains("attribution 3.0 unported") {
            add("CC-BY-3.0");
        }
    }
    found
}

/// The `license` a manifest states: its own package's, else the one its workspace gives.
fn manifest_licence(file: &str, text: &str) -> Option<String> {
    let string = |v: &toml::Value| v.as_str().map(str::to_owned);
    match file {
        "package.json" => serde_json::from_str::<Value>(text).ok()?["license"]
            .as_str()
            .map(str::to_owned),
        _ => {
            let table: toml::Table = toml::from_str(text).ok()?;
            let at = |a: &str, b: &str| table.get(a)?.get(b);
            if file == "Cargo.toml" {
                at("package", "license")
                    .and_then(string)
                    .or_else(|| at("workspace", "package")?.get("license").and_then(string))
            } else {
                let value = at("project", "license")?;
                string(value).or_else(|| value.get("text").and_then(string))
            }
        }
    }
}

struct Forge<'a> {
    http: &'a dyn Http,
    base: String,
    token: Option<&'a str>,
}

impl Forge<'_> {
    /// `Ok(None)` for 404.
    fn get(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let url = format!("{}/api/v1/{path}", self.base);
        let mut request =
            Request::new(Method::Get, &url).header("User-Agent", cfrgf::agent::user_agent());
        if let Some(token) = self.token {
            request = request.header("Authorization", format!("token {token}"));
        }
        let answer = self.http.send(&request)?;
        match answer.status {
            200 => Ok(Some(answer.body)),
            404 => Ok(None),
            status => Err(format!("licence: HTTP {status} from {url}").into()),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<Value>> {
        Ok(match self.get(path)? {
            Some(body) => serde_json::from_slice(&body)?,
            None => Vec::new(),
        })
    }

    fn repositories(&self, org: &str) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        for page in 1.. {
            let items = self.list(&format!("orgs/{org}/repos?limit=50&page={page}"))?;
            let n = items.len();
            all.extend(items);
            if n < 50 {
                break;
            }
        }
        Ok(all)
    }

    fn text(&self, repository: &str, path: &str) -> Result<String> {
        let body = self.get(&format!("repos/{repository}/raw/{path}"))?;
        Ok(String::from_utf8_lossy(&body.unwrap_or_default()).into_owned())
    }

    fn folder(&self, repository: &str, folder: &str) -> Result<Folder> {
        let (at, prefix) = if folder == "." {
            (String::new(), String::new())
        } else {
            (format!("/{folder}"), format!("{folder}/"))
        };
        let mut said = Folder::default();
        for entry in self.list(&format!("repos/{repository}/contents{at}"))? {
            let (Some(name), Some(kind)) = (entry["name"].as_str(), entry["type"].as_str()) else {
                continue;
            };
            let upper = name.to_ascii_uppercase();
            if kind == "dir" && name == "LICENSES" {
                for text in self.list(&format!("repos/{repository}/contents/{prefix}LICENSES"))? {
                    if let Some(id) = text["name"].as_str().and_then(|n| n.strip_suffix(".txt")) {
                        said.has_text = true;
                        // one file may be named after a whole expression
                        said.texts.extend(ids(id));
                    }
                }
            } else if kind == "dir" {
                if !name.starts_with('.') {
                    said.folders.push(format!("{prefix}{name}"));
                }
            } else if ["LICENSE", "LICENCE", "COPYING"]
                .iter()
                .any(|p| upper.starts_with(p))
            {
                said.has_text = true;
                let text = self.text(repository, &format!("{prefix}{name}"))?;
                let held = recognise(&text);
                said.texts.extend(held.iter().cloned());
                said.own.extend(held);
            } else if MANIFESTS.contains(&name) {
                let text = self.text(repository, &format!("{prefix}{name}"))?;
                if let Some(expression) = manifest_licence(name, &text) {
                    said.manifests.push((name.to_owned(), expression));
                }
            }
        }
        Ok(said)
    }

    /// What the files say, and the verdict against the declared value.
    fn judge(&self, repository: &str, declared: &Value) -> Result<(String, String)> {
        let root = self.folder(repository, ".")?;
        let mut found = root.says();
        // A repository of several projects states them in its folders.
        if !root.has_text && !declared.is_object() {
            for folder in &root.folders {
                let said = self.folder(repository, folder)?;
                if said.has_text || !said.manifests.is_empty() {
                    found.push_str(&format!(" | {folder}: {}", said.says()));
                }
            }
        }
        let mut wrong = Vec::new();
        match declared {
            Value::Null => return Ok((found, "not set".to_owned())),
            Value::String(value) => wrong = root.differs(value),
            Value::Object(by_folder) => {
                for (folder, value) in by_folder {
                    let value = value.as_str().unwrap_or_default();
                    let here;
                    let said = if folder == "." {
                        &root
                    } else {
                        here = self.folder(repository, folder)?;
                        found.push_str(&format!(" | {folder}: {}", here.says()));
                        &here
                    };
                    wrong.extend(
                        said.differs(value)
                            .into_iter()
                            .map(|w| format!("{folder}: {w}")),
                    );
                }
                // a folder with a licence of its own needs a value of its own
                for folder in &root.folders {
                    if !by_folder.contains_key(folder) {
                        let said = self.folder(repository, folder)?;
                        if said.has_text {
                            wrong.push(format!("{folder}: no value declared"));
                        }
                    }
                }
            }
            _ => wrong.push("not a licence value".to_owned()),
        }
        let verdict = if wrong.is_empty() {
            "matches".to_owned()
        } else {
            format!("differs: {}", wrong.join("; "))
        };
        Ok((found, verdict))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cidf::http::Response;
    use std::collections::BTreeMap;

    struct Fake(BTreeMap<String, String>);

    impl Http for Fake {
        fn send(&self, request: &Request) -> cidf::Result<Response> {
            assert_eq!(request.method, Method::Get);
            let path = request.url.strip_prefix("https://f/api/v1/").unwrap();
            let body = self.0.get(path);
            Ok(Response {
                status: if body.is_some() { 200 } else { 404 },
                headers: Vec::new(),
                body: body.cloned().unwrap_or_default().into_bytes(),
                url: request.url.clone(),
            })
        }
    }

    const MIT: &str = "MIT License\n\nPermission is hereby granted, free of charge, to any person";

    fn answers() -> Fake {
        let file = |name: &str| serde_json::json!({"name": name, "type": "file"});
        let dir = |name: &str| serde_json::json!({"name": name, "type": "dir"});
        let repo = |name: &str| serde_json::json!({"name": name, "private": false, "empty": false});
        let mut a = BTreeMap::new();
        let mut put = |path: &str, body: String| {
            a.insert(path.to_owned(), body);
        };
        let list = |items: Vec<Value>| Value::Array(items).to_string();
        put(
            "orgs/o/repos?limit=50&page=1",
            list(vec![repo("good"), repo("bad"), repo("many")]),
        );
        put(
            "repos/o/good/contents",
            list(vec![dir("LICENSES"), file("LICENSE"), file("Cargo.toml")]),
        );
        put(
            "repos/o/good/contents/LICENSES",
            list(vec![
                file("LGPL-3.0-only.txt"),
                file("LGPL-3.0-linking-exception.txt"),
                file("GPL-3.0-only.txt"),
                // of code taken in: present, not held against the value
                file("OFL-1.1.txt"),
            ]),
        );
        put(
            "repos/o/good/raw/Cargo.toml",
            "[workspace.package]\nlicense = \"LGPL-3.0-only WITH LGPL-3.0-linking-exception\"\n"
                .into(),
        );
        put(
            "repos/o/bad/contents",
            list(vec![file("LICENSE-MIT"), file("package.json")]),
        );
        put("repos/o/bad/raw/LICENSE-MIT", MIT.into());
        put(
            "repos/o/bad/raw/package.json",
            "{\"license\":\"MIT\"}".into(),
        );
        put("repos/o/many/contents", list(vec![dir("a"), dir("b")]));
        put("repos/o/many/contents/a", list(vec![file("LICENSE")]));
        put("repos/o/many/raw/a/LICENSE", MIT.into());
        put("repos/o/many/contents/b", list(vec![file("main.rs")]));
        Fake(a)
    }

    fn run_with(repositories: Value) -> (Vec<String>, Outcome) {
        let fake = answers();
        let forge = Forge {
            http: &fake,
            base: "https://f".into(),
            token: None,
        };
        let declaration =
            serde_json::json!({"organizations": {"o": {}}, "repositories": repositories});
        let options = Check {
            source: PathBuf::new(),
            forge: String::new(),
            only: Vec::new(),
            skip: Vec::new(),
            token_env: "X".into(),
        };
        let mut lines = Vec::new();
        let outcome = check(&forge, &declaration, &options, &mut |l| lines.push(l)).unwrap();
        (lines, outcome)
    }

    #[test]
    fn without_the_field_the_files_are_listed_and_nothing_is_guessed() {
        let (lines, outcome) = run_with(serde_json::json!({}));
        assert_eq!((outcome.read, outcome.unset, outcome.differ), (3, 3, 0));
        assert!(lines[1].contains("MIT; package.json: MIT"), "{lines:?}");
        assert!(lines[2].contains("no licence file | a: MIT"), "{lines:?}");
    }

    #[test]
    fn a_declared_value_is_compared_with_texts_and_manifests() {
        let (lines, outcome) = run_with(serde_json::json!({
            "o/good": {"licence": "LGPL-3.0-only WITH LGPL-3.0-linking-exception"},
            "o/bad": {"licence": "MIT OR Apache-2.0"},
            "o/many": {"licence": {".": "upstream", "a": "MIT"}},
        }));
        assert!(lines[0].ends_with("\tmatches"), "{lines:?}");
        assert!(
            lines[1].contains("differs: no text of Apache-2.0; package.json says MIT"),
            "{lines:?}"
        );
        assert!(lines[2].ends_with("\tmatches"), "{lines:?}");
        assert_eq!((outcome.differ, outcome.unset), (1, 0));
    }

    #[test]
    fn the_texts_are_told_apart() {
        let found = |t: &str| recognise(t).into_iter().collect::<Vec<_>>();
        assert_eq!(found("GNU LESSER GENERAL PUBLIC LICENSE\n Version 3, 29 June 2007\n This version of the GNU Lesser General Public License incorporates the GNU General Public License"), ["LGPL-3.0"]);
        assert_eq!(
            found("GNU GENERAL PUBLIC LICENSE\n Version 2, June 1991"),
            ["GPL-2.0"]
        );
        assert_eq!(found("Functional Source License, Version 1.1, ALv2 Future License ... Apache License, Version 2.0"), ["FSL-1.1-ALv2"]);
        assert_eq!(
            found(
                "                              Apache License\n                        Version 2.0"
            ),
            ["Apache-2.0"]
        );
        assert_eq!(
            found(
                "x is licensed under LGPL-3.0-only WITH LGPL-3.0-linking-exception. See LICENSES/."
            ),
            ["LGPL-3.0", "LGPL-3.0-linking-exception"]
        );
        assert_eq!(words("MIT OR Apache-2.0"), words("Apache-2.0 OR MIT"));
        assert_ne!(words("MIT OR Apache-2.0"), words("MIT AND Apache-2.0"));
    }
}
