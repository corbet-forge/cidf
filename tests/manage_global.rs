//! The system hooks and OAuth2 applications (`Manage`, `Edit`) against `FakeForgejo`.
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::json;
use std::sync::Arc;

fn forge() -> Forge {
    Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap()
}

fn setup() -> (Arc<FakeForgejo>, Admin, Editor) {
    let fake = Arc::new(FakeForgejo::new());
    let admin = administer(forge(), fake.clone(), Some(Token::new("t0k")));
    let editor = editor(forge(), fake.clone(), Some(Token::new("t0k")));
    (fake, admin, editor)
}

fn hook() -> NewSystemHook {
    NewSystemHook {
        kind: "forgejo".into(),
        active: true,
        events: vec!["push".into()],
        branch_filter: "*".into(),
        url: "https://hook.example/".into(),
        content_type: "json".into(),
        secret: "s3cret".into(),
    }
}

#[test]
fn a_system_hook_is_created_as_a_system_webhook_listed_and_corrected_without_its_type() {
    let (fake, admin, editor) = setup();
    editor.create_system_hook(&hook()).unwrap();
    let writes = fake.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].path, "/admin/hooks");
    assert_eq!(
        writes[0].body.as_ref().unwrap()["config"]["is_system_webhook"],
        json!("true")
    );
    let page = admin.system_hooks(PageRequest::first(50)).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].kind, "forgejo");
    assert_eq!(page.items[0].config.url, "https://hook.example/");
    let id = page.items[0].id;
    let mut edit = hook().edit();
    edit.events = vec!["release".into()];
    editor.edit_system_hook(id, &edit).unwrap();
    let body = &fake.writes()[1].body.clone().unwrap();
    assert!(
        body.get("type").is_none(),
        "an edit carries no type: {body}"
    );
    let stored = &fake.stored_system_hooks()[0];
    assert_eq!(stored["events"], json!(["release"]));
    assert_eq!(stored["_system"], json!(true));
}

#[test]
fn a_hook_without_the_system_config_is_a_default_webhook_the_listing_never_shows() {
    let (fake, admin, _) = setup();
    fake.system_hook(
        json!({"id": 3, "type": "forgejo", "active": true, "events": ["push"],
        "branch_filter": "", "_system": false,
        "config": {"url": "https://default.example/", "content_type": "json"}}),
    );
    assert!(admin
        .system_hooks(PageRequest::first(50))
        .unwrap()
        .items
        .is_empty());
}

#[test]
fn system_hooks_and_applications_page() {
    let (fake, admin, _) = setup();
    for n in 0..3 {
        fake.system_hook(
            json!({"id": n + 1, "type": "forgejo", "active": true, "events": ["push"],
            "branch_filter": "", "_system": true,
            "config": {"url": format!("https://h{n}.example/"), "content_type": "json"}}),
        );
        fake.oauth2_application(
            json!({"id": n + 1, "name": format!("app{n}"), "client_id": format!("c{n}"),
            "redirect_uris": ["http://127.0.0.1/"], "confidential_client": false}),
        );
    }
    let first = admin.system_hooks(PageRequest::first(2)).unwrap();
    assert_eq!(first.items.len(), 2);
    let second = admin.system_hooks(first.next.unwrap()).unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(
        admin
            .oauth2_applications(PageRequest::first(50))
            .unwrap()
            .items
            .len(),
        3
    );
}

#[test]
fn an_oauth2_application_is_created_with_its_client_id_and_the_secret_is_never_kept() {
    let (fake, admin, editor) = setup();
    let new = NewOAuth2Application {
        name: "reader".into(),
        redirect_uris: vec!["http://127.0.0.1/".into()],
        confidential_client: false,
    };
    let client_id = editor.create_oauth2_application(&new).unwrap();
    assert_eq!(client_id.as_deref(), Some("client-101"));
    assert_eq!(fake.writes()[0].path, "/user/applications/oauth2");
    let stored = &fake.stored_oauth2_applications()[0];
    assert!(
        stored.get("client_secret").is_none(),
        "the secret is never stored: {stored}"
    );
    let apps = admin.oauth2_applications(PageRequest::first(50)).unwrap();
    assert_eq!(apps.items[0].client_id, "client-101");
    let edit = new.edit();
    editor
        .edit_oauth2_application(apps.items[0].id, &edit)
        .unwrap();
    assert_eq!(
        fake.writes()[1].path,
        format!("/user/applications/oauth2/{}", apps.items[0].id)
    );
}

#[test]
fn the_other_kinds_answer_not_supported() {
    for kind in [Kind::Github, Kind::Gitlab, Kind::Bitbucket] {
        let admin = administer(
            Forge::new(kind, "https://host.example").unwrap(),
            Arc::new(FakeForgejo::new()),
            None,
        );
        assert!(matches!(
            admin.system_hooks(PageRequest::first(50)),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            admin.oauth2_applications(PageRequest::first(50)),
            Err(Error::NotSupported { .. })
        ));
        let editor = editor(
            Forge::new(kind, "https://host.example").unwrap(),
            Arc::new(FakeForgejo::new()),
            None,
        );
        assert!(matches!(
            editor.create_system_hook(&hook()),
            Err(Error::NotSupported { .. })
        ));
    }
}

#[test]
fn a_hook_secret_never_reaches_a_debug_print() {
    let hook = cidf::NewSystemHook {
        kind: "forgejo".to_owned(),
        active: true,
        events: vec!["push".to_owned()],
        branch_filter: "*".to_owned(),
        url: "https://hooks.example/x".to_owned(),
        content_type: "json".to_owned(),
        secret: "s3cret-value".to_owned(),
    };
    let edit = cidf::SystemHookEdit {
        active: true,
        events: vec![],
        branch_filter: String::new(),
        url: "https://hooks.example/x".to_owned(),
        content_type: "json".to_owned(),
        secret: "s3cret-value".to_owned(),
    };
    let config = cidf::HookConfig {
        url: "https://hooks.example/x".to_owned(),
        content_type: "json".to_owned(),
        secret: "s3cret-value".to_owned(),
    };
    for shown in [
        format!("{hook:?}"),
        format!("{edit:?}"),
        format!("{config:?}"),
    ] {
        assert!(!shown.contains("s3cret-value"), "{shown}");
        assert!(shown.contains("<hidden>"), "{shown}");
    }
}
