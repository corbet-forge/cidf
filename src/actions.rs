//! Forge Actions: the workflow runs of a repository, their jobs and logs, and the writes a program makes on them
//! (start a workflow on a ref, cancel a run, re-run a job). The types are the model; the Forgejo and Gitea driver is in the
//! [`Face`](crate::Face) methods `runs`, `all_runs`, `run`, `run_jobs`, `job_log`, `dispatch_workflow`, `cancel_run` and `rerun_job`.
use crate::{Error, Result};
use serde_json::Value;

/// The state of a run or of one of its jobs, in the forge's words. The set is the forge's and may grow, so a word
/// this crate does not know is kept as [`RunStatus::Other`] and never refused: a caller that waits for a verdict must
/// not stall on a new word, it decides on [`RunStatus::is_finished`] and on the states it names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RunStatus {
    Success,
    Failure,
    Error,
    Cancelled,
    Skipped,
    Waiting,
    Running,
    /// Waiting for another job to end.
    Blocked,
    /// Any other word of the forge (Forgejo also says `unknown`).
    Other(String),
}

impl RunStatus {
    /// The word the forge uses (and takes in the `status` filter of a listing).
    pub fn as_str(&self) -> &str {
        match self {
            RunStatus::Success => "success",
            RunStatus::Failure => "failure",
            RunStatus::Error => "error",
            RunStatus::Cancelled => "cancelled",
            RunStatus::Skipped => "skipped",
            RunStatus::Waiting => "waiting",
            RunStatus::Running => "running",
            RunStatus::Blocked => "blocked",
            RunStatus::Other(word) => word,
        }
    }

    /// The status for a forge's word.
    pub fn from_word(word: &str) -> Self {
        match word {
            "success" => RunStatus::Success,
            "failure" => RunStatus::Failure,
            "error" => RunStatus::Error,
            "cancelled" => RunStatus::Cancelled,
            "skipped" => RunStatus::Skipped,
            "waiting" => RunStatus::Waiting,
            "running" => RunStatus::Running,
            "blocked" => RunStatus::Blocked,
            other => RunStatus::Other(other.to_owned()),
        }
    }

    /// Whether nothing more will happen to the run or job: success, failure, error, cancelled or skipped. A word this
    /// crate does not know is not finished.
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            RunStatus::Success
                | RunStatus::Failure
                | RunStatus::Error
                | RunStatus::Cancelled
                | RunStatus::Skipped
        )
    }
}

/// One workflow run of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub id: u64,
    /// The workflow's file name as the forge names it (`ci.yml`).
    pub workflow: String,
    pub status: RunStatus,
    /// The branch or tag the run is on, as the forge prints it (`main`, `topic/x`); empty when the forge does not say.
    pub git_ref: String,
    /// The commit the run is on (40 hex digits).
    pub commit: String,
    /// What started it (`push`, `schedule`, ...); empty when the forge does not say.
    pub event: String,
    /// The forge's second word for what started it (`push`, `workflow_dispatch`, ...): a dispatched run has it where `event` is empty. Empty when the forge
    /// does not say.
    pub trigger_event: String,
    /// The run's number in its repository (the one in its web address); 0 when the forge does not say.
    pub number: u64,
    pub title: String,
    pub web_url: String,
    /// When the run was made and last changed, as the forge writes them (RFC 3339); empty when not stated.
    pub created: String,
    pub updated: String,
    /// The event's payload exactly as the forge holds it (a JSON text); empty when there is none.
    pub event_payload: String,
}

impl Run {
    /// The `ref` of the event's payload (`refs/heads/x`, `refs/tags/v1`), which can differ from [`Run::git_ref`] for a
    /// run on a tag; `None` when the payload is empty, not JSON or has no text `ref`.
    pub fn payload_ref(&self) -> Option<String> {
        serde_json::from_str::<Value>(&self.event_payload)
            .ok()?
            .get("ref")?
            .as_str()
            .map(str::to_owned)
    }
}

/// One job of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub run: u64,
    pub name: String,
    pub status: RunStatus,
    /// The attempt this job record is of, when the forge says.
    pub attempt: Option<u64>,
    /// The runner labels the job asks for (`runs-on`), when the forge says; empty when it does not.
    pub runs_on: Vec<String>,
    /// The name a runner asks this attempt of the job by (Forgejo's `handle`); empty when the forge does not say.
    pub handle: String,
}

/// What a listing of runs is narrowed to; a field left `None` narrows nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunFilter {
    /// Only the runs on exactly this commit (a full commit id).
    pub commit: Option<String>,
    pub status: Option<RunStatus>,
    /// Only the runs of this workflow file (`ci.yml`).
    pub workflow: Option<String>,
}

/// Start a workflow on a ref (the forge's "workflow dispatch"). A push made with a workflow's own token starts nothing,
/// so a program that wants a run on a ref it just pushed dispatches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDispatch {
    /// The workflow's file name (`ci.yml`).
    pub workflow: String,
    /// The branch or tag the run is made on.
    pub git_ref: String,
    /// The workflow's inputs; the forge takes text only.
    pub inputs: Vec<(String, String)>,
}

pub(crate) fn run_from(v: &Value) -> Result<Run> {
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    let own = |k: &str| text(k).unwrap_or_default().to_owned();
    let required = |k: &str| {
        text(k)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| Error::Answer(format!("a run without {k}")))
    };
    let commit = match text("commit_sha").or_else(|| text("head_sha")) {
        Some(c) if !c.is_empty() => c.to_owned(),
        _ => return Err(Error::Answer("a run without commit_sha".into())),
    };
    // `prettyref` is the ref when the forge states it, an empty text included (a run that says "no ref" is on no ref a
    // caller can name, and must not be taken for one); `head_branch` only stands in when `prettyref` is absent or null.
    let git_ref = text("prettyref")
        .or_else(|| text("head_branch"))
        .unwrap_or_default()
        .to_owned();
    Ok(Run {
        id: number(v, "id", "a run")?,
        workflow: required("workflow_id")?,
        status: RunStatus::from_word(&required("status")?),
        git_ref,
        commit,
        event: own("event"),
        trigger_event: own("trigger_event"),
        number: v.get("index_in_repo").and_then(Value::as_u64).unwrap_or(0),
        title: own("title"),
        web_url: own("html_url"),
        created: own("created"),
        updated: own("updated"),
        event_payload: own("event_payload"),
    })
}

pub(crate) fn job_from(v: &Value) -> Result<Job> {
    let word = v
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Answer("a job without status".into()))?;
    Ok(Job {
        id: number(v, "id", "a job")?,
        run: number(v, "run_id", "a job")?,
        name: v
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Answer("a job without name".into()))?,
        status: RunStatus::from_word(word),
        attempt: v.get("attempt").and_then(Value::as_u64),
        // Forgejo and Gitea say `runs_on`, GitHub `labels`.
        runs_on: v
            .get("runs_on")
            .or_else(|| v.get("labels"))
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        handle: v
            .get("handle")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

fn number(v: &Value, key: &str, what: &str) -> Result<u64> {
    v.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::Answer(format!("{what} without {key}")))
}

#[cfg(test)]
mod job_tests {
    use super::*;

    #[test]
    fn a_job_says_its_handle_and_is_read_without_one() {
        let mut v: Value = serde_json::from_str(
            r#"{"id":1,"run_id":2,"name":"n","status":"failure","handle":"91f8c45d-2e0a"}"#,
        )
        .unwrap();
        assert_eq!(job_from(&v).unwrap().handle, "91f8c45d-2e0a");
        v.as_object_mut().unwrap().remove("handle");
        assert_eq!(job_from(&v).unwrap().handle, "");
    }
}
