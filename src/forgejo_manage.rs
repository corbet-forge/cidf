//! The Forgejo and Gitea driver of [`Manage`]: the administering reads (`/api/v1`).
use crate::forgejo::{check_sha, paged, Forgejo};
use crate::manage::{
    BranchProtection, Contents, Manage, OAuth2Application, Organization, Probe, RepositoryView,
    SystemHook,
};
use crate::manage_org::Team;
use crate::model::{Page, PageRequest, RepoId};
use crate::rest::{self, repo_path};
use crate::step::Step;
use crate::url::{encode, encode_path};
use crate::{Error, Result};

impl Manage for Forgejo {
    fn forge(&self) -> &crate::forge::Forge {
        &self.rest.forge
    }

    fn organizations(&self, page: PageRequest) -> Step<Page<Organization>> {
        Step::send(self.rest.get(&paged("/orgs", page)), move |answer| {
            rest::page(answer, page, Organization::read).map(Step::done)
        })
    }

    fn organization(&self, name: &str) -> Step<Option<Organization>> {
        Step::send(
            self.rest.get(&format!("/orgs/{}", encode(name))),
            |answer| {
                rest::optional(answer)?
                    .map(|v| Organization::read(&v))
                    .transpose()
                    .map(Step::done)
            },
        )
    }

    fn search_repositories(&self, page: PageRequest) -> Step<Page<RepositoryView>> {
        // The search wraps its list: `{"ok": true, "data": [...]}`.
        Step::send(
            self.rest.get(&paged("/repos/search", page)),
            move |answer| {
                rest::page_of(answer, page, Some("data"), RepositoryView::read).map(Step::done)
            },
        )
    }

    fn repository_view(&self, repo: &RepoId) -> Step<Option<RepositoryView>> {
        Step::send(
            self.rest.get(&format!("/repos/{}", repo_path(repo))),
            |answer| {
                rest::optional(answer)?
                    .map(|v| RepositoryView::read(&v))
                    .transpose()
                    .map(Step::done)
            },
        )
    }

    fn probe_repository(&self, repo: &RepoId) -> Step<Probe> {
        Step::send(
            self.rest.get(&format!("/repos/{}", repo_path(repo))),
            |answer| match answer.status {
                200 => Ok(Step::done(Probe::Found(Box::new(RepositoryView::read(
                    &answer.json()?,
                )?)))),
                404 => Ok(Step::done(Probe::Absent)),
                301 | 302 | 303 | 307 | 308 => Ok(Step::done(Probe::Moved(
                    answer.header("location").map(str::to_owned),
                ))),
                _ => Err(rest::failure(&answer)),
            },
        )
    }

    fn topics(&self, repo: &RepoId) -> Step<Vec<String>> {
        Step::send(
            self.rest.get(&format!("/repos/{}/topics", repo_path(repo))),
            |answer| {
                let body = rest::json(answer, &[200])?;
                body.get("topics")
                    .and_then(serde_json::Value::as_array)
                    .ok_or_else(|| Error::Answer("no topics".into()))?
                    .iter()
                    .map(|t| {
                        t.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| Error::Answer("a topic that is not text".into()))
                    })
                    .collect::<Result<Vec<String>>>()
                    .map(Step::done)
            },
        )
    }

    fn contents(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<Contents>> {
        let path = path.trim_matches('/');
        let at = if path.is_empty() {
            format!("/repos/{}/contents?ref={}", repo_path(repo), encode(rev))
        } else {
            format!(
                "/repos/{}/contents/{}?ref={}",
                repo_path(repo),
                encode_path(path),
                encode(rev)
            )
        };
        Step::send(self.rest.get(&at), |answer| match answer.status {
            200 => {
                // An empty body is an empty listing (the forge answers a directory without entries so).
                let value = if answer.body.iter().all(u8::is_ascii_whitespace) {
                    serde_json::Value::Null
                } else {
                    answer.json()?
                };
                Contents::read(&value).map(|c| Step::done(Some(c)))
            }
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    fn file_text(&self, repo: &RepoId, path: &str, rev: &str) -> Step<Option<String>> {
        let at = format!(
            "/repos/{}/contents/{}?ref={}",
            repo_path(repo),
            encode_path(path.trim_matches('/')),
            encode(rev)
        );
        Step::send(self.rest.get(&at), |answer| {
            let Some(found) = rest::optional(answer)? else {
                return Ok(Step::done(None));
            };
            // a directory is a list: there is no file there
            if found.is_array() {
                return Ok(Step::done(None));
            }
            let coded = found
                .get("content")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let bytes = crate::base64::decode(coded)
                .ok_or_else(|| Error::Answer("file content that is not base64".into()))?;
            Ok(Step::done(Some(
                String::from_utf8_lossy(&bytes).into_owned(),
            )))
        })
    }

    fn branch_protections(&self, repo: &RepoId) -> Step<Vec<BranchProtection>> {
        Step::send(
            self.rest
                .get(&format!("/repos/{}/branch_protections", repo_path(repo))),
            |answer| {
                let body = rest::json(answer, &[200])?;
                body.as_array()
                    .ok_or_else(|| Error::Answer("branch protections that are not a list".into()))?
                    .iter()
                    .map(BranchProtection::read)
                    .collect::<Result<Vec<_>>>()
                    .map(Step::done)
            },
        )
    }

    fn hooks(&self, repo: &RepoId) -> Step<Vec<crate::manage_objects::RepositoryHook>> {
        Step::send(
            self.rest.get(&format!("/repos/{}/hooks", repo_path(repo))),
            |answer| {
                let body = rest::json(answer, &[200])?;
                body.as_array()
                    .ok_or_else(|| Error::Answer("hooks that are not a list".into()))?
                    .iter()
                    .map(crate::manage_objects::RepositoryHook::read)
                    .collect::<crate::Result<Vec<_>>>()
                    .map(Step::done)
            },
        )
    }

    fn deploy_keys(&self, repo: &RepoId) -> Step<Vec<crate::manage_objects::DeployKey>> {
        Step::send(
            self.rest.get(&format!("/repos/{}/keys", repo_path(repo))),
            |answer| {
                let body = rest::json(answer, &[200])?;
                body.as_array()
                    .ok_or_else(|| Error::Answer("deploy keys that are not a list".into()))?
                    .iter()
                    .map(crate::manage_objects::DeployKey::read)
                    .collect::<crate::Result<Vec<_>>>()
                    .map(Step::done)
            },
        )
    }

    fn branch_protection_objects(&self, repo: &RepoId) -> Step<Vec<serde_json::Value>> {
        Step::send(
            self.rest
                .get(&format!("/repos/{}/branch_protections", repo_path(repo))),
            |answer| {
                let body = rest::json(answer, &[200])?;
                body.as_array()
                    .cloned()
                    .ok_or_else(|| Error::Answer("branch protections that are not a list".into()))
                    .map(Step::done)
            },
        )
    }

    fn commit_exists(&self, repo: &RepoId, oid: &str) -> Step<bool> {
        if let Err(error) = check_sha(oid) {
            return Step::fail(error);
        }
        Step::send(
            self.rest
                .get(&format!("/repos/{}/git/commits/{oid}", repo_path(repo))),
            |answer| match answer.status {
                200 => Ok(Step::done(true)),
                404 => Ok(Step::done(false)),
                _ => Err(rest::failure(&answer)),
            },
        )
    }

    fn system_hooks(&self, page: PageRequest) -> Step<Page<SystemHook>> {
        Step::send(self.rest.get(&paged("/admin/hooks", page)), move |answer| {
            rest::page(answer, page, SystemHook::read).map(Step::done)
        })
    }

    fn oauth2_applications(&self, page: PageRequest) -> Step<Page<OAuth2Application>> {
        Step::send(
            self.rest.get(&paged("/user/applications/oauth2", page)),
            move |answer| rest::page(answer, page, OAuth2Application::read).map(Step::done),
        )
    }

    fn teams(&self, org: &str, page: PageRequest) -> Step<Page<Team>> {
        Step::send(
            self.rest
                .get(&paged(&format!("/orgs/{}/teams", encode(org)), page)),
            move |answer| rest::page(answer, page, Team::read).map(Step::done),
        )
    }

    fn team(&self, id: u64) -> Step<Option<Team>> {
        Step::send(self.rest.get(&format!("/teams/{id}")), |answer| {
            rest::optional(answer)?
                .map(|v| Team::read(&v))
                .transpose()
                .map(Step::done)
        })
    }

    fn team_repositories(&self, team: u64, page: PageRequest) -> Step<Page<String>> {
        Step::send(
            self.rest.get(&paged(&format!("/teams/{team}/repos"), page)),
            move |answer| rest::page(answer, page, |v| rest::text(v, "name")).map(Step::done),
        )
    }

    fn team_members(&self, team: u64, page: PageRequest) -> Step<Page<String>> {
        Step::send(
            self.rest
                .get(&paged(&format!("/teams/{team}/members"), page)),
            move |answer| rest::page(answer, page, |v| rest::text(v, "login")).map(Step::done),
        )
    }

    fn organization_secrets(&self, org: &str, page: PageRequest) -> Step<Page<String>> {
        Step::send(
            self.rest.get(&paged(
                &format!("/orgs/{}/actions/secrets", encode(org)),
                page,
            )),
            move |answer| rest::page(answer, page, |v| rest::text(v, "name")).map(Step::done),
        )
    }
}
