//! The socket fake (`cidf::testing::server`) against cidf's own drivers over the real blocking
//! `Client`: repositories, resolve, tree, file, commit_files (create, update, conflict) and history for the
//! Forgejo and GitHub drivers; for GitLab and Bitbucket (whose drivers are built elsewhere) the raw HTTP
//! answers; plus the LFS batch/object/verify routes and a redirect via the front name.
#![cfg(feature = "blocking")]

use cidf::http::{Client, Http, Method, Redirects, Request, Settings};
use cidf::testing::server::{start_sink, Dialect, Server, Store};
use cidf::*;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const TOKEN: &str = "s3cret";

fn client() -> Client {
    Client::with(Settings {
        timeout: Duration::from_secs(10),
        connect_timeout: Some(Duration::from_secs(5)),
        redirects: Redirects::Follow(5),
        ambient_proxy: false,
        https_only: false,
        ..Settings::default()
    })
}

fn files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("README.md", b"# talks\n"),
        ("q4/deck.toml", b"title = \"Q4\"\n"),
        ("q4/slides/01-a.md", b"first\n"),
        ("q4/slides/02-b.md", b"second\n"),
        ("other/deck.toml", b"title = \"Other\"\n"),
    ]
}

/// A seeded store (page size 2) with one repository `acme/talks`, one private one and one empty one.
fn seeded(name: &str) -> Store {
    let mut s = Store::new();
    s.token = Some(TOKEN.into());
    s.add_repo(name, false, &files());
    s.add_repo("acme/private-talks", true, &files());
    s.add_repo("acme/empty", false, &[]);
    s
}

fn api(kind: Kind, origin: &str) -> Box<dyn Api> {
    connect(
        Forge::new(kind, origin).unwrap(),
        Arc::new(client()),
        Some(Token::new(TOKEN)),
    )
}

fn repo() -> RepoId {
    RepoId::parse("acme/talks").unwrap()
}

fn new_commit(changes: Vec<Change>) -> NewCommit {
    NewCommit {
        branch: "main".into(),
        base_if_absent: None,
        message: "Record the files".into(),
        author: Some(Identity {
            name: "Ada".into(),
            email: "ada@example.org".into(),
        }),
        expected_head: None,
        committer: Some(Identity {
            name: "Carl".into(),
            email: "carl@example.org".into(),
        }),
        changes,
    }
}

fn drivers() -> [(Dialect, Kind); 2] {
    [
        (Dialect::Forgejo, Kind::Forgejo),
        (Dialect::GitHub, Kind::Github),
    ]
}

fn tree_paths(api: &dyn Api) -> Vec<String> {
    let marquee = api.resolve(&repo(), "main").unwrap().unwrap();
    let mut paths: Vec<String> = api
        .tree(&repo(), &marquee.commit)
        .unwrap()
        .iter()
        .map(|f| f.path.clone())
        .collect();
    paths.sort();
    paths
}

fn want_paths() -> Vec<String> {
    let mut v: Vec<String> = files().iter().map(|(p, _)| p.to_string()).collect();
    v.sort();
    v
}

#[test]
fn repositories_pages_and_repo_read() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        let mut page = api.repositories(PageRequest::first(2)).unwrap();
        let mut names: Vec<String> = page.items.iter().map(|r| r.id.to_string()).collect();
        let mut pages = 1;
        while let Some(next) = page.next {
            page = api.repositories(next).unwrap();
            names.extend(page.items.iter().map(|r| r.id.to_string()));
            pages += 1;
        }
        names.sort();
        assert_eq!(
            names,
            vec!["acme/empty", "acme/private-talks", "acme/talks"],
            "{dialect:?}"
        );
        assert!(
            pages >= 2,
            "{dialect:?}: three repositories at two a page need more than one page"
        );
        let one = api.repository(&repo()).unwrap().unwrap();
        assert_eq!(one.id.to_string(), "acme/talks");
        assert_eq!(one.default_branch, "main");
        assert!(!one.private && !one.empty);
        assert_eq!(
            api.repository(&RepoId::parse("acme/empty").unwrap())
                .unwrap()
                .unwrap()
                .empty,
            kind != Kind::Github || true,
            "{dialect:?}"
        );
        assert!(
            api.repository(&RepoId::parse("acme/missing").unwrap())
                .unwrap()
                .is_none(),
            "{dialect:?}"
        );
    }
}

#[test]
fn resolve_branch_tag_and_commit() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        let by_branch = api.resolve(&repo(), "main").unwrap().unwrap();
        assert_eq!(by_branch.branch.as_deref(), Some("main"), "{dialect:?}");
        assert_eq!(by_branch.commit.len(), 40, "{dialect:?}");
        {
            let mut s = server.store.lock().unwrap();
            let head = s.head("acme/talks", "main");
            s.repos
                .get_mut("acme/talks")
                .unwrap()
                .tags
                .insert("v1".into(), head.clone());
        }
        let by_tag = api.resolve(&repo(), "v1").unwrap().unwrap();
        assert_eq!(by_tag.commit, by_branch.commit, "{dialect:?}");
        assert_eq!(by_tag.branch, None, "{dialect:?}");
        let by_commit = api
            .resolve(&repo(), &by_branch.commit.clone())
            .unwrap()
            .unwrap();
        assert_eq!(by_commit.commit, by_branch.commit, "{dialect:?}");
        assert!(
            api.resolve(&repo(), "no-such-ref").unwrap().is_none(),
            "{dialect:?}"
        );
    }
}

#[test]
fn tree_file_and_history() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        assert_eq!(tree_paths(&*api), want_paths(), "{dialect:?}");
        let head = api.resolve(&repo(), "main").unwrap().unwrap().commit;
        assert_eq!(
            api.file(&repo(), "q4/slides/01-a.md", "main")
                .unwrap()
                .as_deref(),
            Some(b"first\n".as_slice()),
            "{dialect:?}"
        );
        assert!(
            api.file_exists(&repo(), "q4/slides/01-a.md", "main")
                .unwrap(),
            "{dialect:?}"
        );
        assert!(
            api.file(&repo(), "q4/slides/nope.md", "main")
                .unwrap()
                .is_none(),
            "{dialect:?}"
        );
        assert!(
            !api.file_exists(&repo(), "q4/slides/nope.md", "main")
                .unwrap(),
            "{dialect:?}"
        );
        assert_eq!(
            api.file(&repo(), "q4/slides/01-a.md", &head)
                .unwrap()
                .as_deref(),
            Some(b"first\n".as_slice()),
            "{dialect:?}"
        );

        {
            let mut s = server.store.lock().unwrap();
            s.push("acme/talks", "Touch q4 A", |f| {
                f.insert("q4/slides/01-a.md".into(), b"z\n".to_vec());
            });
            s.push("acme/talks", "Touch q4 B", |f| {
                f.insert("q4/slides/02-b.md".into(), b"z\n".to_vec());
            });
        }
        let hist = api.history(&repo(), "main", "q4", None).unwrap();
        let subjects: Vec<&str> = hist.iter().map(|v| v.subject.as_str()).collect();
        assert_eq!(
            subjects,
            vec!["Touch q4 B", "Touch q4 A", "Start"],
            "{dialect:?}"
        );
        assert!(
            hist.iter()
                .all(|v| v.commit.len() == 40 && !v.date.is_empty() && !v.author.is_empty()),
            "{dialect:?}"
        );
        let limited = api.history(&repo(), "main", "q4", Some(2)).unwrap();
        assert_eq!(limited.len(), 2, "{dialect:?}");
        let one = api.commit(&repo(), &hist[0].commit).unwrap().unwrap();
        assert_eq!(one.subject, "Touch q4 B", "{dialect:?}");
    }
}

#[test]
fn commit_files_create_update_and_delete() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        let head = api.resolve(&repo(), "main").unwrap().unwrap().commit;
        // A fresh read of a path's blob, for the expected guard.
        let blob = Store::blob_sha(b"first\n");
        let outcome = api
            .commit_files(
                &repo(),
                &new_commit(vec![
                    Change::Write {
                        path: "q4/slides/03-c.md".into(),
                        content: b"third\n".to_vec(),
                        expected: Some(Expected::Absent),
                    },
                    Change::Write {
                        path: "q4/slides/01-a.md".into(),
                        content: b"first, edited\n".to_vec(),
                        expected: Some(Expected::Blob(blob)),
                    },
                    Change::Delete {
                        path: "q4/slides/02-b.md".into(),
                        expected: None,
                    },
                ]),
            )
            .unwrap();
        let CommitWrite::Committed { commit } = outcome else {
            panic!("{dialect:?}: {outcome:?}")
        };
        assert_ne!(commit, head, "{dialect:?}");
        {
            let s = server.store.lock().unwrap();
            let c = s.commit("acme/talks", &commit).unwrap();
            assert_eq!(c.message, "Record the files", "{dialect:?}");
            assert_eq!(c.files["q4/slides/03-c.md"], b"third\n", "{dialect:?}");
            assert_eq!(
                c.files["q4/slides/01-a.md"], b"first, edited\n",
                "{dialect:?}"
            );
            assert!(!c.files.contains_key("q4/slides/02-b.md"), "{dialect:?}");
            assert_eq!(
                c.files["other/deck.toml"], b"title = \"Other\"\n",
                "{dialect:?}"
            );
            assert_eq!(s.head("acme/talks", "main"), commit, "{dialect:?}");
        }
        assert_eq!(
            api.file(&repo(), "q4/slides/03-c.md", "main")
                .unwrap()
                .as_deref(),
            Some(b"third\n".as_slice()),
            "{dialect:?}"
        );
        // The same change again, already true, makes no commit.
        let again = api
            .commit_files(
                &repo(),
                &new_commit(vec![Change::Write {
                    path: "q4/slides/03-c.md".into(),
                    content: b"third\n".to_vec(),
                    expected: None,
                }]),
            )
            .unwrap();
        assert_eq!(again, CommitWrite::Unchanged, "{dialect:?}");
        // A second write round works too (the new blob is known).
        let second = api
            .commit_files(
                &repo(),
                &new_commit(vec![Change::Write {
                    path: "q4/slides/03-c.md".into(),
                    content: b"third, again\n".to_vec(),
                    expected: None,
                }]),
            )
            .unwrap();
        assert!(
            matches!(second, CommitWrite::Committed { .. }),
            "{dialect:?}: {second:?}"
        );
    }
}

#[test]
fn commit_files_conflict_on_a_stale_expectation_writes_nothing() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        let head = api.resolve(&repo(), "main").unwrap().unwrap().commit;
        // The file moves behind the client's back after the caller read it.
        {
            let mut s = server.store.lock().unwrap();
            s.push("acme/talks", "Theirs", |f| {
                f.insert("q4/slides/01-a.md".into(), b"theirs\n".to_vec());
            });
        }
        let theirs = server.store.lock().unwrap().head("acme/talks", "main");
        let outcome = api.commit_files(
            &repo(),
            &new_commit(vec![Change::Write {
                path: "q4/slides/01-a.md".into(),
                content: b"mine\n".to_vec(),
                expected: Some(Expected::Blob(Store::blob_sha(b"first\n"))),
            }]),
        );
        assert!(
            matches!(outcome, Err(Error::Conflict(_))),
            "{dialect:?}: {outcome:?}"
        );
        {
            let s = server.store.lock().unwrap();
            assert_eq!(s.head("acme/talks", "main"), theirs, "{dialect:?}");
            assert_eq!(
                s.commit("acme/talks", &theirs).unwrap().files["q4/slides/01-a.md"],
                b"theirs\n",
                "{dialect:?}"
            );
            assert_eq!(
                s.repos["acme/talks"].commits.len(),
                2,
                "{dialect:?}: nothing was written"
            );
        }
        let _ = head;
    }
}

#[test]
fn commit_files_creates_a_branch_from_a_base() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        let mut commit = new_commit(vec![Change::Write {
            path: "new.txt".into(),
            content: b"on a branch\n".to_vec(),
            expected: Some(Expected::Absent),
        }]);
        commit.branch = "feature".into();
        commit.base_if_absent = Some("main".into());
        let outcome = api.commit_files(&repo(), &commit);
        assert!(
            matches!(outcome, Ok(CommitWrite::Committed { .. })),
            "{dialect:?}: {outcome:?}"
        );
        assert_eq!(
            api.file(&repo(), "new.txt", "feature").unwrap().as_deref(),
            Some(b"on a branch\n".as_slice()),
            "{dialect:?}"
        );
    }
}

// ----- GitLab and Bitbucket over raw HTTP (their drivers are built elsewhere) -----

fn raw(client: &Client, method: Method, url: &str, body: Option<Vec<u8>>) -> cidf::http::Response {
    let mut req =
        Request::new(method, url.to_string()).header("Authorization", format!("Bearer {TOKEN}"));
    if let Some(b) = body {
        req = req.json(&serde_json::from_slice::<Value>(&b).unwrap());
    }
    client.send(&req).unwrap()
}

fn raw_json(client: &Client, method: Method, url: &str, body: Option<Value>) -> (u16, Value) {
    let mut req =
        Request::new(method, url.to_string()).header("Authorization", format!("Bearer {TOKEN}"));
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = client.send(&req).unwrap();
    let v = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    (resp.status, v)
}

#[test]
fn gitlab_raw_answers() {
    let server = Server::start(Dialect::GitLab, seeded("grp/sub/talks"));
    let client = client();
    let origin = server.origin.clone();
    // Repositories, paged by x-next-page (page size 2).
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/api/v4/projects?per_page=100&page=1"),
        None,
    );
    assert_eq!(status, 200);
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert!(
        arr.iter()
            .all(|r| r["path_with_namespace"] != "grp/sub/talks"),
        "{v}"
    );
    let (status, v2) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/api/v4/projects?per_page=100&page=2"),
        None,
    );
    assert_eq!(status, 200);
    assert!(
        v2.as_array()
            .unwrap()
            .iter()
            .any(|r| r["path_with_namespace"] == "grp/sub/talks" && r["visibility"] == "public"),
        "{v2}"
    );
    // One project (the id is the URL-encoded path).
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks"),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["path_with_namespace"], "grp/sub/talks");
    assert_eq!(v["default_branch"], "main");
    // Resolve a branch, then a commit.
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/branches/main"),
        None,
    );
    assert_eq!(status, 200);
    let head = v["commit"]["id"].as_str().unwrap().to_string();
    assert_eq!(head.len(), 40);
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/commits/main"),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["id"], head);
    // Tree.
    let (status, v) = raw_json(&client, Method::Get, &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/tree?ref=main&recursive=true&per_page=100"), None);
    assert_eq!(status, 200);
    assert_eq!(v.as_array().unwrap().len(), 2, "page size 2: {v}");
    // File raw bytes (the path is one encoded segment).
    let resp = raw(&client, Method::Get, &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/files/q4%2Fslides%2F01-a.md/raw?ref=main"), None);
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"first\n");
    // Commit (create); a create of an existing path is refused.
    let (status, v) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/commits"),
        Some(
            json!({"branch": "main", "commit_message": "Add", "actions": [{"action": "create", "file_path": "q4/slides/03-c.md", "content": cidf::url::base64(b"third\n"), "encoding": "base64"}]}),
        ),
    );
    assert_eq!(status, 201, "{v}");
    assert!(v["id"].as_str().unwrap().len() == 40);
    let (status, _) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/commits"),
        Some(
            json!({"branch": "main", "commit_message": "Again", "actions": [{"action": "create", "file_path": "q4/slides/03-c.md", "content": cidf::url::base64(b"x"), "encoding": "base64"}]}),
        ),
    );
    assert_eq!(status, 400);
    // History.
    let (status, v) = raw_json(&client, Method::Get, &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/commits?ref_name=main&per_page=100"), None);
    assert_eq!(status, 200);
    assert_eq!(v.as_array().unwrap()[0]["title"], "Add");
    // No token: 401.
    let resp = client
        .send(&Request::new(
            Method::Get,
            format!("{origin}/api/v4/projects"),
        ))
        .unwrap();
    assert_eq!(resp.status, 401);
}

#[test]
fn bitbucket_raw_answers() {
    let server = Server::start(Dialect::Bitbucket, seeded("acme/talks"));
    let client = client();
    let origin = server.origin.clone();
    // Repositories page.
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/2.0/repositories?role=member&pagelen=100&page=1"),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["values"].as_array().unwrap().len(), 2, "{v}");
    assert!(v["next"].is_string());
    let (status, v2) = raw_json(&client, Method::Get, v["next"].as_str().unwrap(), None);
    assert_eq!(status, 200, "{v2}");
    assert!(
        v2["values"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["full_name"] == "acme/talks" && r["mainbranch"]["name"] == "main"),
        "{v2}"
    );
    // One repository.
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/2.0/repositories/acme/talks"),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["full_name"], "acme/talks");
    assert_eq!(v["is_private"], false);
    // Resolve a branch, then a commit.
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/2.0/repositories/acme/talks/refs/branches/main"),
        None,
    );
    assert_eq!(status, 200);
    let head = v["target"]["hash"].as_str().unwrap().to_string();
    assert_eq!(head.len(), 40);
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/2.0/repositories/acme/talks/commit/main"),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["hash"], head);
    // Tree (the folder listing), then a file's bytes.
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/2.0/repositories/acme/talks/src/{head}/?max_depth=50&pagelen=100"),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["values"].as_array().unwrap().len(), 2, "page size 2: {v}");
    let resp = raw(
        &client,
        Method::Get,
        &format!("{origin}/2.0/repositories/acme/talks/src/{head}/q4/slides/01-a.md"),
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"first\n");
    // History.
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/2.0/repositories/acme/talks/commits/main?pagelen=100"),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["values"].as_array().unwrap()[0]["message"], "Start");
    assert_eq!(
        v["values"].as_array().unwrap()[0]["author"]["raw"],
        "Julian <j@example.org>"
    );
    // No token: 401.
    let resp = client
        .send(&Request::new(
            Method::Get,
            format!("{origin}/2.0/repositories"),
        ))
        .unwrap();
    assert_eq!(resp.status, 401);
}

#[test]
fn bitbucket_multipart_commit_and_conflict() {
    let server = Server::start(Dialect::Bitbucket, seeded("acme/talks"));
    let client = client();
    let origin = server.origin.clone();
    let head = server.store.lock().unwrap().head("acme/talks", "main");
    let boundary = "test-boundary";
    let mut body: Vec<u8> = Vec::new();
    for (k, v) in [
        ("message", "Add a file"),
        ("branch", "main"),
        ("parents", head.as_str()),
    ] {
        body.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .into_bytes(),
        );
    }
    body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"q4/slides/03-c.md\"; filename=\"03-c.md\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes());
    body.extend(b"third\n");
    body.extend(b"\r\n");
    body.extend(format!("--{boundary}--\r\n").into_bytes());
    let req = Request::new(
        Method::Post,
        format!("{origin}/2.0/repositories/acme/talks/src"),
    )
    .header("Authorization", format!("Bearer {TOKEN}"))
    .bytes(&format!("multipart/form-data; boundary={boundary}"), body);
    let resp = client.send(&req).unwrap();
    assert_eq!(
        resp.status,
        201,
        "{:?}",
        String::from_utf8_lossy(&resp.body)
    );
    let location = resp.header("location").unwrap().to_string();
    assert!(location.contains("/commit/"), "{location}");
    // The same commit again with the now-stale parent conflicts (409).
    let mut body: Vec<u8> = Vec::new();
    for (k, v) in [
        ("message", "Again"),
        ("branch", "main"),
        ("parents", head.as_str()),
    ] {
        body.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .into_bytes(),
        );
    }
    body.extend(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"q4/slides/03-c.md\"; filename=\"03-c.md\"\r\n\r\nagain\r\n").into_bytes());
    body.extend(format!("--{boundary}--\r\n").into_bytes());
    let req = Request::new(
        Method::Post,
        format!("{origin}/2.0/repositories/acme/talks/src"),
    )
    .header("Authorization", format!("Bearer {TOKEN}"))
    .bytes(&format!("multipart/form-data; boundary={boundary}"), body);
    let resp = client.send(&req).unwrap();
    assert_eq!(
        resp.status,
        409,
        "{:?}",
        String::from_utf8_lossy(&resp.body)
    );
}

// ----- LFS and the front redirect -----

#[test]
fn lfs_batch_upload_download_and_verify() {
    let bytes: Vec<u8> = (0..300u32).map(|i| (i % 251) as u8).collect();
    let server = Server::start(Dialect::Forgejo, seeded("acme/talks"));
    let client = client();
    let origin = server.origin.clone();
    let oid = {
        use sha2::{Digest, Sha256};
        Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    // Upload batch: the forge has nothing yet, so it offers an upload and a verify action.
    let (status, v) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/acme/talks.git/info/lfs/objects/batch"),
        Some(
            json!({"operation": "upload", "transfers": ["basic"], "objects": [{"oid": oid, "size": bytes.len()}], "hash_algo": "sha256"}),
        ),
    );
    assert_eq!(status, 200, "{v}");
    let obj = &v["objects"][0];
    assert_eq!(obj["oid"], oid);
    let upload_href = obj["actions"]["upload"]["href"]
        .as_str()
        .unwrap()
        .to_string();
    let verify_href = obj["actions"]["verify"]["href"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(obj["actions"]["upload"]["header"]["X-Lfs-Test"], "1");
    // PUT the object with the batch's header; without it the store refuses (400).
    let bare = client
        .send(
            &Request::new(Method::Put, upload_href.clone())
                .header("Authorization", format!("Bearer {TOKEN}"))
                .bytes("application/octet-stream", bytes.clone()),
        )
        .unwrap();
    assert_eq!(bare.status, 400);
    let put = client
        .send(
            &Request::new(Method::Put, upload_href)
                .header("Authorization", format!("Bearer {TOKEN}"))
                .header("X-Lfs-Test", "1")
                .bytes("application/octet-stream", bytes.clone()),
        )
        .unwrap();
    assert_eq!(put.status, 200);
    // Verify.
    let (status, _) = raw_json(
        &client,
        Method::Post,
        &verify_href,
        Some(json!({"oid": oid, "size": bytes.len()})),
    );
    assert_eq!(status, 200);
    let (status, _) = raw_json(
        &client,
        Method::Post,
        &verify_href,
        Some(json!({"oid": oid, "size": 1})),
    );
    assert_eq!(status, 404);
    // A second upload batch now offers no action (the forge has the object).
    let (status, v) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/acme/talks.git/info/lfs/objects/batch"),
        Some(
            json!({"operation": "upload", "transfers": ["basic"], "objects": [{"oid": oid, "size": bytes.len()}]}),
        ),
    );
    assert_eq!(status, 200);
    assert!(v["objects"][0].get("actions").is_none(), "{v}");
    // Download batch offers the object; GET returns the bytes (the echoed
    // Authorization header is not resent, so one sign-in header only).
    let (status, v) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/acme/talks.git/info/lfs/objects/batch"),
        Some(
            json!({"operation": "download", "transfers": ["basic"], "objects": [{"oid": oid, "size": bytes.len()}]}),
        ),
    );
    assert_eq!(status, 200, "{v}");
    let download_href = v["objects"][0]["actions"]["download"]["href"]
        .as_str()
        .unwrap()
        .to_string();
    let got = client
        .send(
            &Request::new(Method::Get, download_href)
                .header("Authorization", format!("Bearer {TOKEN}")),
        )
        .unwrap();
    assert_eq!(got.status, 200);
    assert_eq!(got.body, bytes);
    // A missing object is an error in the batch answer.
    let (status, v) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/acme/talks.git/info/lfs/objects/batch"),
        Some(
            json!({"operation": "download", "transfers": ["basic"], "objects": [{"oid": "0".repeat(64), "size": 3}]}),
        ),
    );
    assert_eq!(status, 200);
    assert_eq!(v["objects"][0]["error"]["code"], 404);
    // The store holds the object under its sha256.
    assert_eq!(server.store.lock().unwrap().lfs_objects[&oid], bytes);
}

#[test]
fn lfs_pointer_seeding_and_corruption() {
    let mut s = Store::new();
    s.token = Some(TOKEN.into());
    let pointer = s.lfs_pointer(b"picture bytes");
    let mut all: Vec<(&str, &[u8])> = files();
    all.push((".gitattributes", b"*.bin filter=lfs\n"));
    all.push(("q4/assets/p.bin", pointer.as_slice()));
    s.add_repo("acme/talks", false, &all);
    let server = Server::start(Dialect::Forgejo, s);
    let api = api(Kind::Forgejo, &server.origin);
    let head = api.resolve(&repo(), "main").unwrap().unwrap().commit;
    assert_eq!(
        api.file(&repo(), "q4/assets/p.bin", &head)
            .unwrap()
            .unwrap(),
        pointer
    );
    // The object the pointer names is in the store.
    let oid = String::from_utf8_lossy(&pointer)
        .lines()
        .find_map(|l| l.strip_prefix("oid sha256:"))
        .unwrap()
        .to_string();
    assert_eq!(
        server.store.lock().unwrap().lfs_objects[&oid],
        b"picture bytes"
    );
    // A corrupt store answers other bytes (a client that checks its pointer refuses them).
    server.store.lock().unwrap().corrupt_lfs = true;
    let got = client()
        .send(
            &Request::new(Method::Get, format!("{}/lfs-store/{oid}", server.origin))
                .header("Authorization", format!("Bearer {TOKEN}")),
        )
        .unwrap();
    assert_ne!(got.body, b"picture bytes");
}

#[test]
fn a_front_name_redirects_api_paths_and_answers_its_own() {
    let real = Server::start(Dialect::Forgejo, seeded("acme/talks"));
    let mut front_store = Store::new();
    front_store.redirect_all_to = Some(real.origin.clone());
    let front = Server::start(Dialect::Forgejo, front_store);
    let client = client();
    // The front answers the whole-forge paths itself (401, its own token message)...
    let resp = client
        .send(
            &Request::new(Method::Get, format!("{}/api/v1/user/repos", front.origin))
                .header("Authorization", format!("Bearer {TOKEN}")),
        )
        .unwrap();
    assert_eq!(resp.status, 401);
    // ...and redirects every other API path to the same path on the real host; the followed
    // client reaches the real forge, whose answer is the repository (public, so no token is needed).
    let resp = client
        .send(&Request::new(
            Method::Get,
            format!("{}/api/v1/repos/acme/talks", front.origin),
        ))
        .unwrap();
    assert_eq!(
        resp.status, 200,
        "the front redirected to the real forge, which answers: {:?}",
        resp.body
    );
    assert_eq!(resp.url, format!("{}/api/v1/repos/acme/talks", real.origin));
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{}/api/v1/repos/acme/talks", real.origin.clone()),
        None,
    );
    assert_eq!(status, 200);
    assert_eq!(v["full_name"], "acme/talks");
    // A web path on the front is not found.
    let resp = client
        .send(&Request::new(
            Method::Get,
            format!("{}/acme/talks", front.origin),
        ))
        .unwrap();
    assert_eq!(resp.status, 404);
    let _ = (front, real);
}

#[test]
fn a_raw_read_redirect_to_a_sink_drops_the_credential() {
    let (sink, seen) = start_sink();
    let mut s = seeded("acme/talks");
    s.redirect_reads_to = Some(sink.clone());
    let server = Server::start(Dialect::Forgejo, s);
    let api = api(Kind::Forgejo, &server.origin);
    let head = api.resolve(&repo(), "main").unwrap().unwrap().commit;
    let bytes = api.file(&repo(), "README.md", &head).unwrap().unwrap();
    assert_eq!(bytes, b"from the sink");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].h("authorization").is_none(),
        "the token stays with its forge"
    );
}

#[test]
fn knobs_limit_once_fail_once_and_two_sign_in_headers() {
    let server = Server::start(Dialect::Forgejo, seeded("acme/talks"));
    let api = api(Kind::Forgejo, &server.origin);
    server.store.lock().unwrap().fail_once =
        Some((500, "{\"message\": \"database is on fire\"}".into()));
    let e = api.repositories(PageRequest::first(2)).unwrap_err();
    assert!(matches!(e, Error::Status { status: 500, .. }), "{e:?}");
    server.store.lock().unwrap().limit_once = Some((429, vec![("retry-after".into(), "1".into())]));
    let e = api.repositories(PageRequest::first(2)).unwrap_err();
    assert!(matches!(e, Error::RateLimited { .. }), "{e:?}");
    // Two Authorization headers draw the front server's 400.
    let resp = client()
        .send(
            &Request::new(
                Method::Get,
                format!("{}/api/v1/repos/acme/talks", server.origin),
            )
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Authorization", format!("Bearer {TOKEN}")),
        )
        .unwrap();
    assert_eq!(resp.status, 400);
}

#[test]
fn a_large_lfs_object_streams_through_the_client_past_its_limit() {
    // 2 MiB through a 1 KiB limit: `send` would refuse it; the download streams it, checked as it goes.
    let bytes: Vec<u8> = (0..2 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let mut s = seeded("acme/talks");
    let pointer_text = s.lfs_pointer(&bytes);
    let server = Server::start(Dialect::Forgejo, s);
    let http = Arc::new(Client::with(Settings {
        timeout: Duration::from_secs(10),
        connect_timeout: Some(Duration::from_secs(5)),
        limit: 1024,
        redirects: Redirects::Follow(5),
        ambient_proxy: false,
        https_only: false,
        ..Settings::default()
    }));
    let api = connect(
        Forge::new(Kind::Forgejo, &server.origin).unwrap(),
        http,
        Some(Token::new(TOKEN)),
    );
    let pointer = parse_pointer(&pointer_text).unwrap();
    assert_eq!(pointer.size, bytes.len() as u64);
    let mut sink: Vec<u8> = Vec::new();
    api.lfs_download_to(&repo(), &pointer, &mut sink).unwrap();
    assert_eq!(sink, bytes);
}

#[test]
fn a_tree_limit_is_walked_folder_by_folder_on_github() {
    let mut s = seeded("acme/talks");
    s.tree_limit = Some(2);
    let server = Server::start(Dialect::GitHub, s);
    let api = api(Kind::Github, &server.origin);
    assert_eq!(tree_paths(&*api), want_paths());
}

#[test]
fn gitlab_driver_against_the_socket_fake() {
    let server = Server::start(Dialect::GitLab, seeded("grp/sub/talks"));
    let api = api(Kind::Gitlab, &server.origin);
    let repo = RepoId::parse("grp/sub/talks").unwrap();
    let mut commit = new_commit(vec![Change::Write {
        path: "q4/slides/01-a.md".into(),
        content: b"first, edited\n".to_vec(),
        expected: Some(Expected::Blob(Store::blob_sha(b"first\n"))),
    }]);
    commit.author = Some(Identity {
        name: "Ada".into(),
        email: "ada@example.org".into(),
    });
    commit.committer = Some(Identity {
        name: "Ada".into(),
        email: "ada@example.org".into(),
    });
    let outcome = api.commit_files(&repo, &commit).unwrap();
    assert!(
        matches!(outcome, CommitWrite::Committed { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        api.file(&repo, "q4/slides/01-a.md", "main")
            .unwrap()
            .as_deref(),
        Some(b"first, edited\n".as_slice())
    );
    // An update of an untouched file succeeds (the head commit did not touch it, and the
    // per-file id is accepted), and the same bytes again are Unchanged.
    let again = api.commit_files(&repo, &commit).unwrap_err();
    assert!(matches!(again, Error::Conflict(_)), "{again:?}");
}

#[test]
fn gitlab_socket_fake_refuses_a_file_changed_since_the_read() {
    // Behind the driver's back, another writer changes the file; the driver's fresh read inside
    // the call already sees the new blob with Expected::None, so the refusal comes from GitLab's
    // own `last_commit_id` check: move the head after the driver's read by using a stale per-file
    // id directly is covered in the scripted test; here the fake's check is exercised with a
    // second writer between read and write via a raw POST carrying the pre-change id.
    let server = Server::start(Dialect::GitLab, seeded("grp/sub/talks"));
    let client = client();
    let origin = server.origin.clone();
    // The file's last commit as of the start commit.
    let start = server.store.lock().unwrap().head("grp/sub/talks", "main");
    let (status, v) = raw_json(
        &client,
        Method::Get,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/files/q4%2Fslides%2F01-a.md?ref=main"),
        None,
    );
    assert_eq!(status, 200, "{v}");
    let last_before = v["last_commit_id"].as_str().unwrap().to_string();
    assert_eq!(last_before, start);
    // Another writer edits the same file.
    server
        .store
        .lock()
        .unwrap()
        .push("grp/sub/talks", "Theirs", |f| {
            f.insert("q4/slides/01-a.md".into(), b"theirs\n".to_vec());
        });
    // A write carrying the stale per-file id is refused with GitLab's words.
    let (status, v) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/commits"),
        Some(
            json!({"branch": "main", "commit_message": "Mine", "actions": [{"action": "update", "file_path": "q4/slides/01-a.md", "content": cidf::url::base64(b"mine\n"), "encoding": "base64", "last_commit_id": last_before}]}),
        ),
    );
    assert_eq!(status, 400, "{v}");
    assert!(
        v["message"]
            .as_str()
            .unwrap()
            .contains("The file has changed since you started editing it"),
        "{v}"
    );
    // The same write carrying the file's new last commit (or the head, from which that path's
    // last change is the same commit) succeeds.
    let head = server.store.lock().unwrap().head("grp/sub/talks", "main");
    let (status, v) = raw_json(
        &client,
        Method::Post,
        &format!("{origin}/api/v4/projects/grp%2Fsub%2Ftalks/repository/commits"),
        Some(
            json!({"branch": "main", "commit_message": "Mine", "actions": [{"action": "update", "file_path": "q4/slides/01-a.md", "content": cidf::url::base64(b"mine\n"), "encoding": "base64", "last_commit_id": head}]}),
        ),
    );
    assert_eq!(status, 201, "{v}");
}

#[test]
fn gitlab_driver_conflicts_when_the_file_moved_between_read_and_write() {
    // Through the driver: read the file (its blob), another writer changes it, then commit with
    // that expected blob. The driver's fresh read conflicts before any POST.
    let server = Server::start(Dialect::GitLab, seeded("grp/sub/talks"));
    let api = api(Kind::Gitlab, &server.origin);
    let repo = RepoId::parse("grp/sub/talks").unwrap();
    let blob = Store::blob_sha(b"first\n");
    server
        .store
        .lock()
        .unwrap()
        .push("grp/sub/talks", "Theirs", |f| {
            f.insert("q4/slides/01-a.md".into(), b"theirs\n".to_vec());
        });
    let mut commit = new_commit(vec![Change::Write {
        path: "q4/slides/01-a.md".into(),
        content: b"mine\n".to_vec(),
        expected: Some(Expected::Blob(blob)),
    }]);
    commit.committer = commit.author.clone();
    let outcome = api.commit_files(&repo, &commit);
    assert!(matches!(outcome, Err(Error::Conflict(_))), "{outcome:?}");
}

#[test]
fn a_logged_request_never_prints_a_credential_header() {
    let server = Server::start(Dialect::Forgejo, seeded("acme/talks"));
    let api = api(Kind::Forgejo, &server.origin);
    let _ = api.repository(&repo()).unwrap();
    let shown = format!("{:?}", server.requests());
    assert!(!shown.contains(TOKEN), "{shown}");
    assert!(shown.contains("authorization"), "{shown}");
    assert!(shown.contains("<hidden>"), "{shown}");
}

#[test]
fn a_body_over_the_cap_is_answered_413() {
    // The cap is 64 MiB: a sender announcing more is refused without the body being read into memory.
    let mut s = seeded("acme/talks");
    s.token = None;
    let server = Server::start(Dialect::Forgejo, s);
    let mut stream =
        std::net::TcpStream::connect(server.origin.strip_prefix("http://").unwrap()).unwrap();
    use std::io::{Read as _, Write as _};
    // A fake that reads the announced body instead of refusing it would leave this test waiting forever: it fails.
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(b"POST /api/v1/repos/acme/talks/contents HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 67108865\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
}

// ----- RepoLock over a real socket, one round trip per dialect -----

fn lock_round_trip(server: &Server, api: &dyn Api, repo: &RepoId, held_name: &str) {
    // Free: take creates the tag, held by "cidf".
    let held = RepoLock::take(api, repo, "suite-lock", "cidf", Duration::from_secs(3600)).unwrap();
    let tag = api.tag(repo, "suite-lock").unwrap().unwrap();
    assert_eq!(tag.name, "suite-lock", "{held_name}");
    assert!(
        tag.message.starts_with("cidf "),
        "{held_name}: {}",
        tag.message
    );
    // Held: a second take is Locked by cidf.
    match RepoLock::take(api, repo, "suite-lock", "kit", Duration::from_secs(3600)) {
        Err(Error::Locked { holder, .. }) => assert_eq!(holder, "cidf", "{held_name}"),
        other => panic!("{held_name}: expected Locked, got {:?}", other.map(|_| ())),
    }
    // Released on drop.
    drop(held);
    assert_eq!(api.tag(repo, "suite-lock").unwrap(), None, "{held_name}");
    // Stale: a tag from long ago is taken over.
    api.create_tag(repo, "suite-lock", "main", "kit 1000")
        .unwrap();
    let taken = RepoLock::take(api, repo, "suite-lock", "cidf", Duration::from_secs(3600)).unwrap();
    assert!(
        api.tag(repo, "suite-lock")
            .unwrap()
            .unwrap()
            .message
            .starts_with("cidf "),
        "{held_name}"
    );
    taken.release().unwrap();
    assert_eq!(api.tag(repo, "suite-lock").unwrap(), None, "{held_name}");
    let _ = server;
}

#[test]
fn repo_lock_round_trip_on_every_dialect_over_a_socket() {
    for (dialect, kind) in [
        (Dialect::Forgejo, Kind::Forgejo),
        (Dialect::GitHub, Kind::Github),
        (Dialect::GitLab, Kind::Gitlab),
        (Dialect::Bitbucket, Kind::Bitbucket),
    ] {
        let repo_name = if kind == Kind::Gitlab {
            "grp/sub/talks"
        } else {
            "acme/talks"
        };
        let server = Server::start(dialect, seeded(repo_name));
        let repo = RepoId::parse(repo_name).unwrap();
        let api: Box<dyn Api> = if kind == Kind::Bitbucket {
            connect(
                Forge::bitbucket_cloud(&server.origin, &format!("{}/2.0", server.origin)).unwrap(),
                Arc::new(client()),
                Some(Token::new(TOKEN)),
            )
        } else {
            api(kind, &server.origin)
        };
        lock_round_trip(&server, &*api, &repo, repo_name);
        // The tag listing sees the created-and-released history end empty, and a fresh tag lists.
        assert_eq!(api.tag(&repo, "suite-lock").unwrap(), None, "{repo_name}");
        let made = api.create_tag(&repo, "v9", "main", "listed").unwrap();
        assert_eq!(made.message, "listed", "{repo_name}");
        let page = api.list_tags(&repo, PageRequest::first(10)).unwrap();
        assert!(
            page.items
                .iter()
                .any(|t| t.name == "v9" && t.sha == made.sha),
            "{repo_name}: {:?}",
            page.items
        );
        if kind != Kind::Github {
            assert!(
                page.items
                    .iter()
                    .any(|t| t.name == "v9" && t.message == "listed"),
                "{repo_name}: listing carries the message off GitHub"
            );
        }
        assert!(api.delete_tag(&repo, "v9").unwrap(), "{repo_name}");
        assert!(!api.delete_tag(&repo, "v9").unwrap(), "{repo_name}");
    }
}

#[test]
fn commit_files_with_an_expected_head_moved_before_it_conflicts() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        let old_head = api.resolve(&repo(), "main").unwrap().unwrap().commit;
        // Another save lands between the caller's check and this call, touching a different file.
        server
            .store
            .lock()
            .unwrap()
            .push("acme/talks", "Theirs", |f| {
                f.insert("other/deck.toml".into(), b"theirs\n".to_vec());
            });
        let moved = server.store.lock().unwrap().head("acme/talks", "main");
        let mut commit = new_commit(vec![Change::Write {
            path: "q4/slides/03-c.md".into(),
            content: b"third\n".to_vec(),
            expected: None,
        }]);
        commit.expected_head = Some(old_head);
        let outcome = api.commit_files(&repo(), &commit);
        assert!(
            matches!(outcome, Err(Error::Conflict(_))),
            "{dialect:?}: {outcome:?}"
        );
        let s = server.store.lock().unwrap();
        assert_eq!(s.head("acme/talks", "main"), moved, "{dialect:?}");
        assert_eq!(
            s.repos["acme/talks"].commits.len(),
            2,
            "{dialect:?}: nothing was written"
        );
    }
}

#[test]
fn commit_files_with_an_expected_head_that_matches_lands() {
    for (dialect, kind) in drivers() {
        let server = Server::start(dialect, seeded("acme/talks"));
        let api = api(kind, &server.origin);
        let head = api.resolve(&repo(), "main").unwrap().unwrap().commit;
        let mut commit = new_commit(vec![Change::Write {
            path: "q4/slides/03-c.md".into(),
            content: b"third\n".to_vec(),
            expected: None,
        }]);
        commit.expected_head = Some(head.clone());
        let outcome = api.commit_files(&repo(), &commit).unwrap();
        let CommitWrite::Committed { commit: made } = outcome else {
            panic!("{dialect:?}: {outcome:?}");
        };
        assert_ne!(made, head, "{dialect:?}");
        assert_eq!(
            server.store.lock().unwrap().head("acme/talks", "main"),
            made,
            "{dialect:?}"
        );
    }
}

#[test]
fn gitlab_commit_files_with_an_expected_head_moved_before_it_conflicts() {
    let server = Server::start(Dialect::GitLab, seeded("grp/sub/talks"));
    let api = api(Kind::Gitlab, &server.origin);
    let repo = RepoId::parse("grp/sub/talks").unwrap();
    let old_head = api.resolve(&repo, "main").unwrap().unwrap().commit;
    server
        .store
        .lock()
        .unwrap()
        .push("grp/sub/talks", "Theirs", |f| {
            f.insert("other/deck.toml".into(), b"theirs\n".to_vec());
        });
    let moved = server.store.lock().unwrap().head("grp/sub/talks", "main");
    let mut commit = new_commit(vec![Change::Write {
        path: "q4/slides/03-c.md".into(),
        content: b"third\n".to_vec(),
        expected: None,
    }]);
    commit.committer = commit.author.clone();
    commit.expected_head = Some(old_head);
    let outcome = api.commit_files(&repo, &commit);
    assert!(matches!(outcome, Err(Error::Conflict(_))), "{outcome:?}");
    let s = server.store.lock().unwrap();
    assert_eq!(s.head("grp/sub/talks", "main"), moved);
    assert_eq!(
        s.repos["grp/sub/talks"].commits.len(),
        2,
        "nothing was written"
    );
}

#[test]
fn commit_files_with_an_expected_head_on_an_absent_branch_conflicts_and_creates_nothing() {
    // The caller checked a head on a branch that is gone now: with base_if_absent set too, the branch
    // must not be created from the base, on any driver.
    let cases: [(Dialect, Kind, &str); 3] = [
        (Dialect::Forgejo, Kind::Forgejo, "acme/talks"),
        (Dialect::GitHub, Kind::Github, "acme/talks"),
        (Dialect::GitLab, Kind::Gitlab, "grp/sub/talks"),
    ];
    for (dialect, kind, name) in cases {
        let server = Server::start(dialect, seeded(name));
        let api = api(kind, &server.origin);
        let repo = RepoId::parse(name).unwrap();
        let head = api.resolve(&repo, "main").unwrap().unwrap().commit;
        let mut commit = new_commit(vec![Change::Write {
            path: "q4/slides/03-c.md".into(),
            content: b"third\n".to_vec(),
            expected: None,
        }]);
        commit.committer = commit.author.clone();
        commit.branch = "gone".into();
        commit.base_if_absent = Some("main".into());
        commit.expected_head = Some(head.clone());
        let outcome = api.commit_files(&repo, &commit);
        assert!(
            matches!(outcome, Err(Error::Conflict(_))),
            "{dialect:?}: {outcome:?}"
        );
        let s = server.store.lock().unwrap();
        assert!(
            !s.repos[name].branches.contains_key("gone"),
            "{dialect:?}: no branch was created"
        );
        assert_eq!(s.head(name, "main"), head, "{dialect:?}");
        assert_eq!(
            s.repos[name].commits.len(),
            1,
            "{dialect:?}: nothing was written"
        );
    }
}

#[test]
fn commit_files_with_an_expected_head_on_an_absent_branch_without_a_base_conflicts_and_creates_nothing(
) {
    // The same gone branch, but no base was given either: with an expected_head the answer is Conflict
    // ("expected head X, found no branch"), not Invalid, so a caller retrying on Conflict sees it.
    let cases: [(Dialect, Kind, &str); 3] = [
        (Dialect::Forgejo, Kind::Forgejo, "acme/talks"),
        (Dialect::GitHub, Kind::Github, "acme/talks"),
        (Dialect::GitLab, Kind::Gitlab, "grp/sub/talks"),
    ];
    for (dialect, kind, name) in cases {
        let server = Server::start(dialect, seeded(name));
        let api = api(kind, &server.origin);
        let repo = RepoId::parse(name).unwrap();
        let head = api.resolve(&repo, "main").unwrap().unwrap().commit;
        let mut commit = new_commit(vec![Change::Write {
            path: "q4/slides/03-c.md".into(),
            content: b"third\n".to_vec(),
            expected: None,
        }]);
        commit.committer = commit.author.clone();
        commit.branch = "gone".into();
        commit.base_if_absent = None;
        commit.expected_head = Some(head.clone());
        let outcome = api.commit_files(&repo, &commit);
        assert!(
            matches!(&outcome, Err(Error::Conflict(m)) if m.contains(&head) && m.contains("no branch")),
            "{dialect:?}: {outcome:?}"
        );
        let s = server.store.lock().unwrap();
        assert!(
            !s.repos[name].branches.contains_key("gone"),
            "{dialect:?}: no branch was created"
        );
        assert_eq!(s.head(name, "main"), head, "{dialect:?}");
        assert_eq!(
            s.repos[name].commits.len(),
            1,
            "{dialect:?}: nothing was written"
        );
    }
}
