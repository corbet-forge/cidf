//! The Forgejo and Gitea driver of the Actions operations of [`Face`](crate::Face): runs, their jobs and logs, dispatching
//! a workflow, cancelling a run and re-running a job (`/api/v1/repos/{owner}/{repo}/actions/...`).
use crate::actions::{job_from, run_from, Job, NewDispatch, Run, RunFilter};
use crate::forgejo::{check_sha, paged, Forgejo};
use crate::http::{Method, Response};
use crate::model::{Page, PageRequest, RepoId};
use crate::rest::{self, repo_path, Rest};
use crate::step::Step;
use crate::url::encode;
use crate::{Error, Result};
use serde_json::{json, Map, Value};

/// The most pages of runs `all_runs` reads (50 a page): 1000 runs. More is an error, not a cut list.
const RUN_PAGES: u32 = 20;

/// The statuses a write of the Actions interface answers with when it was done.
const WRITTEN: &[u16] = &[200, 201, 202, 204];

/// Whether a listing has a page after this one: told by the forge (a `Link` header, or the `total_count` it states) or
/// only guessed from a full page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum More {
    Yes,
    No,
    Maybe,
}

/// The path of a listing of runs below `/api/v1`, with the filter and the mandatory page and limit. The forge applies
/// `limit` only together with `page` and answers the whole table of runs for a request without them.
fn runs_path(repo: &RepoId, filter: &RunFilter, page: PageRequest) -> Result<String> {
    let mut query = Vec::new();
    if let Some(commit) = &filter.commit {
        check_sha(commit)?;
        query.push(format!("head_sha={commit}"));
    }
    if let Some(status) = &filter.status {
        query.push(format!("status={}", encode(status.as_str())));
    }
    if let Some(workflow) = &filter.workflow {
        if workflow.is_empty() {
            return Err(Error::Invalid("a workflow filter without a name".into()));
        }
        query.push(format!("workflow_id={}", encode(workflow)));
    }
    if page.page == 0 || page.per_page == 0 {
        return Err(Error::Invalid("a page and a limit start at 1".into()));
    }
    let base = format!("/repos/{}/actions/runs", repo_path(repo));
    let base = if query.is_empty() {
        base
    } else {
        format!("{base}?{}", query.join("&"))
    };
    Ok(paged(&base, page))
}

fn read_runs(answer: Response, asked: PageRequest) -> Result<(Vec<Run>, More)> {
    let has_link = answer.header("link").is_some();
    let link_next = answer.next_link().is_some();
    let value = rest::json(answer, &[200])?;
    let items = value
        .get("workflow_runs")
        .ok_or_else(|| Error::Answer("a listing without workflow_runs".into()))?
        .as_array()
        .ok_or_else(|| Error::Answer("workflow_runs is not a list".into()))?
        .iter()
        .map(run_from)
        .collect::<Result<Vec<Run>>>()?;
    let total = value.get("total_count").and_then(Value::as_u64);
    let seen = u64::from(asked.page) * u64::from(asked.per_page);
    let more = if items.is_empty() {
        More::No
    } else if has_link {
        if link_next {
            More::Yes
        } else {
            More::No
        }
    } else if let Some(total) = total {
        if seen < total {
            More::Yes
        } else {
            More::No
        }
    } else if items.len() as u32 >= asked.per_page {
        More::Maybe
    } else {
        More::No
    };
    Ok((items, more))
}

fn all_from(
    rest: Rest,
    repo: RepoId,
    filter: RunFilter,
    page: PageRequest,
    mut all: Vec<Run>,
) -> Step<Vec<Run>> {
    // Past the last page read, one more page is asked only to tell "exactly the bound" from "more": it must be empty.
    let probe = page.page > RUN_PAGES;
    let path = match runs_path(&repo, &filter, page) {
        Ok(path) => path,
        Err(error) => return Step::fail(error),
    };
    let too_many = move || {
        Error::Answer(format!(
            "more than {} workflow runs match",
            RUN_PAGES * page.per_page
        ))
    };
    Step::send(rest.get(&path), move |answer| {
        read_runs(answer, page).map(Step::done)
    })
    .and_then(move |(items, more)| {
        // A forge may answer a page past the end with the last page again: a page whose runs were all read already ends
        // the listing, and its runs are not added a second time.
        let fresh: Vec<Run> = items
            .into_iter()
            .filter(|run| all.iter().all(|seen| seen.id != run.id))
            .collect();
        if fresh.is_empty() {
            return Step::done(all);
        }
        // Past the bound, a page with runs not read before means there are more than the bound.
        if probe {
            return Step::fail(too_many());
        }
        all.extend(fresh);
        let next = PageRequest {
            page: page.page + 1,
            per_page: page.per_page,
        };
        match more {
            More::No => Step::done(all),
            More::Yes if page.page >= RUN_PAGES => Step::fail(too_many()),
            More::Yes | More::Maybe => all_from(rest, repo, filter, next, all),
        }
    })
}

impl Forgejo {
    pub(crate) fn action_runs(
        &self,
        repo: &RepoId,
        filter: &RunFilter,
        page: PageRequest,
    ) -> Step<Page<Run>> {
        let path = match runs_path(repo, filter, page) {
            Ok(path) => path,
            Err(error) => return Step::fail(error),
        };
        Step::send(self.rest.get(&path), move |answer| {
            let (items, more) = read_runs(answer, page)?;
            let next = (more != More::No).then_some(PageRequest {
                page: page.page + 1,
                per_page: page.per_page,
            });
            Ok(Step::done(Page { items, next }))
        })
    }

    pub(crate) fn action_all_runs(&self, repo: &RepoId, filter: &RunFilter) -> Step<Vec<Run>> {
        all_from(
            self.rest.clone(),
            repo.clone(),
            filter.clone(),
            PageRequest::first(50),
            Vec::new(),
        )
    }

    pub(crate) fn action_run(&self, repo: &RepoId, id: u64) -> Step<Option<Run>> {
        Step::send(
            self.rest
                .get(&format!("/repos/{}/actions/runs/{id}", repo_path(repo))),
            |answer| {
                rest::optional(answer)?
                    .map(|v| run_from(&v))
                    .transpose()
                    .map(Step::done)
            },
        )
    }

    pub(crate) fn action_jobs(&self, repo: &RepoId, run: u64) -> Step<Option<Vec<Job>>> {
        Step::send(
            self.rest.get(&format!(
                "/repos/{}/actions/runs/{run}/jobs",
                repo_path(repo)
            )),
            |answer| {
                let Some(value) = rest::optional(answer)? else {
                    return Ok(Step::done(None));
                };
                // Forgejo answers the jobs as a bare list; Gitea wraps it in `{"jobs": [...]}`.
                let list = match &value {
                    Value::Array(list) => list,
                    other => other
                        .get("jobs")
                        .and_then(Value::as_array)
                        .ok_or_else(|| Error::Answer("the jobs are not a list".into()))?,
                };
                list.iter()
                    .map(job_from)
                    .collect::<Result<Vec<Job>>>()
                    .map(|jobs| Step::done(Some(jobs)))
            },
        )
    }

    pub(crate) fn action_job_log(&self, repo: &RepoId, job: u64) -> Step<Option<Vec<u8>>> {
        // The log is plain text: no JSON preference, as for any client that names none.
        let request = self.rest.send(
            Method::Get,
            &format!("/repos/{}/actions/jobs/{job}/logs", repo_path(repo)),
            None,
            Some("*/*"),
        );
        Step::send(request, |answer| match answer.status {
            200 => Ok(Step::done(Some(answer.body))),
            404 => Ok(Step::done(None)),
            _ => Err(rest::failure(&answer)),
        })
    }

    pub(crate) fn action_dispatch(&self, repo: &RepoId, dispatch: &NewDispatch) -> Step<()> {
        if dispatch.workflow.is_empty() || dispatch.git_ref.is_empty() {
            return Step::fail(Error::Invalid(
                "a dispatch needs a workflow and a ref".into(),
            ));
        }
        let mut body = Map::new();
        body.insert("ref".into(), json!(dispatch.git_ref));
        if !dispatch.inputs.is_empty() {
            let inputs: Map<String, Value> = dispatch
                .inputs
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            body.insert("inputs".into(), Value::Object(inputs));
        }
        let request = self.rest.send(
            Method::Post,
            &format!(
                "/repos/{}/actions/workflows/{}/dispatches",
                repo_path(repo),
                encode(&dispatch.workflow)
            ),
            Some(&Value::Object(body)),
            None,
        );
        Step::send(request, |answer| {
            if WRITTEN.contains(&answer.status) {
                Ok(Step::done(()))
            } else {
                Err(rest::failure(&answer))
            }
        })
    }

    pub(crate) fn action_cancel(&self, repo: &RepoId, id: u64) -> Step<bool> {
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/actions/runs/{id}/cancel", repo_path(repo)),
            None,
            None,
        );
        Step::send(request, |answer| match answer.status {
            s if WRITTEN.contains(&s) => Ok(Step::done(true)),
            404 => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }

    pub(crate) fn action_rerun(&self, repo: &RepoId, job: u64) -> Step<bool> {
        let request = self.rest.send(
            Method::Post,
            &format!("/repos/{}/actions/jobs/{job}/rerun", repo_path(repo)),
            None,
            None,
        );
        Step::send(request, |answer| match answer.status {
            s if (200..300).contains(&s) => Ok(Step::done(true)),
            404 => Ok(Step::done(false)),
            _ => Err(rest::failure(&answer)),
        })
    }
}
