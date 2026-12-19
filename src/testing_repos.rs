//! The writes of `FakeForgejo` for repositories and organizations, and the reads that go with them: create a
//! repository in an organization, edit a repository, replace its topics, read and edit an organization.
use crate::http::{Method, Request, Response};
use crate::testing::{answer, full_name, State};
use serde_json::{json, Value};

impl State {
    pub(crate) fn route_repos(
        &mut self,
        request: &Request,
        path: &str,
        segments: &[&str],
    ) -> Option<Response> {
        let said = |status: u16, body: Value| Some(answer(request, status, vec![], body));
        let none = || {
            Some(answer(
                request,
                404,
                vec![],
                json!({"message": "not found", "url": "https://forge.example/api/swagger"}),
            ))
        };
        let body = || -> Option<Value> { serde_json::from_slice(request.body.as_deref()?).ok() };
        // Like Forgejo: every write on an archived repository, but the one that lifts the archive (or sets it) through
        // the repository edit, answers 423; the topics, hooks, keys and branch protections cannot be written then.
        // Reads are unchanged, and `PATCH /repos/{owner}/{name}` still works.
        if request.method != Method::Get
            && matches!(
                segments,
                [
                    "repos",
                    _,
                    _,
                    "topics" | "hooks" | "keys" | "branch_protections",
                    ..
                ]
            )
        {
            let full = format!("{}/{}", segments[1], segments[2]);
            if self
                .repos
                .iter()
                .any(|r| full_name(r) == full && r["archived"] == true)
            {
                return said(423, json!({"message": "repository is archived"}));
            }
        }
        if request.method != Method::Get
            && self.ignoring.iter().any(|p| path.starts_with(p.as_str()))
        {
            return said(
                if request.method == Method::Post {
                    201
                } else if request.method == Method::Put {
                    204
                } else {
                    200
                },
                json!({}),
            );
        }
        match (request.method, segments) {
            (Method::Get, ["orgs", org]) => match self.orgs.iter().find(|o| o["name"] == *org) {
                Some(found) => said(200, found.clone()),
                None => none(),
            },
            (Method::Post, ["orgs", org, "repos"]) => {
                let body = body()?;
                self.next_id += 1;
                let created = json!({
                    "id": self.next_id,
                    "full_name": format!("{org}/{}", body["name"].as_str()?),
                    "private": body.get("private").and_then(Value::as_bool).unwrap_or(true),
                    "description": body.get("description").cloned().unwrap_or(json!("")),
                    "default_branch": body.get("default_branch").cloned().unwrap_or(json!("main")),
                    "empty": true, "archived": false, "fork": false, "mirror": false,
                    "has_actions": false, "updated_at": "created",
                });
                self.repos.push(created.clone());
                said(201, created)
            }
            (Method::Patch, ["repos", owner, name]) => {
                let full = format!("{owner}/{name}");
                let body = body()?;
                let repo = self.repos.iter_mut().find(|r| full_name(r) == full)?;
                for (k, v) in body.as_object()? {
                    repo[k] = v.clone();
                }
                said(200, repo.clone())
            }
            (Method::Put, ["repos", owner, name, "topics"]) => {
                let full = format!("{owner}/{name}");
                let body = body()?;
                match self.repos.iter_mut().find(|r| full_name(r) == full) {
                    Some(repo) => {
                        repo["topics"] = body.get("topics")?.clone();
                        said(204, Value::Null)
                    }
                    None => none(),
                }
            }
            (Method::Patch, ["repos", owner, name, "branch_protections", rule]) => {
                let full = format!("{owner}/{name}");
                let rule = crate::url::decode(rule);
                let body = body()?;
                let found = self
                    .protections
                    .iter_mut()
                    .find(|(r, v)| *r == full && v["rule_name"] == rule.as_str());
                match found {
                    Some((_, stored)) => {
                        for (k, v) in body.as_object()? {
                            stored[k] = v.clone();
                        }
                        said(200, stored.clone())
                    }
                    None => none(),
                }
            }
            (Method::Patch, ["orgs", org]) => {
                let body = body()?;
                let found = self.orgs.iter_mut().find(|o| o["name"] == *org)?;
                // Like Forgejo's organization edit: these are set from the request whether it sent them or not.
                for k in ["full_name", "website", "location", "description"] {
                    found[k] = body.get(k).cloned().unwrap_or(json!(""));
                }
                said(200, found.clone())
            }
            _ => None,
        }
    }
}
