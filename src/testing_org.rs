//! The teams and organization Actions secrets of `FakeForgejo`: teams with their repositories and members, and
//! organization secrets (names only when listed). A secret value is stored (the tests read it back through
//! [`FakeForgejo::stored_org_secret`]) but never returned by a route.
use crate::http::{Method, Request, Response};
use crate::testing::{answer, State};
use crate::url::decode;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) fn team_view(team: &Value) -> Value {
    let mut shown = team.clone();
    if let Some(object) = shown.as_object_mut() {
        object.retain(|key, _| !key.starts_with('_'));
    }
    shown
}

fn page_of(
    items: Vec<Value>,
    query: &BTreeMap<String, String>,
    request: &Request,
) -> (Vec<Value>, Vec<(String, String)>) {
    let number = |key: &str, default: usize| {
        query
            .get(key)
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(default)
    };
    let (page, limit) = (number("page", 1), number("limit", 50));
    let total = items.len();
    let shown: Vec<Value> = items
        .into_iter()
        .skip((page - 1) * limit)
        .take(limit)
        .collect();
    let mut headers = Vec::new();
    if page * limit < total {
        let base = request.url.split('?').next().unwrap_or_default();
        headers.push((
            "link".to_owned(),
            format!("<{base}?page={}&limit={limit}>; rel=\"next\"", page + 1),
        ));
    }
    (shown, headers)
}

impl State {
    pub(crate) fn route_org(
        &mut self,
        request: &Request,
        path: &str,
        segments: &[&str],
        query: &BTreeMap<String, String>,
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
            (Method::Post, ["orgs", org, "teams"]) => {
                let body = body()?;
                self.next_id += 1;
                let id = self.next_id;
                let mut team = json!({
                    "id": id,
                    "name": body.get("name")?.clone(),
                    "description": body.get("description").cloned().unwrap_or(json!("")),
                    "permission": body.get("permission").cloned().unwrap_or(json!("")),
                    "includes_all_repositories": body.get("includes_all_repositories").cloned().unwrap_or(json!(false)),
                    "can_create_org_repo": body.get("can_create_org_repo").cloned().unwrap_or(json!(false)),
                    "units": body.get("units").cloned().unwrap_or(json!([])),
                    "units_map": body.get("units_map").cloned().unwrap_or(json!({})),
                    "_org": *org,
                    "_repos": [],
                    "_members": [],
                });
                if let Some(object) = team.as_object_mut() {
                    // The Python fake keeps every body key it was given besides org/repos/members.
                    for (k, v) in body.as_object()? {
                        if !k.starts_with('_') {
                            object.insert(k.clone(), v.clone());
                        }
                    }
                }
                let view = team_view(&team);
                self.teams.insert(id, team);
                said(201, view)
            }
            (Method::Get, ["orgs", org, "teams"]) => {
                let items: Vec<Value> = self
                    .teams
                    .values()
                    .filter(|t| t.get("_org").and_then(Value::as_str) == Some(*org))
                    .map(team_view)
                    .collect();
                let (items, headers) = page_of(items, query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Get, ["teams", id]) => {
                let id: u64 = id.parse().ok()?;
                match self.teams.get(&id) {
                    Some(team) => said(200, team_view(team)),
                    None => none(),
                }
            }
            (Method::Patch, ["teams", id]) => {
                let id: u64 = id.parse().ok()?;
                let body = body()?;
                match self.teams.get_mut(&id) {
                    Some(team) => {
                        for k in [
                            "name",
                            "permission",
                            "includes_all_repositories",
                            "description",
                            "units_map",
                            "can_create_org_repo",
                            "units",
                        ] {
                            if let Some(v) = body.get(k) {
                                team[k] = v.clone();
                            }
                        }
                        said(200, team_view(team))
                    }
                    None => none(),
                }
            }
            (Method::Get, ["teams", id, "repos"]) => {
                let id: u64 = id.parse().ok()?;
                let Some(team) = self.teams.get(&id) else {
                    return none();
                };
                let items: Vec<Value> = team["_repos"]
                    .as_array()
                    .map(|repos| repos.iter().map(|r| json!({"name": r})).collect())
                    .unwrap_or_default();
                let (items, headers) = page_of(items, query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Get, ["teams", id, "members"]) => {
                let id: u64 = id.parse().ok()?;
                let Some(team) = self.teams.get(&id) else {
                    return none();
                };
                let items: Vec<Value> = team["_members"]
                    .as_array()
                    .map(|members| members.iter().map(|m| json!({"login": m})).collect())
                    .unwrap_or_default();
                let (items, headers) = page_of(items, query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Put, ["teams", id, "repos", _org, repo]) => {
                let id: u64 = id.parse().ok()?;
                let repo = decode(repo);
                match self.teams.get_mut(&id) {
                    Some(team) => {
                        let repos = team["_repos"].as_array_mut()?;
                        if !repos.iter().any(|r| r.as_str() == Some(repo.as_str())) {
                            repos.push(json!(repo));
                        }
                        said(204, Value::Null)
                    }
                    None => none(),
                }
            }
            (Method::Delete, ["teams", id, "repos", _org, repo]) => {
                let id: u64 = id.parse().ok()?;
                let repo = decode(repo);
                match self.teams.get_mut(&id) {
                    Some(team) => {
                        if let Some(repos) = team["_repos"].as_array_mut() {
                            repos.retain(|r| r.as_str() != Some(repo.as_str()));
                        }
                        said(204, Value::Null)
                    }
                    None => none(),
                }
            }
            (Method::Put, ["teams", id, "members", login]) => {
                let id: u64 = id.parse().ok()?;
                let login = decode(login);
                match self.teams.get_mut(&id) {
                    Some(team) => {
                        let members = team["_members"].as_array_mut()?;
                        if !members.iter().any(|m| m.as_str() == Some(login.as_str())) {
                            members.push(json!(login));
                        }
                        said(204, Value::Null)
                    }
                    None => none(),
                }
            }
            (Method::Delete, ["teams", id, "members", login]) => {
                let id: u64 = id.parse().ok()?;
                let login = decode(login);
                match self.teams.get_mut(&id) {
                    Some(team) => {
                        if let Some(members) = team["_members"].as_array_mut() {
                            members.retain(|m| m.as_str() != Some(login.as_str()));
                        }
                        said(204, Value::Null)
                    }
                    None => none(),
                }
            }
            (Method::Put, ["orgs", org, "actions", "secrets", name]) => {
                let body = body()?;
                let value = body.get("data")?.as_str()?.to_owned();
                // As Forgejo: 201 when the secret is new, 204 when it is updated.
                let created = self
                    .org_secrets
                    .entry(decode(org))
                    .or_default()
                    .insert(decode(name), value)
                    .is_none();
                said(if created { 201 } else { 204 }, Value::Null)
            }
            (Method::Get, ["orgs", org, "actions", "secrets"]) => {
                let items: Vec<Value> = self
                    .org_secrets
                    .get(*org)
                    .map(|secrets| {
                        secrets
                            .keys()
                            .map(|name| json!({"name": name, "created_at": "2026-11-05T00:00:00Z"}))
                            .collect()
                    })
                    .unwrap_or_default();
                let (items, headers) = page_of(items, query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            _ => None,
        }
    }
}
