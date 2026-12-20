//! The administering reads (`Manage`, `Admin`) against `FakeForgejo`, and the fake itself.
use cidf::http::{Http, Method, Request, Response};
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::json;
use std::sync::Arc;

fn forgejo(fake: &Arc<FakeForgejo>) -> Admin {
    administer(
        Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(),
        fake.clone(),
        Some(Token::new("t0k")),
    )
}

fn repo(full: &str) -> RepoId {
    RepoId::parse(full).unwrap()
}

fn fake() -> Arc<FakeForgejo> {
    Arc::new(FakeForgejo::new())
}

#[test]
fn the_organizations_come_page_by_page_with_their_identity() {
    let fake = fake();
    fake.org("alpha", 1, "public")
        .org("beta", 2, "private")
        .org_json(json!({"id": 3, "username": "gamma", "visibility": "limited", "description": "the third"}));
    let admin = forgejo(&fake);
    let first = admin.organizations(PageRequest::first(2)).unwrap();
    assert_eq!(first.items.len(), 2);
    assert_eq!(
        first.items[1],
        Organization {
            id: 2,
            name: "beta".into(),
            visibility: "private".into(),
            description: String::new(),
            full_name: String::new(),
            website: String::new(),
            location: String::new(),
        }
    );
    let second = admin.organizations(first.next.unwrap()).unwrap();
    // the forge may name an organization by `username` only
    assert_eq!(
        second.items,
        vec![Organization {
            id: 3,
            name: "gamma".into(),
            visibility: "limited".into(),
            description: "the third".into(),
            full_name: String::new(),
            website: String::new(),
            location: String::new(),
        }]
    );
    assert_eq!(second.next, None);
    assert_eq!(
        fake.reads(),
        ["/orgs?page=1&limit=2", "/orgs?page=2&limit=2"]
    );
}

#[test]
fn an_organization_without_an_id_or_a_visibility_is_an_unreadable_answer() {
    let fake = fake();
    fake.org_json(json!({"name": "alpha", "visibility": "public"}));
    assert!(matches!(
        forgejo(&fake).organizations(PageRequest::first(50)),
        Err(Error::Answer(_))
    ));
    let fake = self::fake();
    fake.org_json(json!({"id": 1, "name": "alpha"}));
    assert!(matches!(
        forgejo(&fake).organizations(PageRequest::first(50)),
        Err(Error::Answer(_))
    ));
}

#[test]
fn the_search_unwraps_its_list_and_reads_every_field_of_a_repository() {
    let fake = fake();
    fake.repo(json!({
        "id": 11, "full_name": "team/tool", "private": true, "archived": false, "fork": false, "mirror": false,
        "empty": false, "default_branch": "trunk", "updated_at": "2026-12-01T10:00:00Z", "topics": ["rust", "forge"],
        "description": "a tool", "website": "", "has_wiki": true, "has_issues": false, "has_pull_requests": true,
        "has_projects": false, "has_releases": true, "has_packages": false, "has_actions": true,
        "stars_count": 5
    }))
    .repo(json!({"private": true, "full_name": "team/bare", "mirror": true, "fork": true, "archived": true, "empty": true, "topics": null}));
    let admin = forgejo(&fake);
    let page = admin.search_repositories(PageRequest::first(50)).unwrap();
    assert_eq!(page.next, None);
    assert_eq!(
        page.items[0],
        RepositoryView {
            id: Some(11),
            full_name: "team/tool".into(),
            private: true,
            default_branch: "trunk".into(),
            updated_at: Some("2026-12-01T10:00:00Z".into()),
            topics: Some(vec!["rust".into(), "forge".into()]),
            description: Some("a tool".into()),
            website: Some(String::new()),
            has_wiki: Some(true),
            has_issues: Some(false),
            has_pull_requests: Some(true),
            has_projects: Some(false),
            has_releases: Some(true),
            has_packages: Some(false),
            has_actions: Some(true),
            ..RepositoryView::default()
        }
    );
    let bare = &page.items[1];
    // what the forge did not state is `None` (a comparison with a declared value sees a difference), never a guess
    assert_eq!(bare.id, None);
    assert_eq!(bare.topics, None);
    assert_eq!(bare.has_actions, None);
    assert_eq!(bare.description, None);
    assert!(bare.mirror && bare.fork && bare.archived && bare.empty);
    assert_eq!(bare.default_branch, "");
    assert_eq!(fake.reads(), ["/repos/search?page=1&limit=50"]);
}

#[test]
fn the_search_pages_follow_the_link_header() {
    let fake = fake();
    for n in 0..5 {
        fake.repo(json!({"private": false, "full_name": format!("team/r{n}")}));
    }
    let admin = forgejo(&fake);
    let mut asked = Some(PageRequest::first(2));
    let mut names = Vec::new();
    while let Some(page) = asked {
        let got = admin.search_repositories(page).unwrap();
        names.extend(got.items.into_iter().map(|r| r.full_name));
        asked = got.next;
    }
    assert_eq!(
        names,
        ["team/r0", "team/r1", "team/r2", "team/r3", "team/r4"]
    );
    assert_eq!(fake.reads().len(), 3);
}

#[test]
fn a_repository_is_read_in_full_and_absent_is_none() {
    let fake = fake();
    fake.repo(json!({"private": true, "full_name": "team/tool", "id": 4, "has_actions": false}));
    let admin = forgejo(&fake);
    let got = admin.repository_view(&repo("team/tool")).unwrap().unwrap();
    assert_eq!((got.id, got.has_actions), (Some(4), Some(false)));
    assert_eq!(admin.repository_view(&repo("team/none")).unwrap(), None);
}

#[test]
fn the_topics_of_a_repository_are_listed_and_a_missing_repository_is_an_error() {
    let fake = fake();
    fake.repo(json!({"private": true, "full_name": "team/tool", "topics": ["rust", "forge"]}))
        .repo(json!({"private": true, "full_name": "team/plain"}));
    let admin = forgejo(&fake);
    assert_eq!(admin.topics(&repo("team/tool")).unwrap(), ["rust", "forge"]);
    assert!(admin.topics(&repo("team/plain")).unwrap().is_empty());
    assert!(matches!(
        admin.topics(&repo("team/none")),
        Err(Error::Status { status: 404, .. })
    ));
    assert_eq!(fake.reads()[0], "/repos/team/tool/topics");
}

#[test]
fn the_probe_tells_found_absent_and_moved_apart() {
    let fake = fake();
    fake.repo(json!({"private": true, "full_name": "team/tool"}))
        .moved("team/old", "https://forge.example/api/v1/repositories/9");
    let admin = forgejo(&fake);
    assert!(matches!(
        admin.probe_repository(&repo("team/tool")).unwrap(),
        Probe::Found(v) if v.full_name == "team/tool"
    ));
    assert_eq!(
        admin.probe_repository(&repo("team/none")).unwrap(),
        Probe::Absent
    );
    assert_eq!(
        admin.probe_repository(&repo("team/old")).unwrap(),
        Probe::Moved(Some("https://forge.example/api/v1/repositories/9".into()))
    );
}

#[test]
fn a_redirect_without_a_location_is_moved_to_nowhere_and_a_failure_is_an_error() {
    let step = manage(Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(), None)
        .probe_repository(&repo("team/old"));
    let Step::Send(_, then) = step else {
        panic!("the probe sends a request")
    };
    let answer = |status| Response {
        status,
        headers: vec![],
        body: b"{}".to_vec(),
        url: String::new(),
    };
    assert!(matches!(
        then(answer(307)).unwrap(),
        Step::Done(Ok(Probe::Moved(None)))
    ));
    let step = manage(Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(), None)
        .probe_repository(&repo("team/old"));
    let Step::Send(_, then) = step else {
        panic!("the probe sends a request")
    };
    assert!(matches!(
        then(answer(500)),
        Err(Error::Status { status: 500, .. })
    ));
}

#[test]
fn a_redirect_is_an_error_where_none_is_expected() {
    let fake = fake();
    fake.moved("team/old", "https://forge.example/elsewhere");
    assert!(matches!(
        forgejo(&fake).repository_view(&repo("team/old")),
        Err(Error::Status { status: 301, .. })
    ));
}

#[test]
fn contents_tell_a_file_a_directory_the_root_and_nothing() {
    let fake = fake();
    fake.repo(json!({"private": true, "full_name": "team/tool", "default_branch": "dev/main"}))
        .file("team/tool", ".ci/ccid.toml")
        .file("team/tool", ".forgejo/workflows/ci.yml")
        .file("team/tool", "Cargo.toml")
        .file("team/tool", "src/lib.rs");
    let admin = forgejo(&fake);
    let tool = repo("team/tool");
    assert_eq!(
        admin.contents(&tool, ".ci/ccid.toml", "dev/main").unwrap(),
        Some(Contents::One(Entry {
            name: "ccid.toml".into(),
            kind: EntryKind::File
        }))
    );
    let dir = admin
        .contents(&tool, ".forgejo/workflows", "dev/main")
        .unwrap()
        .unwrap();
    assert_eq!(
        dir,
        Contents::Dir(vec![Entry {
            name: "ci.yml".into(),
            kind: EntryKind::File
        }])
    );
    assert!(!dir.is_empty());
    let root = admin.contents(&tool, "", "dev/main").unwrap().unwrap();
    assert_eq!(
        root,
        Contents::Dir(
            [
                (".ci", EntryKind::Dir),
                (".forgejo", EntryKind::Dir),
                ("Cargo.toml", EntryKind::File),
                ("src", EntryKind::Dir)
            ]
            .map(|(name, kind)| Entry {
                name: name.into(),
                kind
            })
            .to_vec()
        )
    );
    assert_eq!(admin.contents(&tool, "nothing", "dev/main").unwrap(), None);
    // a revision the repository does not have, and a repository that is not there
    assert_eq!(admin.contents(&tool, "Cargo.toml", "other").unwrap(), None);
    assert_eq!(
        admin.contents(&repo("team/none"), "", "main").unwrap(),
        None
    );
    // the revision is one query value, the path keeps its slashes, and the root has no slash after `contents`
    assert_eq!(
        fake.reads()[..3],
        [
            "/repos/team/tool/contents/.ci/ccid.toml?ref=dev%2Fmain",
            "/repos/team/tool/contents/.forgejo/workflows?ref=dev%2Fmain",
            "/repos/team/tool/contents?ref=dev%2Fmain"
        ]
    );
}

#[test]
fn an_empty_directory_listing_is_empty_and_so_is_an_empty_body() {
    assert!(Contents::Dir(vec![]).is_empty());
    let step = manage(Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(), None).contents(
        &repo("team/tool"),
        ".forgejo/workflows",
        "main",
    );
    let Step::Send(_, then) = step else {
        panic!("sends a request")
    };
    let answer = |body: &str| Response {
        status: 200,
        headers: vec![],
        body: body.as_bytes().to_vec(),
        url: String::new(),
    };
    let Step::Done(Ok(Some(empty))) = then(answer("")).unwrap() else {
        panic!("an empty body is an empty listing")
    };
    assert!(empty.is_empty());
    let step = manage(Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(), None).contents(
        &repo("team/tool"),
        "",
        "main",
    );
    let Step::Send(_, then) = step else {
        panic!("sends a request")
    };
    // an entry without a type is a file, an unknown type is `Other`
    let Step::Done(Ok(Some(Contents::Dir(entries)))) = then(answer(
        r#"[{"name":"a"},{"name":"b","type":"dir"},{"name":"c","type":"weird"}]"#,
    ))
    .unwrap() else {
        panic!("a listing")
    };
    assert_eq!(
        entries.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [EntryKind::File, EntryKind::Dir, EntryKind::Other]
    );
}

#[test]
fn a_commit_is_there_or_not_and_a_short_name_is_refused_before_any_request() {
    let fake = fake();
    let oid = "a".repeat(40);
    fake.repo(json!({"private": true, "full_name": "team/tool"}))
        .commit("team/tool", &oid);
    let admin = forgejo(&fake);
    assert!(admin.commit_exists(&repo("team/tool"), &oid).unwrap());
    assert!(!admin
        .commit_exists(&repo("team/tool"), &"b".repeat(64))
        .unwrap());
    assert!(matches!(
        admin.commit_exists(&repo("team/tool"), "main"),
        Err(Error::Address(_))
    ));
    assert_eq!(fake.requests().len(), 2);
}

#[test]
fn an_answer_the_operation_does_not_expect_is_a_typed_error() {
    let fake = fake();
    fake.failing("/orgs", 500)
        .failing("/repos/search", 403)
        .failing("/repos/team/tool/git", 401);
    let admin = forgejo(&fake);
    assert!(matches!(
        admin.organizations(PageRequest::first(50)),
        Err(Error::Status { status: 500, .. })
    ));
    assert!(matches!(
        admin.search_repositories(PageRequest::first(50)),
        Err(Error::Forbidden(_))
    ));
    assert!(matches!(
        admin.commit_exists(&repo("team/tool"), &"c".repeat(40)),
        Err(Error::Unauthorized(_))
    ));
}

#[test]
fn every_request_is_recorded_and_the_writes_carry_their_body() {
    let fake = fake();
    fake.org("team", 7, "public").repo(
        json!({"private": true, "full_name": "team/tool", "description": "old", "has_wiki": true}),
    );
    let http: &dyn Http = &*fake;
    let base = format!("{}/api/v1", FakeForgejo::BASE);
    let send = |method, path: &str, body: serde_json::Value| {
        let request = Request::new(method, format!("{base}{path}")).json(&body);
        http.send(&request).unwrap()
    };
    let created = send(
        Method::Post,
        "/orgs/team/repos",
        json!({"name": "new", "private": true, "description": "d", "auto_init": false, "default_branch": "main"}),
    );
    assert_eq!(created.status, 201);
    assert_eq!(created.json().unwrap()["full_name"], "team/new");
    let edited = send(
        Method::Patch,
        "/repos/team/tool",
        json!({"description": "new", "has_wiki": false}),
    );
    assert_eq!(edited.status, 200);
    let org = send(Method::Patch, "/orgs/team", json!({"description": "about"}));
    assert_eq!(org.json().unwrap()["description"], "about");
    let admin = forgejo(&fake);
    assert_eq!(
        admin
            .repository_view(&repo("team/new"))
            .unwrap()
            .unwrap()
            .default_branch,
        "main"
    );
    let tool = admin.repository_view(&repo("team/tool")).unwrap().unwrap();
    assert_eq!(
        (tool.description.as_deref(), tool.has_wiki),
        (Some("new"), Some(false))
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 3);
    assert_eq!(
        (
            writes[1].method,
            writes[1].path.as_str(),
            writes[1].body.clone()
        ),
        (
            Method::Patch,
            "/repos/team/tool",
            Some(json!({"description": "new", "has_wiki": false}))
        )
    );
    // the reads are in `requests` but not in `writes`
    assert_eq!(fake.requests().len(), 5);
}

#[test]
fn a_request_without_a_route_is_recorded_and_fails_loudly() {
    let fake = fake();
    let request = Request::new(
        Method::Delete,
        format!("{}/api/v1/repos/team/tool", FakeForgejo::BASE),
    );
    assert!(matches!(
        fake.send(&request),
        Err(Error::Transport {
            kind: TransportKind::Other,
            ..
        })
    ));
    assert_eq!(fake.writes().len(), 1);
    let elsewhere = Request::new(Method::Get, "https://elsewhere.example/api/v1/orgs");
    assert!(fake.send(&elsewhere).is_err());
}

#[test]
fn a_file_is_read_as_text_a_directory_and_a_missing_path_are_not_a_file() {
    let fake = fake();
    fake.repo(json!({"full_name": "team/tool", "private": true, "default_branch": "main"}));
    // two lines, a non-ASCII character and a byte that is not UTF-8 (replaced)
    fake.file_text(
        "team/tool",
        ".forgejo/workflows/ci.yml",
        "name: ci\nj\u{e9}\n",
    );
    let admin = forgejo(&fake);
    let tool = repo("team/tool");
    assert_eq!(
        admin
            .file_text(&tool, ".forgejo/workflows/ci.yml", "main")
            .unwrap()
            .as_deref(),
        Some("name: ci\nj\u{e9}\n")
    );
    // a file the fake holds without text has no content: empty text, not a failure
    fake.file("team/tool", "plain");
    assert_eq!(
        admin.file_text(&tool, "plain", "main").unwrap().as_deref(),
        Some("")
    );
    assert_eq!(
        admin
            .file_text(&tool, ".forgejo/workflows", "main")
            .unwrap(),
        None
    );
    assert_eq!(admin.file_text(&tool, "missing", "main").unwrap(), None);
    assert_eq!(
        admin.file_text(&repo("team/none"), "x", "main").unwrap(),
        None
    );
    assert_eq!(
        fake.reads()[0],
        "/repos/team/tool/contents/.forgejo/workflows/ci.yml?ref=main"
    );
}

#[test]
fn branch_protections_are_read_with_the_defaults_of_a_forge_that_states_less() {
    let fake = fake();
    fake.repo(json!({"full_name": "team/tool", "private": true}));
    fake.protection(
        "team/tool",
        json!({"rule_name": "main", "enable_push": false, "enable_status_check": true,
               "status_check_contexts": ["ci / verify (pull_request)"], "enable_merge_whitelist": true,
               "protected_file_patterns": "a/**"}),
    );
    fake.protection("team/tool", json!({"rule_name": "green"}));
    fake.protection("team/other", json!({"rule_name": "main"}));
    let admin = forgejo(&fake);
    let rules = admin.branch_protections(&repo("team/tool")).unwrap();
    assert_eq!(
        rules,
        [
            BranchProtection {
                rule_name: "main".into(),
                enable_push: false,
                enable_push_whitelist: false,
                enable_merge_whitelist: true,
                protected_file_patterns: "a/**".into(),
                enable_status_check: Some(true),
                status_check_contexts: vec!["ci / verify (pull_request)".into()],
            },
            BranchProtection {
                rule_name: "green".into(),
                enable_push: true,
                enable_push_whitelist: false,
                enable_merge_whitelist: false,
                protected_file_patterns: String::new(),
                enable_status_check: None,
                status_check_contexts: vec![],
            },
        ]
    );
    assert!(admin.branch_protections(&repo("team/none")).is_err());
}

#[test]
fn the_other_kinds_of_forge_answer_not_supported() {
    for kind in [Kind::Github, Kind::Gitlab, Kind::Bitbucket] {
        let forge = Forge::new(kind, "https://host.example").unwrap();
        let admin = administer(forge, fake(), None);
        assert!(matches!(
            admin.organizations(PageRequest::first(50)),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            admin.commit_exists(&repo("a/b"), &"d".repeat(40)),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            admin.file_text(&repo("a/b"), "x", "main"),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            admin.branch_protections(&repo("a/b")),
            Err(Error::NotSupported { .. })
        ));
    }
}

#[cfg(feature = "blocking")]
mod paced {
    use super::*;
    use cidf::http::Paced;
    use std::time::{Duration, Instant};

    #[test]
    fn the_first_request_goes_at_once_and_each_later_one_waits_for_the_interval() {
        let fake = fake();
        fake.org("team", 1, "public");
        let paced = Arc::new(Paced::new(fake.clone(), Duration::from_millis(60)));
        let admin = administer(
            Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(),
            paced,
            None,
        );
        let start = Instant::now();
        admin.organizations(PageRequest::first(50)).unwrap();
        assert!(start.elapsed() < Duration::from_millis(40));
        admin.organizations(PageRequest::first(50)).unwrap();
        admin.organizations(PageRequest::first(50)).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(120));
    }

    #[test]
    fn a_failed_exchange_also_starts_the_pause() {
        let fake = fake();
        let paced = Paced::new(fake.clone(), Duration::from_millis(50));
        let request = Request::new(Method::Get, "https://elsewhere.example/x");
        let start = Instant::now();
        assert!(paced.send(&request).is_err());
        assert!(paced.send(&request).is_err());
        assert!(start.elapsed() >= Duration::from_millis(50));
    }
}

/// The probe over the real client: it must not follow the redirect, and the `Location` comes back.
#[cfg(feature = "blocking")]
#[test]
fn the_real_client_without_redirects_sees_a_moved_repository() {
    use cidf::http::{Client, Redirects, Settings};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim_end().is_empty() {
                    break;
                }
            }
            let answer = if line.contains("/repos/team/old") {
                "HTTP/1.1 301 Moved Permanently\r\nLocation: /api/v1/repos/team/new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
            };
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    let client = Client::with(Settings {
        timeout: Duration::from_secs(10),
        redirects: Redirects::None,
        ambient_proxy: false,
        ..Settings::default()
    });
    let admin = administer(
        Forge::new(Kind::Forgejo, &format!("http://127.0.0.1:{port}")).unwrap(),
        Arc::new(client),
        None,
    );
    assert_eq!(
        admin.probe_repository(&repo("team/old")).unwrap(),
        Probe::Moved(Some("/api/v1/repos/team/new".into()))
    );
    assert_eq!(
        admin.probe_repository(&repo("team/x")).unwrap(),
        Probe::Absent
    );
}

#[test]
fn a_repository_without_private_is_an_unreadable_answer_never_a_public_one() {
    let fake = fake();
    fake.repo(json!({"full_name": "team/tool"}));
    let admin = forgejo(&fake);
    assert!(matches!(
        admin.search_repositories(PageRequest::first(50)),
        Err(Error::Answer(_))
    ));
    assert!(matches!(
        admin.repository_view(&repo("team/tool")),
        Err(Error::Answer(_))
    ));
    assert!(matches!(
        admin.probe_repository(&repo("team/tool")),
        Err(Error::Answer(_))
    ));
}

#[test]
fn a_read_only_transport_sends_reads_and_refuses_every_write_before_the_wire() {
    use cidf::http::ReadOnly;
    let fake = fake();
    fake.org("team", 1, "public");
    let read_only = ReadOnly(fake.clone());
    let url = |path: &str| format!("{}/api/v1{path}", FakeForgejo::BASE);
    assert_eq!(
        read_only
            .send(&Request::new(Method::Get, url("/orgs")))
            .unwrap()
            .status,
        200
    );
    for method in [Method::Post, Method::Patch, Method::Put, Method::Delete] {
        let refused = read_only.send(&Request::new(method, url("/orgs/team/repos")));
        assert_eq!(
            refused,
            Err(Error::ReadOnly {
                method: method.as_str()
            })
        );
    }
    // HEAD is a read (the fake has no route for it: an error of the fake, not of the guard)
    assert!(!matches!(
        read_only.send(&Request::new(Method::Head, url("/orgs"))),
        Err(Error::ReadOnly { .. })
    ));
    // nothing but the GET and the HEAD reached the fake
    assert_eq!(fake.requests().len(), 2);
    assert!(fake.writes().iter().all(|w| w.method == Method::Head));
    // an Admin over it reads as before
    let admin = administer(
        Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(),
        Arc::new(read_only),
        None,
    );
    assert_eq!(
        admin
            .organizations(PageRequest::first(50))
            .unwrap()
            .items
            .len(),
        1
    );
}
