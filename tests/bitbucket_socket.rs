//! The Bitbucket Cloud driver against the socket fake over the real blocking client, reached through
//! [`Forge::bitbucket_cloud`] at the fake's origin: list repositories, resolve main, read a file, a
//! guarded commit that lands, and a guarded commit whose expected version is stale.
#![cfg(feature = "blocking")]

use cidf::http::{Client, Redirects, Settings};
use cidf::testing::server::{Dialect, Server, Store};
use cidf::*;
use std::sync::Arc;
use std::time::Duration;

const TOKEN: &str = "s3cret";

fn seeded() -> Store {
    let mut s = Store::new();
    s.token = Some(TOKEN.into());
    s.add_repo(
        "acme/talks",
        false,
        &[
            ("README.md", b"# talks\n"),
            ("q4/slides/01-a.md", b"first\n"),
            ("q4/slides/02-b.md", b"second\n"),
        ],
    );
    s.add_repo("acme/empty", false, &[]);
    s
}

fn bitbucket_api(origin: &str) -> Box<dyn Api> {
    let http = Arc::new(Client::with(Settings {
        timeout: Duration::from_secs(10),
        connect_timeout: Some(Duration::from_secs(5)),
        redirects: Redirects::Follow(5),
        ambient_proxy: false,
        https_only: false,
        ..Settings::default()
    }));
    connect(
        Forge::bitbucket_cloud(origin, &format!("{origin}/2.0")).unwrap(),
        http,
        Some(Token::new(TOKEN)),
    )
}

fn commit(changes: Vec<Change>) -> NewCommit {
    NewCommit {
        branch: "main".into(),
        base_if_absent: None,
        message: "Record the files".into(),
        author: Some(Identity {
            name: "Ada".into(),
            email: "ada@example.org".into(),
        }),
        committer: Some(Identity {
            name: "Ada".into(),
            email: "ada@example.org".into(),
        }),
        expected_head: None,
        changes,
    }
}

#[test]
fn the_bitbucket_driver_runs_against_the_socket_fake_at_an_explicit_cloud_base() {
    let repo = RepoId::parse("acme/talks").unwrap();
    let server = Server::start(Dialect::Bitbucket, seeded());
    let api = bitbucket_api(&server.origin);

    // List repositories (paged by the whole-URL next).
    let mut page = api.repositories(PageRequest::first(2)).unwrap();
    let mut names: Vec<String> = page.items.iter().map(|r| r.id.to_string()).collect();
    while let Some(next) = page.next {
        page = api.repositories(next).unwrap();
        names.extend(page.items.iter().map(|r| r.id.to_string()));
    }
    names.sort();
    assert_eq!(names, vec!["acme/empty", "acme/talks"]);

    // Resolve main.
    let head = api.resolve(&repo, "main").unwrap().unwrap();
    assert_eq!(head.branch.as_deref(), Some("main"));
    assert_eq!(head.commit.len(), 40);

    // Read a file at the branch (the driver resolves first, then reads meta and bytes at that head).
    assert_eq!(
        api.file(&repo, "q4/slides/01-a.md", "main")
            .unwrap()
            .as_deref(),
        Some(b"first\n".as_slice())
    );

    // A guarded commit that lands.
    let outcome = api
        .commit_files(
            &repo,
            &commit(vec![
                Change::Write {
                    path: "q4/slides/03-c.md".into(),
                    content: b"third\n".to_vec(),
                    expected: Some(Expected::Absent),
                },
                Change::Write {
                    path: "q4/slides/01-a.md".into(),
                    content: b"first, edited\n".to_vec(),
                    expected: Some(Expected::Blob(cidf::blob_id(b"first\n"))),
                },
            ]),
        )
        .unwrap();
    let CommitWrite::Committed { commit: made } = outcome else {
        panic!("{outcome:?}");
    };
    assert_ne!(made, head.commit);
    assert_eq!(
        api.file(&repo, "q4/slides/03-c.md", "main")
            .unwrap()
            .as_deref(),
        Some(b"third\n".as_slice())
    );

    // A guarded commit whose expected version is stale conflicts and writes nothing.
    server
        .store
        .lock()
        .unwrap()
        .push("acme/talks", "Theirs", |f| {
            f.insert("q4/slides/02-b.md".into(), b"theirs\n".to_vec());
        });
    let live_head = server.store.lock().unwrap().head("acme/talks", "main");
    let outcome = api.commit_files(
        &repo,
        &commit(vec![Change::Write {
            path: "q4/slides/02-b.md".into(),
            content: b"mine\n".to_vec(),
            expected: Some(Expected::Blob(cidf::blob_id(b"second\n"))),
        }]),
    );
    assert!(matches!(outcome, Err(Error::Conflict(_))), "{outcome:?}");
    assert_eq!(
        server.store.lock().unwrap().head("acme/talks", "main"),
        live_head
    );
}

#[test]
fn the_bitbucket_driver_refuses_an_expected_head_that_moved_before_it() {
    let repo = RepoId::parse("acme/talks").unwrap();
    let server = Server::start(Dialect::Bitbucket, seeded());
    let api = bitbucket_api(&server.origin);
    let old_head = api.resolve(&repo, "main").unwrap().unwrap().commit;
    // Another save lands between the caller's check and this call, touching a different file.
    server
        .store
        .lock()
        .unwrap()
        .push("acme/talks", "Theirs", |f| {
            f.insert("q4/slides/02-b.md".into(), b"theirs\n".to_vec());
        });
    let moved = server.store.lock().unwrap().head("acme/talks", "main");
    let mut mine = commit(vec![Change::Write {
        path: "q4/slides/03-c.md".into(),
        content: b"third\n".to_vec(),
        expected: None,
    }]);
    mine.expected_head = Some(old_head);
    let outcome = api.commit_files(&repo, &mine);
    assert!(matches!(outcome, Err(Error::Conflict(_))), "{outcome:?}");
    let s = server.store.lock().unwrap();
    assert_eq!(s.head("acme/talks", "main"), moved);
    assert_eq!(
        s.repos["acme/talks"].commits.len(),
        2,
        "nothing was written"
    );
}

#[test]
fn the_bitbucket_driver_refuses_an_expected_head_on_an_absent_branch() {
    let repo = RepoId::parse("acme/talks").unwrap();
    let server = Server::start(Dialect::Bitbucket, seeded());
    let api = bitbucket_api(&server.origin);
    let head = api.resolve(&repo, "main").unwrap().unwrap().commit;
    let mut mine = commit(vec![Change::Write {
        path: "q4/slides/03-c.md".into(),
        content: b"third\n".to_vec(),
        expected: None,
    }]);
    mine.branch = "gone".into();
    mine.base_if_absent = Some("main".into());
    mine.expected_head = Some(head.clone());
    let outcome = api.commit_files(&repo, &mine);
    assert!(matches!(outcome, Err(Error::Conflict(_))), "{outcome:?}");
    let s = server.store.lock().unwrap();
    assert!(
        !s.repos["acme/talks"].branches.contains_key("gone"),
        "no branch was created"
    );
    assert_eq!(s.head("acme/talks", "main"), head);
    assert_eq!(
        s.repos["acme/talks"].commits.len(),
        1,
        "nothing was written"
    );
}
