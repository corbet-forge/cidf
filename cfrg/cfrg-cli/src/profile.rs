//! `cfrg profile render`: one profile per organisation, the same words on every forge.
//!
//! Source of truth: a declaration file (`organizations.<name>.{name,description,website}` and
//! `repositories.<org>/<name>.{visibility,settings.description}`) and a directory of texts. The repository table of each
//! carrier lists what exists on THAT forge, read at every run. An organisation that cannot be read is left as it is and
//! named; the others go on, and only a run that could read none of them fails. An organisation with no repository to
//! list has no page: nothing of it is written, its own fields included. Reads are repeated with growing pauses (see
//! [`Patient`]).
//!
//! The texts directory holds the page template `README.md` and the shared files (`CONTRIBUTING.md`, ...). A file at
//! `<texts>/<org>/<file>` replaces the shared one for that organisation. The template's placeholders are `{title}`,
//! `{description}`, `{website}`, `{find}`, `{repositories}` and `{links}`: the file `links.md`, in which `{base}` is
//! where the shared files lie on that forge; empty, like the shared files, where nothing is listed.

use cfrgl::Result;
use cidf::{
    blob_id,
    http::{Http, Method, Request},
    manage::Admin,
    manage_repos::{editor, Editor, OrganizationEdit},
    Api, Change, CommitWrite, Expected, Identity, NewCommit, NewFile, RepoId,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The pauses between the attempts of one read; a forge that names a longer one is obeyed.
const PAUSES: [u64; 4] = [2, 10, 30, 90];
/// How many reads go to GitLab in a row before a pause, and how long that is.
const BURST: u32 = 20;
const BURST_PAUSE: Duration = Duration::from_secs(60);
/// A wait longer than this is said on standard error.
const SAY_ABOVE: Duration = Duration::from_secs(5);

/// A client that reads patiently: a GET that did not arrive, or was answered with a rate limit or a gateway error, is
/// repeated after a pause; reads of one paced host go in bursts. Writes pass through unchanged.
pub(crate) struct Patient<H> {
    inner: H,
    /// The address whose reads are paced.
    paced: String,
    burst: AtomicU32,
    pause: fn(Duration),
}

impl<H: Http> Patient<H> {
    pub(crate) fn new(inner: H, paced: &str, pause: fn(Duration)) -> Self {
        Self {
            inner,
            // an empty address paces nothing
            paced: if paced.is_empty() {
                String::new()
            } else {
                format!("{}/", paced.trim_end_matches('/'))
            },
            burst: AtomicU32::new(0),
            pause,
        }
    }
}

/// What the answer asks to wait before the next attempt; `None`: the answer stands.
fn wait_asked(response: &cidf::http::Response, now: u64) -> Option<Duration> {
    let number = |name: &str| response.header(name)?.trim().parse::<u64>().ok();
    let after = number("retry-after");
    // GitHub says "no more until then" with a 403 and no `Retry-After`.
    let reset = (number("x-ratelimit-remaining") == Some(0))
        .then(|| number("x-ratelimit-reset"))
        .flatten()
        .map(|at| at.saturating_sub(now) + 1);
    let asked = after.or(reset);
    match response.status {
        429 | 500 | 502 | 503 | 504 => Some(Duration::from_secs(asked.unwrap_or(0))),
        403 => asked.map(Duration::from_secs),
        _ => None,
    }
}

/// The line said before a long wait: which host, why, and until when (UTC).
fn wait_line(url: &str, why: &str, wait: Duration, now: u64) -> String {
    let host = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or(host);
    let until = now + wait.as_secs();
    format!(
        "profile: waiting for {host} ({why}) until {:02}:{:02}:{:02} UTC, {} s",
        until / 3600 % 24,
        until / 60 % 60,
        until % 60,
        wait.as_secs()
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl<H: Http> Patient<H> {
    fn wait(&self, url: &str, why: &str, wait: Duration) {
        if wait > SAY_ABOVE {
            eprintln!("{}", wait_line(url, why, wait, now()));
        }
        (self.pause)(wait);
    }
}

impl<H: Http> Http for Patient<H> {
    fn send(&self, request: &Request) -> cidf::Result<cidf::http::Response> {
        if !matches!(request.method, Method::Get | Method::Head) {
            return self.inner.send(request);
        }
        let mut attempt = 0;
        loop {
            if !self.paced.is_empty() && request.url.starts_with(&self.paced) {
                let before = self.burst.fetch_add(1, Ordering::Relaxed);
                if before > 0 && before.is_multiple_of(BURST) {
                    self.wait(&request.url, "pause between bursts of reads", BURST_PAUSE);
                }
            }
            let answer = self.inner.send(request);
            let status = answer.as_ref().ok().map(|response| response.status);
            let asked = match &answer {
                Ok(response) => wait_asked(response, now()),
                Err(cidf::Error::Transport { .. }) => Some(Duration::ZERO),
                Err(_) => None,
            };
            match (asked, PAUSES.get(attempt)) {
                (Some(asked), Some(&pause)) => {
                    let wait = asked.max(Duration::from_secs(pause));
                    let why =
                        status.map_or_else(|| "no answer".to_owned(), |s| format!("HTTP {s}"));
                    self.wait(&request.url, &why, wait);
                }
                _ => return answer,
            }
            attempt += 1;
        }
    }
}

#[derive(clap::Args)]
pub struct Options {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand)]
enum Action {
    /// Write the profile repositories of every declared organisation below `--out`; only files that differ are touched.
    Render(Render),
}

#[derive(clap::Args)]
struct Render {
    /// The declaration file.
    #[arg(long)]
    source: PathBuf,
    /// The directory of the page template and the shared files.
    #[arg(long)]
    texts: PathBuf,
    #[arg(long)]
    out: PathBuf,
    /// The primary forge.
    #[arg(long)]
    forge: String,
    /// Render only these organisations.
    #[arg(long)]
    only: Vec<String>,
    /// Never render these organisations.
    #[arg(long)]
    skip: Vec<String>,
    /// A table with more rows than this is folded.
    #[arg(long, default_value_t = 30)]
    fold_above: usize,
    #[arg(long, default_value = "https://api.github.com")]
    github_api: String,
    #[arg(long, default_value = "https://gitlab.com")]
    gitlab: String,
    /// Environment variable with a token for the GitHub reads (a higher request allowance); public reads work without.
    #[arg(long, default_value = "GITHUB_TOKEN")]
    github_token_env: String,
    /// Also write the result to the primary forge: each profile repository that is there, and the organisation's name,
    /// description and website. Only differences are written; a hand edit is overwritten and reported.
    #[arg(long)]
    publish: bool,
    /// Environment variable with the primary forge's token (for `--publish`).
    #[arg(long, default_value = "FORGEJO_TOKEN")]
    forge_token_env: String,
    /// Author and committer of the published commits, as `Name <address>` (required with `--publish`).
    #[arg(long, required_if_eq("publish", "true"))]
    author: Option<String>,
}

/// One file of a rendering. `repository` is `None` for the organisation's own fields.
struct File {
    org: String,
    repository: Option<&'static str>,
    path: String,
    content: String,
}

struct Rendering {
    report: Vec<String>,
    /// Only what this run rendered: the output directory may hold other things.
    files: Vec<File>,
}

pub fn run(options: Options) -> Result<()> {
    let Action::Render(options) = options.action;
    let token = std::env::var(&options.github_token_env)
        .ok()
        .filter(|t| !t.is_empty());
    let client = Patient::new(
        cidf::http::Client::default(),
        &options.gitlab,
        std::thread::sleep,
    );
    let rendering = render(&client, &options, token.as_deref())?;
    for line in &rendering.report {
        println!("{line}");
    }
    if options.publish {
        let token = std::env::var(&options.forge_token_env)
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("profile: {} is not set", options.forge_token_env))?;
        let author = identity(options.author.as_deref().unwrap_or_default())?;
        let forge = cidf::detect(&client, &options.forge, Some(cidf::Kind::Forgejo))?;
        let http: std::sync::Arc<dyn Http> = std::sync::Arc::new(Patient::new(
            cidf::http::Client::default(),
            &options.gitlab,
            std::thread::sleep,
        ));
        let token = cidf::Token::new(&token);
        let admin = cidf::manage::administer(forge.clone(), http.clone(), Some(token.clone()));
        let api = cidf::connect(forge.clone(), http.clone(), Some(token.clone()));
        let editor = editor(forge, http, Some(token));
        for line in publish(
            &admin,
            &editor,
            api.as_ref(),
            &rendering.files,
            &author,
            &options.only,
        )? {
            println!("{line}");
        }
    }
    Ok(())
}

fn identity(text: &str) -> Result<Identity> {
    let (name, rest) = text
        .split_once('<')
        .ok_or("profile: the author is `Name <address>`")?;
    let email = rest
        .strip_suffix('>')
        .ok_or("profile: the author is `Name <address>`")?;
    Ok(Identity {
        name: name.trim().to_owned(),
        email: email.to_owned(),
    })
}

const PUBLISH_MESSAGE: &str = "profile: rendered from the declaration";

/// Write the rendered organisations to the primary forge. A repository that is not there is reported, not created:
/// repositories come from the declaration. Files the rendering does not have are left alone. A failure of one
/// organisation does not stop the others.
fn publish(
    admin: &Admin,
    editor: &Editor,
    api: &dyn Api,
    files: &[File],
    author: &Identity,
    named: &[String],
) -> Result<Vec<String>> {
    let mut orgs: BTreeMap<&str, Vec<&File>> = BTreeMap::new();
    for file in files {
        orgs.entry(&file.org).or_default().push(file);
    }
    let mut report = Vec::new();
    let mut failed = Vec::new();
    for (org, files) in &orgs {
        let named = named.iter().any(|n| n == org);
        if let Err(e) = publish_org(admin, editor, api, (org, named), files, author, &mut report) {
            report.push(format!("{org}: FAILED: {e}"));
            failed.push(*org);
        }
    }
    if failed.is_empty() {
        Ok(report)
    } else {
        for line in &report {
            println!("{line}");
        }
        Err(format!("profile: not published: {}", failed.join(", ")).into())
    }
}

fn publish_org(
    admin: &Admin,
    editor: &Editor,
    api: &dyn Api,
    (org, named): (&str, bool),
    files: &[&File],
    author: &Identity,
    report: &mut Vec<String>,
) -> Result<()> {
    let fields = files
        .iter()
        .find(|f| f.repository.is_none())
        .ok_or("no fields were rendered")?;
    let fields: Value = serde_json::from_str(&fields.content)?;
    let field = |key: &str| fields[key].as_str().unwrap_or_default().to_owned();
    let live = admin
        .organization(org)?
        .ok_or_else(|| format!("no organisation {org}"))?;
    // the forge sets all four from an edit, so what is not declared is sent back as it is
    let or = |declared: String, live: &str| {
        if declared.is_empty() {
            live.to_owned()
        } else {
            declared
        }
    };
    let want = OrganizationEdit {
        full_name: or(field("name"), &live.full_name),
        website: or(field("website"), &live.website),
        location: live.location.clone(),
        description: field("description"),
    };
    let had = [&live.full_name, &live.website, &live.description];
    if had != [&want.full_name, &want.website, &want.description] {
        editor.edit_organization(org, &want)?;
        report.push(format!(
            "{org}: the organisation's fields replaced; they were {had:?}"
        ));
    }
    for carrier in Carrier::ALL {
        let name = carrier.repository();
        let mut changes: Vec<Change> = files
            .iter()
            .filter(|f| f.repository == Some(name))
            .map(|f| Change::Write {
                path: f.path.clone(),
                content: f.content.clone().into_bytes(),
                expected: None,
            })
            .collect();
        if changes.is_empty() {
            continue;
        }
        let repo = RepoId::new(org, name);
        let Some(view) = admin.repository_view(&repo)? else {
            report.push(format!("{org}/{name}: not on the forge, declare it"));
            continue;
        };
        // A private .github holds what its members wrote for each other.
        if carrier == Carrier::Github && view.private && !named {
            report.push(format!(
                "{org}/{name}: private, not written (only when --only names {org})"
            ));
            continue;
        }
        let branch = if view.default_branch.is_empty() {
            "main".to_owned()
        } else {
            view.default_branch
        };
        // The page is ours to write. A shared file is written only where there is none: an organisation's own stays.
        let shared = changes
            .iter()
            .any(|c| matches!(c, Change::Write { path, .. } if path != carrier.page()));
        if !view.empty && shared {
            let head = api
                .branch_head(&repo, &branch)?
                .ok_or_else(|| format!("{org}/{name}: no branch {branch}"))?;
            let there: BTreeMap<String, Option<String>> = api
                .tree(&repo, &head)?
                .into_iter()
                .map(|f| (f.path, f.sha))
                .collect();
            changes.retain_mut(|change| {
                let Change::Write {
                    path,
                    content,
                    expected,
                } = change
                else {
                    return true;
                };
                if path == carrier.page() {
                    return true;
                }
                match there.get(path) {
                    Some(sha) => {
                        if sha.as_deref() != Some(blob_id(content).as_str()) {
                            report.push(format!(
                                "{org}/{name}: {path} is there and differs, left as it is"
                            ));
                        }
                        false
                    }
                    None => {
                        *expected = Some(Expected::Absent);
                        true
                    }
                }
            });
            if changes.is_empty() {
                continue;
            }
        }
        // A repository without a commit has no branch to commit several files to: its first file makes one.
        if view.empty {
            if let Change::Write { path, content, .. } = changes.remove(0) {
                api.write_file(
                    &repo,
                    &NewFile {
                        path,
                        content,
                        message: PUBLISH_MESSAGE.to_owned(),
                        branch: Some(branch.clone()),
                        author: Some((author.name.clone(), author.email.clone())),
                    },
                )?;
                report.push(format!("{org}/{name}: first commit written"));
            }
            if changes.is_empty() {
                continue;
            }
        }
        let commit = NewCommit {
            branch,
            base_if_absent: None,
            message: PUBLISH_MESSAGE.to_owned(),
            author: Some(author.clone()),
            committer: Some(author.clone()),
            expected_head: None,
            changes,
        };
        if let CommitWrite::Committed { commit } = api.commit_files(&repo, &commit)? {
            report.push(format!("{org}/{name}: written, commit {commit}"));
        }
    }
    Ok(())
}

/// The carriers: where the page and the shared files of one forge lie.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Carrier {
    Forge,
    Github,
    Gitlab,
}

impl Carrier {
    const ALL: [Carrier; 3] = [Carrier::Forge, Carrier::Github, Carrier::Gitlab];

    fn label(self) -> &'static str {
        match self {
            Carrier::Forge => "forge",
            Carrier::Github => "GitHub",
            Carrier::Gitlab => "GitLab",
        }
    }

    fn repository(self) -> &'static str {
        match self {
            Carrier::Forge => ".profile",
            Carrier::Github => ".github",
            Carrier::Gitlab => "gitlab-profile",
        }
    }

    fn page(self) -> &'static str {
        match self {
            Carrier::Github => "profile/README.md",
            _ => "README.md",
        }
    }
}

/// What one forge shows of an organisation: its public repositories (lower-case name to the name as written there).
/// What a mirror holds: by lower-case name, the name as written there and whether it has a release there; `None`: the
/// listing does not say, the release is asked for.
type Listing = BTreeMap<String, (String, Option<bool>)>;

/// One page of a GitLab group's projects, each with its latest release: one request where the REST listing would take
/// one more per released repository. A `GET`, so that it is repeated like every other read.
const GITLAB_QUERY: &str =
    "query($org:ID!,$after:String){group(fullPath:$org){projects(first:100,after:$after){\
pageInfo{hasNextPage endCursor} nodes{path visibility releases(first:1){nodes{tagName}}}}}}";

fn gitlab_query(gitlab: &str, org: &str, after: Option<&str>) -> String {
    let variables = serde_json::json!({"org": org, "after": after}).to_string();
    format!(
        "{gitlab}/api/graphql?query={}&variables={}",
        encoded(GITLAB_QUERY),
        encoded(&variables)
    )
}

fn encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

struct Forges<'a> {
    http: &'a dyn Http,
    forge: String,
    github_api: String,
    gitlab: String,
    token: Option<&'a str>,
}

impl Forges<'_> {
    /// `Ok(None)` for 404; any other answer than 200 and 404 is an error.
    fn get(&self, url: &str, github: bool) -> Result<Option<Value>> {
        let mut request =
            Request::new(Method::Get, url).header("User-Agent", cfrgf::agent::user_agent());
        if let (true, Some(token)) = (github, self.token) {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let answer = self.http.send(&request)?;
        match answer.status {
            200 => Ok(Some(serde_json::from_slice(&answer.body)?)),
            404 => Ok(None),
            status => Err(format!("profile: HTTP {status} from {url}").into()),
        }
    }

    /// Every entry of a paged list; `None` when the organisation is not there.
    fn pages(&self, url: &str, size: usize, github: bool) -> Result<Option<Vec<Value>>> {
        let mut all = Vec::new();
        for page in 1.. {
            let sep = if url.contains('?') { '&' } else { '?' };
            let Some(body) = self.get(&format!("{url}{sep}page={page}"), github)? else {
                return Ok((page > 1).then_some(all));
            };
            let Value::Array(items) = body else {
                return Err(format!("profile: {url} did not answer with a list").into());
            };
            let n = items.len();
            all.extend(items);
            if n < size {
                break;
            }
        }
        Ok(Some(all))
    }

    fn primary(&self, org: &str) -> Result<Option<Vec<Value>>> {
        self.pages(
            &format!("{}/api/v1/orgs/{org}/repos?limit=50", self.forge),
            50,
            false,
        )
    }

    /// A repository that holds only its boilerplate is reserved.
    fn has_content(&self, org: &str, name: &str) -> Result<bool> {
        let url = format!("{}/api/v1/repos/{org}/{name}/contents", self.forge);
        Ok(match self.get(&url, false)? {
            Some(Value::Array(entries)) => entries
                .iter()
                .filter_map(|e| e["name"].as_str())
                .any(|n| !boilerplate(n)),
            _ => false,
        })
    }

    fn mirror(&self, carrier: Carrier, org: &str) -> Result<Option<Listing>> {
        match carrier {
            Carrier::Github => {
                let url = format!(
                    "{}/orgs/{org}/repos?type=public&per_page=100",
                    self.github_api
                );
                Ok(self.pages(&url, 100, true)?.map(|items| {
                    items
                        .iter()
                        .filter_map(|i| i["name"].as_str())
                        .map(|n| (n.to_lowercase(), (n.to_owned(), None)))
                        .collect()
                }))
            }
            Carrier::Gitlab => self.gitlab_group(org),
            Carrier::Forge => Ok(None),
        }
    }

    /// The public projects of a GitLab group; `None` when the group is not there.
    fn gitlab_group(&self, org: &str) -> Result<Option<Listing>> {
        let mut listing = Listing::new();
        let mut after: Option<String> = None;
        loop {
            let url = gitlab_query(&self.gitlab, org, after.as_deref());
            let Some(body) = self.get(&url, false)? else {
                return Ok(None);
            };
            if let Some(errors) = body.get("errors") {
                return Err(
                    format!("profile: GitLab refused the listing of {org}: {errors}").into(),
                );
            }
            if body["data"]["group"].is_null() {
                return Ok(None);
            }
            let projects = &body["data"]["group"]["projects"];
            let nodes = projects["nodes"]
                .as_array()
                .ok_or_else(|| format!("profile: GitLab did not list the projects of {org}"))?;
            for node in nodes.iter().filter(|n| n["visibility"] == "public") {
                let Some(path) = node["path"].as_str() else {
                    continue;
                };
                let released = node["releases"]["nodes"]
                    .as_array()
                    .is_some_and(|releases| !releases.is_empty());
                listing.insert(path.to_lowercase(), (path.to_owned(), Some(released)));
            }
            if projects["pageInfo"]["hasNextPage"] != true {
                return Ok(Some(listing));
            }
            after = Some(
                projects["pageInfo"]["endCursor"]
                    .as_str()
                    .ok_or_else(|| format!("profile: GitLab gave no next page of {org}"))?
                    .to_owned(),
            );
        }
    }

    /// The page of the latest release on that forge, if it has one there; `known` is what the listing said.
    fn release(
        &self,
        carrier: Carrier,
        org: &str,
        name: &str,
        known: Option<bool>,
    ) -> Result<Option<String>> {
        Ok(match carrier {
            Carrier::Forge => Some(format!("{}/{org}/{name}/releases/latest", self.forge)),
            Carrier::Github => self
                .get(
                    &format!("{}/repos/{org}/{name}/releases/latest", self.github_api),
                    true,
                )?
                .map(|_| format!("https://github.com/{org}/{name}/releases/latest")),
            Carrier::Gitlab => (known == Some(true))
                .then(|| format!("{}/{org}/{name}/-/releases/permalink/latest", self.gitlab)),
        })
    }

    fn web(&self, carrier: Carrier) -> &str {
        match carrier {
            Carrier::Forge => &self.forge,
            Carrier::Github => "https://github.com",
            Carrier::Gitlab => &self.gitlab,
        }
    }
}

fn boilerplate(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    [
        "LICENSE",
        "LICENCE",
        "README",
        "SECURITY",
        "CONTRIBUTING",
        "NOTICE",
        "AUTHORS",
        "CHANGELOG",
    ]
    .iter()
    .any(|p| upper.starts_with(p))
        || upper.starts_with("RENOVATE.JSON")
        || matches!(
            name,
            "REUSE.toml"
                | ".gitignore"
                | ".gitattributes"
                | ".editorconfig"
                | ".ci"
                | ".forgejo"
                | ".github"
        )
}

/// One listed repository of an organisation.
struct Row {
    name: String,
    description: String,
    released: bool,
}

/// The public repositories to show: declared public, there on the primary, neither empty nor reserved; those with a
/// release first, each group by name.
fn rows(declaration: &Value, forges: &Forges, org: &str, primary: &[Value]) -> Result<Vec<Row>> {
    let declared = declaration["repositories"]
        .as_object()
        .ok_or("profile: the declaration has no `repositories`")?;
    let there: BTreeMap<String, &Value> = primary
        .iter()
        .filter_map(|r| Some((r["name"].as_str()?.to_lowercase(), r)))
        .collect();
    let mut rows = Vec::new();
    for (key, entry) in declared {
        let Some((owner, name)) = key.split_once('/') else {
            continue;
        };
        if owner != org || name.starts_with('.') || name == "gitlab-profile" {
            continue;
        }
        if entry["visibility"] != "public" {
            continue;
        }
        let Some(live) = there.get(&name.to_lowercase()) else {
            continue;
        };
        let description = entry["settings"]["description"].as_str().unwrap_or("");
        if live["private"] == true
            || live["empty"] == true
            || description.contains("(reserved)")
            || description.contains("not decided")
            || !forges.has_content(org, name)?
        {
            continue;
        }
        rows.push(Row {
            name: name.to_owned(),
            description: description.to_owned(),
            released: live["release_counter"].as_u64().unwrap_or(0) > 0,
        });
    }
    rows.sort_by_key(|r| (!r.released, r.name.to_lowercase()));
    Ok(rows)
}

fn table(
    forges: &Forges,
    carrier: Carrier,
    org: &str,
    rows: &[Row],
    listing: Option<&Listing>,
    fold_above: usize,
) -> Result<String> {
    let mut lines = Vec::new();
    for row in rows {
        let (name, known) = match listing {
            Some(listing) => match listing.get(&row.name.to_lowercase()) {
                Some((there, released)) => (there, *released),
                None => continue,
            },
            None => (&row.name, None),
        };
        let mut link = format!("[{name}]({}/{org}/{name})", forges.web(carrier));
        if row.released {
            if let Some(url) = forges.release(carrier, org, name, known)? {
                link.push_str(&format!(" ([latest release]({url}))"));
            }
        }
        lines.push(format!(
            "| {link} | {} |",
            row.description.replace('|', "\\|").replace('\n', " ")
        ));
    }
    if lines.is_empty() {
        return Ok(String::new());
    }
    let count = lines.len();
    let table = format!(
        "| Repository | What it is |\n|---|---|\n{}",
        lines.join("\n")
    );
    Ok(if count > fold_above {
        format!("## What is here\n\n<details><summary>All repositories</summary>\n\n{table}\n\n</details>")
    } else {
        format!("## What is here\n\n{table}")
    })
}

/// Fill the template; a placeholder that stands alone on its line and is empty takes the line with it.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in template.lines() {
        let alone = values
            .iter()
            .any(|(key, value)| value.is_empty() && line.trim() == format!("{{{key}}}"));
        if alone {
            continue;
        }
        let mut line = line.to_owned();
        for (key, value) in values {
            line = line.replace(&format!("{{{key}}}"), value);
        }
        // never two blank lines where an empty block was taken out
        if line.is_empty() && lines.last().is_some_and(String::is_empty) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n") + "\n"
}

fn text(texts: &Path, org: &str, file: &str) -> Result<Option<String>> {
    for path in [texts.join(org).join(file), texts.join(file)] {
        match fs::read_to_string(&path) {
            Ok(text) => return Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("profile: {}: {e}", path.display()).into()),
        }
    }
    Ok(None)
}

const SHARED: [&str; 4] = [
    "CONTRIBUTING.md",
    "SECURITY.md",
    "SUPPORT.md",
    "CODE_OF_CONDUCT.md",
];
/// Read by GitHub only, from `.github`.
const GITHUB_ONLY: [&str; 3] = [
    "PULL_REQUEST_TEMPLATE.md",
    "ISSUE_TEMPLATE/bug_report.yml",
    "ISSUE_TEMPLATE/config.yml",
];

/// Write `content` unless the file holds it already; whether it was written.
fn write_if_different(path: &Path, content: &str) -> Result<bool> {
    if fs::read(path).is_ok_and(|old| old == content.as_bytes()) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(true)
}

/// The files of one organisation and the line that says what was done with it.
fn render_org(
    declaration: &Value,
    forges: &Forges,
    options: &Render,
    org: &str,
    entry: &Value,
    description: &str,
) -> Result<(Vec<File>, String)> {
    let mut files = Vec::new();
    let Some(primary) = forges.primary(org)? else {
        return Ok((files, format!("{org}: not on the primary forge, left out")));
    };
    let rows = rows(declaration, forges, org, &primary)?;
    if rows.is_empty() {
        return Ok((files, format!("{org}: nothing to list, left alone")));
    }
    let github = forges.mirror(Carrier::Github, org)?;
    let gitlab = forges.mirror(Carrier::Gitlab, org)?;
    let title = entry["name"].as_str().unwrap_or(org);
    let website = entry["website"].as_str().unwrap_or("");
    let website_line = if website.is_empty() {
        String::new()
    } else {
        format!("Website: <{website}>")
    };
    let mut find = vec![format!("[forge]({}/{org})", forges.forge)];
    if github.is_some() {
        find.push(format!("[GitHub](https://github.com/{org})"));
    }
    if gitlab.is_some() {
        find.push(format!("[GitLab]({}/{org})", forges.gitlab));
    }
    let find = format!("Find us on: {}", find.join(" - "));
    let template = text(&options.texts, org, "README.md")?
        .ok_or("profile: the texts have no README.md template")?;
    for carrier in Carrier::ALL {
        let listing = match carrier {
            Carrier::Forge => None,
            Carrier::Github => match &github {
                Some(l) => Some(l),
                None => continue,
            },
            Carrier::Gitlab => match &gitlab {
                Some(l) => Some(l),
                None => continue,
            },
        };
        let repositories = table(forges, carrier, org, &rows, listing, options.fold_above)?;
        // A page with an empty list helps nobody.
        if repositories.is_empty() {
            continue;
        }
        let base = match carrier {
            Carrier::Forge => format!("{}/{org}/.profile/src/branch/main/", forges.forge),
            Carrier::Github => format!("https://github.com/{org}/.github/blob/main/"),
            Carrier::Gitlab => format!("{}/{org}/gitlab-profile/-/blob/main/", forges.gitlab),
        };
        let links = match text(&options.texts, org, "links.md")? {
            Some(links) => links.trim_end().replace("{base}", &base),
            _ => String::new(),
        };
        let page = fill(
            &template,
            &[
                ("title", title),
                ("description", description),
                ("website", &website_line),
                ("find", &find),
                ("repositories", &repositories),
                ("links", &links),
            ],
        );
        let file = |path: &str, content: String| File {
            org: org.to_owned(),
            repository: Some(carrier.repository()),
            path: path.to_owned(),
            content,
        };
        files.push(file(carrier.page(), page));
        let github_only: &[&str] = if carrier == Carrier::Github {
            &GITHUB_ONLY
        } else {
            &[]
        };
        for name in SHARED.iter().chain(github_only) {
            if let Some(content) = text(&options.texts, org, name)? {
                files.push(file(name, content));
            }
        }
    }
    // The organisation's own fields, the same on every forge. An empty value is one the declaration does not give.
    let name = entry["name"].as_str().unwrap_or("");
    let fields = serde_json::json!({"name": name, "description": description, "website": website});
    files.push(File {
        org: org.to_owned(),
        repository: None,
        path: "fields.json".to_owned(),
        content: serde_json::to_string_pretty(&fields)? + "\n",
    });
    let line = format!(
        "{org}: {} repositories listed ({}{})",
        rows.len(),
        [Carrier::Github, Carrier::Gitlab]
            .iter()
            .zip([&github, &gitlab])
            .map(|(c, l)| match l {
                Some(l) => format!(
                    "{} of them on {}",
                    rows.iter()
                        .filter(|r| l.contains_key(&r.name.to_lowercase()))
                        .count(),
                    c.label()
                ),
                None => format!("no organisation on {}", c.label()),
            })
            .collect::<Vec<_>>()
            .join(", "),
        ""
    );
    Ok((files, line))
}

fn render(http: &dyn Http, options: &Render, token: Option<&str>) -> Result<Rendering> {
    let declaration: Value = serde_json::from_slice(&fs::read(&options.source)?)?;
    let organizations = declaration["organizations"]
        .as_object()
        .ok_or("profile: the declaration has no `organizations`")?;
    let forges = Forges {
        http,
        forge: options.forge.trim_end_matches('/').to_owned(),
        github_api: options.github_api.trim_end_matches('/').to_owned(),
        gitlab: options.gitlab.trim_end_matches('/').to_owned(),
        token,
    };
    // Every organisation is read and rendered before the first file is written.
    let mut files: Vec<File> = Vec::new();
    let mut report = Vec::new();
    let (mut read, mut unread) = (0, Vec::new());
    for (org, entry) in organizations {
        if options.skip.contains(org) || (!options.only.is_empty() && !options.only.contains(org)) {
            continue;
        }
        let Some(description) = entry["description"].as_str() else {
            report.push(format!("{org}: no description declared, left out"));
            continue;
        };
        match render_org(&declaration, &forges, options, org, entry, description) {
            Ok((mut rendered, line)) => {
                read += 1;
                files.append(&mut rendered);
                report.push(line);
            }
            Err(e) => {
                report.push(format!("{org}: left as it is, not read: {e}"));
                unread.push(org.as_str());
            }
        }
    }
    if read == 0 && !unread.is_empty() {
        return Err(format!("profile: nothing could be read: {}", report.join("; ")).into());
    }
    let mut written = 0;
    for file in &files {
        let dir = options.out.join(&file.org);
        let dir = match file.repository {
            Some(repository) => dir.join(repository),
            None => dir,
        };
        written += usize::from(write_if_different(&dir.join(&file.path), &file.content)?);
    }
    report.push(format!(
        "{written} of {} files differed and were written",
        files.len()
    ));
    Ok(Rendering { report, files })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cidf::http::Response;

    struct Fake(BTreeMap<String, (u16, Value)>);

    impl Http for Fake {
        fn send(&self, request: &Request) -> cidf::Result<Response> {
            let (status, body) = self
                .0
                .get(&request.url)
                .cloned()
                .unwrap_or((404, Value::Null));
            Ok(Response {
                status,
                headers: Vec::new(),
                body: body.to_string().into_bytes(),
                url: request.url.clone(),
            })
        }
    }

    fn fake(github: u16) -> Fake {
        let repo = |name: &str, releases: u64| serde_json::json!({"name": name, "private": false, "empty": false, "release_counter": releases});
        let code = serde_json::json!([{"name": "README.md"}, {"name": "src"}]);
        let reserved =
            serde_json::json!([{"name": "README.md"}, {"name": "LICENSE"}, {"name": ".ci"}]);
        let mut answers = BTreeMap::new();
        for (url, status, body) in [
            (
                "https://f/api/v1/orgs/o/repos?limit=50&page=1",
                200,
                serde_json::json!([
                    repo("alib", 0),
                    repo("tool", 2),
                    repo("held", 0),
                    repo("gone", 0)
                ]),
            ),
            ("https://f/api/v1/repos/o/alib/contents", 200, code.clone()),
            ("https://f/api/v1/repos/o/tool/contents", 200, code.clone()),
            ("https://f/api/v1/repos/o/gone/contents", 200, code),
            ("https://f/api/v1/repos/o/held/contents", 200, reserved),
            (
                "https://gh/orgs/o/repos?type=public&per_page=100&page=1",
                github,
                serde_json::json!([{"name": "tool"}]),
            ),
            (
                "https://gh/repos/o/tool/releases/latest",
                200,
                serde_json::json!({}),
            ),
        ] {
            answers.insert(url.to_owned(), (status, body));
        }
        Fake(answers)
    }

    fn options(dir: &Path) -> Render {
        let source = serde_json::json!({
            "organizations": {"o": {"name": "Org", "description": "Does things."}},
            "repositories": {
                "o/alib": {"visibility": "public", "settings": {"description": "A library."}},
                "o/tool": {"visibility": "public", "settings": {"description": "A tool."}},
                "o/held": {"visibility": "public"},
                "o/secret": {"visibility": "private"},
                "o/gone": {"visibility": "public", "settings": {"description": "x (reserved)"}},
            }
        });
        fs::write(dir.join("s.json"), source.to_string()).unwrap();
        fs::create_dir_all(dir.join("t")).unwrap();
        fs::write(
            dir.join("t/README.md"),
            "# {title}\n\n{description}\n\n{website}\n\n{find}\n\n{repositories}\n\n{links}\n",
        )
        .unwrap();
        fs::write(dir.join("t/CONTRIBUTING.md"), "shared\n").unwrap();
        fs::write(
            dir.join("t/links.md"),
            "[Contributing]({base}CONTRIBUTING.md)\n",
        )
        .unwrap();
        Render {
            source: dir.join("s.json"),
            texts: dir.join("t"),
            out: dir.join("out"),
            forge: "https://f".into(),
            only: Vec::new(),
            skip: Vec::new(),
            fold_above: 30,
            github_api: "https://gh".into(),
            gitlab: "https://gl".into(),
            github_token_env: "X".into(),
            publish: false,
            forge_token_env: "Y".into(),
            author: None,
        }
    }

    #[test]
    fn each_forge_lists_what_is_there_with_the_same_words() {
        let dir = tempfile::tempdir().unwrap();
        let options = options(dir.path());
        render(&fake(200), &options, None).unwrap();
        let read = |p: &str| fs::read_to_string(options.out.join("o").join(p)).unwrap();
        let forge = read(".profile/README.md");
        // released first; reserved, private and boilerplate-only repositories never
        let tool = forge.find("[tool]").unwrap();
        assert!(tool < forge.find("[alib]").unwrap());
        assert!(!forge.contains("held") && !forge.contains("secret") && !forge.contains("gone"));
        assert!(forge.contains("https://f/o/tool/releases/latest"));
        assert!(!forge.contains("GitLab") && !forge.contains("Website"));
        let github = read(".github/profile/README.md");
        assert!(github.contains("https://github.com/o/tool/releases/latest"));
        assert!(!github.contains("alib"));
        assert!(github.contains("https://github.com/o/.github/blob/main/CONTRIBUTING.md"));
        assert_eq!(read(".github/CONTRIBUTING.md"), "shared\n");
        // no organisation on GitLab: nothing is written for it
        assert!(!options.out.join("o/gitlab-profile").exists());
        // a second run writes nothing
        let again = render(&fake(200), &options, None).unwrap();
        assert!(again.report.last().unwrap().starts_with("0 of "));
    }

    #[test]
    fn one_gitlab_request_says_what_is_there_and_what_is_released() {
        let project = |name: &str, releases: Value| serde_json::json!({"path": name, "visibility": "public", "releases": {"nodes": releases}});
        let group = |projects: Vec<Value>, next: Option<&str>| {
            serde_json::json!({"data": {"group": {"projects": {
                "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}, "nodes": projects}}}})
        };
        let mut http = fake(200);
        http.0.insert(
            gitlab_query("https://gl", "o", None),
            (
                200,
                group(
                    vec![project("Tool", serde_json::json!([{"tagName": "v1"}]))],
                    Some("c"),
                ),
            ),
        );
        http.0.insert(
            gitlab_query("https://gl", "o", Some("c")),
            (
                200,
                group(vec![project("alib", serde_json::json!([]))], None),
            ),
        );
        let dir = tempfile::tempdir().unwrap();
        let options = options(dir.path());
        render(&http, &options, None).unwrap();
        let page = fs::read_to_string(options.out.join("o/gitlab-profile/README.md")).unwrap();
        // no release was asked for one by one: the fake would have answered 404 and no link would be there
        assert!(
            page.contains("[Tool](https://gl/o/Tool) ([latest release](https://gl/o/Tool/-/releases/permalink/latest))"),
            "{page}"
        );
        assert!(page.contains("[alib](https://gl/o/alib) |"), "{page}");
        assert_eq!(encoded("a b{c}$"), "a%20b%7Bc%7D%24");
    }

    #[test]
    fn publishing_writes_only_what_differs() {
        let file = |repository: Option<&'static str>, path: &str, content: &str| File {
            org: "o".into(),
            repository,
            path: path.into(),
            content: content.into(),
        };
        let files = [
            file(
                None,
                "fields.json",
                r#"{"name":"Org","description":"Does things.","website":""}"#,
            ),
            file(Some(".profile"), "README.md", "# Org\n"),
            file(Some("gitlab-profile"), "README.md", "# Org\n"),
        ];
        let fake = std::sync::Arc::new(cidf::testing::FakeForgejo::new());
        fake.org("o", 1, "public")
            .repo(serde_json::json!({"id": 1, "full_name": "o/.profile", "private": false, "default_branch": "main"}))
            .branch_file("o/.profile", "main", "README.md", b"by hand\n");
        let forge = cidf::detect(
            fake.as_ref(),
            cidf::testing::FakeForgejo::BASE,
            Some(cidf::Kind::Forgejo),
        )
        .unwrap();
        let admin = cidf::manage::administer(forge.clone(), fake.clone(), None);
        let editor = editor(forge.clone(), fake.clone(), None);
        let api = cidf::connect(forge, fake.clone(), None);
        let author = identity("A B <a@example.org>").unwrap();
        let first = publish(&admin, &editor, api.as_ref(), &files, &author, &[])
            .unwrap()
            .join("\n");
        assert!(first.contains("fields replaced"), "{first}");
        assert!(first.contains("o/.profile: written"), "{first}");
        assert!(
            first.contains("o/gitlab-profile: not on the forge"),
            "{first}"
        );
        assert_eq!(
            fake.stored_branch_file("o/.profile", "main", "README.md")
                .unwrap(),
            b"# Org\n"
        );
        fake.clear_log();
        let again = publish(&admin, &editor, api.as_ref(), &files, &author, &[])
            .unwrap()
            .join("\n");
        assert!(
            !again.contains("written") && !again.contains("replaced"),
            "{again}"
        );
        assert!(fake.writes().is_empty());
    }

    #[test]
    fn a_file_that_is_there_stays_and_a_private_github_repository_is_left_alone() {
        let file = |repository: Option<&'static str>, path: &str, content: &str| File {
            org: "o".into(),
            repository,
            path: path.into(),
            content: content.into(),
        };
        let files = [
            file(
                None,
                "fields.json",
                r#"{"name":"Org","description":"Does things.","website":""}"#,
            ),
            file(Some(".profile"), "README.md", "# Org\n"),
            file(Some(".profile"), "SECURITY.md", "shared\n"),
            file(Some(".profile"), "SUPPORT.md", "shared\n"),
            file(Some(".github"), "profile/README.md", "# Org\n"),
        ];
        let fake = std::sync::Arc::new(cidf::testing::FakeForgejo::new());
        fake.org("o", 1, "public")
            .repo(serde_json::json!({"id": 1, "full_name": "o/.profile", "private": false, "default_branch": "main"}))
            .branch_file("o/.profile", "main", "README.md", b"by hand\n")
            .branch_file("o/.profile", "main", "SECURITY.md", b"our own\n")
            .branch("o/.profile", "main", &"a".repeat(40), "2026-01-01T00:00:00Z")
            .repo(serde_json::json!({"id": 2, "full_name": "o/.github", "private": true, "default_branch": "main"}))
            .branch_file("o/.github", "main", "profile/README.md", b"members only\n");
        let forge = cidf::detect(
            fake.as_ref(),
            cidf::testing::FakeForgejo::BASE,
            Some(cidf::Kind::Forgejo),
        )
        .unwrap();
        let admin = cidf::manage::administer(forge.clone(), fake.clone(), None);
        let editor = editor(forge.clone(), fake.clone(), None);
        let api = cidf::connect(forge, fake.clone(), None);
        let author = identity("A B <a@example.org>").unwrap();
        let held = |repo: &str, path: &str| fake.stored_branch_file(repo, "main", path).unwrap();
        let report = publish(&admin, &editor, api.as_ref(), &files, &author, &[])
            .unwrap()
            .join("\n");
        assert_eq!(held("o/.profile", "README.md"), b"# Org\n");
        assert_eq!(held("o/.profile", "SECURITY.md"), b"our own\n");
        assert_eq!(held("o/.profile", "SUPPORT.md"), b"shared\n");
        assert!(
            report.contains("o/.profile: SECURITY.md is there and differs, left as it is"),
            "{report}"
        );
        assert_eq!(held("o/.github", "profile/README.md"), b"members only\n");
        assert!(
            report.contains("o/.github: private, not written"),
            "{report}"
        );
        // named, it is written
        // the fake's own commit ids are no object ids
        fake.branch(
            "o/.profile",
            "main",
            &"b".repeat(40),
            "2026-01-02T00:00:00Z",
        );
        publish(
            &admin,
            &editor,
            api.as_ref(),
            &files,
            &author,
            &["o".into()],
        )
        .unwrap();
        assert_eq!(held("o/.github", "profile/README.md"), b"# Org\n");
    }

    #[test]
    fn an_empty_repository_gets_its_first_commit() {
        let files = [
            File {
                org: "o".into(),
                repository: None,
                path: "fields.json".into(),
                content: r#"{"name":"","description":"","website":""}"#.into(),
            },
            File {
                org: "o".into(),
                repository: Some(".profile"),
                path: "README.md".into(),
                content: "# Org\n".into(),
            },
        ];
        let fake = std::sync::Arc::new(cidf::testing::FakeForgejo::new());
        fake.org("o", 1, "public").repo(serde_json::json!(
            {"id": 1, "full_name": "o/.profile", "private": false, "empty": true, "default_branch": "main"}
        ));
        let forge = cidf::detect(
            fake.as_ref(),
            cidf::testing::FakeForgejo::BASE,
            Some(cidf::Kind::Forgejo),
        )
        .unwrap();
        let admin = cidf::manage::administer(forge.clone(), fake.clone(), None);
        let editor = editor(forge.clone(), fake.clone(), None);
        let api = cidf::connect(forge, fake.clone(), None);
        let author = identity("A B <a@example.org>").unwrap();
        let report = publish(&admin, &editor, api.as_ref(), &files, &author, &[]).unwrap();
        assert!(
            report.join("\n").contains("first commit written"),
            "{report:?}"
        );
        assert_eq!(
            fake.stored_branch_file("o/.profile", "main", "README.md")
                .unwrap(),
            b"# Org\n"
        );
    }

    #[test]
    fn only_this_run_is_published_from_a_used_directory() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = options(dir.path());
        render(&fake(200), &options, None).unwrap();
        write_if_different(&options.out.join("o/.profile/stray"), "x").unwrap();
        options.skip = vec!["o".into()];
        let rendering = render(&fake(200), &options, None).unwrap();
        assert!(options.out.join("o/.profile/README.md").exists());
        assert!(rendering.files.is_empty());
    }

    /// Answers in turn, then 200; records what was asked.
    struct Turns(std::sync::Mutex<Vec<cidf::Result<Response>>>, AtomicU32);

    impl Http for Turns {
        fn send(&self, request: &Request) -> cidf::Result<Response> {
            self.1.fetch_add(1, Ordering::Relaxed);
            let mut turns = self.0.lock().unwrap();
            if turns.is_empty() {
                Ok(answer(200, &[], &request.url))
            } else {
                turns.remove(0)
            }
        }
    }

    fn answer(status: u16, headers: &[(&str, &str)], url: &str) -> Response {
        Response {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: Vec::new(),
            url: url.to_owned(),
        }
    }

    static PAUSED: std::sync::Mutex<Vec<(std::thread::ThreadId, u64)>> =
        std::sync::Mutex::new(Vec::new());

    fn note(pause: Duration) {
        PAUSED
            .lock()
            .unwrap()
            .push((std::thread::current().id(), pause.as_secs()));
    }

    fn paused() -> Vec<u64> {
        let me = std::thread::current().id();
        let paused = PAUSED.lock().unwrap();
        paused.iter().filter(|p| p.0 == me).map(|p| p.1).collect()
    }

    #[test]
    fn a_long_wait_names_the_host_the_answer_and_the_time() {
        let hour = Duration::from_secs(3600);
        assert_eq!(
            wait_line(
                "https://gitlab.com/api/v4/groups/o",
                "HTTP 429",
                hour,
                27_900
            ),
            "profile: waiting for gitlab.com (HTTP 429) until 08:45:00 UTC, 3600 s"
        );
        assert_eq!(
            wait_line(
                "https://api.github.com/orgs/o",
                "no answer",
                Duration::from_secs(10),
                86_399
            ),
            "profile: waiting for api.github.com (no answer) until 00:00:09 UTC, 10 s"
        );
    }

    #[test]
    fn a_read_is_repeated_and_a_named_pause_is_obeyed() {
        let turns = vec![
            Ok(answer(429, &[("retry-after", "45")], "u")),
            Ok(answer(502, &[], "u")),
        ];
        let http = Patient::new(Turns(turns.into(), AtomicU32::new(0)), "https://gl", note);
        let got = http
            .send(&Request::new(Method::Get, "https://f/x"))
            .unwrap();
        assert_eq!(got.status, 200);
        assert_eq!(paused(), [45, 10]);
    }

    #[test]
    fn attempts_end_and_other_answers_and_writes_are_not_repeated() {
        let limited = || Ok(answer(429, &[], "u"));
        let turns = vec![limited(), limited(), limited(), limited(), limited()];
        let http = Patient::new(Turns(turns.into(), AtomicU32::new(0)), "https://gl", note);
        let got = http
            .send(&Request::new(Method::Get, "https://f/x"))
            .unwrap();
        assert_eq!(got.status, 429);
        assert_eq!(paused(), PAUSES);
        for (method, status) in [(Method::Get, 403), (Method::Get, 404), (Method::Post, 503)] {
            let turns = vec![Ok(answer(status, &[], "u"))];
            let http = Patient::new(Turns(turns.into(), AtomicU32::new(0)), "https://gl", note);
            http.send(&Request::new(method, "https://f/x")).unwrap();
            assert_eq!(http.inner.1.load(Ordering::Relaxed), 1);
        }
        let spent = answer(
            403,
            &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "160")],
            "u",
        );
        assert_eq!(wait_asked(&spent, 100), Some(Duration::from_secs(61)));
    }

    #[test]
    fn the_paced_forge_is_read_in_bursts() {
        let http = Patient::new(
            Turns(Vec::new().into(), AtomicU32::new(0)),
            "https://gl",
            note,
        );
        for _ in 0..41 {
            http.send(&Request::new(Method::Get, "https://gl/x"))
                .unwrap();
            http.send(&Request::new(Method::Get, "https://f/x"))
                .unwrap();
        }
        assert_eq!(paused(), [60, 60]);
    }

    #[test]
    fn one_unread_organisation_leaves_the_others_and_one_without_a_list_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let options = options(dir.path());
        let mut declaration: Value =
            serde_json::from_slice(&fs::read(&options.source).unwrap()).unwrap();
        for org in ["bare", "down"] {
            declaration["organizations"][org] =
                serde_json::json!({"name": "N", "description": "D."});
        }
        fs::write(&options.source, declaration.to_string()).unwrap();
        let mut forges = fake(200);
        forges.0.insert(
            "https://f/api/v1/orgs/bare/repos?limit=50&page=1".into(),
            (200, serde_json::json!([])),
        );
        forges.0.insert(
            "https://f/api/v1/orgs/down/repos?limit=50&page=1".into(),
            (500, Value::Null),
        );
        let rendering = render(&forges, &options, None).unwrap();
        let report = rendering.report.join("\n");
        assert!(
            report.contains("bare: nothing to list, left alone"),
            "{report}"
        );
        assert!(report.contains("down: left as it is, not read"), "{report}");
        assert!(rendering.files.iter().all(|f| f.org == "o"));
        assert!(!options.out.join("bare").exists() && !options.out.join("down").exists());
    }

    #[test]
    fn a_failed_read_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let options = options(dir.path());
        assert!(render(&fake(500), &options, None).is_err());
        assert!(!options.out.exists());
    }
}
