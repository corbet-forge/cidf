//! GitLab destination lifecycle and exclusive mirror-principal protection.
use cfrgf::native::{plan_move, Destination, Move, Naming, Repository};
use cfrgf::{
    endpoint::{encode, Endpoint, Provider},
    http::{expect, Auth, Request, Response, Transport},
};
use cfrgl::Result;
use serde_json::{json, Value};

pub(crate) fn call(
    io: &mut dyn Transport,
    dest: &Destination,
    method: &'static str,
    path: String,
    body: Option<Value>,
    creation: bool,
) -> Result<Response> {
    if dest.provider != Provider::Gitlab {
        return Err("GitLab adapter requires a GitLab destination".into());
    }
    io.send(Request {
        endpoint: dest.endpoint.clone(),
        auth: Auth::PrivateToken,
        method,
        path: format!("/api/v4{path}"),
        body,
        scope: format!(
            "{}/{}",
            dest.endpoint.origin,
            if creation { "create-project" } else { "api" }
        ),
        creation,
    })
}
pub fn clone_url(dest: &Destination) -> String {
    if dest.use_ssh {
        format!(
            "ssh://git@{}/{}.git",
            dest.endpoint.origin.trim_start_matches("https://"),
            dest.path
        )
    } else {
        format!("{}/{}.git", dest.endpoint.origin, dest.path)
    }
}

/// A private copy of a public primary passes: publishing it needs an approval the settings pass holds for
/// (`publishing-needs-approval`), and mirroring into a private copy shows nobody anything. A public copy of a private
/// primary, and any other visibility, is refused.
fn visibility_fits(private: bool, copy: &Value) -> bool {
    (copy == "private" || copy == "public")
        && cfrgf::visibility::refusal(Some(private), Some(copy == "private")).is_none()
}

fn verify(value: Value, repo: &Repository, dest: &Destination) -> Result<Value> {
    if repo.private && cfrgf::visibility::private_in(&value) == Some(false) {
        return Err(cfrgf::visibility::PRIVATE_TO_PUBLIC.into());
    }
    if value["path_with_namespace"] != dest.path
        || !visibility_fits(repo.private, &value["visibility"])
        || value["id"].as_u64().is_none()
        || dest
            .repository_id
            .as_ref()
            .is_some_and(|id| value["id"].as_u64().map(|n| n.to_string()).as_ref() != Some(id))
    {
        return Err("GitLab destination identity or visibility mismatch".into());
    }
    Ok(value)
}

/// GET first: an existing project never touches the creation-rate scope.
pub fn ensure_destination_repo(
    io: &mut dyn Transport,
    repo: &Repository,
    dest: &Destination,
    apply: bool,
    allow_create: bool,
) -> Result<Option<Value>> {
    if dest
        .path
        .rsplit('/')
        .next()
        .is_none_or(|p| p.starts_with('.'))
    {
        return Err("GitLab leading-dot profile requires projection".into());
    }
    let response = call(
        io,
        dest,
        "GET",
        format!("/projects/{}", encode(&dest.path)),
        None,
        false,
    )?;
    if response.status == 200 {
        let mut value = verify(response.body, repo, dest)?;
        if value["builds_access_level"] != "disabled" && apply {
            value = verify(
                expect(
                    call(
                        io,
                        dest,
                        "PUT",
                        format!("/projects/{}", encode(&dest.path)),
                        Some(json!({"builds_access_level":"disabled"})),
                        false,
                    )?,
                    &[200],
                )?,
                repo,
                dest,
            )?;
            if value["builds_access_level"] != "disabled" {
                return Err("GitLab pipelines remain enabled".into());
            }
        }
        return Ok(Some(value));
    }
    // A redirect to a project that waits to be deleted is no copy: the path is free for a new one.
    let was_deleted =
        response.status == 301 && redirects_to_deleted(io, &dest.endpoint, &response.body)?;
    if response.status != 404 && !was_deleted {
        expect(response, &[200])?;
    }
    if dest.repository_id.is_some() {
        return Err("Declared GitLab project disappeared; refusing replacement".into());
    }
    if !apply || !allow_create {
        return Ok(None);
    }
    let namespace_id: u64 = dest
        .namespace
        .parse()
        .map_err(|_| "GitLab namespace ID required")?;
    let name = dest.path.rsplit('/').next().ok_or("Missing GitLab name")?;
    let mut body = json!({
        "namespace_id":namespace_id, "name":name, "path":name,
        "visibility":if repo.private {"private"} else {"public"},
        "initialize_with_readme":false
    });
    body["builds_access_level"] = json!("disabled");
    let response = call(io, dest, "POST", "/projects".into(), Some(body), true)?;
    if was_deleted && response.status == 400 && response.body["kind"] == "duplicate-value" {
        return Err(PATH_HELD.into());
    }
    let value = expect(response, &[201])?;
    Ok(Some(verify(value, repo, dest)?))
}

/// GitLab refused to create a project at a path that a project waiting to be deleted still holds. It passes with the deletion.
pub const PATH_HELD: &str = "path held by a deletion";

/// Whether the redirect in the answer to a lookup by path (`body` as the transport tells it) leads to a project that GitLab
/// holds for deletion: it renames such a project to `<path>-deletion_scheduled-<its id>` and redirects the old path to it.
/// The one request is a read on the same origin's API; a redirect to anything else is `false`, and nothing ever writes to
/// where a redirect points.
pub(crate) fn redirects_to_deleted(
    io: &mut dyn Transport,
    endpoint: &Endpoint,
    body: &Value,
) -> Result<bool> {
    let Some(to) = body["location"].as_str() else {
        return Ok(false);
    };
    let to = to.strip_prefix(endpoint.origin.as_str()).unwrap_or(to);
    let Some(project) = to
        .strip_prefix("/api/v4/projects/")
        .and_then(|rest| rest.split(['?', '/']).next())
        .filter(|project| !project.is_empty())
    else {
        return Ok(false);
    };
    let response = io.send(Request {
        endpoint: endpoint.clone(),
        auth: Auth::PrivateToken,
        method: "GET",
        path: format!("/api/v4/projects/{project}"),
        body: None,
        scope: format!("{}/api", endpoint.origin),
        creation: false,
    })?;
    if response.status != 200 {
        return Ok(false);
    }
    let held = response.body["id"].as_u64().is_some_and(|id| {
        response.body["path_with_namespace"]
            .as_str()
            .is_some_and(|path| path.ends_with(&format!("-deletion_scheduled-{id}")))
    });
    Ok(held)
}

/// Compare the project's actual name, found by its immutable ID, with the wanted
/// one (`dest.path`) and rename it when only the last component differs. GitLab
/// keeps redirecting the old path, so existing remotes keep working. The path
/// moves, and so does the display name when it carried the same text. A taken
/// name or a different namespace is reported and never forced. Without a
/// recorded ID there is nothing to look up and the caller's by-path flow runs.
pub fn naming(io: &mut dyn Transport, dest: &Destination, apply: bool) -> Result<Naming> {
    let Some(id) = dest.repository_id.as_deref() else {
        return Ok(Naming::Current);
    };
    let id: u64 = id
        .parse()
        .map_err(|_| "GitLab repository_id must be a numeric project ID")?;
    let response = call(io, dest, "GET", format!("/projects/{id}"), None, false)?;
    if response.status == 404 {
        return Err("Declared GitLab project disappeared; refusing replacement".into());
    }
    let project = expect(response, &[200])?;
    if project["id"].as_u64() != Some(id) {
        return Err("GitLab destination identity mismatch".into());
    }
    let live = project["path_with_namespace"]
        .as_str()
        .ok_or("Missing GitLab project path")?
        .to_string();
    let leaf = match plan_move(&live, &dest.path) {
        Move::Same => return Ok(Naming::Current),
        Move::Transfer => {
            return Ok(Naming::Blocked {
                from: live,
                reason: "the namespace differs; transfers are not supported",
            })
        }
        Move::Rename { leaf } => leaf,
    };
    let wanted = call(
        io,
        dest,
        "GET",
        format!("/projects/{}", encode(&dest.path)),
        None,
        false,
    )?;
    match wanted.status {
        // 301: only a redirect that an earlier project of that name left behind.
        404 | 301 => {}
        200 if wanted.body["id"].as_u64() == Some(id) => return Ok(Naming::Current),
        200 => {
            return Ok(Naming::Blocked {
                from: live,
                reason: "the wanted name is already taken",
            })
        }
        other => return Err(format!("GitLab name lookup failed with HTTP {other}").into()),
    }
    if !apply {
        return Ok(Naming::Planned { from: live });
    }
    let mut body = json!({"path":leaf});
    if project["name"] == project["path"] {
        body["name"] = json!(leaf);
    }
    let response = call(
        io,
        dest,
        "PUT",
        format!("/projects/{id}"),
        Some(body),
        false,
    )?;
    match response.status {
        200 if response.body["path_with_namespace"] == dest.path => {
            Ok(Naming::Renamed { from: live })
        }
        200 => Err("GitLab rename not confirmed; inspect the project before retrying".into()),
        400 | 404 | 409 | 422 => Ok(Naming::Blocked {
            from: live,
            reason: "GitLab refused the new name",
        }),
        other => Err(format!("GitLab rename failed with HTTP {other}").into()),
    }
}

/// Remove the deploy key cfrg enrolled for a mirror that no longer exists (its
/// private half died with the mirror), so a replaced mirror leaves no orphan.
pub fn forget_key(io: &mut dyn Transport, dest: &Destination, remote_name: &str) -> Result<()> {
    let title = format!("cfrg:{remote_name}");
    for page in 1..=20 {
        let value = expect(
            call(
                io,
                dest,
                "GET",
                format!(
                    "/projects/{}/deploy_keys?per_page=100&page={page}",
                    encode(&dest.path)
                ),
                None,
                false,
            )?,
            &[200],
        )?;
        let keys = value.as_array().ok_or("Malformed deploy key list")?;
        if let Some(key) = keys.iter().find(|key| key["title"] == title.as_str()) {
            let id = key["id"].as_u64().ok_or("Missing deploy key ID")?;
            expect(
                call(
                    io,
                    dest,
                    "DELETE",
                    format!("/projects/{}/deploy_keys/{id}", encode(&dest.path)),
                    None,
                    false,
                )?,
                &[204],
            )?;
            return Ok(());
        }
        if keys.len() < 100 {
            return Ok(());
        }
    }
    Err("Deploy key pagination bound exceeded".into())
}

/// Which branches a lock covers.
#[derive(Clone, Copy)]
enum Scope<'a> {
    /// Every branch (`*`): the freeze that denies all writers, used while a key
    /// is being enrolled and when a receiver is frozen for a switch.
    All,
    /// The default branch only: the receiver lock. GitLab refuses to delete a
    /// protected branch by push, whatever the pusher may do, so a protected
    /// non-default branch that the primary deletes would freeze the mirror
    /// (the push is refused and the stale branch never leaves). Other branches
    /// stay unprotected: deletions and prunes mirror through.
    Default(&'a str),
}

/// Strict verification includes every overlapping rule: GitLab uses the most
/// permissive matching rule. The receiver lock is exactly one rule, the one of
/// the default branch.
pub fn exclusive_rules(values: &[Value], user: u64, default_branch: &str) -> bool {
    exclusive_principal(values, "user_id", user, Scope::Default(default_branch))
}

fn exclusive_principal(values: &[Value], field: &str, id: u64, scope: Scope) -> bool {
    let only = |levels: &Value, push: bool| {
        levels.as_array().is_some_and(|rows| {
            !rows.is_empty()
                && rows.iter().all(|r| {
                    let no_group = r["group_id"].is_null()
                        && r["member_role_id"].is_null()
                        && (field == "deploy_key_id" || r["deploy_key_id"].is_null())
                        && (field == "user_id" || r["user_id"].is_null());
                    no_group
                        && ((r[field].as_u64() == Some(id) && push)
                            || (r["user_id"].is_null()
                                && r["deploy_key_id"].is_null()
                                && r["access_level"] == 0))
                })
        })
    };
    let covers = |name: &Value| match scope {
        Scope::All => name == "*",
        Scope::Default(branch) => name == branch,
    };
    values.iter().any(|v| {
        covers(&v["name"])
            && v["push_access_levels"]
                .as_array()
                .is_some_and(|a| a.iter().any(|r| r[field] == id))
    }) && values.iter().all(|v| {
        // A rule of another name is never part of the lock. For the default
        // branch it is a foreign protection that would block pruning.
        (matches!(scope, Scope::All) || covers(&v["name"]))
            && v["allow_force_push"] == true
            && only(&v["push_access_levels"], true)
            && only(&v["merge_access_levels"], false)
    })
}

pub(crate) fn rules(io: &mut dyn Transport, dest: &Destination) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    for page in 1..=20 {
        let value = expect(
            call(
                io,
                dest,
                "GET",
                format!(
                    "/projects/{}/protected_branches?per_page=100&page={page}",
                    encode(&dest.path)
                ),
                None,
                false,
            )?,
            &[200],
        )?;
        let values = value
            .as_array()
            .ok_or("Malformed GitLab branch protections")?;
        for value in values {
            if result
                .iter()
                .any(|old: &Value| old["name"] == value["name"])
            {
                return Err("Repeated GitLab protection page".into());
            }
            result.push(value.clone());
        }
        // A page that is not full is the last one.
        if values.len() < 100 {
            return Ok(result);
        }
    }
    Err("GitLab protection pagination exceeded".into())
}

pub fn protect(
    io: &mut dyn Transport,
    dest: &Destination,
    default_branch: &str,
    apply: bool,
) -> Result<bool> {
    let user: u64 = dest
        .mirror_user
        .parse()
        .map_err(|_| "GitLab mirror_user must be numeric user ID")?;
    protect_principal(
        io,
        dest,
        apply,
        "user_id",
        user,
        Scope::Default(default_branch),
    )
}

pub fn finalize_default_branch(
    io: &mut dyn Transport,
    repo: &Repository,
    dest: &Destination,
    target: &Value,
    apply: bool,
) -> Result<bool> {
    if target["default_branch"] == repo.default_branch {
        return Ok(true);
    }
    if !apply {
        return Ok(false);
    }
    let branch = call(
        io,
        dest,
        "GET",
        format!(
            "/projects/{}/repository/branches/{}",
            encode(&dest.path),
            encode(&repo.default_branch)
        ),
        None,
        false,
    )?;
    if branch.status == 404 {
        return Ok(false);
    }
    if expect(branch, &[200])?["name"] != repo.default_branch {
        return Err("GitLab branch identity mismatch".into());
    }
    let value = expect(
        call(
            io,
            dest,
            "PUT",
            format!("/projects/{}", encode(&dest.path)),
            Some(json!({"default_branch":repo.default_branch})),
            false,
        )?,
        &[200],
    )?;
    if value["default_branch"] != repo.default_branch {
        return Err("GitLab default branch update not confirmed".into());
    }
    Ok(true)
}

fn protect_principal(
    io: &mut dyn Transport,
    dest: &Destination,
    apply: bool,
    field: &str,
    id: u64,
    scope: Scope,
) -> Result<bool> {
    let current = rules(io, dest)?;
    if exclusive_principal(&current, field, id, scope) {
        return Ok(true);
    }
    if !apply {
        return Ok(false);
    }
    match scope {
        Scope::All => {
            // Updating existing protection is possible without an unprotected interval.
            // Never delete protection to make a write succeed, and never widen to a role.
            narrow_rules(io, dest, field, id, current.iter())?;
            if !current.iter().any(|r| r["name"] == "*") {
                create_rule(io, dest, field, id, "*")?;
            }
        }
        Scope::Default(branch) => {
            narrow_rules(
                io,
                dest,
                field,
                id,
                current.iter().filter(|r| r["name"] == branch),
            )?;
            if !current.iter().any(|r| r["name"] == branch) {
                create_rule(io, dest, field, id, branch)?;
            }
            // Only once the default branch is locked to the principal are the other
            // rules removed (the wildcard of the earlier lock, a branch protected
            // for an earlier default, GitLab's own rule for a pushed branch). The
            // branches they covered are plain unprotected branches afterwards.
            let locked = rules(io, dest)?;
            if !exclusive_principal(
                &locked
                    .iter()
                    .filter(|r| r["name"] == branch)
                    .cloned()
                    .collect::<Vec<_>>(),
                field,
                id,
                scope,
            ) {
                return Err(
                    "GitLab did not enforce exclusive mirror user (tier capability); no mirror enabled"
                        .into(),
                );
            }
            for rule in locked.iter().filter(|r| r["name"] != branch) {
                let name = rule["name"]
                    .as_str()
                    .ok_or("Missing protected branch name")?;
                expect(
                    call(
                        io,
                        dest,
                        "DELETE",
                        format!(
                            "/projects/{}/protected_branches/{}",
                            encode(&dest.path),
                            encode(name)
                        ),
                        None,
                        false,
                    )?,
                    &[204],
                )?;
            }
        }
    }
    if !exclusive_principal(&rules(io, dest)?, field, id, scope) {
        return Err(
            "GitLab did not enforce exclusive mirror user (tier capability); no mirror enabled"
                .into(),
        );
    }
    Ok(true)
}

/// Update `rules` in place so that only the principal may push, nobody may merge
/// and force-push is on.
fn narrow_rules<'a>(
    io: &mut dyn Transport,
    dest: &Destination,
    field: &str,
    id: u64,
    list: impl Iterator<Item = &'a Value>,
) -> Result<()> {
    for rule in list {
        let name = rule["name"]
            .as_str()
            .ok_or("Missing protected branch name")?;
        let push = access_delta(&rule["push_access_levels"], field, id)?;
        let merge = access_delta(&rule["merge_access_levels"], "access_level", 0)?;
        if push.is_empty() && merge.is_empty() && rule["allow_force_push"] == true {
            continue;
        }
        let mut body = json!({"allow_force_push":true});
        if !push.is_empty() {
            body["allowed_to_push"] = json!(push);
        }
        if !merge.is_empty() {
            body["allowed_to_merge"] = json!(merge);
        }
        expect(
            call(
                io,
                dest,
                "PATCH",
                format!(
                    "/projects/{}/protected_branches/{}",
                    encode(&dest.path),
                    encode(name)
                ),
                Some(body),
                false,
            )?,
            &[200],
        )?;
    }
    Ok(())
}

fn create_rule(
    io: &mut dyn Transport,
    dest: &Destination,
    field: &str,
    id: u64,
    name: &str,
) -> Result<()> {
    let mut body = json!({"name":name, "allow_force_push":true, "push_access_level":0, "merge_access_level":0});
    if field != "access_level" {
        body["allowed_to_push"] = json!([{field:id}]);
    }
    expect(
        call(
            io,
            dest,
            "POST",
            format!("/projects/{}/protected_branches", encode(&dest.path)),
            Some(body),
            false,
        )?,
        &[201],
    )?;
    Ok(())
}

fn access_delta(levels: &Value, field: &str, id: u64) -> Result<Vec<Value>> {
    let mut changes = Vec::new();
    let mut kept = false;
    for row in levels
        .as_array()
        .ok_or("Missing protected branch access levels")?
    {
        let matches = row[field] == id
            && ["user_id", "group_id", "member_role_id", "deploy_key_id"]
                .iter()
                .all(|key| *key == field || row[*key].is_null());
        if matches && !kept {
            kept = true;
        } else {
            changes.push(
                json!({"id":row["id"].as_u64().ok_or("Missing access level ID")?, "_destroy":true}),
            );
        }
    }
    if !kept {
        changes.push(json!({field:id}));
    }
    Ok(changes)
}

/// Before the new Forgejo key has write access, deny all branch writers.
pub fn deny_branch_writes(io: &mut dyn Transport, dest: &Destination) -> Result<()> {
    protect_principal(io, dest, true, "access_level", 0, Scope::All)?;
    Ok(())
}

/// Generated keys stay inside Forgejo. Only their public part crosses to GitLab.
/// The creating API principal must be the declared mirror account.
pub fn protect_ssh(
    io: &mut dyn Transport,
    dest: &Destination,
    default_branch: &str,
    mirror: &Value,
    apply: bool,
) -> Result<bool> {
    let public_key = mirror["public_key"]
        .as_str()
        .filter(|s| s.starts_with("ssh-"))
        .ok_or("Forgejo did not expose an SSH public key")?;
    let key_parts = |s: &str| {
        s.split_whitespace()
            .take(2)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut found = None;
    for page in 1..=20 {
        let value = expect(
            call(
                io,
                dest,
                "GET",
                format!(
                    "/projects/{}/deploy_keys?per_page=100&page={page}",
                    encode(&dest.path)
                ),
                None,
                false,
            )?,
            &[200],
        )?;
        let values = value.as_array().ok_or("Malformed deploy key list")?;
        for key in values {
            if key["key"]
                .as_str()
                .is_some_and(|s| key_parts(s) == key_parts(public_key))
            {
                if found.is_some() {
                    return Err("Duplicate/repeated deploy key".into());
                }
                found = Some(key.clone());
            }
        }
        // A page that is not full is the last one.
        if values.len() < 100 {
            break;
        }
        if page == 20 {
            return Err("Deploy key pagination bound exceeded".into());
        }
    }
    if found.is_none() {
        if !apply {
            return Ok(false);
        }
        deny_branch_writes(io, dest)?;
        let user = expect(call(io, dest, "GET", "/user".into(), None, false)?, &[200])?;
        if user["id"].as_u64().map(|v| v.to_string()).as_deref() != Some(dest.mirror_user.as_str())
        {
            return Err("GitLab API credential is not the declared mirror principal".into());
        }
        let title = format!(
            "cfrg:{}",
            mirror["remote_name"]
                .as_str()
                .ok_or("Missing SSH mirror identity")?
        );
        found = Some(expect(
            call(
                io,
                dest,
                "POST",
                format!("/projects/{}/deploy_keys", encode(&dest.path)),
                Some(json!({"title":title, "key":public_key, "can_push":true})),
                false,
            )?,
            &[201],
        )?);
    }
    let key = found.ok_or("Missing deploy key")?;
    let id = key["id"].as_u64().ok_or("Missing deploy key ID")?;
    if key["can_push"] != true
        || key["key"]
            .as_str()
            .is_none_or(|s| key_parts(s) != key_parts(public_key))
    {
        return Err("Deploy key capability or identity mismatch".into());
    }
    protect_principal(
        io,
        dest,
        apply,
        "deploy_key_id",
        id,
        Scope::Default(default_branch),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_copy_of_a_public_primary_passes_and_a_public_copy_of_a_private_one_does_not() {
        for (private, copy, fits) in [
            (false, "public", true),
            (false, "private", true),
            (false, "internal", false),
            (true, "private", true),
            (true, "public", false),
            (true, "internal", false),
        ] {
            assert_eq!(
                visibility_fits(private, &json!(copy)),
                fits,
                "{private} {copy}"
            );
        }
    }

    #[test]
    fn permission_delta_preserves_matching_grants_without_duplicate_recreation() {
        let no_access = json!([{"id":123,"access_level":0}]);
        assert!(access_delta(&no_access, "access_level", 0)
            .unwrap()
            .is_empty());
        assert_eq!(
            access_delta(&no_access, "deploy_key_id", 7).unwrap(),
            vec![
                json!({"id":123,"_destroy":true}),
                json!({"deploy_key_id":7})
            ]
        );
        let key = json!([{"id":124,"access_level":40,"deploy_key_id":7}]);
        assert!(access_delta(&key, "deploy_key_id", 7).unwrap().is_empty());
    }
    #[test]
    fn permissive_overlapping_rule_prevents_enrollment() {
        let exact = json!({"name":"main", "allow_force_push":true, "push_access_levels":[{"user_id":7}], "merge_access_levels":[{"access_level":0}]});
        assert!(exclusive_rules(std::slice::from_ref(&exact), 7, "main"));
        let broad = json!({"name":"main", "allow_force_push":true, "push_access_levels":[{"access_level":40}], "merge_access_levels":[{"access_level":0}]});
        assert!(!exclusive_rules(&[broad], 7, "main"));
    }

    #[test]
    fn any_rule_beyond_the_default_branch_breaks_the_lock() {
        // A wildcard (the earlier lock) or any other protected branch would block
        // the deletion of a branch by push, even when only the mirror may push.
        let rule = |name: &str| json!({"name":name, "allow_force_push":true, "push_access_levels":[{"user_id":7}], "merge_access_levels":[{"access_level":0}]});
        assert!(exclusive_rules(&[rule("main")], 7, "main"));
        assert!(!exclusive_rules(&[rule("*")], 7, "main"));
        assert!(!exclusive_rules(&[rule("main"), rule("*")], 7, "main"));
        assert!(!exclusive_rules(
            &[rule("main"), rule("release/*")],
            7,
            "main"
        ));
        // The default branch moved: the rule of the old one is foreign now.
        assert!(!exclusive_rules(&[rule("master")], 7, "main"));
        // The everywhere scope is the freeze and still demands the wildcard.
        assert!(exclusive_principal(&[rule("*")], "user_id", 7, Scope::All));
        assert!(!exclusive_principal(
            &[rule("main")],
            "user_id",
            7,
            Scope::All
        ));
    }

    #[test]
    fn deploy_key_and_deny_all_are_exclusive_without_role_fallback() {
        let key = json!({"name":"main", "allow_force_push":true, "push_access_levels":[{"deploy_key_id":9,"access_level":40}], "merge_access_levels":[{"access_level":0}]});
        assert!(exclusive_principal(
            std::slice::from_ref(&key),
            "deploy_key_id",
            9,
            Scope::Default("main")
        ));
        assert!(!exclusive_rules(&[key], 9, "main"));
        let deny = json!({"name":"*", "allow_force_push":true, "push_access_levels":[{"access_level":0}], "merge_access_levels":[{"access_level":0}]});
        assert!(exclusive_principal(&[deny], "access_level", 0, Scope::All));
    }

    struct Existing;
    struct Missing;
    impl Transport for Missing {
        fn send(&mut self, request: Request) -> Result<Response> {
            assert_eq!(request.method, "GET");
            assert!(!request.creation);
            Ok(Response {
                status: 404,
                body: Value::Null,
            })
        }
    }
    impl Transport for Existing {
        fn send(&mut self, request: Request) -> Result<Response> {
            assert_eq!(request.method, "GET");
            assert!(!request.creation);
            assert!(request.scope.ends_with("/api"));
            assert_eq!(request.path, "/api/v4/projects/team%2Frepo");
            Ok(Response {
                status: 200,
                body: json!({"id":7,"path_with_namespace":"team/repo","visibility":"private","builds_access_level":"disabled"}),
            })
        }
    }
    fn plain_pair() -> (Repository, Destination) {
        (
            serde_json::from_value(json!({"path":"team/repo","source_id":1,"private":true,"default_branch":"main","content":"native-git","destinations":[]})).unwrap(),
            serde_json::from_value(json!({"provider":"gitlab","endpoint":{"origin":"https://gitlab.example","token_env":"TOKEN"},"path":"team/repo","namespace":"2","mirror_user":"9","password_env":"TOKEN","interval_seconds":3600})).unwrap(),
        )
    }

    fn moved(to: &str) -> (u16, Value) {
        (301, json!({"location": to}))
    }

    #[test]
    fn a_redirect_to_a_project_waiting_for_deletion_leaves_the_path_free() {
        let (repo, dest) = plain_pair();
        let held = (
            200,
            json!({"id":5,"path_with_namespace":"team/repo-deletion_scheduled-5"}),
        );
        let created = json!({"id":8,"path_with_namespace":"team/repo","visibility":"private","builds_access_level":"disabled"});
        for to in [
            "https://gitlab.example/api/v4/projects/5",
            "/api/v4/projects/team%2Frepo-deletion_scheduled-5?x=1",
        ] {
            let mut io = Script::new(vec![moved(to), held.clone(), (201, created.clone())]);
            let value = ensure_destination_repo(&mut io, &repo, &dest, true, true).unwrap();
            assert_eq!(value.unwrap()["id"], 8);
            // one read of where it points, then the creation at the declared path; nothing written there
            let asked: Vec<_> = io.asked.iter().map(|a| a.0).collect();
            assert_eq!(asked, ["GET", "GET", "POST"], "{to}");
            assert_eq!(io.asked[2].1, "/api/v4/projects");
        }
        // Without apply it is only absent.
        let mut io = Script::new(vec![moved("/api/v4/projects/5"), held.clone()]);
        assert!(ensure_destination_repo(&mut io, &repo, &dest, false, true)
            .unwrap()
            .is_none());
        // GitLab keeps the path while the deletion waits: a state of its own.
        let mut io = Script::new(vec![
            moved("/api/v4/projects/5"),
            held,
            (400, json!({"kind":"duplicate-value"})),
        ]);
        let error = ensure_destination_repo(&mut io, &repo, &dest, true, true).unwrap_err();
        assert_eq!(error.to_string(), PATH_HELD);
    }

    #[test]
    fn any_other_redirect_stays_an_error() {
        let (repo, dest) = plain_pair();
        for (to, target) in [
            (
                "/api/v4/projects/5",
                Some(json!({"id":5,"path_with_namespace":"team/renamed"})),
            ),
            // the marker must carry the project's own id
            (
                "/api/v4/projects/5",
                Some(json!({"id":5,"path_with_namespace":"team/repo-deletion_scheduled-6"})),
            ),
            // another host is not asked, with or without the key
            ("https://elsewhere.example/api/v4/projects/5", None),
            ("https://gitlab.example/team/repo", None),
        ] {
            let mut answers = vec![moved(to)];
            answers.extend(target.map(|body| (200, body)));
            let reads = answers.len();
            let mut io = Script::new(answers);
            let error = ensure_destination_repo(&mut io, &repo, &dest, true, true).unwrap_err();
            assert_eq!(error.to_string(), "Native API HTTP 301; no retry", "{to}");
            assert_eq!(io.asked.len(), reads, "{to}");
        }
    }

    #[test]
    fn existing_destination_never_uses_project_creation_scope() {
        let repo: Repository = serde_json::from_value(json!({"path":"team/repo","source_id":1,"private":true,"default_branch":"main","content":"native-git","destinations":[]})).unwrap();
        let dest: Destination = serde_json::from_value(json!({"provider":"gitlab","endpoint":{"origin":"https://gitlab.example","token_env":"TOKEN"},"path":"team/repo","namespace":"2","repository_id":"7","mirror_user":"9","password_env":"TOKEN","interval_seconds":3600})).unwrap();
        assert!(
            ensure_destination_repo(&mut Existing, &repo, &dest, true, false)
                .unwrap()
                .is_some()
        );
        let mut absent = dest;
        absent.repository_id = None;
        assert!(
            ensure_destination_repo(&mut Missing, &repo, &absent, true, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn gitlab_pipelines_are_switched_off_and_no_declaration_keeps_them_on() {
        let repo: Repository = serde_json::from_value(json!({"path":"team/repo","source_id":1,"private":true,"default_branch":"main","content":"native-git","destinations":[]})).unwrap();
        let dest = wanted("team/repo", Some("7"));
        let project = |level: &str| json!({"id":7,"path_with_namespace":"team/repo","visibility":"private","builds_access_level":level});
        // Pipelines are on: the reconcile writes the switch-off and reads it back.
        let mut io = Script::new(vec![(200, project("enabled")), (200, project("disabled"))]);
        let value = ensure_destination_repo(&mut io, &repo, &dest, true, false)
            .unwrap()
            .unwrap();
        assert_eq!(value["builds_access_level"], "disabled");
        assert_eq!(io.asked.len(), 2);
        assert_eq!(io.asked[1].0, "PUT");
        assert_eq!(
            io.asked[1].2,
            Some(json!({"builds_access_level":"disabled"}))
        );
        // A plan (apply = false) only reads, and an answer that stays enabled is an error, never accepted.
        let mut io = Script::new(vec![(200, project("enabled"))]);
        ensure_destination_repo(&mut io, &repo, &dest, false, false).unwrap();
        assert_eq!(io.asked.len(), 1, "a plan writes nothing");
        let mut io = Script::new(vec![(200, project("enabled")), (200, project("enabled"))]);
        assert!(ensure_destination_repo(&mut io, &repo, &dest, true, false).is_err());
    }

    /// Plays back canned answers and records what was asked.
    struct Script {
        answers: Vec<(u16, Value)>,
        asked: Vec<(&'static str, String, Option<Value>)>,
    }
    impl Script {
        fn new(answers: Vec<(u16, Value)>) -> Self {
            Self {
                answers,
                asked: Vec::new(),
            }
        }
    }
    impl Transport for Script {
        fn send(&mut self, request: Request) -> Result<Response> {
            self.asked
                .push((request.method, request.path, request.body));
            let (status, body) = self.answers.remove(0);
            Ok(Response { status, body })
        }
    }
    fn wanted(path: &str, id: Option<&str>) -> Destination {
        serde_json::from_value(json!({"provider":"gitlab","endpoint":{"origin":"https://gitlab.example","token_env":"TOKEN"},"path":path,"namespace":"2","repository_id":id,"mirror_user":"9","password_env":"TOKEN","interval_seconds":3600})).unwrap()
    }
    fn project(path: &str, name: &str) -> Value {
        json!({"id":7,"path_with_namespace":path,"name":name,"path":path.rsplit('/').next().unwrap()})
    }

    #[test]
    fn a_renamed_primary_renames_the_project_inside_its_namespace() {
        let mut io = Script::new(vec![
            (200, project("team/old", "old")),
            (404, Value::Null),
            (200, json!({"path_with_namespace":"team/new"})),
        ]);
        let result = naming(&mut io, &wanted("team/new", Some("7")), true).unwrap();
        assert_eq!(
            result,
            Naming::Renamed {
                from: "team/old".into()
            }
        );
        let asked: Vec<_> = io.asked.iter().map(|(m, p, _)| (*m, p.as_str())).collect();
        assert_eq!(
            asked,
            [
                ("GET", "/api/v4/projects/7"),
                ("GET", "/api/v4/projects/team%2Fnew"),
                ("PUT", "/api/v4/projects/7"),
            ]
        );
        // The display name moved with the path because it carried the same text.
        assert_eq!(io.asked[2].2, Some(json!({"path":"new","name":"new"})));
    }

    #[test]
    fn a_custom_display_name_is_left_alone() {
        let mut io = Script::new(vec![
            (200, project("team/old", "Old, with a story")),
            (404, Value::Null),
            (200, json!({"path_with_namespace":"team/new"})),
        ]);
        naming(&mut io, &wanted("team/new", Some("7")), true).unwrap();
        assert_eq!(io.asked[2].2, Some(json!({"path":"new"})));
    }

    #[test]
    fn planning_writes_nothing() {
        let mut io = Script::new(vec![(200, project("team/old", "old")), (404, Value::Null)]);
        let result = naming(&mut io, &wanted("team/new", Some("7")), false).unwrap();
        assert_eq!(
            result,
            Naming::Planned {
                from: "team/old".into()
            }
        );
        assert!(io.asked.iter().all(|(method, _, _)| *method == "GET"));
    }

    #[test]
    fn a_taken_name_or_another_namespace_is_reported_not_forced() {
        let mut io = Script::new(vec![
            (200, project("team/old", "old")),
            (200, json!({"id":99,"path_with_namespace":"team/new"})),
        ]);
        let result = naming(&mut io, &wanted("team/new", Some("7")), true).unwrap();
        assert!(matches!(result, Naming::Blocked { reason, .. } if reason.contains("taken")));
        assert_eq!(io.asked.len(), 2);

        let mut io = Script::new(vec![(200, project("elsewhere/old", "old"))]);
        let result = naming(&mut io, &wanted("team/new", Some("7")), true).unwrap();
        assert!(matches!(result, Naming::Blocked { reason, .. } if reason.contains("namespace")));
        assert_eq!(io.asked.len(), 1);

        let mut io = Script::new(vec![
            (200, project("team/old", "old")),
            (404, Value::Null),
            (422, Value::Null),
        ]);
        let result = naming(&mut io, &wanted("team/new", Some("7")), true).unwrap();
        assert!(matches!(result, Naming::Blocked { reason, .. } if reason.contains("refused")));
    }

    #[test]
    fn the_right_name_or_no_recorded_identity_asks_for_nothing_more() {
        let mut io = Script::new(vec![(200, project("team/new", "new"))]);
        assert_eq!(
            naming(&mut io, &wanted("team/new", Some("7")), true).unwrap(),
            Naming::Current
        );
        assert_eq!(io.asked.len(), 1);
        let mut io = Script::new(vec![]);
        assert_eq!(
            naming(&mut io, &wanted("team/new", None), true).unwrap(),
            Naming::Current
        );
        assert!(io.asked.is_empty());
        let mut io = Script::new(vec![(404, Value::Null)]);
        assert!(naming(&mut io, &wanted("team/new", Some("7")), true).is_err());
    }

    #[test]
    fn only_the_key_of_the_replaced_mirror_is_removed() {
        let mut io = Script::new(vec![
            (
                200,
                json!([{"id":1,"title":"cfrg:remote_mirror_old"},{"id":2,"title":"cfrg:remote_mirror_new"}]),
            ),
            (204, Value::Null),
        ]);
        forget_key(&mut io, &wanted("team/new", Some("7")), "remote_mirror_old").unwrap();
        assert_eq!(io.asked[1].0, "DELETE");
        assert_eq!(io.asked[1].1, "/api/v4/projects/team%2Fnew/deploy_keys/1");
        let mut io = Script::new(vec![(
            200,
            json!([{"id":2,"title":"cfrg:remote_mirror_new"}]),
        )]);
        forget_key(&mut io, &wanted("team/new", Some("7")), "remote_mirror_old").unwrap();
        assert_eq!(io.asked.len(), 1);
    }

    fn user_rule(name: &str) -> Value {
        json!({"name":name, "allow_force_push":true, "push_access_levels":[{"access_level":40,"user_id":9}], "merge_access_levels":[{"access_level":0}]})
    }
    fn methods(io: &Script) -> Vec<&'static str> {
        io.asked.iter().map(|(method, _, _)| *method).collect()
    }

    #[test]
    fn the_wildcard_lock_is_narrowed_to_the_default_branch() {
        // The state of every receiver locked before: the default branch and `*`.
        let mut io = Script::new(vec![
            (200, json!([user_rule("main"), user_rule("*")])),
            (200, json!([user_rule("main"), user_rule("*")])),
            (204, Value::Null),
            (200, json!([user_rule("main")])),
        ]);
        assert!(protect(&mut io, &wanted("team/new", Some("7")), "main", true).unwrap());
        assert_eq!(methods(&io), ["GET", "GET", "DELETE", "GET"]);
        assert_eq!(
            io.asked[2].1,
            "/api/v4/projects/team%2Fnew/protected_branches/%2A"
        );
    }

    #[test]
    fn the_default_branch_rule_exists_before_any_other_rule_goes() {
        // Only the wildcard exists: create the rule of the default branch first.
        let mut io = Script::new(vec![
            (200, json!([user_rule("*")])),
            (201, Value::Null),
            (200, json!([user_rule("*"), user_rule("main")])),
            (204, Value::Null),
            (200, json!([user_rule("main")])),
        ]);
        assert!(protect(&mut io, &wanted("team/new", Some("7")), "main", true).unwrap());
        assert_eq!(methods(&io), ["GET", "POST", "GET", "DELETE", "GET"]);
        let body = io.asked[1].2.as_ref().unwrap();
        assert_eq!(body["name"], "main");
        assert_eq!(body["allowed_to_push"], json!([{"user_id":9}]));
        assert_eq!(body["allow_force_push"], true);
    }

    #[test]
    fn a_planning_run_changes_nothing_and_reports_the_wildcard() {
        let mut io = Script::new(vec![(200, json!([user_rule("main"), user_rule("*")]))]);
        assert!(!protect(&mut io, &wanted("team/new", Some("7")), "main", false).unwrap());
        assert_eq!(methods(&io), ["GET"]);
    }

    #[test]
    fn a_lock_that_is_already_narrow_is_left_alone() {
        let mut io = Script::new(vec![(200, json!([user_rule("main")]))]);
        assert!(protect(&mut io, &wanted("team/new", Some("7")), "main", true).unwrap());
        assert_eq!(methods(&io), ["GET"]);
    }

    #[test]
    fn a_page_that_is_not_full_ends_a_listing() {
        // One answer each: a second request would find no answer and panic.
        let dest = wanted("team/new", Some("7"));
        let mut io = Script::new(vec![(200, json!([user_rule("main")]))]);
        assert_eq!(rules(&mut io, &dest).unwrap().len(), 1);
        assert_eq!(io.asked.len(), 1);
        // A full page is followed by the next one.
        let full: Vec<Value> = (0..100).map(|i| json!({"name": format!("b{i}")})).collect();
        let mut io = Script::new(vec![(200, json!(full)), (200, json!([]))]);
        assert_eq!(rules(&mut io, &dest).unwrap().len(), 100);
        assert_eq!(io.asked.len(), 2);
    }

    #[test]
    fn only_a_copy_read_as_public_is_the_proven_case_of_a_private_source() {
        let dest = wanted("org/repo", None);
        let repo: Repository = serde_json::from_value(json!({"path":"org/repo","source_id":1,"private":true,"default_branch":"main","content":"native-git","destinations":[]})).unwrap();
        for (copy, proven) in [(json!({"visibility":"public"}), true), (json!({}), false)] {
            let said = verify(copy, &repo, &dest).unwrap_err().to_string();
            assert_eq!(
                said == cfrgf::visibility::PRIVATE_TO_PUBLIC,
                proven,
                "{said}"
            );
        }
    }
}
