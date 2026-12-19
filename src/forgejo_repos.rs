//! The Forgejo and Gitea driver of [`Edit`]: the writes of repositories and organizations (`/api/v1`).
use crate::forgejo::Forgejo;
use crate::http::Method;
use crate::manage_repos::{
    Edit, NewRepository, OrganizationEdit, RepositoryEdit, StatusChecksEdit,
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

    fn edit_organization(&self, org: &str, edit: &OrganizationEdit) -> Step<()> {
        let request = self.rest.send(
            Method::Patch,
            &format!("/orgs/{}", encode(org)),
            Some(&serde_json::to_value(edit).unwrap_or_default()),
            None,
        );
        Step::send(request, |answer| done(answer, &[200]))
    }
}
