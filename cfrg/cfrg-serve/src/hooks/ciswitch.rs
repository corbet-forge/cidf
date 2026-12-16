//! `/hooks/ciswitch`: a repository's CI switch follows the push that changes its CI manifest.
//!
//! Forgejo system hook for `push`. Accepts a push to the repository's DEFAULT branch (`refs/heads/<default_branch>` of the
//! payload) whose commits list the file `.ci/ccid.toml` (exact path) as added, modified or removed. The command
//! (`hook_commands.ciswitch`) gets `OWNER/REPO` and reconciles that one repository's Actions setting. Forgejo lists only the
//! latest commits of a very large push and reports the real count in `total_commits`: when the push holds more commits than
//! the payload lists, the file may be in the unlisted part, so the push is queued anyway (a no-op for the command when nothing
//! changed). One key per repository: pushes that arrive while a job waits are one job.
use super::{event, valid_repo, Job};
use http::HeaderMap;
use serde_json::Value;

pub const PATH: &str = "/hooks/ciswitch";

const MANIFEST: &str = ".ci/ccid.toml";

fn lists_manifest(commit: &Value) -> bool {
    ["added", "modified", "removed"].iter().any(|list| {
        commit[*list]
            .as_array()
            .is_some_and(|paths| paths.iter().any(|p| p.as_str() == Some(MANIFEST)))
    })
}

pub fn plan(headers: &HeaderMap, payload: &Value) -> Option<Job> {
    if event(headers) != "push" {
        return None;
    }
    let branch = payload["repository"]["default_branch"]
        .as_str()
        .filter(|b| !b.is_empty())?;
    if payload["ref"].as_str()? != format!("refs/heads/{branch}") {
        return None;
    }
    let repo = payload["repository"]["full_name"].as_str()?;
    if !valid_repo(repo) {
        return None;
    }
    let commits = payload["commits"].as_array();
    let listed = commits.map_or(0, |c| c.len() as u64);
    // a push that holds more commits than the payload lists: the file may sit in the part that was cut off
    let truncated = payload["total_commits"]
        .as_u64()
        .is_some_and(|total| total > listed);
    let touches = commits.is_some_and(|c| c.iter().any(lists_manifest))
        || lists_manifest(&payload["head_commit"]);
    (touches || truncated).then(|| Job {
        command: "ciswitch",
        key: repo.to_owned(),
        args: vec![repo.to_owned()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn h(e: &str) -> HeaderMap {
        let mut m = HeaderMap::new();
        m.insert("x-forgejo-event", e.parse().unwrap());
        m
    }

    fn push(reference: &str, commits: Value) -> Value {
        json!({"ref": reference, "repository": {"full_name": "o/r", "default_branch": "main"}, "commits": commits})
    }

    #[test]
    fn a_change_of_the_manifest_on_the_default_branch_queues_one_repository() {
        for list in ["added", "modified", "removed"] {
            let p = push(
                "refs/heads/main",
                json!([{ "added": [], "modified": ["README.md"], "removed": [], list: [".ci/ccid.toml"] }]),
            );
            let job = plan(&h("push"), &p).unwrap();
            assert_eq!(job.command, "ciswitch");
            assert_eq!(job.key, "o/r");
            assert_eq!(job.args, ["o/r".to_owned()]);
        }
        let head = json!({"ref": "refs/heads/main", "repository": {"full_name": "o/r", "default_branch": "main"}, "commits": [], "head_commit": {"added": [".ci/ccid.toml"]}});
        assert!(plan(&h("push"), &head).is_some());
    }

    #[test]
    fn the_branch_is_the_one_the_repository_names() {
        let changed = json!([{ "added": [".ci/ccid.toml"] }]);
        let mut p = push("refs/heads/trunk", changed.clone());
        assert!(plan(&h("push"), &p).is_none());
        p["repository"]["default_branch"] = json!("trunk");
        assert!(plan(&h("push"), &p).is_some());
        // main is no longer the default: a push to it is dropped
        let q = {
            let mut q = push("refs/heads/main", changed);
            q["repository"]["default_branch"] = json!("trunk");
            q
        };
        assert!(plan(&h("push"), &q).is_none());
        // no default branch in the payload: nothing to compare with
        let mut r = push("refs/heads/main", json!([{ "added": [".ci/ccid.toml"] }]));
        r["repository"]
            .as_object_mut()
            .unwrap()
            .remove("default_branch");
        assert!(plan(&h("push"), &r).is_none());
    }

    #[test]
    fn a_push_that_does_not_touch_the_manifest_is_ignored() {
        let other = json!([{ "modified": ["src/main.rs", "ccid.toml", ".ci/ccid.toml.bak", "sub/.ci/ccid.toml", ".ci/jobs.json"] }]);
        assert!(plan(&h("push"), &push("refs/heads/main", other)).is_none());
        let changed = json!([{ "modified": [".ci/ccid.toml"] }]);
        assert!(plan(&h("release"), &push("refs/heads/main", changed.clone())).is_none());
        assert!(plan(&h("push"), &push("refs/tags/v1", changed)).is_none());
        let mut bad = push(
            "refs/heads/main",
            json!([{ "modified": [".ci/ccid.toml"] }]),
        );
        bad["repository"]["full_name"] = json!("../x");
        assert!(plan(&h("push"), &bad).is_none());
    }

    #[test]
    fn a_truncated_push_is_queued_anyway() {
        let mut p = push("refs/heads/main", json!([{ "modified": ["a.rs"] }]));
        p["total_commits"] = json!(1);
        assert!(plan(&h("push"), &p).is_none());
        p["total_commits"] = json!(30);
        assert!(plan(&h("push"), &p).is_some());
        // still only on the default branch
        p["ref"] = json!("refs/heads/dev");
        assert!(plan(&h("push"), &p).is_none());
    }
}
