//! The writes of `FakeForgejo` for the repository objects (hooks, deploy keys, branch protections) and the reads
//! that go with them: a hook or key made by hand is stored as the forge writes it (with an `id`), an edit keeps what
//! the edit does not name (a hook's type; a protection's other fields), and like Forgejo an edit of a branch
//! protection without `enable_push` does not apply the whitelist fields.
use crate::http::{Method, Request, Response};
use crate::testing::{answer, full_name, State};
use serde_json::{json, Value};

/// The whitelist fields an edit of a branch protection sends only with `enable_push` (Forgejo's behaviour, seen
/// 2026-11-16 on a live rule: an edit without it is answered and the whitelist fields are not applied).
const WHITELIST_FIELDS: [&str; 6] = [
    "enable_push_whitelist",
    "push_whitelist_deploy_keys",
    "push_whitelist_usernames",
    "push_whitelist_teams",
    "enable_merge_whitelist",
    "merge_whitelist_usernames",
];

impl State {
    pub(crate) fn route_objects(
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
        // Like Forgejo: every write on an archived repository answers 423 (already routed for the topics); the
        // same stands here for hooks, keys and branch protections.
        if request.method != Method::Get
            && matches!(
                segments,
                ["repos", _, _, "hooks" | "keys" | "branch_protections", ..]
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
            (Method::Get, ["repos", owner, name, "hooks"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none();
                }
                said(
                    200,
                    Value::Array(
                        self.hooks
                            .iter()
                            .filter(|(r, _)| *r == full)
                            .map(|(_, v)| v.clone())
                            .collect(),
                    ),
                )
            }
            (Method::Post, ["repos", owner, name, "hooks"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none();
                }
                let body = body()?;
                self.next_id += 1;
                let config = body.get("config").cloned().unwrap_or(json!({}));
                let item = json!({
                    "id": self.next_id,
                    "type": body.get("type").cloned().unwrap_or(Value::Null),
                    "active": body.get("active").cloned().unwrap_or(json!(true)),
                    "events": body.get("events").cloned().unwrap_or(json!([])),
                    "branch_filter": body.get("branch_filter").cloned().unwrap_or(json!("")),
                    "config": {"url": config.get("url").cloned().unwrap_or(Value::Null),
                               "content_type": config.get("content_type").cloned().unwrap_or(Value::Null)},
                    "secret": config.get("secret").cloned().unwrap_or(Value::Null),
                });
                self.hooks.push((full, item.clone()));
                said(201, item)
            }
            (Method::Patch, ["repos", owner, name, "hooks", id]) => {
                let full = format!("{owner}/{name}");
                let body = body()?;
                let found = self.hooks.iter_mut().find(|(r, v)| {
                    *r == full && v["id"].as_u64().is_some_and(|n| n.to_string() == *id)
                });
                match found {
                    Some((_, stored)) => {
                        // What an edit keeps: the type (an edit carries none) and every config field it does not name.
                        if let Some(active) = body.get("active") {
                            stored["active"] = active.clone();
                        }
                        if let Some(events) = body.get("events") {
                            stored["events"] = events.clone();
                        }
                        if let Some(filter) = body.get("branch_filter") {
                            stored["branch_filter"] = filter.clone();
                        }
                        if let Some(config) = body.get("config") {
                            if let Some(url) = config.get("url") {
                                stored["config"]["url"] = url.clone();
                            }
                            if let Some(content_type) = config.get("content_type") {
                                stored["config"]["content_type"] = content_type.clone();
                            }
                            if let Some(secret) = config.get("secret") {
                                stored["secret"] = secret.clone();
                            }
                        }
                        said(200, stored.clone())
                    }
                    None => none(),
                }
            }
            (Method::Delete, ["repos", owner, name, "hooks", id]) => {
                let full = format!("{owner}/{name}");
                let before = self.hooks.len();
                self.hooks.retain(|(r, v)| {
                    !(*r == full && v["id"].as_u64().is_some_and(|n| n.to_string() == *id))
                });
                if self.hooks.len() == before {
                    none()
                } else {
                    said(204, Value::Null)
                }
            }
            (Method::Get, ["repos", owner, name, "keys"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none();
                }
                said(
                    200,
                    Value::Array(
                        self.keys
                            .iter()
                            .filter(|(r, _)| *r == full)
                            .map(|(_, v)| v.clone())
                            .collect(),
                    ),
                )
            }
            (Method::Post, ["repos", owner, name, "keys"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none();
                }
                let body = body()?;
                self.next_id += 1;
                let mut item = body.clone();
                item["id"] = json!(self.next_id);
                // the stored key is what would change the login the admin sees: keep the same fields
                self.keys.push((full, item.clone()));
                said(201, item)
            }
            (Method::Delete, ["repos", owner, name, "keys", id]) => {
                let full = format!("{owner}/{name}");
                let before = self.keys.len();
                self.keys.retain(|(r, v)| {
                    !(*r == full && v["id"].as_u64().is_some_and(|n| n.to_string() == *id))
                });
                if self.keys.len() == before {
                    none()
                } else {
                    said(204, Value::Null)
                }
            }
            (Method::Post, ["repos", owner, name, "branch_protections"]) => {
                let full = format!("{owner}/{name}");
                if !self.repos.iter().any(|r| full_name(r) == full) {
                    return none();
                }
                let body = body()?;
                let rule_name = body["rule_name"].as_str()?.to_owned();
                let mut stored = json!({"branch_name": rule_name.clone(), "rule_name": rule_name.clone(),
                                        "enable_push_whitelist": false, "require_signed_commits": false});
                for (k, v) in body.as_object()? {
                    stored[k] = v.clone();
                }
                // a rule the fake already holds under this name is replaced by the created one
                self.protections
                    .retain(|(r, v)| !(*r == full && v["rule_name"] == rule_name.as_str()));
                self.protections.push((full, stored.clone()));
                said(201, stored)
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
                        let has_push = body.get("enable_push").is_some();
                        for (k, v) in body.as_object()? {
                            // Forgejo ignores the whitelist fields of an edit that does not carry enable_push.
                            if !has_push && WHITELIST_FIELDS.contains(&k.as_str()) {
                                continue;
                            }
                            stored[k] = v.clone();
                        }
                        said(200, stored.clone())
                    }
                    None => none(),
                }
            }
            (Method::Delete, ["repos", owner, name, "branch_protections", rule]) => {
                let full = format!("{owner}/{name}");
                let rule = crate::url::decode(rule);
                let before = self.protections.len();
                self.protections
                    .retain(|(r, v)| !(*r == full && v["rule_name"] == rule.as_str()));
                if self.protections.len() == before {
                    none()
                } else {
                    said(204, Value::Null)
                }
            }
            _ => None,
        }
    }
}
