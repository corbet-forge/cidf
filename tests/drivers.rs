//! The drivers against recorded answers: the requests they send and how they read the answers.
use cidf::http::{Http, Method, Request, Response};
use cidf::*;
use serde_json::json;
use std::sync::{Arc, Mutex};

type Answer = (Method, String, u16, Vec<(String, String)>, Vec<u8>);

/// Answers by method and address; records every request.
#[derive(Default)]
struct Fake {
    answers: Vec<Answer>,
    seen: Mutex<Vec<Request>>,
}

impl Fake {
    fn on(mut self, method: Method, url: &str, status: u16, body: serde_json::Value) -> Self {
        self.answers.push((
            method,
            url.into(),
            status,
            vec![],
            body.to_string().into_bytes(),
        ));
        self
    }
    fn raw(mut self, url: &str, status: u16, headers: &[(&str, &str)], body: &[u8]) -> Self {
        let h = headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.answers
            .push((Method::Get, url.into(), status, h, body.to_vec()));
        self
    }
}

impl Http for Fake {
    fn send(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
        let (_, _, status, headers, body) = self
            .answers
            .iter()
            .find(|(m, u, ..)| *m == request.method && *u == request.url)
            .ok_or_else(|| Error::Transport {
                kind: TransportKind::Other,
                detail: format!(
                    "no answer recorded for {} {}",
                    request.method.as_str(),
                    request.url
                ),
            })?;
        Ok(Response {
            status: *status,
            headers: headers.clone(),
            body: body.clone(),
            url: request.url.clone(),
        })
    }
}

fn repo_json(full: &str) -> serde_json::Value {
    json!({"full_name": full, "private": true, "archived": false, "empty": false, "default_branch": "main",
           "description": "d", "html_url": format!("https://f.example/{full}"), "clone_url": format!("https://f.example/{full}.git"),
           "permissions": {"admin": false, "push": true, "pull": true}})
}

fn pull_json(n: u64, merged: bool) -> serde_json::Value {
    json!({"number": n, "title": "t", "body": null, "state": if merged {"closed"} else {"open"}, "merged": merged,
           "user": {"login": "reader"}, "html_url": format!("https://f.example/team/tool/pulls/{n}"),
           "head": {"ref": "topic", "sha": "a".repeat(40), "repo": {"full_name": "reader/tool"}},
           "base": {"ref": "main", "sha": "b".repeat(40), "repo": {"full_name": "team/tool"}}})
}

fn forgejo(fake: Fake) -> (Arc<Fake>, Box<dyn Api>) {
    let fake = Arc::new(fake);
    let api = connect(
        Forge::new(Kind::Forgejo, "https://f.example").unwrap(),
        fake.clone(),
        Some(Token::new("t0k")),
    );
    (fake, api)
}

#[test]
fn forgejo_reads_who_and_pages_the_repositories() {
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://f.example/api/v1/user",
            200,
            json!({"login": "reader", "id": 7, "full_name": "", "email": "r@x"}),
        )
        .raw(
            "https://f.example/api/v1/user/repos?page=1&limit=2",
            200,
            &[(
                "link",
                "<https://f.example/api/v1/user/repos?page=2&limit=2>; rel=\"next\"",
            )],
            json!([repo_json("team/tool"), repo_json("reader/notes")])
                .to_string()
                .as_bytes(),
        )
        .raw(
            "https://f.example/api/v1/user/repos?page=2&limit=2",
            200,
            &[(
                "link",
                "<https://f.example/api/v1/user/repos?page=1&limit=2>; rel=\"prev\"",
            )],
            json!([repo_json("team/other")]).to_string().as_bytes(),
        );
    let (fake, api) = forgejo(fake);
    let me = api.whoami().unwrap();
    assert_eq!(
        (me.login.as_str(), me.id, me.name, me.email.as_deref()),
        ("reader", 7, None, Some("r@x"))
    );
    let p1 = api.repositories(PageRequest::first(2)).unwrap();
    assert_eq!(p1.items[0].id, RepoId::new("team", "tool"));
    assert!(p1.items[0].permission.write && !p1.items[0].permission.admin);
    let p2 = api.repositories(p1.next.unwrap()).unwrap();
    assert_eq!((p2.items.len(), p2.next), (1, None));
    let seen = fake.seen.lock().unwrap();
    assert!(seen.iter().all(|r| r
        .headers
        .iter()
        .any(|(k, v)| k == "Authorization" && v == "Bearer t0k")));
    assert!(
        !format!("{:?}", seen[0]).contains("t0k"),
        "the credential is never printed"
    );
}

#[test]
fn forgejo_probes_and_reads_files_and_a_directory_is_not_a_file() {
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/contents/docs/a%20b.md?ref=main",
            200,
            json!({"type": "file"}),
        )
        .raw(
            "https://f.example/api/v1/repos/team/tool/raw/docs/a%20b.md?ref=main",
            200,
            &[],
            b"hello",
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/contents/docs?ref=main",
            200,
            json!([{"type": "file"}]),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/contents/none?ref=main",
            404,
            json!({"message": "not found"}),
        );
    let (_, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    assert!(api.file_exists(&r, "docs/a b.md", "main").unwrap());
    assert_eq!(
        api.file(&r, "docs/a b.md", "main").unwrap().as_deref(),
        Some(&b"hello"[..])
    );
    assert!(!api.file_exists(&r, "docs", "main").unwrap());
    assert_eq!(api.file(&r, "none", "main").unwrap(), None);
}

#[test]
fn forgejo_pull_requests_statuses_and_release_files() {
    let sha = "c".repeat(40);
    let fake = Fake::default()
        .on(Method::Get, "https://f.example/api/v1/repos/team/tool/pulls?state=all&page=1&limit=50", 200, json!([pull_json(1, false), pull_json(2, true)]))
        .on(Method::Get, "https://f.example/api/v1/repos/team/tool/pulls/9", 404, json!({}))
        .on(Method::Post, "https://f.example/api/v1/repos/team/tool/pulls", 201, pull_json(3, false))
        .on(Method::Post, &format!("https://f.example/api/v1/repos/team/tool/statuses/{sha}"), 201,
            json!({"status": "warning", "context": "ckg", "description": "x", "target_url": "", "created_at": "2026-12-16T00:00:00Z"}))
        .on(Method::Get, &format!("https://f.example/api/v1/repos/team/tool/commits/{sha}/statuses?sort=newest&page=1&limit=50"), 200,
            json!([{"status": "success", "context": "ckg", "created_at": "t"}]))
        .on(Method::Get, "https://f.example/api/v1/repos/team/tool/releases/latest", 200,
            json!({"tag_name": "v1", "assets": [{"name": "tool.tar.gz", "size": 5, "browser_download_url": "https://f.example/team/tool/releases/download/v1/tool.tar.gz"}]}))
        .on(Method::Get, "https://f.example/api/v1/repos/team/tool/releases/tags/v0", 404, json!({}));
    let (fake, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let all = api
        .pulls(&r, PullFilter::All, PageRequest::default())
        .unwrap();
    assert_eq!(
        (all.items[0].state, all.items[1].state, all.next),
        (PullState::Open, PullState::Merged, None)
    );
    assert_eq!(all.items[0].head.repo, Some(RepoId::new("reader", "tool")));
    assert_eq!(api.pull(&r, 9).unwrap(), None);
    let new = NewPull {
        title: "t".into(),
        body: "b".into(),
        head: "topic".into(),
        base: "main".into(),
    };
    assert_eq!(api.open_pull(&r, &new).unwrap().number, 3);
    let set = NewStatus {
        state: StatusState::Pending,
        context: "ckg".into(),
        description: "x".into(),
        target_url: None,
    };
    assert_eq!(
        api.set_status(&r, &sha, &set).unwrap().state,
        StatusState::Failure
    );
    assert!(
        matches!(api.set_status(&r, "main", &set), Err(Error::Address(_))),
        "statuses go on commits only"
    );
    assert_eq!(
        api.statuses(&r, &sha).unwrap()[0].state,
        StatusState::Success
    );
    let a = api
        .release_asset(&r, &Release::Latest, "tool.tar.gz")
        .unwrap()
        .unwrap();
    assert_eq!((a.tag.as_str(), a.size), ("v1", 5));
    assert_eq!(
        api.release_asset(&r, &Release::Latest, "other").unwrap(),
        None
    );
    assert_eq!(
        api.release_asset(&r, &Release::Tag("v0".into()), "tool.tar.gz")
            .unwrap(),
        None
    );
    let seen = fake.seen.lock().unwrap();
    let posted: serde_json::Value = serde_json::from_slice(
        seen.iter()
            .find(|r| r.url.ends_with("/pulls") && r.method == Method::Post)
            .unwrap()
            .body
            .as_ref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        posted,
        json!({"title": "t", "body": "b", "head": "topic", "base": "main"})
    );
}

#[test]
fn answers_map_to_typed_errors() {
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://f.example/api/v1/user",
            401,
            json!({"message": "token is required"}),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool",
            403,
            json!({"message": "no"}),
        )
        .raw(
            "https://f.example/api/v1/repos/team/limit",
            403,
            &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "99")],
            b"{}",
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/broken",
            500,
            json!({"message": "boom"}),
        );
    let (_, api) = forgejo(fake);
    assert!(matches!(api.whoami(), Err(Error::Unauthorized(_))));
    assert_eq!(
        api.repository(&RepoId::new("team", "tool")),
        Err(Error::Forbidden("no".into()))
    );
    assert_eq!(
        api.repository(&RepoId::new("team", "limit")),
        Err(Error::RateLimited { reset: Some(99) })
    );
    assert_eq!(
        api.repository(&RepoId::new("team", "broken")),
        Err(Error::Status {
            status: 500,
            body: "boom".into()
        })
    );
}

#[test]
fn github_reads_and_says_not_supported_for_what_it_does_not_do_yet() {
    let fake = Arc::new(
        Fake::default()
            .on(Method::Get, "https://api.github.com/user", 200, json!({"login": "bob", "id": 1, "name": "Bob"}))
            .on(Method::Get, "https://api.github.com/user/repos?affiliation=owner,collaborator,organization_member&sort=full_name&page=1&per_page=100", 200,
                json!([{"full_name": "bob/notes", "private": false, "archived": false, "size": 0, "default_branch": "main", "description": null,
                        "html_url": "https://github.com/bob/notes", "clone_url": "https://github.com/bob/notes.git", "permissions": {"admin": true, "push": true, "pull": true}}]))
            .on(Method::Get, "https://api.github.com/repos/bob/notes/contents/MANIFEST.toml?ref=main", 200, json!({"type": "file"}))
            .raw("https://api.github.com/repos/bob/notes/contents/MANIFEST.toml?ref=main", 200, &[], b"x"),
    );
    let api = connect(
        Forge::new(Kind::Github, "github.com").unwrap(),
        fake.clone(),
        None,
    );
    assert_eq!(api.whoami().unwrap().name.as_deref(), Some("Bob"));
    let page = api.repositories(PageRequest::first(100)).unwrap();
    assert!(page.items[0].empty && page.items[0].permission.admin && page.next.is_none());
    let r = RepoId::new("bob", "notes");
    assert!(api.file_exists(&r, "MANIFEST.toml", "main").unwrap());
    let new = NewPull {
        title: "t".into(),
        body: String::new(),
        head: "a".into(),
        base: "main".into(),
    };
    assert_eq!(
        api.open_pull(&r, &new),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "opening a pull request"
        })
    );
    assert_eq!(
        api.merge_pull(&r, 1, MergeStyle::Merge),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "merging a pull request"
        })
    );
    let seen = fake.seen.lock().unwrap();
    assert!(seen.iter().all(|r| r
        .headers
        .iter()
        .any(|(k, v)| k == "X-GitHub-Api-Version" && v == "2022-11-28")));
    assert!(
        seen.iter()
            .all(|r| !r.headers.iter().any(|(k, _)| k == "Authorization")),
        "no credential, no header"
    );
}

#[test]
fn detection_names_known_hosts_asks_others_and_never_guesses() {
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://forge.example/api/forgejo/v1/version",
            200,
            json!({"version": "17.0.2"}),
        )
        .on(
            Method::Get,
            "https://gitea.example/api/forgejo/v1/version",
            404,
            json!({}),
        )
        .on(
            Method::Get,
            "https://gitea.example/api/v1/version",
            200,
            json!({"version": "1.24"}),
        )
        .on(
            Method::Get,
            "https://odd.example/api/forgejo/v1/version",
            404,
            json!({}),
        )
        .on(
            Method::Get,
            "https://odd.example/api/v1/version",
            200,
            json!({"other": 1}),
        )
        .on(
            Method::Get,
            "https://odd.example/api/v3/meta",
            404,
            json!({}),
        );
    assert_eq!(
        detect(&fake, "github.com", None).unwrap().kind,
        Kind::Github
    );
    assert_eq!(
        detect(&fake, "https://forge.example/", None).unwrap(),
        Forge {
            kind: Kind::Forgejo,
            base: "https://forge.example".into(),
            bitbucket_api_base: None
        }
    );
    assert_eq!(
        detect(&fake, "gitea.example", None).unwrap().kind,
        Kind::Gitea
    );
    assert_eq!(
        detect(&fake, "odd.example", None),
        Err(Error::UnknownKind {
            address: "https://odd.example".into()
        })
    );
    assert_eq!(
        detect(&fake, "odd.example", Some(Kind::Gitlab))
            .unwrap()
            .kind,
        Kind::Gitlab
    );
}

#[test]
fn forgejo_wiki_probe_and_open() {
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/wiki/pages?limit=1",
            200,
            json!([{"title": "Home"}]),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/none/wiki/pages?limit=1",
            404,
            json!({}),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/empty/wiki/pages?limit=1",
            200,
            json!([]),
        )
        .on(
            Method::Post,
            "https://f.example/api/v1/repos/team/none/wiki/new",
            201,
            json!({"title": "Home"}),
        );
    let (fake, api) = forgejo(fake);
    assert!(api.wiki_exists(&RepoId::new("team", "tool")).unwrap());
    assert!(!api.wiki_exists(&RepoId::new("team", "none")).unwrap());
    assert!(!api.wiki_exists(&RepoId::new("team", "empty")).unwrap());
    api.open_wiki(&RepoId::new("team", "none"), "Home", b"hi", "Open the wiki")
        .unwrap();
    let seen = fake.seen.lock().unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(seen.last().unwrap().body.as_ref().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"title": "Home", "content_base64": "aGk=", "message": "Open the wiki"})
    );
    let gh = connect(
        Forge::new(Kind::Github, "github.com").unwrap(),
        Arc::new(Fake::default()),
        None,
    );
    assert!(matches!(
        gh.wiki_exists(&RepoId::new("a", "b")),
        Err(Error::NotSupported { .. })
    ));
}

#[test]
fn forgejo_merges_and_closes_pull_requests() {
    let fake = Fake::default()
        .on(
            Method::Post,
            "https://f.example/api/v1/repos/team/tool/pulls/4/merge",
            200,
            json!(null),
        )
        .on(
            Method::Post,
            "https://f.example/api/v1/repos/team/tool/pulls/5/merge",
            405,
            json!({"message": "Please try again later"}),
        )
        .on(
            Method::Patch,
            "https://f.example/api/v1/repos/team/tool/pulls/6",
            201,
            {
                let mut p = pull_json(6, false);
                p["state"] = json!("closed");
                p
            },
        );
    let (fake, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    api.merge_pull(&r, 4, MergeStyle::Squash).unwrap();
    assert!(matches!(
        api.merge_pull(&r, 5, MergeStyle::Merge),
        Err(Error::Status { status: 405, .. })
    ));
    assert_eq!(api.close_pull(&r, 6).unwrap().state, PullState::Closed);
    let seen = fake.seen.lock().unwrap();
    let body = |i: usize| {
        serde_json::from_slice::<serde_json::Value>(seen[i].body.as_ref().unwrap()).unwrap()
    };
    assert_eq!(body(0), json!({"Do": "squash"}));
    assert_eq!(body(1), json!({"Do": "merge"}));
    assert_eq!(body(2), json!({"state": "closed"}));
}

#[test]
fn forgejo_packages_put_and_get_files() {
    let url = "https://f.example/api/packages/owner/generic/tool/1.2.3/release.json";
    let file = PackageFile::new("owner", "tool", "1.2.3", "release.json").unwrap();
    let bytes: &[u8] = b"{\"ok\":true}";
    let fake = Fake::default()
        .on(Method::Put, url, 201, json!(null))
        .raw(url, 200, &[], bytes)
        .on(
            Method::Get,
            "https://f.example/api/packages/owner/generic/tool/1.2.3/none",
            404,
            json!({}),
        );
    let (fake, api) = forgejo(fake);
    assert_eq!(api.package_put(&file, bytes).unwrap(), Put::Created);
    let seen = fake.seen.lock().unwrap();
    let put = seen.iter().find(|r| r.method == Method::Put).unwrap();
    assert_eq!(put.url, url);
    assert_eq!(put.body.as_deref(), Some(bytes));
    assert_eq!(
        put.headers
            .iter()
            .find(|(k, _)| k == "Content-Type")
            .map(|(_, v)| v.as_str()),
        Some("application/octet-stream")
    );
    assert_eq!(
        put.headers
            .iter()
            .find(|(k, _)| k == "Authorization")
            .map(|(_, v)| v.as_str()),
        Some("Bearer t0k")
    );
    drop(seen);
    assert_eq!(api.package_get(&file).unwrap().as_deref(), Some(bytes));
    let none = PackageFile::new("owner", "tool", "1.2.3", "none").unwrap();
    assert_eq!(api.package_get(&none).unwrap(), None);
}

#[test]
fn forgejo_package_put_treats_existing_same_bytes_as_same() {
    let url = "https://f.example/api/packages/owner/generic/tool/1d2e3f4/ccvs-site";
    let file = PackageFile::new("owner", "tool", "1d2e3f4", "ccvs-site").unwrap();
    let fake = Fake::default()
        .on(Method::Put, url, 409, json!({"message": "already exists"}))
        .raw(url, 200, &[], b"same");
    let (fake, api) = forgejo(fake);
    assert_eq!(api.package_put(&file, b"same").unwrap(), Put::Same);
    let seen = fake.seen.lock().unwrap();
    assert_eq!(
        seen.iter().map(|r| r.method).collect::<Vec<_>>(),
        vec![Method::Put, Method::Get]
    );
    assert!(seen.iter().all(|r| r.url == url));
}

#[test]
fn forgejo_package_put_refuses_existing_other_bytes() {
    let url = "https://f.example/api/packages/owner/generic/tool/1d2e3f4/ccvs-site";
    let file = PackageFile::new("owner", "tool", "1d2e3f4", "ccvs-site").unwrap();
    let fake = Fake::default()
        .on(Method::Put, url, 409, json!({"message": "already exists"}))
        .raw(url, 200, &[], b"other");
    let (fake, api) = forgejo(fake);
    let error = api.package_put(&file, b"mine").unwrap_err();
    assert!(matches!(error, Error::Status { status: 409, .. }));
    let message = error.to_string();
    assert!(message.contains("other content"), "{message}");
    assert!(
        message.contains("owner/tool/1d2e3f4/ccvs-site"),
        "{message}"
    );
    assert_eq!(fake.seen.lock().unwrap().len(), 2);
}

#[test]
fn package_file_names_are_validated() {
    let bad = ["", ".", "..", "a/b", "a b", ".hidden"];
    for part in bad {
        assert!(
            PackageFile::new(part, "tool", "1.0.0", "SHA256SUMS").is_err(),
            "{part:?} as owner"
        );
        assert!(
            PackageFile::new("owner", part, "1.0.0", "SHA256SUMS").is_err(),
            "{part:?} as package"
        );
        assert!(
            PackageFile::new("owner", "tool", part, "SHA256SUMS").is_err(),
            "{part:?} as version"
        );
        assert!(
            PackageFile::new("owner", "tool", "1.0.0", part).is_err(),
            "{part:?} as file"
        );
    }
    for good in ["ccvs-site", "1d2e3f4", "release.json", "SHA256SUMS"] {
        assert!(PackageFile::new("owner", "tool", "1.0.0", good).is_ok());
        assert!(PackageFile::new("owner", "tool", good, "SHA256SUMS").is_ok());
    }
    let file = PackageFile::new("owner", "tool", "v1.2.3+build", "release.json").unwrap();
    assert_eq!(file.version, "v1.2.3+build");
    assert!(PackageFile::new("owner", "tool", "v1.2.3", "a+b").is_err());
    assert!(PackageFile::new("x".repeat(256), "tool", "1.0.0", "a").is_err());
    assert!(PackageFile::new("x".repeat(255), "tool", "1.0.0", "a").is_ok());
}

#[test]
fn github_answers_not_supported_for_package_files() {
    let api = connect(
        Forge::new(Kind::Github, "github.com").unwrap(),
        Arc::new(Fake::default()),
        None,
    );
    let file = PackageFile::new("owner", "tool", "1.0.0", "release.json").unwrap();
    assert_eq!(
        api.package_put(&file, b"x"),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "storing a package file"
        })
    );
    assert_eq!(
        api.package_get(&file),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "reading a package file"
        })
    );
}

#[test]
fn forgejo_tags_read_create_and_delete() {
    let t = json!({"name": "suite-lock", "message": "kit 5\n", "commit": {"sha": "d".repeat(40)}});
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/tags/suite-lock",
            200,
            t.clone(),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/tags/none",
            404,
            json!({}),
        )
        .on(
            Method::Post,
            "https://f.example/api/v1/repos/team/tool/tags",
            201,
            t.clone(),
        )
        .on(
            Method::Delete,
            "https://f.example/api/v1/repos/team/tool/tags/suite-lock",
            204,
            json!(null),
        )
        .on(
            Method::Delete,
            "https://f.example/api/v1/repos/team/tool/tags/none",
            404,
            json!({}),
        )
        .raw(
            "https://f.example/api/v1/repos/team/tool/tags?page=1&limit=2",
            200,
            &[(
                "link",
                "<https://f.example/api/v1/repos/team/tool/tags?page=2&limit=2>; rel=\"next\"",
            )],
            json!([
                t.clone(),
                json!({"name": "v2", "message": "", "commit": {"sha": "e".repeat(40)}})
            ])
            .to_string()
            .as_bytes(),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/tags?page=2&limit=2",
            200,
            json!([json!({"name": "v3", "message": "three", "commit": {"sha": "f".repeat(40)}})]),
        );

    let (fake, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let read = api.tag(&r, "suite-lock").unwrap().unwrap();
    assert_eq!((read.message.as_str(), read.sha.len()), ("kit 5", 40));
    assert_eq!(api.tag(&r, "none").unwrap(), None);
    assert_eq!(
        api.create_tag(&r, "suite-lock", "main", "kit 5").unwrap(),
        read
    );
    assert!(api.delete_tag(&r, "suite-lock").unwrap());
    assert!(!api.delete_tag(&r, "none").unwrap());
    // List: paged by Link, messages carried (Forgejo's listing has them).
    let page = api
        .list_tags(
            &r,
            PageRequest {
                page: 1,
                per_page: 2,
            },
        )
        .unwrap();
    assert_eq!(page.items[0], read);
    assert_eq!(page.items[1].message, "");
    assert_eq!(
        page.next,
        Some(PageRequest {
            page: 2,
            per_page: 2
        })
    );
    let rest = api.list_tags(&r, page.next.unwrap()).unwrap();
    assert_eq!(rest.next, None);
    assert_eq!(rest.items[0].message, "three");
    // Bad names send nothing.
    let before = fake.seen.lock().unwrap().len();
    for bad in ["..", "a b", "-x", ""] {
        assert!(
            matches!(api.tag(&r, bad).unwrap_err(), Error::Invalid(_)),
            "{bad:?}"
        );
        assert!(
            matches!(api.delete_tag(&r, bad).unwrap_err(), Error::Invalid(_)),
            "{bad:?}"
        );
        assert!(
            matches!(
                api.create_tag(&r, bad, "main", "m").unwrap_err(),
                Error::Invalid(_)
            ),
            "{bad:?}"
        );
        assert!(
            matches!(
                api.create_tag(&r, "v1", bad, "m").unwrap_err(),
                Error::Invalid(_)
            ),
            "target {bad:?}"
        );
    }
    assert_eq!(
        fake.seen.lock().unwrap().len(),
        before,
        "nothing sent for a bad name"
    );
    let seen = fake.seen.lock().unwrap();
    let posted: serde_json::Value = serde_json::from_slice(seen[2].body.as_ref().unwrap()).unwrap();
    assert_eq!(
        posted,
        json!({"tag_name": "suite-lock", "target": "main", "message": "kit 5"})
    );
}

#[test]
fn forgejo_creating_an_existing_tag_is_the_one_conflict_and_bad_names_send_nothing() {
    let fake = Fake::default().on(
        Method::Post,
        "https://f.example/api/v1/repos/team/tool/tags",
        409,
        json!({"message": "tag already exists"}),
    );
    let (fake, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let error = api
        .create_tag(&r, "suite-lock", "main", "kit 5")
        .unwrap_err();
    assert!(
        matches!(&error, Error::Conflict(m) if m.contains("already exists")),
        "{error}"
    );
    let before = fake.seen.lock().unwrap().len();
    for bad in ["..", "a b", "-x", ""] {
        assert!(
            matches!(api.tag(&r, bad).unwrap_err(), Error::Invalid(_)),
            "{bad:?}"
        );
        assert!(
            matches!(api.delete_tag(&r, bad).unwrap_err(), Error::Invalid(_)),
            "{bad:?}"
        );
        assert!(
            matches!(
                api.create_tag(&r, bad, "main", "m").unwrap_err(),
                Error::Invalid(_)
            ),
            "{bad:?}"
        );
        assert!(
            matches!(
                api.create_tag(&r, "v1", bad, "m").unwrap_err(),
                Error::Invalid(_)
            ),
            "target {bad:?}"
        );
    }
    assert_eq!(
        fake.seen.lock().unwrap().len(),
        before,
        "nothing sent for a bad name"
    );
}

#[test]
fn forgejo_is_ancestor_compares_commits() {
    let anc = "a".repeat(40);
    let desc = "b".repeat(40);
    let other = "c".repeat(40);
    let url = format!("https://f.example/api/v1/repos/team/tool/compare/{desc}...{anc}");
    let other_url = format!("https://f.example/api/v1/repos/team/tool/compare/{desc}...{other}");
    let fake = Fake::default()
        .on(Method::Get, &url, 200, json!({"total_commits": 0}))
        .on(Method::Get, &other_url, 200, json!({"total_commits": 4}));
    let (fake, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    assert!(api.is_ancestor(&r, &anc, &desc).unwrap());
    assert!(!api.is_ancestor(&r, &other, &desc).unwrap());
    assert!(api.is_ancestor(&r, &anc, &anc).unwrap());
    assert!(matches!(
        api.is_ancestor(&r, "main", &desc),
        Err(Error::Address(_))
    ));
    assert!(matches!(
        api.is_ancestor(&r, &anc, "main"),
        Err(Error::Address(_))
    ));
    assert_eq!(
        fake.seen.lock().unwrap().len(),
        2,
        "equal commits send no request"
    );

    let gh = connect(
        Forge::new(Kind::Github, "github.com").unwrap(),
        Arc::new(Fake::default()),
        None,
    );
    assert_eq!(
        gh.is_ancestor(&RepoId::new("owner", "site"), &anc, &desc),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "checking commit ancestry"
        })
    );
}

#[test]
fn forgejo_is_ancestor_names_both_commits_on_404_and_maps_other_failures() {
    let anc = "a".repeat(40);
    let desc = "b".repeat(40);
    let missing = "c".repeat(40);
    let url = format!("https://f.example/api/v1/repos/team/tool/compare/{desc}...{missing}");
    let failing = format!("https://f.example/api/v1/repos/team/tool/compare/{missing}...{anc}");
    let fake = Fake::default()
        .on(Method::Get, &url, 404, json!({"message": "not found"}))
        .on(Method::Get, &failing, 500, json!({"message": "boom"}));
    let (_, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let error = api.is_ancestor(&r, &missing, &desc).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains(&missing) && message.contains(&desc),
        "{message}"
    );
    assert_eq!(
        api.is_ancestor(&r, &anc, &missing),
        Err(Error::Status {
            status: 500,
            body: "boom".into()
        })
    );
}

fn issue_json(n: u64, state: &str, labels: &[&str], body: serde_json::Value) -> serde_json::Value {
    json!({"number": n, "title": "Contribution from reader/tool", "body": body, "state": state,
           "user": {"login": "relay"}, "labels": labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
           "html_url": format!("https://f.example/team/tool/issues/{n}")})
}

fn comment_json(id: u64, body: &str) -> serde_json::Value {
    json!({"id": id, "body": body, "user": {"login": "relay"}, "created_at": "2026-12-18T10:00:00+01:00",
           "html_url": format!("https://f.example/team/tool/issues/4#issuecomment-{id}")})
}

#[test]
fn forgejo_reads_an_issue_with_its_labels_and_none_for_a_missing_one() {
    let marker =
        "x\n\n<!-- cfrg-contribution origin=https://o.example/a ref=refs/heads/m sha=abc -->\n";
    let mut pull = issue_json(5, "closed", &[], json!(null));
    pull["pull_request"] = json!({"merged": false});
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/issues/4",
            200,
            issue_json(4, "open", &["contribution", "bug"], json!(marker)),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/issues/5",
            200,
            pull,
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/issues/9",
            404,
            json!({"message": "not found"}),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/issues/8",
            500,
            json!({"message": "boom"}),
        );
    let (_, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let got = api.issue(&r, 4).unwrap().unwrap();
    assert_eq!(got.number, 4);
    assert_eq!(got.state, IssueState::Open);
    assert_eq!(got.labels, ["contribution", "bug"]);
    assert_eq!(got.author, "relay");
    assert_eq!(got.body, marker);
    assert!(!got.is_pull);
    assert_eq!(got.web_url, "https://f.example/team/tool/issues/4");
    let pr = api.issue(&r, 5).unwrap().unwrap();
    assert_eq!(
        (pr.state, pr.is_pull, pr.body.as_str()),
        (IssueState::Closed, true, "")
    );
    assert_eq!(api.issue(&r, 9).unwrap(), None);
    let line = serde_json::to_value(&got).unwrap();
    assert_eq!(
        (&line["state"], &line["labels"]),
        (&json!("open"), &json!(["contribution", "bug"])),
        "a program that prints the issue writes the forge's words"
    );
    assert_eq!(
        api.issue(&r, 8),
        Err(Error::Status {
            status: 500,
            body: "boom".into()
        })
    );
}

#[test]
fn forgejo_lists_issue_comments_over_every_page_oldest_first() {
    let fake = Fake::default()
        .raw(
            "https://f.example/api/v1/repos/team/tool/issues/4/comments?page=1&limit=50",
            200,
            &[(
                "link",
                "<https://f.example/api/v1/repos/team/tool/issues/4/comments?page=2&limit=50>; rel=\"next\"",
            )],
            json!([comment_json(1, "first"), comment_json(2, "second")])
                .to_string()
                .as_bytes(),
        )
        .raw(
            "https://f.example/api/v1/repos/team/tool/issues/4/comments?page=2&limit=50",
            200,
            &[],
            json!([comment_json(3, "<!-- cfrg-review head=abc -->")])
                .to_string()
                .as_bytes(),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/issues/6/comments?page=1&limit=50",
            200,
            json!([]),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool/issues/9/comments?page=1&limit=50",
            404,
            json!({"message": "not found"}),
        );
    let (_, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let all = api.issue_comments(&r, 4).unwrap();
    assert_eq!(
        all.iter().map(|c| c.id).collect::<Vec<_>>(),
        [1, 2, 3],
        "all pages, in the forge's order"
    );
    assert!(all[2].body.contains("cfrg-review head=abc"));
    assert_eq!(all[0].author, "relay");
    assert_eq!(all[0].created, "2026-12-18T10:00:00+01:00");
    assert!(api.issue_comments(&r, 6).unwrap().is_empty());
    assert_eq!(
        api.issue_comments(&r, 9),
        Err(Error::Status {
            status: 404,
            body: "not found".into()
        })
    );
}

/// A fake whose comment pages 1..=`pages` hold `per_page` comments each; `link_next` gives every page but the last a `next` link,
/// `last_link` says what the last page's `Link` header is (none, or a header without `next`). `extra` is page `pages + 1`.
fn comment_pages(
    pages: u32,
    link_next: bool,
    last_link: Option<&str>,
    extra: Option<usize>,
) -> Fake {
    let base = "https://f.example/api/v1/repos/team/tool/issues/4/comments";
    let mut fake = Fake::default();
    let mut id = 0;
    let mut page_body = |n: usize| {
        let items: Vec<_> = (0..n)
            .map(|_| {
                id += 1;
                comment_json(id, "c")
            })
            .collect();
        json!(items).to_string()
    };
    for page in 1..=pages {
        let link = if page < pages && link_next {
            Some(format!("<{base}?page={}&limit=50>; rel=\"next\"", page + 1))
        } else if page == pages {
            last_link.map(str::to_owned)
        } else {
            None
        };
        let headers: Vec<(&str, &str)> = link.iter().map(|l| ("link", l.as_str())).collect();
        fake = fake.raw(
            &format!("{base}?page={page}&limit=50"),
            200,
            &headers,
            page_body(50).as_bytes(),
        );
    }
    if let Some(n) = extra {
        fake = fake.raw(
            &format!("{base}?page={}&limit=50", pages + 1),
            200,
            &[],
            page_body(n).as_bytes(),
        );
    }
    fake
}

#[test]
fn forgejo_issue_comments_exactly_at_the_bound_are_listed() {
    // The forge says there is no next page: 1000 comments, 20 requests.
    let (fake, api) = forgejo(comment_pages(
        20,
        true,
        Some("<https://f.example/x?page=19&limit=50>; rel=\"prev\""),
        None,
    ));
    let all = api.issue_comments(&RepoId::new("team", "tool"), 4).unwrap();
    assert_eq!(all.len(), 1000);
    assert_eq!(fake.seen.lock().unwrap().len(), 20);

    // No Link header at all: a full page reads as "there may be more", so one probe page is asked; it is empty.
    let (fake, api) = forgejo(comment_pages(20, false, None, Some(0)));
    let all = api.issue_comments(&RepoId::new("team", "tool"), 4).unwrap();
    assert_eq!(all.len(), 1000);
    assert_eq!(fake.seen.lock().unwrap().len(), 21);
}

#[test]
fn forgejo_issue_comments_a_repeated_last_page_is_the_end_not_more_comments() {
    let base = "https://f.example/api/v1/repos/team/tool/issues/4/comments";
    let page = |from: u64| -> String {
        json!((from..from + 50)
            .map(|id| comment_json(id, "c"))
            .collect::<Vec<_>>())
        .to_string()
    };
    // Two full pages without a Link header; the page past the end is the second page again. Both the ordinary page 3 and the
    // probe past the bound (the repeat of the last page) end the list at 100 comments.
    let fake = Fake::default()
        .raw(
            &format!("{base}?page=1&limit=50"),
            200,
            &[],
            page(1).as_bytes(),
        )
        .raw(
            &format!("{base}?page=2&limit=50"),
            200,
            &[],
            page(51).as_bytes(),
        )
        .raw(
            &format!("{base}?page=3&limit=50"),
            200,
            &[],
            page(51).as_bytes(),
        );
    let (_, api) = forgejo(fake);
    let all = api.issue_comments(&RepoId::new("team", "tool"), 4).unwrap();
    assert_eq!(all.len(), 100);
    assert_eq!(all.last().unwrap().id, 100);

    // The same at the bound: 20 full pages, the probe page repeats the last one.
    let mut fake = Fake::default();
    for n in 1..=20u64 {
        fake = fake.raw(
            &format!("{base}?page={n}&limit=50"),
            200,
            &[],
            page(1 + (n - 1) * 50).as_bytes(),
        );
    }
    fake = fake.raw(
        &format!("{base}?page=21&limit=50"),
        200,
        &[],
        page(951).as_bytes(),
    );
    let (_, api) = forgejo(fake);
    assert_eq!(
        api.issue_comments(&RepoId::new("team", "tool"), 4)
            .unwrap()
            .len(),
        1000
    );
}

#[test]
fn forgejo_issue_comments_over_the_bound_are_an_error_not_a_cut_list() {
    let (fake, api) = forgejo(comment_pages(20, true, Some(
        "<https://f.example/api/v1/repos/team/tool/issues/4/comments?page=21&limit=50>; rel=\"next\"",
    ), Some(1)));
    let error = api
        .issue_comments(&RepoId::new("team", "tool"), 4)
        .unwrap_err();
    assert!(
        matches!(&error, Error::Answer(m) if m.contains("more than 1000")),
        "{error}"
    );
    assert_eq!(
        fake.seen.lock().unwrap().len(),
        21,
        "the probe page is the last request"
    );
}

#[test]
fn forgejo_refusals_on_issues_and_comments_are_typed_errors() {
    let get = "https://f.example/api/v1/repos/team/tool/issues";
    let fake = Fake::default()
        .on(
            Method::Get,
            &format!("{get}/1"),
            403,
            json!({"message": "no access"}),
        )
        .on(
            Method::Get,
            &format!("{get}/2"),
            401,
            json!({"message": "bad token"}),
        )
        .on(
            Method::Get,
            &format!("{get}/1/comments?page=1&limit=50"),
            403,
            json!({"message": "no access"}),
        )
        .on(
            Method::Get,
            &format!("{get}/2/comments?page=1&limit=50"),
            401,
            json!({"message": "bad token"}),
        )
        .on(
            Method::Post,
            &format!("{get}/9/comments"),
            404,
            json!({"message": "no such issue"}),
        )
        .on(
            Method::Post,
            &format!("{get}/4/comments"),
            422,
            json!({"message": "body is empty"}),
        );
    let (_, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    assert_eq!(api.issue(&r, 1), Err(Error::Forbidden("no access".into())));
    assert!(matches!(api.issue(&r, 2), Err(Error::Unauthorized(_))));
    assert_eq!(
        api.issue_comments(&r, 1),
        Err(Error::Forbidden("no access".into()))
    );
    assert!(matches!(
        api.issue_comments(&r, 2),
        Err(Error::Unauthorized(_))
    ));
    assert_eq!(
        api.create_comment(&r, 9, "x"),
        Err(Error::Status {
            status: 404,
            body: "no such issue".into()
        })
    );
    assert_eq!(
        api.create_comment(&r, 4, ""),
        Err(Error::Status {
            status: 422,
            body: "body is empty".into()
        })
    );
}

#[test]
fn forgejo_malformed_issue_answers_are_answer_errors() {
    let get = "https://f.example/api/v1/repos/team/tool/issues";
    let fake = Fake::default()
        .on(
            Method::Get,
            &format!("{get}/1"),
            200,
            json!({"title": "t", "state": "open"}),
        )
        .on(
            Method::Get,
            &format!("{get}/2"),
            200,
            json!({"number": 2, "state": "open"}),
        )
        .on(
            Method::Get,
            &format!("{get}/3"),
            200,
            json!({"number": 3, "title": "t", "state": "merged"}),
        )
        .on(
            Method::Get,
            &format!("{get}/4"),
            200,
            json!(["not", "an", "issue"]),
        )
        .on(
            Method::Get,
            &format!("{get}/5/comments?page=1&limit=50"),
            200,
            json!({"not": "a list"}),
        )
        .on(
            Method::Get,
            &format!("{get}/6/comments?page=1&limit=50"),
            200,
            json!([{"body": "no id"}]),
        )
        .on(
            Method::Post,
            &format!("{get}/7/comments"),
            201,
            json!({"body": "no id"}),
        );
    let (_, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    for n in 1..=4 {
        assert!(
            matches!(api.issue(&r, n), Err(Error::Answer(_))),
            "issue {n}"
        );
    }
    assert!(matches!(api.issue_comments(&r, 5), Err(Error::Answer(_))));
    assert!(matches!(api.issue_comments(&r, 6), Err(Error::Answer(_))));
    assert!(matches!(
        api.create_comment(&r, 7, "x"),
        Err(Error::Answer(_))
    ));
}

#[test]
fn forgejo_creates_an_issue_comment_and_reports_a_refusal() {
    let fake = Fake::default()
        .on(
            Method::Post,
            "https://f.example/api/v1/repos/team/tool/issues/4/comments",
            201,
            comment_json(77, "Review \"text\"\nline two"),
        )
        .on(
            Method::Post,
            "https://f.example/api/v1/repos/team/tool/issues/5/comments",
            403,
            json!({"message": "no write access"}),
        );
    let (fake, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let made = api
        .create_comment(&r, 4, "Review \"text\"\nline two")
        .unwrap();
    assert_eq!(
        (made.id, made.body.as_str()),
        (77, "Review \"text\"\nline two")
    );
    assert_eq!(
        api.create_comment(&r, 5, "x"),
        Err(Error::Forbidden("no write access".into()))
    );
    let seen = fake.seen.lock().unwrap();
    let posted: serde_json::Value = serde_json::from_slice(seen[0].body.as_ref().unwrap()).unwrap();
    assert_eq!(posted, json!({"body": "Review \"text\"\nline two"}));
}

#[test]
fn github_answers_not_supported_for_issues() {
    let api = connect(
        Forge::new(Kind::Github, "github.com").unwrap(),
        Arc::new(Fake::default()),
        None,
    );
    let r = RepoId::new("owner", "site");
    assert_eq!(
        api.issue(&r, 1),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "reading an issue"
        })
    );
    assert_eq!(
        api.issue_comments(&r, 1),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "listing issue comments"
        })
    );
    assert_eq!(
        api.create_comment(&r, 1, "x"),
        Err(Error::NotSupported {
            kind: Kind::Github,
            operation: "writing an issue comment"
        })
    );
}

/// One page of a commit's statuses, as a forge that serves fewer rows than asked (2 per page for `limit=50`).
fn status_page(
    fake: Fake,
    sha: &str,
    page: u32,
    rows: usize,
    next: bool,
    total: Option<usize>,
) -> Fake {
    let base = format!("https://f.example/api/v1/repos/team/tool/commits/{sha}/statuses");
    let body: Vec<_> = (0..rows)
        .map(|i| json!({"status": "success", "context": format!("c{page}-{i}"), "created_at": "t"}))
        .collect();
    let link = format!(
        "<{base}?sort=newest&page={}&limit=50>; rel=\"next\"",
        page + 1
    );
    let total = total.map(|t| t.to_string());
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if next {
        headers.push(("link", &link));
    } else {
        headers.push(("link", "<https://f.example/x?page=1>; rel=\"first\""));
    }
    if let Some(total) = &total {
        headers.push(("x-total-count", total));
    }
    fake.raw(
        &format!("{base}?sort=newest&page={page}&limit=50"),
        200,
        &headers,
        json!(body).to_string().as_bytes(),
    )
}

#[test]
fn forgejo_statuses_listing_complete_when_the_pages_end_and_the_total_agrees() {
    let sha = "d".repeat(40);
    let mut fake = Fake::default();
    fake = status_page(fake, &sha, 1, 2, true, Some(5));
    fake = status_page(fake, &sha, 2, 2, true, Some(5));
    fake = status_page(fake, &sha, 3, 1, false, Some(5));
    let (_, api) = forgejo(fake);
    let list = api
        .statuses_listing(&RepoId::new("team", "tool"), &sha)
        .unwrap();
    assert_eq!(list.items.len(), 5);
    assert_eq!((list.truncated, list.total), (false, Some(5)));
    assert!(list.is_complete());
}

#[test]
fn forgejo_statuses_listing_is_truncated_at_the_page_limit_while_a_next_page_exists() {
    let sha = "d".repeat(40);
    let mut fake = Fake::default();
    for page in 1..=20 {
        fake = status_page(fake, &sha, page, 2, true, Some(500));
    }
    let (seen, api) = forgejo(fake);
    let r = RepoId::new("team", "tool");
    let list = api.statuses_listing(&r, &sha).unwrap();
    assert_eq!(list.items.len(), 40);
    assert!(list.truncated, "a next page was left unread");
    assert_eq!(list.total, Some(500));
    assert!(!list.is_complete());
    assert_eq!(
        seen.seen.lock().unwrap().len(),
        20,
        "the page limit holds: no 21st request"
    );
    // `statuses` still answers the rows read, for the callers that do not look at the flag.
    assert_eq!(api.statuses(&r, &sha).unwrap().len(), 40);
}

#[test]
fn forgejo_statuses_listing_with_a_total_beyond_the_rows_is_incomplete_without_truncation() {
    let sha = "d".repeat(40);
    // The forge answered a short page, sent no next link, but counts seven statuses.
    let fake = status_page(Fake::default(), &sha, 1, 2, false, Some(7));
    let (_, api) = forgejo(fake);
    let list = api
        .statuses_listing(&RepoId::new("team", "tool"), &sha)
        .unwrap();
    assert!(!list.truncated);
    assert!(!list.is_complete(), "total 7 against 2 rows read");
}

#[test]
fn forgejo_statuses_listing_without_a_total_header_is_complete_when_not_truncated() {
    let sha = "d".repeat(40);
    let fake = status_page(Fake::default(), &sha, 1, 2, false, None);
    let (_, api) = forgejo(fake);
    let list = api
        .statuses_listing(&RepoId::new("team", "tool"), &sha)
        .unwrap();
    assert_eq!(list.total, None);
    assert!(list.is_complete());
}

#[test]
fn a_short_or_too_long_commit_id_is_refused_with_what_to_do() {
    let (seen, api) = forgejo(Fake::default());
    let r = RepoId::new("team", "tool");
    // A short id: its length and the id itself are named.
    assert_eq!(
        api.statuses(&r, "abc1234"),
        Err(Error::Address(
            "a commit id must be the full 40 hex characters (got 7 characters: \"abc1234\")".into()
        ))
    );
    // A value that is too long (and not hex) is quoted at most 12 characters; the count is the whole value.
    let long = "x".repeat(70);
    assert_eq!(
        api.statuses(&r, &long),
        Err(Error::Address(
            "a commit id must be the full 40 hex characters (got 70 characters: \"xxxxxxxxxxxx\")"
                .into()
        ))
    );
    // A 41-character hex value is too long as well; the refusal comes before any request.
    let error = api.statuses(&r, &"a".repeat(41)).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("got 41 characters: \"aaaaaaaaaaaa\""),
        "{error}"
    );
    assert!(
        seen.seen.lock().unwrap().is_empty(),
        "no request for a refused id"
    );
}

/// One page of statuses with the given `(state word, context)` rows, the way Forgejo writes them.
fn status_words(sha: &str, rows: &[(&str, &str)]) -> Fake {
    let body: Vec<_> = rows
        .iter()
        .map(|(word, context)| json!({"status": word, "context": context, "created_at": "t"}))
        .collect();
    Fake::default().raw(
        &format!("https://f.example/api/v1/repos/team/tool/commits/{sha}/statuses?sort=newest&page=1&limit=50"),
        200,
        &[],
        json!(body).to_string().as_bytes(),
    )
}

#[test]
fn forgejo_statuses_read_skipped_and_warning() {
    let sha = "d".repeat(40);
    let (_, api) = forgejo(status_words(
        &sha,
        &[
            ("skipped", "ci/skipped"),
            ("warning", "ci/warn"),
            ("success", "ci/ok"),
        ],
    ));
    let list = api.statuses(&RepoId::new("team", "tool"), &sha).unwrap();
    let states: Vec<_> = list.iter().map(|s| s.state).collect();
    assert_eq!(
        states,
        [
            StatusState::Skipped,
            StatusState::Failure,
            StatusState::Success
        ]
    );
    assert_eq!(StatusState::Skipped.as_str(), "skipped");
}

#[test]
fn forgejo_statuses_with_one_unknown_word_fail_by_name_and_return_nothing() {
    let sha = "d".repeat(40);
    let (_, api) = forgejo(status_words(
        &sha,
        &[
            ("success", "ci/ok"),
            ("teapot", "ci/odd"),
            ("failure", "ci/bad"),
        ],
    ));
    let r = RepoId::new("team", "tool");
    let expected = Error::Answer("unknown status state \"teapot\" on context ci/odd".into());
    assert_eq!(api.statuses(&r, &sha), Err(expected.clone()));
    assert_eq!(api.statuses_listing(&r, &sha), Err(expected));
}

#[test]
fn an_unknown_status_word_without_a_context_names_the_word_only() {
    let sha = "d".repeat(40);
    let (_, api) = forgejo(status_words(&sha, &[("teapot", "")]));
    assert_eq!(
        api.statuses(&RepoId::new("team", "tool"), &sha),
        Err(Error::Answer("unknown status state \"teapot\"".into()))
    );
}

#[test]
fn a_refused_sign_in_carries_the_forges_own_message() {
    // The forge's words say why (expired, revoked, a scope missing); they reach the caller and the message.
    let fake = Fake::default()
        .on(
            Method::Get,
            "https://f.example/api/v1/user",
            401,
            json!({"message": "token is expired"}),
        )
        .on(
            Method::Get,
            "https://f.example/api/v1/repos/team/tool",
            401,
            json!({}),
        );
    let (_, api) = forgejo(fake);
    let error = api.whoami().unwrap_err();
    assert_eq!(error, Error::Unauthorized("token is expired".into()));
    assert_eq!(
        error.to_string(),
        "the forge did not accept the credential (token is expired): sign in again"
    );
    let bare = api.repository(&RepoId::new("team", "tool")).unwrap_err();
    assert!(matches!(bare, Error::Unauthorized(_)), "{bare:?}");
}

#[test]
fn forgejo_commit_statuses_carry_the_forge_id_and_none_where_it_sends_none() {
    let sha = "c".repeat(40);
    let fake = Fake::default().on(
        Method::Get,
        &format!("https://f.example/api/v1/repos/team/tool/commits/{sha}/statuses?sort=newest&page=1&limit=50"),
        200,
        json!([{"id": 9, "status": "success", "context": "ci", "created_at": "t"},
               {"id": 7, "status": "failure", "context": "ci", "created_at": "t"},
               {"status": "pending", "context": "other", "created_at": "t"}]),
    );
    let (_, api) = forgejo(fake);
    let ids: Vec<_> = api
        .statuses(&RepoId::new("team", "tool"), &sha)
        .unwrap()
        .into_iter()
        .map(|status| status.id)
        .collect();
    assert_eq!(ids, [Some(9), Some(7), None]);
}

#[test]
fn github_commit_statuses_carry_the_forge_id() {
    let sha = "c".repeat(40);
    let fake = Arc::new(Fake::default().on(
        Method::Get,
        &format!(
            "https://api.github.com/repos/team/tool/commits/{sha}/statuses?page=1&per_page=100"
        ),
        200,
        json!([{"id": 41_000_000_001_i64, "state": "success", "context": "ci", "created_at": "t"}]),
    ));
    let api = connect(
        Forge::new(Kind::Github, "https://github.com").unwrap(),
        fake,
        None,
    );
    let listing = api
        .statuses_listing(&RepoId::new("team", "tool"), &sha)
        .unwrap();
    assert_eq!(listing.items[0].id, Some(41_000_000_001));
}
