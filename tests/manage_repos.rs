//! The writes of repositories and organizations (`Edit`, `Editor`) against `FakeForgejo`: the requests they send, the
//! typed bodies (which have no visibility field but the creation's), and the errors.
use cidf::http::{Method, ReadOnly};
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::{json, Value};
use std::sync::Arc;

const VISIBILITY_KEYS: [&str; 4] = ["private", "visibility", "internal", "is_private"];

fn forge() -> Forge {
    Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap()
}

fn setup() -> (Arc<FakeForgejo>, Admin, Editor) {
    let fake = Arc::new(FakeForgejo::new());
    fake.org("team", 7, "public");
    fake.repo(
        json!({"private": true, "full_name": "team/tool", "description": "old", "has_wiki": true}),
    );
    let admin = administer(forge(), fake.clone(), Some(Token::new("t0k")));
    let editor = editor(forge(), fake.clone(), Some(Token::new("t0k")));
    (fake, admin, editor)
}

fn repo(full: &str) -> RepoId {
    RepoId::parse(full).unwrap()
}

fn has_visibility(body: &Value) -> bool {
    body.as_object()
        .is_some_and(|o| VISIBILITY_KEYS.iter().any(|k| o.contains_key(*k)))
}

#[test]
fn a_repository_is_created_with_the_visibility_it_is_given_and_nothing_else() {
    let (fake, admin, editor) = setup();
    editor
        .create_repository("team", &NewRepository::new("new", true, "a new one"))
        .unwrap();
    editor
        .create_repository("team", &NewRepository::new("open", false, ""))
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (
            writes[0].method,
            writes[0].path.as_str(),
            writes[0].body.clone()
        ),
        (
            Method::Post,
            "/orgs/team/repos",
            Some(
                json!({"name": "new", "private": true, "description": "a new one", "auto_init": false, "default_branch": "main"})
            )
        )
    );
    assert_eq!(writes[1].body.as_ref().unwrap()["private"], false);
    let made = admin.repository_view(&repo("team/new")).unwrap().unwrap();
    assert_eq!(
        (
            made.private,
            made.description.as_deref(),
            made.default_branch.as_str(),
            made.empty
        ),
        (true, Some("a new one"), "main", true)
    );
}

#[test]
fn settings_are_sent_as_the_ones_set_and_a_visibility_name_cannot_be_set() {
    let (fake, admin, editor) = setup();
    let mut edit = RepositoryEdit::default();
    assert!(edit.is_empty());
    edit.set("has_wiki", &json!(false)).unwrap();
    edit.set("description", &json!("new")).unwrap();
    assert!(!edit.is_empty());
    editor.edit_repository(&repo("team/tool"), &edit).unwrap();
    let writes = fake.writes();
    assert_eq!(
        (
            writes[0].method,
            writes[0].path.as_str(),
            writes[0].body.clone()
        ),
        (
            Method::Patch,
            "/repos/team/tool",
            Some(json!({"has_wiki": false, "description": "new"}))
        )
    );
    let now = admin.repository_view(&repo("team/tool")).unwrap().unwrap();
    assert_eq!(
        (now.has_wiki, now.description.as_deref()),
        (Some(false), Some("new"))
    );
    // every name the forge's edit takes but a setting is refused, and so is a value of the wrong type
    for name in VISIBILITY_KEYS
        .into_iter()
        .chain(["name", "owner", "has_wikis"])
    {
        let mut edit = RepositoryEdit::default();
        assert!(
            matches!(edit.set(name, &json!(true)), Err(Error::Invalid(_))),
            "{name}"
        );
        assert!(edit.is_empty());
    }
    let mut edit = RepositoryEdit::default();
    assert!(matches!(
        edit.set("has_wiki", &json!("yes")),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        edit.set("archived", &json!("yes")),
        Err(Error::Invalid(_))
    ));
    assert!(edit.is_empty());
    assert!(matches!(
        edit.set("description", &json!(true)),
        Err(Error::Invalid(_))
    ));
    assert_eq!(fake.writes().len(), 1, "a refused setting sends nothing");
}

#[test]
fn no_body_but_the_creation_has_a_visibility_field() {
    let mut all = RepositoryEdit::default();
    for (k, v) in [
        ("has_wiki", json!(true)),
        ("has_issues", json!(true)),
        ("has_pull_requests", json!(true)),
        ("has_projects", json!(true)),
        ("has_releases", json!(true)),
        ("has_packages", json!(true)),
        ("has_actions", json!(true)),
        ("archived", json!(true)),
        ("default_branch", json!("main")),
        ("description", json!("d")),
        ("website", json!("https://example.org/")),
    ] {
        all.set(k, &v).unwrap();
    }
    assert!(!has_visibility(&all.body()));
    assert_eq!(all.body().as_object().unwrap().len(), 11);
    let org = OrganizationEdit {
        full_name: "n".into(),
        website: "w".into(),
        location: "l".into(),
        description: "d".into(),
    };
    assert!(!has_visibility(&serde_json::to_value(&org).unwrap()));
    // the one that has it
    assert!(has_visibility(&NewRepository::new("a", true, "").body()));
}

#[test]
fn topics_replace_the_whole_set() {
    let (fake, admin, editor) = setup();
    editor
        .set_topics(&repo("team/tool"), &["alpha".to_owned(), "zeta".to_owned()])
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (
            writes[0].method,
            writes[0].path.as_str(),
            writes[0].body.clone()
        ),
        (
            Method::Put,
            "/repos/team/tool/topics",
            Some(json!({"topics": ["alpha", "zeta"]}))
        )
    );
    assert_eq!(admin.topics(&repo("team/tool")).unwrap(), ["alpha", "zeta"]);
    assert!(matches!(
        editor.set_topics(&repo("team/none"), &[]),
        Err(Error::Status { status: 404, .. })
    ));
}

#[test]
fn archived_is_set_and_read_back_and_an_archived_repository_refuses_other_writes() {
    let (fake, admin, editor) = setup();
    // archive it through the repository edit, and read it back
    let mut edit = RepositoryEdit::default();
    edit.set("archived", &json!(true)).unwrap();
    editor.edit_repository(&repo("team/tool"), &edit).unwrap();
    assert!(
        admin
            .repository_view(&repo("team/tool"))
            .unwrap()
            .unwrap()
            .archived
    );
    assert_eq!(fake.stored_repo("team/tool").unwrap()["archived"], true);
    // a topic write to an archived repository is answered 423, and the stored topics are unchanged
    let failed = editor.set_topics(&repo("team/tool"), &["alpha".to_owned()]);
    assert!(
        matches!(
            failed,
            Err(Error::Status {
                status: 423,
                ref body
            }) if body.contains("repository is archived")
        ),
        "{failed:?}"
    );
    let stored = fake.stored_repo("team/tool").unwrap();
    assert!(
        stored.get("topics").is_none(),
        "the refused write changed nothing: {stored}"
    );
    assert!(admin.topics(&repo("team/tool")).unwrap().is_empty());
    // unarchiving through the repository edit still works, and then the write goes through
    let mut edit = RepositoryEdit::default();
    edit.set("archived", &json!(false)).unwrap();
    editor.edit_repository(&repo("team/tool"), &edit).unwrap();
    assert!(
        !admin
            .repository_view(&repo("team/tool"))
            .unwrap()
            .unwrap()
            .archived
    );
    editor
        .set_topics(&repo("team/tool"), &["alpha".to_owned()])
        .unwrap();
    assert_eq!(admin.topics(&repo("team/tool")).unwrap(), ["alpha"]);
}

#[test]
fn an_organization_edit_carries_the_live_values_of_the_fields_it_would_clear() {
    let (fake, admin, editor) = setup();
    fake.org_json(
        json!({"id": 8, "name": "kept", "visibility": "public", "description": "",
        "full_name": "Kept Name", "website": "https://kept.example/", "location": "Here"}),
    );
    let live = admin.organization("kept").unwrap().unwrap();
    assert_eq!(
        (
            live.full_name.as_str(),
            live.website.as_str(),
            live.location.as_str()
        ),
        ("Kept Name", "https://kept.example/", "Here")
    );
    editor
        .edit_organization(
            "kept",
            &OrganizationEdit {
                full_name: live.full_name.clone(),
                website: live.website.clone(),
                location: live.location.clone(),
                description: "the new words".into(),
            },
        )
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (writes[0].method, writes[0].path.as_str()),
        (Method::Patch, "/orgs/kept")
    );
    assert_eq!(
        writes[0].body,
        Some(
            json!({"full_name": "Kept Name", "website": "https://kept.example/", "location": "Here", "description": "the new words"})
        )
    );
    let after = admin.organization("kept").unwrap().unwrap();
    assert_eq!(after.description, "the new words");
    assert_eq!(after.full_name, "Kept Name");
    assert_eq!(admin.organization("none").unwrap(), None);
}

#[test]
fn a_write_the_forge_refuses_is_a_typed_error() {
    let (fake, _, editor) = setup();
    fake.failing("/orgs/team/repos", 403)
        .failing("/repos/team/tool", 500);
    assert!(matches!(
        editor.create_repository("team", &NewRepository::new("x", true, "")),
        Err(Error::Forbidden(_))
    ));
    let mut edit = RepositoryEdit::default();
    edit.set("has_wiki", &json!(false)).unwrap();
    assert!(matches!(
        editor.edit_repository(&repo("team/tool"), &edit),
        Err(Error::Status { status: 500, .. })
    ));
}

#[test]
fn a_forge_that_does_not_apply_a_write_answers_done_and_the_read_back_shows_it() {
    let (fake, admin, editor) = setup();
    fake.ignoring("/repos/team/tool");
    let mut edit = RepositoryEdit::default();
    edit.set("has_wiki", &json!(false)).unwrap();
    editor.edit_repository(&repo("team/tool"), &edit).unwrap();
    editor
        .set_topics(&repo("team/tool"), &["x".to_owned()])
        .unwrap();
    let now = admin.repository_view(&repo("team/tool")).unwrap().unwrap();
    assert_eq!(now.has_wiki, Some(true));
    assert!(admin.topics(&repo("team/tool")).unwrap().is_empty());
    assert_eq!(fake.writes().len(), 2);
}

#[test]
fn an_editor_over_a_read_only_transport_sends_nothing() {
    let fake = Arc::new(FakeForgejo::new());
    let editor = editor(forge(), Arc::new(ReadOnly(fake.clone())), None);
    assert_eq!(
        editor.create_repository("team", &NewRepository::new("x", true, "")),
        Err(Error::ReadOnly { method: "POST" })
    );
    assert_eq!(
        editor.set_topics(&repo("team/x"), &[]),
        Err(Error::ReadOnly { method: "PUT" })
    );
    assert!(fake.requests().is_empty());
}

#[test]
fn the_other_kinds_of_forge_answer_not_supported_for_every_write() {
    for kind in [Kind::Github, Kind::Gitlab, Kind::Bitbucket] {
        let editor = editor(
            Forge::new(kind, "https://host.example").unwrap(),
            Arc::new(FakeForgejo::new()),
            None,
        );
        assert!(matches!(
            editor.create_repository("a", &NewRepository::new("b", true, "")),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            editor.edit_organization(
                "a",
                &OrganizationEdit {
                    full_name: String::new(),
                    website: String::new(),
                    location: String::new(),
                    description: String::new()
                }
            ),
            Err(Error::NotSupported { .. })
        ));
    }
}

#[test]
fn the_status_checks_of_an_existing_rule_are_corrected_and_nothing_else_is_written() {
    let (fake, admin, editor) = setup();
    fake.protection(
        "team/tool",
        json!({"rule_name": "main", "enable_push": false, "apply_to_admins": true, "enable_status_check": false}),
    );
    fake.protection(
        "team/tool",
        json!({"rule_name": "feature/x", "enable_push": true}),
    );
    editor
        .edit_status_checks(
            &repo("team/tool"),
            "feature/x",
            &StatusChecksEdit {
                enable_push: true,
                enable_status_check: true,
                status_check_contexts: vec!["ci / verify (pull_request)".into()],
            },
        )
        .unwrap();
    let writes = fake.writes();
    assert_eq!(writes.len(), 1);
    // the rule name is one path segment: its slash is encoded
    assert_eq!(
        (writes[0].method, writes[0].path.as_str()),
        (
            Method::Patch,
            "/repos/team/tool/branch_protections/feature%2Fx"
        )
    );
    assert_eq!(
        writes[0].body.clone().unwrap(),
        json!({"enable_push": true, "enable_status_check": true,
               "status_check_contexts": ["ci / verify (pull_request)"]})
    );
    assert!(!has_visibility(writes[0].body.as_ref().unwrap()));
    let rules = admin.branch_protections(&repo("team/tool")).unwrap();
    assert_eq!(
        rules[1].status_check_contexts,
        ["ci / verify (pull_request)"]
    );
    assert_eq!(rules[1].enable_status_check, Some(true));
    // the other rule is as it was
    assert_eq!(rules[0].enable_status_check, Some(false));
    assert!(!rules[0].enable_push);
    // a rule that is not there is an error and nothing is created
    let none = editor.edit_status_checks(
        &repo("team/tool"),
        "gone",
        &StatusChecksEdit {
            enable_push: true,
            enable_status_check: true,
            status_check_contexts: vec![],
        },
    );
    assert!(none.is_err());
    assert_eq!(fake.stored_protections("team/tool").len(), 2);
}
