//! The global routes of `FakeForgejo` (feature `testing`): the system hooks of `/admin/hooks` and the OAuth2
//! applications of `/user/applications/oauth2`, as stored state answering like the forge: a hook made without
//! `config.is_system_webhook` is a default webhook the listing never shows, and configured event types may be
//! dropped on the way in.
use crate::http::{Method, Request, Response};
use crate::testing::{answer, paged, State};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn shown(mut hook: Value) -> Value {
    if let Some(o) = hook.as_object_mut() {
        o.remove("_system");
    }
    hook
}

impl State {
    pub(crate) fn route_global(
        &mut self,
        request: &Request,
        path: &str,
        query: &BTreeMap<String, String>,
    ) -> Option<Response> {
        let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
        let said = |status: u16, body: Value| Some(answer(request, status, vec![], body));
        let body = || -> Option<Value> { serde_json::from_slice(request.body.as_deref()?).ok() };
        let kept = |events: &Value| -> Option<Vec<Value>> {
            events.as_array().map(|list| {
                list.iter()
                    .filter(|e| {
                        !self
                            .drop_event_types
                            .contains(&e.as_str().unwrap_or_default().to_owned())
                    })
                    .cloned()
                    .collect()
            })
        };
        let ignored = self.ignoring.iter().any(|p| path.starts_with(p.as_str()));
        match (request.method, segments.as_slice()) {
            (Method::Get, ["user", "applications", "oauth2"]) => {
                let (items, headers) = paged(self.oauth2_applications.clone(), query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Post, ["user", "applications", "oauth2"]) => {
                if ignored {
                    return said(201, json!({}));
                }
                let body = body()?;
                self.next_id += 1;
                let mut item =
                    json!({"id": self.next_id, "client_id": format!("client-{}", self.next_id)});
                for (k, v) in body.as_object()? {
                    item[k] = v.clone();
                }
                self.oauth2_applications.push(item.clone());
                item["client_secret"] = json!("never-kept");
                said(201, item)
            }
            (Method::Patch, ["user", "applications", "oauth2", id]) => {
                if ignored {
                    return said(200, json!({}));
                }
                let body = body()?;
                let id: u64 = id.parse().ok()?;
                let item = self
                    .oauth2_applications
                    .iter_mut()
                    .find(|a| a["id"] == id)?;
                for (k, v) in body.as_object()? {
                    item[k] = v.clone();
                }
                said(200, item.clone())
            }
            (Method::Get, ["admin", "hooks"]) => {
                let system: Vec<Value> = self
                    .system_hooks
                    .iter()
                    .filter(|h| h["_system"] == true)
                    .map(|h| shown(h.clone()))
                    .collect();
                let (items, headers) = paged(system, query, request);
                Some(answer(request, 200, headers, Value::Array(items)))
            }
            (Method::Get, ["admin", "hooks", id]) => {
                let id: u64 = id.parse().ok()?;
                match self.system_hooks.iter().find(|h| h["id"] == id) {
                    Some(found) => said(200, shown(found.clone())),
                    None => said(
                        404,
                        json!({"message": "not found", "url": "https://forge.example/api/swagger"}),
                    ),
                }
            }
            (Method::Post, ["admin", "hooks"]) => {
                if ignored {
                    return said(201, json!({}));
                }
                let body = body()?;
                self.next_id += 1;
                let config = body.get("config")?;
                let item = json!({
                    "id": self.next_id,
                    "type": body.get("type").cloned().unwrap_or(Value::Null),
                    "active": body.get("active").cloned().unwrap_or(Value::Null),
                    "events": json!(kept(body.get("events")?)?),
                    "branch_filter": body.get("branch_filter").cloned().unwrap_or(Value::Null),
                    "config": {
                        "url": config.get("url").cloned().unwrap_or(Value::Null),
                        "content_type": config.get("content_type").cloned().unwrap_or(Value::Null)
                    },
                    "secret": config.get("secret").cloned().unwrap_or(Value::Null),
                    "_system": config.get("is_system_webhook") == Some(&json!("true"))
                });
                self.system_hooks.push(item.clone());
                said(201, shown(item))
            }
            (Method::Patch, ["admin", "hooks", id]) => {
                if ignored {
                    return said(200, json!({}));
                }
                let body = body()?;
                if body.as_object().is_some_and(|o| o.contains_key("type")) {
                    return said(
                        422,
                        json!({"message": "a system hook cannot change its type"}),
                    );
                }
                let id: u64 = id.parse().ok()?;
                let config = body.get("config")?;
                let events = kept(body.get("events")?)?;
                let item = self.system_hooks.iter_mut().find(|h| h["id"] == id)?;
                item["active"] = body.get("active").cloned().unwrap_or(Value::Null);
                item["events"] = json!(events);
                item["branch_filter"] = body.get("branch_filter").cloned().unwrap_or(Value::Null);
                item["secret"] = config.get("secret").cloned().unwrap_or(Value::Null);
                item["config"]["url"] = config.get("url").cloned().unwrap_or(Value::Null);
                item["config"]["content_type"] =
                    config.get("content_type").cloned().unwrap_or(Value::Null);
                said(200, shown(item.clone()))
            }
            _ => None,
        }
    }
}
