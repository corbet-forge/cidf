//! The teams and organization Actions secrets (`Manage` reads, `Edit` writes) against `FakeForgejo`.
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::json;
use std::sync::Arc;

fn setup() -> (Arc<FakeForgejo>, Admin, Editor) {
    let fake = Arc::new(FakeForgejo::new());
    fake.org("team", 7, "public");
    let forge = || Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap();
    (
        fake.clone(),
        administer(forge(), fake.clone(), None),
        editor(forge(), fake.clone(), None),
    )
}

fn all_teams(admin: &Admin, org: &str) -> Vec<Team> {
    let mut teams = Vec::new();
    let mut page = Some(PageRequest::first(50));
    while let Some(p) = page {
        let got = admin.teams(org, p).unwrap();
        teams.extend(got.items);
        page = got.next;
    }
    teams
}

fn all_names(mut fetch: impl FnMut(PageRequest) -> cidf::Result<Page<String>>) -> Vec<String> {
    let mut names = Vec::new();
    let mut page = Some(PageRequest::first(50));
    while let Some(p) = page {
        let got = fetch(p).unwrap();
        names.extend(got.items);
        page = got.next;
    }
    names
}

#[test]
fn a_team_is_created_edited_and_read_back_with_its_repositories_and_members() {
    let (fake, admin, editor) = setup();
    let units: Vec<String> = ["repo.code", "repo.issues"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let made = editor
        .create_team(
            "team",
            &TeamEdit::new("yard", "the yard", "write", units.clone()),
        )
        .unwrap();
    assert_eq!(made.name, "yard");
    assert_eq!(made.permission, "write");
    assert!(!made.includes_all_repositories);
    assert_eq!(made.units_map["repo.code"], "write");
    let writes = fake.writes();
    assert_eq!(
        (writes[0].method, writes[0].path.as_str()),
        (cidf::http::Method::Post, "/orgs/team/teams")
    );
    assert_eq!(
        writes[0].body.clone().unwrap(),
        json!({"name": "yard", "description": "the yard", "permission": "write",
               "includes_all_repositories": false, "can_create_org_repo": false,
               "units": ["repo.code", "repo.issues"],
               "units_map": {"repo.code": "write", "repo.issues": "write"}})
    );
    let id = made.id;
    editor.add_team_repository(id, "team", "tool").unwrap();
    editor.add_team_member(id, "tester").unwrap();
    assert_eq!(
        all_names(|p| admin.team_repositories(id, p)),
        ["tool".to_owned()]
    );
    assert_eq!(
        all_names(|p| admin.team_members(id, p)),
        ["tester".to_owned()]
    );
    assert_eq!(admin.team(id).unwrap().unwrap().name, "yard");
    assert_eq!(all_teams(&admin, "team").len(), 1);
    editor
        .edit_team(id, &TeamEdit::new("yard", "new words", "read", units))
        .unwrap();
    let after = admin.team(id).unwrap().unwrap();
    assert_eq!(
        (after.description.as_str(), after.permission.as_str()),
        ("new words", "read")
    );
    editor.remove_team_repository(id, "team", "tool").unwrap();
    editor.remove_team_member(id, "tester").unwrap();
    assert!(all_names(|p| admin.team_repositories(id, p)).is_empty());
    assert!(all_names(|p| admin.team_members(id, p)).is_empty());
    assert_eq!(admin.team(9999).unwrap(), None);
}

#[test]
fn an_organization_secret_is_written_and_listed_by_name_only() {
    let (fake, admin, editor) = setup();
    editor
        .put_organization_secret("team", "MY_SECRET", "a-value-never-printed")
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        (writes[0].method, writes[0].path.as_str()),
        (
            cidf::http::Method::Put,
            "/orgs/team/actions/secrets/MY_SECRET"
        )
    );
    // the value is recorded (the tests need it) but never printed by the fake's Debug
    assert_eq!(
        writes[0].body.clone().unwrap()["data"],
        json!("a-value-never-printed")
    );
    assert!(!format!("{writes:?}").contains("a-value-never-printed"));
    assert_eq!(
        fake.stored_org_secret("team", "MY_SECRET").as_deref(),
        Some("a-value-never-printed")
    );
    assert_eq!(
        all_names(|p| admin.organization_secrets("team", p)),
        ["MY_SECRET".to_owned()]
    );
}

#[test]
fn an_organization_secret_is_created_with_201_and_updated_with_204() {
    let (fake, _admin, editor) = setup();
    // Both answers are a success, as the live forge gives them: the first write creates, the second updates.
    editor
        .put_organization_secret("team", "MY_SECRET", "one")
        .unwrap();
    editor
        .put_organization_secret("team", "MY_SECRET", "two")
        .unwrap();
    let writes = fake.writes();
    assert_eq!(writes.len(), 2);
    assert_eq!(
        fake.stored_org_secret("team", "MY_SECRET").as_deref(),
        Some("two")
    );
}

#[test]
fn the_other_kinds_answer_not_supported() {
    for kind in [Kind::Github, Kind::Gitlab, Kind::Bitbucket] {
        let forge = Forge::new(kind, "https://host.example").unwrap();
        let admin = administer(forge.clone(), Arc::new(FakeForgejo::new()), None);
        let editor = editor(forge, Arc::new(FakeForgejo::new()), None);
        assert!(matches!(
            admin.teams("team", PageRequest::first(50)),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            editor.create_team("team", &TeamEdit::new("yard", "", "read", vec![])),
            Err(Error::NotSupported { .. })
        ));
        assert!(matches!(
            editor.put_organization_secret("team", "X", "v"),
            Err(Error::NotSupported { .. })
        ));
    }
}
