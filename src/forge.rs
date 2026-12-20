//! Where a forge is and what kind it is: the address, the kind (told from the address, or named by a setting), the web
//! links into it and the git remotes that point at it. Nothing here needs a credential; only [`detect`] goes to the network.
use crate::http::{Http, Method, Request};
use crate::model::{Lines, RepoId, Rev};
use crate::url::encode_path;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Forgejo,
    /// Gitea speaks Forgejo's interface; the Forgejo driver serves it.
    Gitea,
    Github,
    Gitlab,
    Bitbucket,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Forgejo,
        Kind::Gitea,
        Kind::Github,
        Kind::Gitlab,
        Kind::Bitbucket,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Forgejo => "forgejo",
            Kind::Gitea => "gitea",
            Kind::Github => "github",
            Kind::Gitlab => "gitlab",
            Kind::Bitbucket => "bitbucket",
        }
    }

    /// The setting's spelling (any case).
    pub fn parse(name: &str) -> Result<Self> {
        let lower = name.trim().to_ascii_lowercase();
        Kind::ALL
            .into_iter()
            .find(|k| k.name() == lower)
            .ok_or_else(|| {
                Error::Address(format!(
                    "{name} is not a kind of forge (forgejo, gitea, github, gitlab, bitbucket)"
                ))
            })
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// A forge: its kind and its web address (`https://host[:port][/prefix]`, no trailing slash).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Forge {
    pub kind: Kind,
    pub base: String,
    /// An explicit Bitbucket Cloud API base (see [`Forge::bitbucket_cloud`]); absent on every forge made any
    /// other way, so a plain forge serializes exactly as it did before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitbucket_api_base: Option<String>,
}

/// The web address of a forge from what a person types: a bare host becomes `https://host`; `http://` is kept (a
/// forge on the person's own machine); a trailing slash goes.
pub fn normalize(address: &str) -> Result<String> {
    let a = address.trim();
    // The trailing slash goes, but only below the scheme: stripping it from `https://` would leave `https:`.
    let (scheme, rest) = if let Some(rest) = a.strip_prefix("https://") {
        ("https://", rest)
    } else if let Some(rest) = a.strip_prefix("http://") {
        ("http://", rest)
    } else {
        ("", a)
    };
    let rest = rest.trim_end_matches('/');
    let full = if !scheme.is_empty() {
        format!("{scheme}{rest}")
    } else if !rest.is_empty() && !rest.contains("://") && !rest.contains(char::is_whitespace) {
        format!("https://{rest}")
    } else {
        return Err(Error::Address(address.to_owned()));
    };
    let host = host_of(&full)?;
    if host.is_empty() || host.contains(char::is_whitespace) || full.contains(['?', '#']) {
        return Err(Error::Address(address.to_owned()));
    }
    Ok(full)
}

/// The host (with its port) of an `http(s)://` address.
pub fn host_of(address: &str) -> Result<String> {
    let rest = address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))
        .ok_or_else(|| Error::Address(address.to_owned()))?;
    let host = rest.split('/').next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    Ok(host.to_ascii_lowercase())
}

/// The forges that are known by their host alone.
fn known_host(host: &str) -> Option<Kind> {
    Some(match host {
        "github.com" => Kind::Github,
        "gitlab.com" => Kind::Gitlab,
        "bitbucket.org" => Kind::Bitbucket,
        "codeberg.org" => Kind::Forgejo,
        "gitea.com" => Kind::Gitea,
        _ => return None,
    })
}

impl Forge {
    pub fn new(kind: Kind, address: &str) -> Result<Self> {
        Ok(Self {
            kind,
            base: normalize(address)?,
            bitbucket_api_base: None,
        })
    }

    /// A Bitbucket Cloud forge whose Cloud API lives at an explicit address, not necessarily on
    /// `bitbucket.org`: for reaching a Bitbucket Cloud interface at another address, such as a test server
    /// or a proxy that speaks Bitbucket Cloud. `address` is the forge's web address and `api_base` the root
    /// of its Cloud API (http or https with a host; a trailing slash goes). The forge's kind is
    /// [`Kind::Bitbucket`], [`Forge::api_base`] gives `api_base`, and it is never Bitbucket Server,
    /// whatever its host. [`Forge::new`] keeps the Server rule: a Bitbucket forge made that way is Cloud
    /// only on `bitbucket.org` and Server (refused) everywhere else.
    pub fn bitbucket_cloud(address: &str, api_base: &str) -> Result<Self> {
        let base = normalize(address)?;
        let trimmed = api_base.trim();
        // Unlike a web address a person types, the API base is named in full: http or https with a host.
        if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
            return Err(Error::Address(api_base.to_owned()));
        }
        let api = normalize(trimmed).map_err(|_| Error::Address(api_base.to_owned()))?;
        Ok(Self {
            kind: Kind::Bitbucket,
            base,
            bitbucket_api_base: Some(api),
        })
    }

    pub fn host(&self) -> String {
        host_of(&self.base).unwrap_or_default()
    }

    /// The root of the forge's interface.
    pub fn api_base(&self) -> String {
        if self.kind == Kind::Bitbucket {
            if let Some(api) = &self.bitbucket_api_base {
                return api.clone();
            }
        }
        match self.kind {
            Kind::Forgejo | Kind::Gitea => format!("{}/api/v1", self.base),
            Kind::Github if self.host() == "github.com" => "https://api.github.com".to_owned(),
            Kind::Github => format!("{}/api/v3", self.base),
            Kind::Gitlab => format!("{}/api/v4", self.base),
            Kind::Bitbucket if self.host() == "bitbucket.org" => {
                "https://api.bitbucket.org/2.0".to_owned()
            }
            Kind::Bitbucket => format!("{}/rest/api/1.0", self.base),
        }
    }

    // ----- Web links: pure shapes, the same for every operation of the program -----

    fn repo_url(&self, repo: &RepoId) -> String {
        format!(
            "{}/{}/{}",
            self.base,
            encode_path(&repo.owner),
            encode_path(&repo.name)
        )
    }

    /// The repository's page.
    pub fn repository_url(&self, repo: &RepoId) -> String {
        self.repo_url(repo)
    }

    /// A commit's page.
    pub fn commit_url(&self, repo: &RepoId, sha: &str) -> String {
        let r = self.repo_url(repo);
        match self.kind {
            Kind::Forgejo | Kind::Gitea | Kind::Github => format!("{r}/commit/{sha}"),
            Kind::Gitlab => format!("{r}/-/commit/{sha}"),
            Kind::Bitbucket => format!("{r}/commits/{sha}"),
        }
    }

    /// A file at a revision, optionally with lines marked.
    pub fn file_url(&self, repo: &RepoId, rev: &Rev, path: &str, lines: Option<Lines>) -> String {
        let r = self.repo_url(repo);
        let path = encode_path(path.trim_start_matches('/'));
        let name = match rev {
            Rev::Commit(s) | Rev::Branch(s) | Rev::Tag(s) => encode_path(s),
        };
        let page = match self.kind {
            Kind::Forgejo | Kind::Gitea => {
                let which = match rev {
                    Rev::Commit(_) => "commit",
                    Rev::Branch(_) => "branch",
                    Rev::Tag(_) => "tag",
                };
                format!("{r}/src/{which}/{name}/{path}")
            }
            Kind::Github => format!("{r}/blob/{name}/{path}"),
            Kind::Gitlab => format!("{r}/-/blob/{name}/{path}"),
            Kind::Bitbucket => format!("{r}/src/{name}/{path}"),
        };
        let Some(Lines { start, end }) = lines else {
            return page;
        };
        let anchor = match (self.kind, start == end) {
            (Kind::Gitlab, true) => format!("#L{start}"),
            (Kind::Gitlab, false) => format!("#L{start}-{end}"),
            (Kind::Bitbucket, true) => format!("#lines-{start}"),
            (Kind::Bitbucket, false) => format!("#lines-{start}:{end}"),
            (_, true) => format!("#L{start}"),
            (_, false) => format!("#L{start}-L{end}"),
        };
        format!("{page}{anchor}")
    }

    /// The ref under which the forge keeps a pull request's head, for `git fetch` (works for a pull request from a fork
    /// too); `None` where the forge keeps none (Bitbucket: fetch the head branch from the head repository).
    pub fn pull_ref(&self, number: u64) -> Option<String> {
        match self.kind {
            Kind::Forgejo | Kind::Gitea | Kind::Github => Some(format!("refs/pull/{number}/head")),
            Kind::Gitlab => Some(format!("refs/merge-requests/{number}/head")),
            Kind::Bitbucket => None,
        }
    }

    /// The user name and password git sends over HTTPS for a token (git's credential protocol). `login` is the person's
    /// login at the forge; the forges that take a fixed name for tokens get theirs.
    pub fn git_credential(&self, login: &str, token: &crate::Token) -> (String, String) {
        let user = match self.kind {
            Kind::Forgejo | Kind::Gitea | Kind::Github => login,
            Kind::Gitlab => "oauth2",
            Kind::Bitbucket => "x-token-auth",
        };
        (user.to_owned(), token.expose().to_owned())
    }

    /// A pull request's page.
    pub fn pull_url(&self, repo: &RepoId, number: u64) -> String {
        let r = self.repo_url(repo);
        match self.kind {
            Kind::Forgejo | Kind::Gitea => format!("{r}/pulls/{number}"),
            Kind::Github => format!("{r}/pull/{number}"),
            Kind::Gitlab => format!("{r}/-/merge_requests/{number}"),
            Kind::Bitbucket => format!("{r}/pull-requests/{number}"),
        }
    }
}

/// What a git remote points at: the forge's web address and the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub base: String,
    pub repo: RepoId,
}

/// Read a git remote (`https://host/owner/repo.git`, `ssh://git@host:2222/owner/repo.git`, `git@host:owner/repo.git`).
/// `rewrites` are the program's settings: `(from, to)` prefixes applied first, the first match wins (a forge whose git
/// address differs from its web address). The web address is `https://` and the host of the remote, without the SSH port;
/// a forge below a path prefix needs a rewrite. The repository is the whole path: on GitLab its owner holds the groups.
pub fn parse_remote(url: &str, rewrites: &[(String, String)]) -> Result<Remote> {
    let mut url = url.trim().to_owned();
    if let Some((from, to)) = rewrites
        .iter()
        .find(|(from, _)| url.starts_with(from.as_str()))
    {
        url = format!("{to}{}", &url[from.len()..]);
    }
    let bad = || Error::Address(url.clone());
    let web = url
        .strip_prefix("https://")
        .map(|r| ("https", r))
        .or_else(|| url.strip_prefix("http://").map(|r| ("http", r)));
    let (scheme, host, path) = if let Some((scheme, rest)) = web {
        let (host, path) = rest.split_once('/').ok_or_else(bad)?;
        let host = host.rsplit('@').next().unwrap_or(host);
        (scheme, host.to_owned(), path.to_owned())
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let (host, path) = rest.split_once('/').ok_or_else(bad)?;
        let host = host.rsplit('@').next().unwrap_or(host);
        let host = host.split(':').next().unwrap_or(host);
        ("https", host.to_owned(), path.to_owned())
    } else if let Some((left, path)) = url.split_once(':').filter(|(l, _)| !l.contains('/')) {
        let host = left.rsplit('@').next().unwrap_or(left);
        ("https", host.to_owned(), path.to_owned())
    } else {
        return Err(bad());
    };
    if host.is_empty() {
        return Err(bad());
    }
    Ok(Remote {
        base: format!("{scheme}://{}", host.to_ascii_lowercase()),
        repo: RepoId::parse(&path)?,
    })
}

/// The forge at `address` WITHOUT the network: the kind the setting names, or the kind of a known public host; `None`
/// when only asking the forge could tell (see [`detect`]).
pub fn known(address: &str, setting: Option<Kind>) -> Result<Option<Forge>> {
    let base = normalize(address)?;
    let kind = setting.or_else(|| host_of(&base).ok().and_then(|h| known_host(&h)));
    Ok(kind.map(|kind| Forge {
        kind,
        base,
        bitbucket_api_base: None,
    }))
}

/// The kind of the forge at `address`. `setting` (the program's settings) wins when given. Otherwise a known public host
/// is recognised by its name, and any other host is asked: Forgejo by `/api/forgejo/v1/version`, Gitea by `/api/v1/version`,
/// GitHub Enterprise by `/api/v3/meta`. The address that answered becomes the base (a redirect to another host is
/// followed). Anything else is [`Error::UnknownKind`]: the program asks for the setting, it never guesses.
pub fn detect(http: &dyn Http, address: &str, setting: Option<Kind>) -> Result<Forge> {
    if let Some(forge) = known(address, setting)? {
        return Ok(forge);
    }
    let base = normalize(address)?;
    let probes: [(&str, Kind, &str); 3] = [
        ("/api/forgejo/v1/version", Kind::Forgejo, "version"),
        ("/api/v1/version", Kind::Gitea, "version"),
        ("/api/v3/meta", Kind::Github, "installed_version"),
    ];
    for (suffix, kind, field) in probes {
        let answer = match http.send(
            &Request::new(Method::Get, format!("{base}{suffix}"))
                .header("Accept", "application/json"),
        ) {
            Ok(a) => a,
            Err(error @ Error::Transport { .. }) => return Err(error),
            Err(_) => continue,
        };
        let fits = answer.status == 200
            && answer
                .json()
                .is_ok_and(|v| v.get(field).is_some_and(|f| f.is_string()));
        if fits {
            let base = answer
                .url
                .strip_suffix(suffix)
                .map(str::to_owned)
                .unwrap_or(base);
            return Ok(Forge {
                kind,
                base: normalize(&base)?,
                bitbucket_api_base: None,
            });
        }
    }
    Err(Error::UnknownKind { address: base })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_of_every_form_name_the_forge_and_the_repository() {
        let r = parse_remote("git@example.org:team/tool.git", &[]).unwrap();
        assert_eq!(
            (r.base.as_str(), r.repo.to_string().as_str()),
            ("https://example.org", "team/tool")
        );
        let r = parse_remote("ssh://git@Example.org:2222/team/tool.git", &[]).unwrap();
        assert_eq!(r.base, "https://example.org");
        let r = parse_remote("https://user@example.org/team/tool", &[]).unwrap();
        assert_eq!(
            (r.base.as_str(), r.repo.name.as_str()),
            ("https://example.org", "tool")
        );
        let r = parse_remote("https://gitlab.example/a/b/c.git", &[]).unwrap();
        assert_eq!((r.repo.owner.as_str(), r.repo.name.as_str()), ("a/b", "c"));
        let rw = [(
            "https://git.example/".to_owned(),
            "https://forge.example/".to_owned(),
        )];
        assert_eq!(
            parse_remote("https://git.example/a/b.git", &rw)
                .unwrap()
                .base,
            "https://forge.example"
        );
        assert!(parse_remote("/local/path", &[]).is_err());
        assert!(parse_remote("https://example.org/only", &[]).is_err());
    }

    #[test]
    fn links_take_each_kind_of_forge_s_shape() {
        let repo = RepoId::new("team", "tool");
        let at = Rev::Commit("abc".into());
        let lines = Some(Lines { start: 3, end: 7 });
        let f = |k| Forge::new(k, "https://f.example").unwrap();
        assert_eq!(
            f(Kind::Forgejo).file_url(&repo, &at, "docs/a b.md", lines),
            "https://f.example/team/tool/src/commit/abc/docs/a%20b.md#L3-L7"
        );
        assert_eq!(
            f(Kind::Forgejo).file_url(&repo, &Rev::Branch("x/y".into()), "a", None),
            "https://f.example/team/tool/src/branch/x/y/a"
        );
        assert_eq!(
            f(Kind::Github).file_url(&repo, &at, "a", Some(Lines { start: 3, end: 3 })),
            "https://f.example/team/tool/blob/abc/a#L3"
        );
        assert_eq!(
            f(Kind::Gitlab).file_url(&repo, &at, "a", lines),
            "https://f.example/team/tool/-/blob/abc/a#L3-7"
        );
        assert_eq!(
            f(Kind::Bitbucket).file_url(&repo, &at, "a", lines),
            "https://f.example/team/tool/src/abc/a#lines-3:7"
        );
        assert_eq!(
            f(Kind::Forgejo).commit_url(&repo, "abc"),
            "https://f.example/team/tool/commit/abc"
        );
        assert_eq!(
            f(Kind::Gitlab).commit_url(&repo, "abc"),
            "https://f.example/team/tool/-/commit/abc"
        );
        assert_eq!(
            f(Kind::Github).pull_url(&repo, 4),
            "https://f.example/team/tool/pull/4"
        );
        assert_eq!(
            f(Kind::Gitea).pull_url(&repo, 4),
            "https://f.example/team/tool/pulls/4"
        );
    }

    #[test]
    fn known_forges_need_no_network_and_others_are_none() {
        assert_eq!(
            known("github.com", None).unwrap().unwrap().kind,
            Kind::Github
        );
        assert_eq!(known("forge.example", None).unwrap(), None);
        assert_eq!(
            known("forge.example", Some(Kind::Forgejo))
                .unwrap()
                .unwrap()
                .base,
            "https://forge.example"
        );
        let f = Forge::new(Kind::Gitlab, "gitlab.com").unwrap();
        assert_eq!(f.pull_ref(3).as_deref(), Some("refs/merge-requests/3/head"));
        assert_eq!(
            f.git_credential("bob", &crate::Token::new("t")),
            ("oauth2".into(), "t".into())
        );
        assert_eq!(
            Forge::new(Kind::Bitbucket, "bitbucket.org")
                .unwrap()
                .pull_ref(3),
            None
        );
    }

    #[test]
    fn addresses_are_normalized_and_bad_ones_refused() {
        assert_eq!(normalize("example.org/").unwrap(), "https://example.org");
        assert_eq!(
            normalize("http://127.0.0.1:3000").unwrap(),
            "http://127.0.0.1:3000"
        );
        assert!(normalize("ftp://x").is_err());
        assert!(normalize("https://x/?a").is_err());
        assert_eq!(Kind::parse("GitHub").unwrap(), Kind::Github);
        assert!(Kind::parse("svn").is_err());
        assert_eq!(
            Forge::new(Kind::Github, "github.com").unwrap().api_base(),
            "https://api.github.com"
        );
    }
}
