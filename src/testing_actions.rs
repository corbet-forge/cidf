//! The Actions routes of `FakeForgejo`: runs (listed with the forge's filters and paging, read by id), the jobs of a run,
//! a job's log, cancelling a run, re-running a job and dispatching a workflow. A listing asked without `page` answers the whole table,
//! as Forgejo does, and states `total_count` instead of a `Link` header.
use crate::http::{Method, Request, Response};
use crate::testing::{answer, State};
use serde_json::{json, Value};
use std::collections::BTreeMap;

impl State {
    pub(crate) fn route_actions(
        &mut self,
        request: &Request,
        segments: &[&str],
        query: &BTreeMap<String, String>,
    ) -> Option<Response> {
        let ["repos", owner, name, "actions", rest @ ..] = segments else {
            return None;
        };
        let repo = format!("{owner}/{name}");
        let said = |status: u16, body: Value| Some(answer(request, status, vec![], body));
        let none = |what: &str| {
            said(
                404,
                json!({"message": format!("{what}: resource does not exist"), "url": "https://forge.example/api/swagger"}),
            )
        };
        let id_of = |s: &str| s.parse::<u64>().ok();
        match (request.method, rest) {
            (Method::Get, ["runs"]) => {
                let matching: Vec<Value> = self
                    .runs
                    .iter()
                    .filter(|(r, v)| {
                        *r == repo
                            && query
                                .get("head_sha")
                                .is_none_or(|s| v["commit_sha"].as_str() == Some(s))
                            && query
                                .get("status")
                                .is_none_or(|s| v["status"].as_str() == Some(s))
                            && query
                                .get("workflow_id")
                                .is_none_or(|s| v["workflow_id"].as_str() == Some(s))
                    })
                    .map(|(_, v)| v.clone())
                    .collect();
                let total = matching.len();
                let shown = match query.get("page") {
                    None => matching,
                    Some(page) => {
                        let page: usize = page.parse().ok().filter(|p| *p > 0).unwrap_or(1);
                        let limit: usize = query
                            .get("limit")
                            .and_then(|l| l.parse().ok())
                            .filter(|l| *l > 0)
                            .unwrap_or(30);
                        matching
                            .into_iter()
                            .skip((page - 1) * limit)
                            .take(limit)
                            .collect()
                    }
                };
                said(200, json!({"workflow_runs": shown, "total_count": total}))
            }
            (Method::Get, ["runs", id]) => {
                let id = id_of(id)?;
                match self.runs.iter().find(|(r, v)| *r == repo && v["id"] == id) {
                    Some((_, run)) => said(200, run.clone()),
                    None => none(&format!("run with id {id}")),
                }
            }
            (Method::Get, ["runs", id, "jobs"]) => {
                let id = id_of(id)?;
                if !self.runs.iter().any(|(r, v)| *r == repo && v["id"] == id) {
                    return none(&format!("run with id {id}"));
                }
                let jobs: Vec<Value> = self
                    .jobs
                    .iter()
                    .filter(|(r, v)| *r == repo && v["run_id"] == id)
                    .map(|(_, v)| v.clone())
                    .collect();
                said(200, Value::Array(jobs))
            }
            (Method::Get, ["jobs", id, "logs"]) => {
                let id = id_of(id)?;
                match self.logs.get(&(repo, id)) {
                    Some(text) => Some(Response {
                        status: 200,
                        headers: vec![("content-type".into(), "text/plain; charset=utf-8".into())],
                        body: text.clone().into_bytes(),
                        url: request.url.clone(),
                    }),
                    None => none(&format!("run job with id {id}")),
                }
            }
            (Method::Post, ["runs", id, "cancel"]) => {
                let id = id_of(id)?;
                match self
                    .runs
                    .iter_mut()
                    .find(|(r, v)| *r == repo && v["id"] == id)
                {
                    Some((_, run)) => {
                        let finished = matches!(
                            run["status"].as_str(),
                            Some("success" | "failure" | "error" | "cancelled" | "skipped")
                        );
                        if finished {
                            return said(
                                400,
                                json!({"message": "the run has ended", "url": "https://forge.example/api/swagger"}),
                            );
                        }
                        run["status"] = json!("cancelled");
                        Some(answer(request, 200, vec![], json!({})))
                    }
                    None => none(&format!("run with id {id}")),
                }
            }
            (Method::Post, ["jobs", id, "rerun"]) => {
                let id = id_of(id)?;
                match self.jobs.iter().find(|(r, v)| *r == repo && v["id"] == id) {
                    Some(_) => Some(answer(request, 204, vec![], json!({}))),
                    None => none(&format!("run job with id {id}")),
                }
            }
            (Method::Post, ["workflows", _, "dispatches"]) => Some(Response {
                status: 204,
                headers: vec![],
                body: Vec::new(),
                url: request.url.clone(),
            }),
            _ => None,
        }
    }
}
