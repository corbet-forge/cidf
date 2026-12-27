//! The Actions operations of the Forgejo face: the exact requests, how the answers are read, every refusal, the paging
//! bound, and the in-memory fake's routes. The fixtures in `tests/data` are synthetic copies of the shapes the forge
//! answers with.
use cidf::http::{Http, Method, Request, Response};
use cidf::testing::FakeForgejo;
use cidf::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const TOKEN: &str = "t0k";
const API: &str = "https://f.example/api/v1/repos/team/tool";
const RUN_FIXTURE: &str = include_str!("data/actions-run.json");
const JOBS_FIXTURE: &str = include_str!("data/actions-jobs.json");

/// A host that checks each request against a script, answers from it and records what it saw.
#[derive(Default)]
struct Script {
    expected: Mutex<VecDeque<(Request, Response)>>,
    seen: Mutex<Vec<Request>>,
}

fn response(status: u16, headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> Response {
    Response {
        status,
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        body: body.into(),
        url: String::new(),
    }
}

impl Script {
    fn expect(self, request: Request, response: Response) -> Self {
        self.expected.lock().unwrap().push_back((request, response));
        self
    }

    fn expect_json(self, request: Request, status: u16, body: Value) -> Self {
        self.expect(request, response(status, &[], body.to_string()))
    }

    fn assert_finished(&self) {
        assert!(
            self.expected.lock().unwrap().is_empty(),
            "scripted exchanges left unused"
        );
    }
}

impl Http for Script {
    fn send(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push(request.clone());
        let (expected, canned) = self
            .expected
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| Error::Answer(format!("unexpected request: {request:?}")))?;
        assert_eq!(request, &expected, "the face's request");
        Ok(canned)
    }
}

/// Answers every request with one status and body, and records them.
struct Always(Response, Mutex<Vec<Request>>);

impl Always {
    fn new(status: u16, body: &str) -> Self {
        Self(response(status, &[], body), Mutex::new(Vec::new()))
    }
}

impl Http for Always {
    fn send(&self, request: &Request) -> Result<Response> {
        self.1.lock().unwrap().push(request.clone());
        Ok(self.0.clone())
    }
}

fn repo() -> RepoId {
    RepoId::new("team", "tool")
}

fn forgejo() -> Box<dyn Face> {
    face(
        Forge::new(Kind::Forgejo, "https://f.example").unwrap(),
        Some(Token::new(TOKEN)),
    )
}

fn get(path_and_query: &str) -> Request {
    Request::new(Method::Get, format!("{API}{path_and_query}"))
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {TOKEN}"))
}

fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

fn run_json(id: u64, workflow: &str, status: &str, git_ref: &str, commit: &str) -> Value {
    let mut v: Value = serde_json::from_str(RUN_FIXTURE).unwrap();
    v["id"] = json!(id);
    v["workflow_id"] = json!(workflow);
    v["status"] = json!(status);
    v["prettyref"] = json!(git_ref);
    v["commit_sha"] = json!(commit);
    v
}

fn listing(runs: Vec<Value>, total: u64) -> Value {
    json!({"workflow_runs": runs, "total_count": total})
}

fn runs_of(n: u64, from: u64) -> Vec<Value> {
    (0..n)
        .map(|i| run_json(from + i, "ci.yml", "success", "main", &sha('a')))
        .collect()
}

#[test]
fn a_run_is_read_from_the_forges_shape() {
    let run = run_from_fixture();
    assert_eq!(run.id, 4242);
    assert_eq!(run.workflow, "ci.yml");
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.git_ref, "queue-batch/1-1");
    assert_eq!(run.commit, sha('a'));
    assert_eq!(run.event, "workflow_dispatch");
    assert_eq!(run.number, 57);
    assert_eq!(run.web_url, "https://f.example/team/tool/actions/runs/57");
    assert_eq!(run.created, "2026-01-02T03:04:00Z");
    assert_eq!(run.updated, "2026-01-02T03:04:06Z");
    assert_eq!(
        run.payload_ref().as_deref(),
        Some("refs/heads/queue-batch/1-1")
    );
}

fn run_from_fixture() -> Run {
    let script =
        Script::default().expect(get("/actions/runs/4242"), response(200, &[], RUN_FIXTURE));
    drive(&script, forgejo().run(&repo(), 4242))
        .unwrap()
        .unwrap()
}

#[test]
fn the_payload_ref_is_none_when_the_payload_says_none() {
    let mut run = run_from_fixture();
    for payload in ["", "not json", "{}", "{\"ref\": 4}", "[]"] {
        run.event_payload = payload.into();
        assert_eq!(run.payload_ref(), None, "{payload}");
    }
}

#[test]
fn both_words_for_what_started_a_run_are_read_apart() {
    // a dispatched run: the forge leaves `event` empty and names it in `trigger_event` alone
    let mut v = run_json(1, "ci.yml", "success", "main", &sha('b'));
    v["event"] = json!("");
    v["trigger_event"] = json!("workflow_dispatch");
    let script = Script::default().expect_json(get("/actions/runs/1"), 200, v);
    let run = drive(&script, forgejo().run(&repo(), 1)).unwrap().unwrap();
    assert_eq!(
        (run.event.as_str(), run.trigger_event.as_str()),
        ("", "workflow_dispatch")
    );
    let mut v = run_json(1, "ci.yml", "success", "main", &sha('b'));
    v.as_object_mut().unwrap().remove("trigger_event");
    let script = Script::default().expect_json(get("/actions/runs/1"), 200, v);
    let run = drive(&script, forgejo().run(&repo(), 1)).unwrap().unwrap();
    assert_eq!(run.trigger_event, "");
}

#[test]
fn a_run_without_a_ref_or_event_is_still_read() {
    let mut v = run_json(1, "ci.yml", "success", "main", &sha('b'));
    v.as_object_mut().unwrap().remove("prettyref");
    v.as_object_mut().unwrap().remove("event");
    v.as_object_mut().unwrap().remove("event_payload");
    v["head_branch"] = json!("topic");
    let script = Script::default().expect_json(get("/actions/runs/1"), 200, v);
    let run = drive(&script, forgejo().run(&repo(), 1)).unwrap().unwrap();
    assert_eq!((run.git_ref.as_str(), run.event.as_str()), ("topic", ""));
    assert_eq!(run.payload_ref(), None);
}

#[test]
fn an_empty_prettyref_is_the_ref_and_head_branch_stands_in_only_for_an_absent_one() {
    // the forge says "no ref" with an empty text: head_branch must not turn it into a ref
    let mut v = run_json(1, "ci.yml", "success", "main", &sha('b'));
    v["prettyref"] = json!("");
    v["head_branch"] = json!("queue-batch/1-1");
    let script = Script::default().expect_json(get("/actions/runs/1"), 200, v);
    let run = drive(&script, forgejo().run(&repo(), 1)).unwrap().unwrap();
    assert_eq!(run.git_ref, "");
    // a null prettyref counts as absent
    let mut v = run_json(1, "ci.yml", "success", "main", &sha('b'));
    v["prettyref"] = Value::Null;
    v["head_branch"] = json!("topic");
    let script = Script::default().expect_json(get("/actions/runs/1"), 200, v);
    let run = drive(&script, forgejo().run(&repo(), 1)).unwrap().unwrap();
    assert_eq!(run.git_ref, "topic");
}

#[test]
fn the_head_sha_of_a_run_is_taken_when_the_forge_says_no_commit_sha() {
    let mut v = run_json(1, "ci.yml", "success", "main", &sha('b'));
    v.as_object_mut().unwrap().remove("commit_sha");
    v["head_sha"] = json!(sha('c'));
    let script = Script::default().expect_json(get("/actions/runs/1"), 200, v);
    let run = drive(&script, forgejo().run(&repo(), 1)).unwrap().unwrap();
    assert_eq!(run.commit, sha('c'));
}

#[test]
fn a_status_word_nobody_knows_is_kept_and_is_not_finished() {
    for (word, finished) in [
        ("success", true),
        ("failure", true),
        ("error", true),
        ("cancelled", true),
        ("skipped", true),
        ("waiting", false),
        ("running", false),
        ("blocked", false),
        ("unknown", false),
        ("paused", false),
    ] {
        let status = RunStatus::from_word(word);
        assert_eq!(status.as_str(), word);
        assert_eq!(status.is_finished(), finished, "{word}");
    }
    assert_eq!(
        RunStatus::from_word("paused"),
        RunStatus::Other("paused".into())
    );
}

#[test]
fn runs_ask_for_a_page_and_a_limit_and_the_filters_in_the_forges_words() {
    let commit = sha('a');
    let script = Script::default()
        .expect_json(
            get(&format!(
                "/actions/runs?head_sha={commit}&page=1&limit=50"
            )),
            200,
            listing(vec![], 0),
        )
        .expect_json(
            get("/actions/runs?status=running&page=1&limit=50"),
            200,
            listing(vec![], 0),
        )
        .expect_json(
            get("/actions/runs?workflow_id=ci.yml&page=2&limit=10"),
            200,
            listing(vec![], 0),
        )
        .expect_json(
            get(&format!(
                "/actions/runs?head_sha={commit}&status=waiting&workflow_id=queue.yml&page=1&limit=5"
            )),
            200,
            listing(vec![], 0),
        )
        .expect_json(
            get("/actions/runs?page=1&limit=50"),
            200,
            listing(vec![], 0),
        );
    let f = forgejo();
    let nothing = RunFilter::default();
    let by_commit = RunFilter {
        commit: Some(commit.clone()),
        ..nothing.clone()
    };
    let running = RunFilter {
        status: Some(RunStatus::Running),
        ..nothing.clone()
    };
    let workflow = RunFilter {
        workflow: Some("ci.yml".into()),
        ..nothing.clone()
    };
    let all_three = RunFilter {
        commit: Some(commit),
        status: Some(RunStatus::Waiting),
        workflow: Some("queue.yml".into()),
    };
    drive(&script, f.runs(&repo(), &by_commit, PageRequest::first(50))).unwrap();
    drive(&script, f.runs(&repo(), &running, PageRequest::first(50))).unwrap();
    let second = PageRequest {
        page: 2,
        per_page: 10,
    };
    drive(&script, f.runs(&repo(), &workflow, second)).unwrap();
    drive(&script, f.runs(&repo(), &all_three, PageRequest::first(5))).unwrap();
    drive(&script, f.runs(&repo(), &nothing, PageRequest::first(50))).unwrap();
    script.assert_finished();
}

#[test]
fn a_filter_the_forge_cannot_take_sends_nothing() {
    let http = Always::new(200, "{}");
    let f = forgejo();
    for filter in [
        RunFilter {
            commit: Some("abc".into()),
            ..RunFilter::default()
        },
        RunFilter {
            commit: Some(format!("{}z", "a".repeat(39))),
            ..RunFilter::default()
        },
        RunFilter {
            workflow: Some(String::new()),
            ..RunFilter::default()
        },
    ] {
        assert!(
            drive(&http, f.runs(&repo(), &filter, PageRequest::first(50))).is_err(),
            "{filter:?}"
        );
        assert!(drive(&http, f.all_runs(&repo(), &filter)).is_err());
    }
    for page in [
        PageRequest {
            page: 0,
            per_page: 50,
        },
        PageRequest {
            page: 1,
            per_page: 0,
        },
    ] {
        assert!(matches!(
            drive(&http, f.runs(&repo(), &RunFilter::default(), page)),
            Err(Error::Invalid(_))
        ));
    }
    assert!(http.1.lock().unwrap().is_empty());
}

#[test]
fn a_listing_is_read_in_order_with_its_fields() {
    let script = Script::default().expect_json(
        get("/actions/runs?page=1&limit=50"),
        200,
        listing(
            vec![
                run_json(3, "ci.yml", "failure", "main", &sha('a')),
                run_json(2, "render-fresh.yml", "success", "main", &sha('a')),
            ],
            2,
        ),
    );
    let page = drive(
        &script,
        forgejo().runs(&repo(), &RunFilter::default(), PageRequest::first(50)),
    )
    .unwrap();
    assert_eq!(page.next, None);
    let seen: Vec<(u64, &str, RunStatus)> = page
        .items
        .iter()
        .map(|r| (r.id, r.workflow.as_str(), r.status.clone()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (3, "ci.yml", RunStatus::Failure),
            (2, "render-fresh.yml", RunStatus::Success)
        ]
    );
}

#[test]
fn the_next_page_is_told_by_the_link_the_total_or_a_full_page() {
    let f = forgejo();
    let page1 = PageRequest::first(2);
    let first = |headers: &[(&str, &str)], body: Value| {
        let script = Script::default().expect(
            get("/actions/runs?page=1&limit=2"),
            response(200, headers, body.to_string()),
        );
        drive(&script, f.runs(&repo(), &RunFilter::default(), page1))
            .unwrap()
            .next
    };
    let two = || runs_of(2, 10);
    let next = Some(PageRequest {
        page: 2,
        per_page: 2,
    });
    // a Link header decides, whatever the total says
    assert_eq!(
        first(
            &[("link", "<https://f.example/x?page=2>; rel=\"next\"")],
            listing(two(), 2)
        ),
        next
    );
    assert_eq!(
        first(
            &[("link", "<https://f.example/x?page=1>; rel=\"prev\"")],
            listing(two(), 9)
        ),
        None
    );
    // the total the forge states decides without a Link header: exactly full is the last page
    assert_eq!(first(&[], listing(two(), 3)), next);
    assert_eq!(first(&[], listing(two(), 2)), None);
    // neither: a full page may have another, a short one has not
    assert_eq!(first(&[], json!({"workflow_runs": two()})), next);
    assert_eq!(first(&[], json!({"workflow_runs": runs_of(1, 10)})), None);
    // an empty page ends the listing whatever the total says
    assert_eq!(first(&[], listing(vec![], 40)), None);
}

fn all_runs_script(pages: u32, total: Option<u64>, probe: Option<usize>) -> Script {
    // `pages` full pages of 50, then (when asked) one more page of `probe` runs
    let mut script = Script::default();
    for p in 1..=pages {
        let body = match total {
            Some(t) => listing(runs_of(50, u64::from(p) * 100), t),
            None => json!({"workflow_runs": runs_of(50, u64::from(p) * 100)}),
        };
        script = script.expect_json(get(&format!("/actions/runs?page={p}&limit=50")), 200, body);
    }
    if let Some(n) = probe {
        let body = match total {
            Some(t) => listing(runs_of(n as u64, 9000), t),
            None => json!({"workflow_runs": runs_of(n as u64, 9000)}),
        };
        script = script.expect_json(
            get(&format!("/actions/runs?page={}&limit=50", pages + 1)),
            200,
            body,
        );
    }
    script
}

#[test]
fn all_runs_follow_the_pages_until_the_last() {
    let script = Script::default()
        .expect_json(
            get("/actions/runs?page=1&limit=50"),
            200,
            listing(runs_of(50, 100), 60),
        )
        .expect_json(
            get("/actions/runs?page=2&limit=50"),
            200,
            listing(runs_of(10, 200), 60),
        );
    let all = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default())).unwrap();
    assert_eq!(all.len(), 60);
    assert_eq!((all[0].id, all[50].id), (100, 200));
    script.assert_finished();
}

#[test]
fn all_runs_stop_at_exactly_the_bound_when_the_forge_states_the_total() {
    // 20 full pages, total 1000: exactly the bound is a list, with no page asked after the 20th
    let script = all_runs_script(20, Some(1000), None);
    let all = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default())).unwrap();
    assert_eq!(all.len(), 1000);
    script.assert_finished();
    // one more than the bound is an error, found without asking for a 21st page
    let script = all_runs_script(20, Some(1001), None);
    let result = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default()));
    assert!(
        matches!(&result, Err(Error::Answer(m)) if m.contains("more than 1000")),
        "{result:?}"
    );
    script.assert_finished();
}

#[test]
fn all_runs_without_a_total_probe_one_page_past_the_bound() {
    // 20 full pages and an empty 21st: exactly the bound
    let script = all_runs_script(20, None, Some(0));
    let all = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default())).unwrap();
    assert_eq!(all.len(), 1000);
    script.assert_finished();
    // 20 full pages and a non-empty 21st: more than the bound
    let script = all_runs_script(20, None, Some(1));
    let result = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default()));
    assert!(
        matches!(&result, Err(Error::Answer(m)) if m.contains("more than 1000")),
        "{result:?}"
    );
    script.assert_finished();
}

#[test]
fn all_runs_end_when_the_forge_repeats_its_last_page_past_the_end() {
    // a forge that answers any page past the end with the last page again: without a total, a full last page looks
    // like "maybe more", and the page after it is the same page; the listing ends there and holds each run once
    let script = Script::default()
        .expect_json(
            get("/actions/runs?page=1&limit=50"),
            200,
            json!({"workflow_runs": runs_of(50, 100)}),
        )
        .expect_json(
            get("/actions/runs?page=2&limit=50"),
            200,
            json!({"workflow_runs": runs_of(50, 200)}),
        )
        .expect_json(
            get("/actions/runs?page=3&limit=50"),
            200,
            json!({"workflow_runs": runs_of(50, 200)}),
        );
    let all = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default())).unwrap();
    assert_eq!(all.len(), 100);
    script.assert_finished();
    // the same with a Link header that keeps saying "next"
    let next = "<https://f.example/x?page=3>; rel=\"next\"";
    let script = Script::default()
        .expect(
            get("/actions/runs?page=1&limit=50"),
            response(
                200,
                &[("Link", next)],
                json!({"workflow_runs": runs_of(3, 100)}).to_string(),
            ),
        )
        .expect(
            get("/actions/runs?page=2&limit=50"),
            response(
                200,
                &[("Link", next)],
                json!({"workflow_runs": runs_of(3, 100)}).to_string(),
            ),
        );
    let all = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default())).unwrap();
    assert_eq!(all.len(), 3);
    script.assert_finished();
    // past the bound: the probe page is the last page again, which is not "more than the bound"
    let mut repeated = Script::default();
    for p in 1..=20u32 {
        repeated = repeated.expect_json(
            get(&format!("/actions/runs?page={p}&limit=50")),
            200,
            json!({"workflow_runs": runs_of(50, u64::from(p) * 100)}),
        );
    }
    let repeated = repeated.expect_json(
        get("/actions/runs?page=21&limit=50"),
        200,
        json!({"workflow_runs": runs_of(50, 2000)}),
    );
    let all = drive(
        &repeated,
        forgejo().all_runs(&repo(), &RunFilter::default()),
    )
    .unwrap();
    assert_eq!(all.len(), 1000);
    repeated.assert_finished();
}

#[test]
fn all_runs_with_a_link_header_stop_when_there_is_no_next() {
    let next = "<https://f.example/x?page=2>; rel=\"next\"";
    let script = Script::default()
        .expect(
            get("/actions/runs?page=1&limit=50"),
            response(
                200,
                &[("link", next)],
                listing(runs_of(2, 1), 2).to_string(),
            ),
        )
        .expect(
            get("/actions/runs?page=2&limit=50"),
            response(
                200,
                &[("link", "<https://f.example/x?page=1>; rel=\"prev\"")],
                listing(runs_of(1, 5), 3).to_string(),
            ),
        );
    let all = drive(&script, forgejo().all_runs(&repo(), &RunFilter::default())).unwrap();
    assert_eq!(all.len(), 3);
    script.assert_finished();
}

#[test]
fn jobs_are_read_from_a_bare_list_or_from_a_wrapped_one() {
    let bare = Script::default().expect(
        get("/actions/runs/4242/jobs"),
        response(200, &[], JOBS_FIXTURE),
    );
    let jobs = drive(&bare, forgejo().run_jobs(&repo(), 4242))
        .unwrap()
        .unwrap();
    let seen: Vec<(u64, &str, RunStatus)> = jobs
        .iter()
        .map(|j| (j.id, j.name.as_str(), j.status.clone()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (9001, "static-checks", RunStatus::Success),
            (9002, "build", RunStatus::Failure),
            (9003, "ci-verdict", RunStatus::Blocked)
        ]
    );
    assert!(jobs.iter().all(|j| j.run == 4242 && j.attempt == Some(1)));
    // The labels of `runs-on`, in the forge's field or GitHub's; none where it says nothing.
    let labelled = Script::default().expect_json(
        get("/actions/runs/4242/jobs"),
        200,
        json!([
            {"id": 1, "run_id": 4242, "name": "a", "status": "waiting", "runs_on": ["linux"]},
            {"id": 2, "run_id": 4242, "name": "b", "status": "waiting", "labels": ["x", "y"]},
            {"id": 3, "run_id": 4242, "name": "c", "status": "waiting"}
        ]),
    );
    let labels: Vec<Vec<String>> = drive(&labelled, forgejo().run_jobs(&repo(), 4242))
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|j| j.runs_on)
        .collect();
    assert_eq!(
        labels,
        [
            vec!["linux".to_owned()],
            vec!["x".to_owned(), "y".to_owned()],
            vec![]
        ]
    );
    let wrapped: Value = serde_json::from_str(JOBS_FIXTURE).unwrap();
    let wrapped = Script::default().expect_json(
        get("/actions/runs/4242/jobs"),
        200,
        json!({"jobs": wrapped, "total_count": 3}),
    );
    let again = drive(&wrapped, forgejo().run_jobs(&repo(), 4242))
        .unwrap()
        .unwrap();
    assert_eq!(again, jobs);
    let none = Script::default().expect_json(get("/actions/runs/4242/jobs"), 200, json!([]));
    assert_eq!(
        drive(&none, forgejo().run_jobs(&repo(), 4242)).unwrap(),
        Some(vec![])
    );
}

#[test]
fn a_job_log_is_the_bytes_the_forge_holds_and_asks_for_no_json() {
    let log = "2026-01-02T03:04:05Z line one\n\u{2b50} two\n";
    let script = Script::default().expect(
        Request::new(Method::Get, format!("{API}/actions/jobs/9002/logs"))
            .header("Accept", "*/*")
            .header("Authorization", format!("Bearer {TOKEN}")),
        response(200, &[("content-type", "text/plain; charset=utf-8")], log),
    );
    assert_eq!(
        drive(&script, forgejo().job_log(&repo(), 9002)).unwrap(),
        Some(log.as_bytes().to_vec())
    );
    script.assert_finished();
    let empty = Always::new(200, "");
    assert_eq!(
        drive(&empty, forgejo().job_log(&repo(), 1)).unwrap(),
        Some(vec![])
    );
}

fn dispatch(workflow: &str, git_ref: &str, inputs: &[(&str, &str)]) -> NewDispatch {
    NewDispatch {
        workflow: workflow.into(),
        git_ref: git_ref.into(),
        inputs: inputs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

fn post(path: &str, body: Option<Value>) -> Request {
    let r = Request::new(Method::Post, format!("{API}{path}"))
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {TOKEN}"));
    match body {
        Some(b) => r.json(&b),
        None => r,
    }
}

#[test]
fn a_dispatch_posts_the_ref_and_only_the_inputs_it_has() {
    let script = Script::default()
        .expect(
            post(
                "/actions/workflows/ci.yml/dispatches",
                Some(json!({"ref": "queue-batch/1-1"})),
            ),
            response(204, &[], ""),
        )
        .expect(
            post(
                "/actions/workflows/queue.yml/dispatches",
                Some(json!({"ref": "main", "inputs": {"attempt": "2"}})),
            ),
            response(204, &[], ""),
        )
        .expect(
            post(
                "/actions/workflows/a%20b.yml/dispatches",
                Some(json!({"ref": "topic/x", "inputs": {"a": "1", "b": "two words"}})),
            ),
            response(200, &[], "{}"),
        );
    let f = forgejo();
    drive(
        &script,
        f.dispatch_workflow(&repo(), &dispatch("ci.yml", "queue-batch/1-1", &[])),
    )
    .unwrap();
    drive(
        &script,
        f.dispatch_workflow(&repo(), &dispatch("queue.yml", "main", &[("attempt", "2")])),
    )
    .unwrap();
    drive(
        &script,
        f.dispatch_workflow(
            &repo(),
            &dispatch("a b.yml", "topic/x", &[("a", "1"), ("b", "two words")]),
        ),
    )
    .unwrap();
    script.assert_finished();
}

#[test]
fn a_dispatch_without_a_workflow_or_a_ref_sends_nothing() {
    let http = Always::new(204, "");
    for d in [dispatch("", "main", &[]), dispatch("ci.yml", "", &[])] {
        assert!(matches!(
            drive(&http, forgejo().dispatch_workflow(&repo(), &d)),
            Err(Error::Invalid(_))
        ));
    }
    assert!(http.1.lock().unwrap().is_empty());
}

#[test]
fn a_dispatch_the_forge_refuses_is_an_error_with_its_words() {
    for (status, body) in [(404, "workflow not found"), (422, "input is not defined")] {
        let http = Always::new(status, &json!({"message": body}).to_string());
        let result = drive(
            &http,
            forgejo().dispatch_workflow(&repo(), &dispatch("ci.yml", "main", &[])),
        );
        assert_eq!(
            result,
            Err(Error::Status {
                status,
                body: body.into()
            })
        );
    }
}

#[test]
fn a_cancel_posts_without_a_body_and_says_whether_the_run_was_there() {
    let script = Script::default()
        .expect(
            post("/actions/runs/7/cancel", None),
            response(200, &[], "{}"),
        )
        .expect(post("/actions/runs/8/cancel", None), response(204, &[], ""))
        .expect_json(
            post("/actions/runs/9/cancel", None),
            404,
            json!({"message": "run with id 9: resource does not exist"}),
        );
    let f = forgejo();
    assert_eq!(drive(&script, f.cancel_run(&repo(), 7)), Ok(true));
    assert_eq!(drive(&script, f.cancel_run(&repo(), 8)), Ok(true));
    assert_eq!(drive(&script, f.cancel_run(&repo(), 9)), Ok(false));
    script.assert_finished();
    let ended = Always::new(400, &json!({"message": "the run has ended"}).to_string());
    assert_eq!(
        drive(&ended, f.cancel_run(&repo(), 7)),
        Err(Error::Status {
            status: 400,
            body: "the run has ended".into()
        })
    );
}

#[test]
fn a_rerun_posts_without_a_body_and_says_whether_the_job_was_there() {
    let script = Script::default()
        .expect(
            post("/actions/jobs/100/rerun", None),
            response(204, &[], ""),
        )
        .expect_json(
            post("/actions/jobs/999/rerun", None),
            404,
            json!({"message": "run job with id 999: resource does not exist"}),
        );
    let f = forgejo();
    assert_eq!(drive(&script, f.rerun_job(&repo(), 100)), Ok(true));
    assert_eq!(drive(&script, f.rerun_job(&repo(), 999)), Ok(false));
    script.assert_finished();
    for (status, body) in [(403, "no access"), (500, "boom")] {
        let refused = Always::new(status, &json!({"message": body}).to_string());
        let expected = if status == 403 {
            Error::Forbidden(body.into())
        } else {
            Error::Status {
                status,
                body: body.into(),
            }
        };
        assert_eq!(drive(&refused, f.rerun_job(&repo(), 100)), Err(expected));
    }
}

#[test]
fn a_missing_run_job_or_log_is_none_and_a_missing_listing_is_an_error() {
    let gone = Always::new(
        404,
        &json!({"message": "resource does not exist"}).to_string(),
    );
    let f = forgejo();
    assert_eq!(drive(&gone, f.run(&repo(), 1)), Ok(None));
    assert_eq!(drive(&gone, f.run_jobs(&repo(), 1)), Ok(None));
    assert_eq!(drive(&gone, f.job_log(&repo(), 1)), Ok(None));
    assert_eq!(drive(&gone, f.cancel_run(&repo(), 1)), Ok(false));
    assert_eq!(drive(&gone, f.rerun_job(&repo(), 1)), Ok(false));
    for result in [
        drive(
            &gone,
            f.runs(&repo(), &RunFilter::default(), PageRequest::first(50)),
        )
        .map(|_| ()),
        drive(&gone, f.all_runs(&repo(), &RunFilter::default())).map(|_| ()),
        drive(
            &gone,
            f.dispatch_workflow(&repo(), &dispatch("ci.yml", "main", &[])),
        ),
    ] {
        assert!(
            matches!(result, Err(Error::Status { status: 404, .. })),
            "{result:?}"
        );
    }
}

type Call = (&'static str, Box<dyn Fn(&dyn Http) -> Result<()>>);

#[test]
fn every_call_reports_401_403_429_and_other_statuses_as_errors() {
    let all: Vec<Call> = vec![
        (
            "runs",
            Box::new(|h| {
                drive(
                    h,
                    forgejo().runs(&repo(), &RunFilter::default(), PageRequest::first(50)),
                )
                .map(|_| ())
            }),
        ),
        (
            "all_runs",
            Box::new(|h| drive(h, forgejo().all_runs(&repo(), &RunFilter::default())).map(|_| ())),
        ),
        (
            "run",
            Box::new(|h| drive(h, forgejo().run(&repo(), 1)).map(|_| ())),
        ),
        (
            "run_jobs",
            Box::new(|h| drive(h, forgejo().run_jobs(&repo(), 1)).map(|_| ())),
        ),
        (
            "job_log",
            Box::new(|h| drive(h, forgejo().job_log(&repo(), 1)).map(|_| ())),
        ),
        (
            "dispatch",
            Box::new(|h| {
                drive(
                    h,
                    forgejo().dispatch_workflow(&repo(), &dispatch("ci.yml", "main", &[])),
                )
            }),
        ),
        (
            "cancel",
            Box::new(|h| drive(h, forgejo().cancel_run(&repo(), 1)).map(|_| ())),
        ),
        (
            "rerun",
            Box::new(|h| drive(h, forgejo().rerun_job(&repo(), 1)).map(|_| ())),
        ),
    ];
    for (name, call) in &all {
        let refused = |status: u16, body: &str| call(&Always::new(status, body));
        assert!(
            matches!(refused(401, "{}"), Err(Error::Unauthorized(_))),
            "{name} 401"
        );
        assert_eq!(
            refused(403, &json!({"message": "no access"}).to_string()),
            Err(Error::Forbidden("no access".into())),
            "{name} 403"
        );
        assert_eq!(
            refused(500, &json!({"message": "boom"}).to_string()),
            Err(Error::Status {
                status: 500,
                body: "boom".into()
            }),
            "{name} 500"
        );
        assert!(
            matches!(refused(429, "{}"), Err(Error::RateLimited { .. })),
            "{name} 429"
        );
        // a failure of the transport itself is the transport's error
        struct Down;
        impl Http for Down {
            fn send(&self, _: &Request) -> Result<Response> {
                Err(Error::Transport {
                    kind: TransportKind::Connect,
                    detail: "refused".into(),
                })
            }
        }
        assert!(
            matches!(call(&Down), Err(Error::Transport { .. })),
            "{name} down"
        );
    }
}

#[test]
fn a_malformed_answer_is_an_unreadable_answer() {
    let f = forgejo();
    let one = |v: Value| drive(&Always::new(200, &v.to_string()), f.run(&repo(), 1));
    let good = run_json(1, "ci.yml", "success", "main", &sha('a'));
    assert!(one(good.clone()).is_ok());
    for key in ["id", "workflow_id", "status", "commit_sha"] {
        let mut v = good.clone();
        v.as_object_mut().unwrap().remove(key);
        assert!(matches!(one(v), Err(Error::Answer(_))), "missing {key}");
    }
    for (key, wrong) in [
        ("id", json!("1")),
        ("id", json!(-1)),
        ("workflow_id", json!(4)),
        ("status", json!(true)),
        ("status", json!("")),
        ("commit_sha", json!(null)),
    ] {
        let mut v = good.clone();
        v[key] = wrong.clone();
        assert!(matches!(one(v), Err(Error::Answer(_))), "{key} = {wrong}");
    }
    assert!(matches!(one(json!([])), Err(Error::Answer(_))));
    let page = |v: Value| {
        drive(
            &Always::new(200, &v.to_string()),
            f.runs(&repo(), &RunFilter::default(), PageRequest::first(50)),
        )
        .map(|_| ())
    };
    assert!(matches!(
        page(json!({"total_count": 0})),
        Err(Error::Answer(_))
    ));
    assert!(matches!(
        page(json!({"workflow_runs": {}})),
        Err(Error::Answer(_))
    ));
    assert!(matches!(page(json!([])), Err(Error::Answer(_))));
    assert!(matches!(
        page(json!({"workflow_runs": [good.clone(), {"id": 2}]})),
        Err(Error::Answer(_))
    ));
    assert!(matches!(
        drive(&Always::new(200, "not json"), f.run(&repo(), 1)),
        Err(Error::Answer(_))
    ));
    let jobs = |v: Value| drive(&Always::new(200, &v.to_string()), f.run_jobs(&repo(), 1));
    assert!(matches!(
        jobs(json!({"nothing": []})),
        Err(Error::Answer(_))
    ));
    assert!(matches!(jobs(json!("x")), Err(Error::Answer(_))));
    let job = json!({"id": 1, "run_id": 1, "name": "a", "status": "success"});
    assert!(jobs(json!([job.clone()])).is_ok());
    for key in ["id", "run_id", "name", "status"] {
        let mut v = job.clone();
        v.as_object_mut().unwrap().remove(key);
        assert!(
            matches!(jobs(json!([v])), Err(Error::Answer(_))),
            "job without {key}"
        );
    }
}

#[test]
fn an_unknown_status_word_of_a_run_or_job_is_read_as_other() {
    let f = forgejo();
    let run = drive(
        &Always::new(
            200,
            &run_json(1, "ci.yml", "paused", "main", &sha('a')).to_string(),
        ),
        f.run(&repo(), 1),
    )
    .unwrap()
    .unwrap();
    assert_eq!(run.status, RunStatus::Other("paused".into()));
    assert!(!run.status.is_finished());
}

#[test]
fn github_does_not_do_actions_yet() {
    let github = face(
        Forge::new(Kind::Github, "https://github.com").unwrap(),
        Some(Token::new(TOKEN)),
    );
    let http = Always::new(200, "{}");
    let results: Vec<Result<()>> = vec![
        drive(
            &http,
            github.runs(&repo(), &RunFilter::default(), PageRequest::first(50)),
        )
        .map(|_| ()),
        drive(&http, github.all_runs(&repo(), &RunFilter::default())).map(|_| ()),
        drive(&http, github.run(&repo(), 1)).map(|_| ()),
        drive(&http, github.run_jobs(&repo(), 1)).map(|_| ()),
        drive(&http, github.job_log(&repo(), 1)).map(|_| ()),
        drive(
            &http,
            github.dispatch_workflow(&repo(), &dispatch("ci.yml", "main", &[])),
        ),
        drive(&http, github.cancel_run(&repo(), 1)).map(|_| ()),
        drive(&http, github.rerun_job(&repo(), 1)).map(|_| ()),
    ];
    for result in results {
        assert!(
            matches!(
                result,
                Err(Error::NotSupported {
                    kind: Kind::Github,
                    ..
                })
            ),
            "{result:?}"
        );
    }
    assert!(http.1.lock().unwrap().is_empty());
}

// ----- the fake -----

const FAKE_REPO: &str = "team/tool";

fn fake() -> Arc<FakeForgejo> {
    let fake = Arc::new(FakeForgejo::new());
    for (id, wf, status, git_ref, commit) in [
        (10, "ci.yml", "success", "queue-batch/1-1", sha('a')),
        (
            11,
            "render-fresh.yml",
            "running",
            "queue-batch/1-1",
            sha('a'),
        ),
        (12, "ci.yml", "failure", "main", sha('b')),
        (13, "ci.yml", "waiting", "topic", sha('c')),
    ] {
        fake.run(FAKE_REPO, run_json(id, wf, status, git_ref, &commit));
    }
    fake.job(
        FAKE_REPO,
        json!({"id": 100, "run_id": 12, "name": "build", "status": "failure", "attempt": 1}),
    );
    fake.job(
        FAKE_REPO,
        json!({"id": 101, "run_id": 12, "name": "ci-verdict", "status": "blocked"}),
    );
    fake.job_log(FAKE_REPO, 100, "fetch failed\n");
    fake
}

fn client(fake: &Arc<FakeForgejo>) -> Box<dyn Api> {
    connect(
        Forge::new(Kind::Forgejo, FakeForgejo::BASE).unwrap(),
        fake.clone(),
        Some(Token::new(TOKEN)),
    )
}

#[test]
fn the_fake_lists_with_the_forges_filters_and_paging() {
    let fake = fake();
    let api = client(&fake);
    let by_commit = RunFilter {
        commit: Some(sha('a')),
        ..RunFilter::default()
    };
    let ids = |runs: Vec<Run>| runs.iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(
        ids(api.all_runs(&repo(), &by_commit).unwrap()),
        vec![10, 11]
    );
    let ci_failed = RunFilter {
        workflow: Some("ci.yml".into()),
        status: Some(RunStatus::Failure),
        ..RunFilter::default()
    };
    assert_eq!(ids(api.all_runs(&repo(), &ci_failed).unwrap()), vec![12]);
    let page = api
        .runs(&repo(), &RunFilter::default(), PageRequest::first(3))
        .unwrap();
    assert_eq!(
        (ids(page.items), page.next.map(|n| n.page)),
        (vec![10, 11, 12], Some(2))
    );
    assert_eq!(
        fake.reads().last().map(String::as_str),
        Some("/repos/team/tool/actions/runs?page=1&limit=3")
    );
    let all = api.all_runs(&repo(), &RunFilter::default()).unwrap();
    assert_eq!(all.len(), 4);
    // a repository the fake does not hold has no runs
    assert!(api
        .all_runs(&RepoId::new("team", "other"), &RunFilter::default())
        .unwrap()
        .is_empty());
}

#[test]
fn the_fake_reads_runs_jobs_and_logs_and_cancels() {
    let fake = fake();
    let api = client(&fake);
    assert_eq!(
        api.run(&repo(), 11).unwrap().unwrap().workflow,
        "render-fresh.yml"
    );
    assert_eq!(api.run(&repo(), 99).unwrap(), None);
    let jobs = api.run_jobs(&repo(), 12).unwrap().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(api.run_jobs(&repo(), 10).unwrap(), Some(vec![]));
    assert_eq!(api.run_jobs(&repo(), 99).unwrap(), None);
    assert_eq!(
        api.job_log(&repo(), 100).unwrap(),
        Some(b"fetch failed\n".to_vec())
    );
    assert_eq!(api.job_log(&repo(), 101).unwrap(), None);
    // cancel: a run that goes is cancelled, an ended one is refused, a missing one is not there
    assert_eq!(api.cancel_run(&repo(), 11), Ok(true));
    assert_eq!(fake.run_status(FAKE_REPO, 11).as_deref(), Some("cancelled"));
    assert!(matches!(
        api.cancel_run(&repo(), 10),
        Err(Error::Status { status: 400, .. })
    ));
    assert_eq!(api.cancel_run(&repo(), 99), Ok(false));
    // re-run: a held job answers, a missing one does not, and the request is logged
    assert_eq!(api.rerun_job(&repo(), 100), Ok(true));
    assert_eq!(api.rerun_job(&repo(), 999), Ok(false));
    let writes = fake.writes();
    assert_eq!(
        writes.last().map(|w| (w.path.as_str(), w.body.clone())),
        Some(("/repos/team/tool/actions/jobs/999/rerun", None))
    );
    // dispatch is logged, with its body
    api.dispatch_workflow(&repo(), &dispatch("ci.yml", "queue-batch/1-2", &[]))
        .unwrap();
    let writes = fake.writes();
    assert_eq!(
        writes.last().map(|w| (w.path.as_str(), w.body.clone())),
        Some((
            "/repos/team/tool/actions/workflows/ci.yml/dispatches",
            Some(json!({"ref": "queue-batch/1-2"}))
        ))
    );
}
