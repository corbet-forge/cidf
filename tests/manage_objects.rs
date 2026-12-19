//! The repository objects of `Manage`/`Edit` (hooks, deploy keys, branch protections as raw objects and as typed
//! bodies) against `FakeForgejo`: the requests, what an edit keeps, the archived repository's 423, and the other
//! kinds' "not supported".
use cidf::http::Method;
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::json;
use std::sync::Arc;

fn forge() -> Forge {
    Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap()
}

fn setup() -> (Arc<FakeForgejo>, Admin, Editor) {
    let fake = Arc::new(FakeForgejo::new());
    fake.org("team", 7, "public");
    fake.repo(json!({"private": true, "full_name": "team/tool"}));
    let admin = administer(forge(), fake.clone(), Some(Token::new("t0k")));
    let editor = editor(forge(), fake.clone(), Some(Token::new("t0k")));
    (fake, admin, editor)
}

fn repo(full: &str) -> RepoId {
    RepoId::parse(full).unwrap()
}

fn hook(kind: &str, url: &str, secret: &str) -> NewHook {
    NewHook {
        kind: kind.into(),
        active: true,
        events: vec!["push".into()],
        branch_filter: "main".into(),
        config: HookConfig {
            url: url.into(),
            content_type: "json".into(),
            secret: secret.into(),
        },
    }
}

#[test]
fn hooks_are_created_edited_and_deleted_by_id_and_an_edit_keeps_the_type() {
    let (fake, admin, editor) = setup();
    editor
        .create_hook(
            &repo("team/tool"),
            &hook("forgejo", "https://relay.example/h", "s3cret"),
        )
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (writes[0].method, writes[0].path.as_str()),
        (Method::Post, "/repos/team/tool/hooks")
    );
    assert_eq!(
        writes[0].body,
        Some(
            json!({"type": "forgejo", "active": true, "events": ["push"], "branch_filter": "main",
                    "config": {"url": "https://relay.example/h", "content_type": "json", "secret": "s3cret"}})
        )
    );
    let held = admin.hooks(&repo("team/tool")).unwrap();
    assert_eq!(held.len(), 1);
    let made = &held[0];
    assert_eq!(made.events, vec!["push".to_owned()]);
    assert_eq!(
        (
            made.kind.as_str(),
            made.active,
            made.branch_filter.as_str(),
            made.url.as_str(),
            made.content_type.as_deref()
        ),
        (
            "forgejo",
            true,
            "main",
            "https://relay.example/h",
            Some("json")
        )
    );
    editor
        .edit_hook(
            &repo("team/tool"),
            made.id,
            &HookEdit {
                active: false,
                events: vec!["push".into(), "create".into()],
                branch_filter: String::new(),
                config: HookConfig {
                    url: "https://relay.example/h2".into(),
                    content_type: "form".into(),
                    secret: "rotated".into(),
                },
            },
        )
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (writes[1].method, writes[1].path.as_str()),
        (
            Method::Patch,
            format!("/repos/team/tool/hooks/{}", made.id).as_str()
        )
    );
    assert_eq!(
        writes[1].body.as_ref().unwrap().get("type"),
        None,
        "an edit sends no type: the forge cannot change it"
    );
    let after = admin.hooks(&repo("team/tool")).unwrap();
    assert_eq!(after[0].kind, "forgejo", "the type is kept");
    assert_eq!(
        (
            after[0].active,
            after[0].url.as_str(),
            after[0].content_type.as_deref()
        ),
        (false, "https://relay.example/h2", Some("form"))
    );
    assert_eq!(
        fake.stored_hooks("team/tool")[0]["secret"],
        json!("rotated")
    );
    editor.delete_hook(&repo("team/tool"), made.id).unwrap();
    assert!(admin.hooks(&repo("team/tool")).unwrap().is_empty());
    assert_eq!(fake.writes()[2].method, Method::Delete);
}

#[test]
fn hooks_made_by_hand_are_read_as_they_are() {
    let (fake, admin, _) = setup();
    fake.hook(
        "team/tool",
        json!({"id": 77, "type": "gitea", "active": true, "events": ["workflow_run_success"], "branch_filter": "*",
               "config": {"url": "https://gate.example/", "content_type": "json"}, "secret": "made-by-hand"}),
    );
    let held = admin.hooks(&repo("team/tool")).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(
        (
            held[0].id,
            held[0].kind.as_str(),
            held[0].branch_filter.as_str()
        ),
        (77, "gitea", "*")
    );
    assert!(admin.hooks(&repo("team/none")).is_err());
}

#[test]
fn deploy_keys_are_created_and_deleted_and_read_back() {
    let (fake, admin, editor) = setup();
    let key = "ssh-ed25519 AAAA render push";
    editor
        .create_deploy_key(
            &repo("team/tool"),
            &NewDeployKey {
                title: "ci".into(),
                key: key.into(),
                read_only: false,
            },
        )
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
            "/repos/team/tool/keys",
            Some(json!({"title": "ci", "key": key, "read_only": false}))
        )
    );
    let held = admin.deploy_keys(&repo("team/tool")).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(
        (
            held[0].title.as_str(),
            held[0].key.as_str(),
            held[0].read_only
        ),
        ("ci", key, false)
    );
    editor
        .delete_deploy_key(&repo("team/tool"), held[0].id)
        .unwrap();
    assert!(admin.deploy_keys(&repo("team/tool")).unwrap().is_empty());
    assert_eq!(fake.writes()[1].method, Method::Delete);
}

#[test]
fn a_branch_protection_is_created_with_exactly_the_given_fields_and_edited_by_its_encoded_name() {
    let (fake, admin, editor) = setup();
    let mut rule = NewBranchProtection {
        rule_name: "feature/x".into(),
        enable_push: true,
        apply_to_admins: true,
        ..NewBranchProtection::default()
    };
    rule.enable_push_whitelist = Some(true);
    rule.push_whitelist_usernames = Some(vec![]);
    editor
        .create_branch_protection(&repo("team/tool"), &rule)
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (writes[0].method, writes[0].path.as_str()),
        (Method::Post, "/repos/team/tool/branch_protections")
    );
    assert_eq!(
        writes[0].body,
        Some(
            json!({"rule_name": "feature/x", "enable_push": true, "apply_to_admins": true,
                    "enable_push_whitelist": true, "push_whitelist_usernames": []})
        )
    );
    // the raw objects carry every field the forge states, declared or not
    let objects = admin.branch_protection_objects(&repo("team/tool")).unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["branch_name"], json!("feature/x"));
    assert_eq!(objects[0]["enable_push_whitelist"], json!(true));
    // an edit sends exactly its fields, the name percent-encoded in the path
    let mut edit = BranchProtectionEdit::default();
    edit.set("apply_to_admins", &json!(false)).unwrap();
    editor
        .edit_branch_protection(&repo("team/tool"), "feature/x", &edit)
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (
            writes[1].method,
            writes[1].path.as_str(),
            writes[1].body.clone()
        ),
        (
            Method::Patch,
            "/repos/team/tool/branch_protections/feature%2Fx",
            Some(json!({"apply_to_admins": false}))
        )
    );
    assert_eq!(
        admin.branch_protection_objects(&repo("team/tool")).unwrap()[0]["apply_to_admins"],
        json!(false)
    );
    editor
        .delete_branch_protection(&repo("team/tool"), "feature/x")
        .unwrap();
    assert!(admin
        .branch_protection_objects(&repo("team/tool"))
        .unwrap()
        .is_empty());
    assert_eq!(fake.writes()[2].method, Method::Delete);
}

#[test]
fn an_edit_of_a_branch_protection_without_enable_push_does_not_apply_the_whitelist_fields() {
    let (fake, admin, editor) = setup();
    fake.protection(
        "team/tool",
        json!({"rule_name": "main", "enable_push": true, "enable_push_whitelist": false, "push_whitelist_usernames": []}),
    );
    let mut edit = BranchProtectionEdit::default();
    edit.set("enable_push_whitelist", &json!(true)).unwrap();
    edit.set("push_whitelist_usernames", &json!(["alice"]))
        .unwrap();
    editor
        .edit_branch_protection(&repo("team/tool"), "main", &edit)
        .unwrap();
    let held = admin.branch_protection_objects(&repo("team/tool")).unwrap();
    assert_eq!(
        held[0]["enable_push_whitelist"],
        json!(false),
        "ignored without enable_push, like the forge"
    );
    assert_eq!(held[0]["push_whitelist_usernames"], json!([]));
    // with enable_push the same fields apply
    edit.set("enable_push", &json!(true)).unwrap();
    editor
        .edit_branch_protection(&repo("team/tool"), "main", &edit)
        .unwrap();
    let held = admin.branch_protection_objects(&repo("team/tool")).unwrap();
    assert_eq!(held[0]["enable_push_whitelist"], json!(true));
    assert_eq!(held[0]["push_whitelist_usernames"], json!(["alice"]));
}

#[test]
fn the_edit_body_refuses_anything_but_the_declared_fields() {
    let mut edit = BranchProtectionEdit::default();
    assert!(edit.is_empty());
    for (key, value) in [
        ("rule_name", json!("main")),
        ("private", json!(true)),
        ("extra", json!(1)),
        ("enable_push", json!("yes")),
        ("status_check_contexts", json!([1])),
    ] {
        assert!(
            matches!(edit.set(key, &value), Err(Error::Invalid(_))),
            "{key} {value}"
        );
    }
    assert!(edit.is_empty());
    edit.set("protected_file_patterns", &json!("src/**"))
        .unwrap();
    assert_eq!(edit.body(), json!({"protected_file_patterns": "src/**"}));
}

#[test]
fn an_archived_repository_answers_423_to_object_writes_and_still_answers_reads() {
    let fake2 = Arc::new(FakeForgejo::new());
    fake2
        .org("team", 7, "public")
        .repo(json!({"private": true, "full_name": "team/tool", "archived": true}));
    let admin2 = administer(forge(), fake2.clone(), None);
    let editor2 = crate::editor(forge(), fake2.clone(), None);
    let writes: Vec<_> = vec![
        editor2.create_hook(
            &repo("team/tool"),
            &hook("forgejo", "https://h.example/", "s"),
        ),
        editor2.create_deploy_key(
            &repo("team/tool"),
            &NewDeployKey {
                title: "t".into(),
                key: "k".into(),
                read_only: true,
            },
        ),
        editor2.create_branch_protection(
            &repo("team/tool"),
            &NewBranchProtection {
                rule_name: "main".into(),
                enable_push: true,
                apply_to_admins: true,
                ..NewBranchProtection::default()
            },
        ),
        editor2.delete_hook(&repo("team/tool"), 1),
        editor2.delete_deploy_key(&repo("team/tool"), 1),
        editor2.delete_branch_protection(&repo("team/tool"), "main"),
    ];
    for failed in &writes {
        assert!(
            matches!(failed, Err(Error::Status { status: 423, .. })),
            "{failed:?}"
        );
    }
    assert!(admin2.hooks(&repo("team/tool")).unwrap().is_empty());
    assert!(admin2.deploy_keys(&repo("team/tool")).unwrap().is_empty());
    assert!(admin2
        .branch_protection_objects(&repo("team/tool"))
        .unwrap()
        .is_empty());
}

#[test]
fn the_other_kinds_of_forge_answer_not_supported_for_every_object_operation() {
    for kind in [Kind::Github, Kind::Gitlab, Kind::Bitbucket] {
        let forge = Forge::new(kind, "https://host.example").unwrap();
        let admin = administer(forge.clone(), Arc::new(FakeForgejo::new()), None);
        let editor = editor(forge, Arc::new(FakeForgejo::new()), None);
        assert!(matches!(
            admin.hooks(&repo("a/b")),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            admin.deploy_keys(&repo("a/b")),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            admin.branch_protection_objects(&repo("a/b")),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            editor.create_hook(&repo("a/b"), &hook("forgejo", "https://h/", "s")),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            editor.edit_branch_protection(&repo("a/b"), "main", &BranchProtectionEdit::default()),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            editor.delete_deploy_key(&repo("a/b"), 1),
            Err(Error::NotSupported { .. })
        ));
    }
}

#[test]
fn a_write_the_forge_refuses_and_a_write_it_ignores_are_typed() {
    let (fake, _admin, editor) = setup();
    fake.failing("/repos/team/tool/hooks", 403);
    assert!(matches!(
        editor.create_hook(&repo("team/tool"), &hook("forgejo", "https://h/", "s")),
        Err(Error::Forbidden(_))
    ));
    fake.failing("/repos/team/tool/keys", 500);
    assert!(matches!(
        editor.create_deploy_key(
            &repo("team/tool"),
            &NewDeployKey {
                title: "t".into(),
                key: "k".into(),
                read_only: true
            }
        ),
        Err(Error::Status { status: 500, .. })
    ));
    // a forge that answers done without applying: the read back shows nothing was made
    let (fake, admin, editor) = setup();
    fake.ignoring("/repos/team/tool/hooks");
    editor
        .create_hook(&repo("team/tool"), &hook("forgejo", "https://h/", "s"))
        .unwrap();
    assert!(admin.hooks(&repo("team/tool")).unwrap().is_empty());
}
