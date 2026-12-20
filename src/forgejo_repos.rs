//! The Forgejo and Gitea driver of [`Edit`]: the writes of repositories and organizations (`/api/v1`).
use crate::forgejo::Forgejo;
use crate::http::Method;
use crate::manage_objects::{
    BranchProtectionEdit, HookEdit, NewBranchProtection, NewDeployKey, NewHook,
};
use crate::manage_org::{Team, TeamEdit};
use crate::manage_repos::{
    Edit, NewOAuth2Application, NewRepository, NewSystemHook, OAuth2ApplicationEdit,
    OrganizationEdit, RepositoryEdit, StatusChecksEdit, SystemHookEdit,
};
use crate::model::RepoId;
use crate::rest::{self, repo_path};
use crate::step::Step;
use crate::url::encode;
use serde_json::json;

/// The statuses a write may answer with; any other is the typed failure.
fn done(answer: crate::http::Response, ok: &[u16]) -> crate::Result<Step<()>> {
    if ok.contains(&answer.status) {
        Ok(Step::done(()))
    } else {
        Err(rest::failure(&answer))
    }
}

impl Edit for Forgejo {
    fn forge(&self) -> &crate::forge::Forge {
        &self.rest.forge
    }

    fn create_repository(&self, org: &str, new: &NewRepository) -> Step<()> {
        let request = self.rest.send(
            Method::Post,
            &format!("/orgs/{}/repos", encode(org)),
            Some(&new.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[201]))
    }

    fn edit_repository(&self, repo: &RepoId, edit: &RepositoryEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!("/repos/{}", repo_path(repo)),
            Some(&edit.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn set_topics(&self, repo: &RepoId, topics: &[String]) -> Step<()> {
        let request = self.rest.send(
            Method::Put,
            &format!("/repos/{}/topics", repo_path(repo)),
            Some(&json!({"topics": topics})),
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    fn edit_status_checks(&self, repo: &RepoId, rule: &str, edit: &StatusChecksEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!(
                "/repos/{}/branch_protections/{}",
                repo_path(repo),
                encode(rule)
            ),
            Some(&serde_json::to_value(edit).unwrap_or_default()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn create_system_hook(&self, new: &NewSystemHook) -> Step<()> {
        let request = self
            .rest
            .send(Method::Post, "/admin/hooks", Some(&new.body()), None);
        Step::send(request, |answer| done(answer, &[201]))
    }

    fn edit_system_hook(&self, id: u64, edit: &SystemHookEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!("/admin/hooks/{id}"),
            Some(&edit.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn create_oauth2_application(&self, new: &NewOAuth2Application) -> Step<Option<String>> {
        let request = self.rest.send(
            Method::Post,
            "/user/applications/oauth2",
            Some(&new.body()),
            None,
        );
        // The answer carries the client id; the client secret it also carries is never kept or printed.
        Step::send(request, |answer| {
            let body = rest::json(answer, &[201])?;
            Ok(Step::done(
                body.get("client_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            ))
        })
    }

    fn edit_oauth2_application(&self, id: u64, edit: &OAuth2ApplicationEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!("/user/applications/oauth2/{id}"),
            Some(&edit.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn edit_organization(&self, org: &str, edit: &OrganizationEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!("/orgs/{}", encode(org)),
            Some(&serde_json::to_value(edit).unwrap_or_default()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn create_hook(&self, repo: &RepoId, hook: &NewHook) -> Step<()> {
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/hooks", repo_path(repo)),
            Some(&hook.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[201]))
    }

    fn edit_hook(&self, repo: &RepoId, id: u64, edit: &HookEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!("/repos/{}/hooks/{}", repo_path(repo), id),
            Some(&edit.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn create_team(&self, org: &str, edit: &TeamEdit) -> Step<Team> {
        let request = self.rest.send(
            Method::Post,
            &format!("/orgs/{}/teams", encode(org)),
            Some(&edit.body()),
            None,
        );
        Step::send(request, |answer| {
            let body = rest::json(answer, &[201])?;
            Team::read(&body).map(Step::done)
        })
    }

    fn edit_team(&self, team: u64, edit: &TeamEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!("/teams/{team}"),
            Some(&edit.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn delete_hook(&self, repo: &RepoId, id: u64) -> Step<()> {
        let request = self.rest.send(
            Method::Delete,
            &format!("/repos/{}/hooks/{}", repo_path(repo), id),
            None,
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    fn add_team_repository(&self, team: u64, org: &str, repo: &str) -> Step<()> {
        let request = self.rest.send(
            Method::Put,
            &format!("/teams/{team}/repos/{}/{}", encode(org), encode(repo)),
            None,
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    fn create_deploy_key(&self, repo: &RepoId, key: &NewDeployKey) -> Step<()> {
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/keys", repo_path(repo)),
            Some(&key.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[201]))
    }

    fn delete_deploy_key(&self, repo: &RepoId, id: u64) -> Step<()> {
        let request = self.rest.send(
            Method::Delete,
            &format!("/repos/{}/keys/{}", repo_path(repo), id),
            None,
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    fn remove_team_repository(&self, team: u64, org: &str, repo: &str) -> Step<()> {
        let request = self.rest.send(
            Method::Delete,
            &format!("/teams/{team}/repos/{}/{}", encode(org), encode(repo)),
            None,
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    fn create_branch_protection(&self, repo: &RepoId, rule: &NewBranchProtection) -> Step<()> {
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/branch_protections", repo_path(repo)),
            Some(&rule.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[201]))
    }

    fn edit_branch_protection(
        &self,
        repo: &RepoId,
        rule: &str,
        edit: &BranchProtectionEdit,
    ) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!(
                "/repos/{}/branch_protections/{}",
                repo_path(repo),
                encode(rule)
            ),
            Some(&edit.body()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }

    fn delete_branch_protection(&self, repo: &RepoId, rule: &str) -> Step<()> {
        let request = self.rest.send(
            Method::Delete,
            &format!(
                "/repos/{}/branch_protections/{}",
                repo_path(repo),
                encode(rule)
            ),
            None,
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    fn add_team_member(&self, team: u64, login: &str) -> Step<()> {
        let request = self.rest.send(
            Method::Put,
            &format!("/teams/{team}/members/{}", encode(login)),
            None,
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    fn remove_team_member(&self, team: u64, login: &str) -> Step<()> {
        let request = self.rest.send(
            Method::Delete,
            &format!("/teams/{team}/members/{}", encode(login)),
            None,
            None,
        );
        Step::send(request, |answer| done(answer, &[204]))
    }

    /// Forgejo answers 201 when the secret is created and 204 when it is updated.
    fn put_organization_secret(&self, org: &str, name: &str, value: &str) -> Step<()> {
        let request = self.rest.send(
            Method::Put,
            &format!("/orgs/{}/actions/secrets/{}", encode(org), encode(name)),
            Some(&json!({"data": value})),
            None,
        );
        Step::send(request, |answer| done(answer, &[201, 204]))
    }
}
