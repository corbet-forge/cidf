//! The live check of the Forgejo driver's branch calls against a real forge:
//! `cargo run --example livecheck` with three variables set:
//!
//! - `CIDF_LIVECHECK_FORGE`: the forge's address (`https://forge.example.org`);
//! - `CIDF_LIVECHECK_REPO`: `owner/name` of a repository whose default branch has an executable file at
//!   `CIDF_LIVECHECK_EXEC` (default `.ci/run-job.sh`);
//! - `CIDF_LIVECHECK_TOKEN`: a token that may write that repository (never printed).
//!
//! It works only on a branch it creates itself, named `livecheck-<seconds>-<process id>`, from the default branch,
//! and refuses any write or delete on a branch without the `livecheck-` prefix. It prints one line per case
//! (`ok <case>: ...` or `FAIL <case>: ...`), deletes its branch at the end, also when a case fails or panics, and
//! exits 1 when any case failed. A fake forge cannot prove the field names a real forge sends; this does.
use cidf::{
    connect, detect, Api, Change, CommitWrite, Error, Expected, Kind, NewCommit, RepoId, Token,
};
use std::sync::Arc;

const PREFIX: &str = "livecheck-";
const FILE: &str = "livecheck/note.txt";

fn guard(branch: &str) -> Result<(), String> {
    if branch.starts_with(PREFIX) && branch.len() > PREFIX.len() {
        Ok(())
    } else {
        Err(format!("refused: {branch} has no {PREFIX} prefix"))
    }
}

/// Deletes the branch when dropped: at the end, on an early return and on a panic.
struct Cleanup {
    http: Arc<cidf::http::Client>,
    api_base: String,
    repo: RepoId,
    branch: String,
    token: String,
    created: bool,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.created {
            println!("ok cleanup: no branch was created");
            return;
        }
        if let Err(why) = guard(&self.branch) {
            println!("FAIL cleanup: {why}");
            return;
        }
        let url = format!(
            "{}/repos/{}/{}/branches/{}",
            self.api_base,
            self.repo.owner,
            self.repo.name,
            cidf::url::encode_path(&self.branch)
        );
        let request = cidf::http::Request::new(cidf::http::Method::Delete, url)
            .header("Authorization", format!("token {}", self.token));
        use cidf::http::Http;
        match self.http.send(&request) {
            Ok(answer) if answer.status == 204 => {
                println!("ok cleanup: branch {} deleted", self.branch)
            }
            Ok(answer) if answer.status == 404 => {
                println!(
                    "ok cleanup: branch {} does not exist, nothing to delete",
                    self.branch
                )
            }
            Ok(answer) => println!(
                "FAIL cleanup: deleting {} answered {}",
                self.branch, answer.status
            ),
            Err(error) => println!("FAIL cleanup: deleting {}: {error}", self.branch),
        }
    }
}

struct Run {
    failed: usize,
    passed: usize,
}

impl Run {
    fn case(&mut self, name: &str, outcome: Result<String, String>) {
        match outcome {
            Ok(detail) => {
                self.passed += 1;
                println!("ok {name}: {detail}");
            }
            Err(detail) => {
                self.failed += 1;
                println!("FAIL {name}: {detail}");
            }
        }
    }
}

fn write(path: &str, content: &[u8], expected: Option<Expected>) -> Change {
    Change::Write {
        path: path.to_owned(),
        content: content.to_vec(),
        expected,
    }
}

fn commit(branch: &str, base: Option<&str>, message: &str, changes: Vec<Change>) -> NewCommit {
    NewCommit {
        branch: branch.to_owned(),
        base_if_absent: base.map(str::to_owned),
        message: message.to_owned(),
        author: None,
        committer: None,
        changes,
    }
}

fn commit_files(api: &dyn Api, repo: &RepoId, new: &NewCommit) -> cidf::Result<CommitWrite> {
    guard(&new.branch).map_err(Error::Refused)?;
    api.commit_files(repo, new)
}

fn head(api: &dyn Api, repo: &RepoId, branch: &str) -> Result<String, String> {
    match api.resolve(repo, branch) {
        Ok(Some(resolved)) => Ok(resolved.commit),
        Ok(None) => Err(format!("{branch} does not resolve")),
        Err(error) => Err(error.to_string()),
    }
}

fn blob_of(
    api: &dyn Api,
    repo: &RepoId,
    commit: &str,
    path: &str,
) -> Result<(String, String), String> {
    let tree = api.tree(repo, commit).map_err(|e| e.to_string())?;
    let file = tree
        .into_iter()
        .find(|f| f.path == path)
        .ok_or_else(|| format!("{path} is not in the tree of {commit}"))?;
    Ok((
        file.sha
            .ok_or_else(|| format!("{path}: the tree gives no blob id"))?,
        file.mode
            .ok_or_else(|| format!("{path}: the tree gives no mode"))?,
    ))
}

fn main() {
    let var = |name: &str| std::env::var(name).map_err(|_| format!("{name} is not set"));
    let setup = (|| -> Result<_, String> {
        Ok((
            var("CIDF_LIVECHECK_FORGE")?,
            RepoId::parse(&var("CIDF_LIVECHECK_REPO")?).map_err(|e| e.to_string())?,
            var("CIDF_LIVECHECK_TOKEN")?,
        ))
    })();
    let (address, repo, token) = match setup {
        Ok(setup) => setup,
        Err(why) => {
            println!("FAIL setup: {why}");
            std::process::exit(2);
        }
    };
    let exec = std::env::var("CIDF_LIVECHECK_EXEC").unwrap_or_else(|_| ".ci/run-job.sh".to_owned());
    let http = Arc::new(cidf::http::Client::default());
    let forge = match detect(http.as_ref(), &address, None) {
        Ok(forge) if matches!(forge.kind, Kind::Forgejo | Kind::Gitea) => forge,
        Ok(forge) => {
            println!("FAIL setup: {address} is {}, not Forgejo", forge.kind);
            std::process::exit(2);
        }
        Err(error) => {
            println!("FAIL setup: {address}: {error}");
            std::process::exit(2);
        }
    };
    let api = connect(forge.clone(), http.clone(), Some(Token::new(token.clone())));
    let api = api.as_ref();
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let branch = format!("{PREFIX}{seconds}-{}", std::process::id());
    let mut cleanup = Cleanup {
        http: http.clone(),
        api_base: forge.api_base(),
        repo: repo.clone(),
        branch: branch.clone(),
        token,
        created: false,
    };
    let mut run = Run {
        failed: 0,
        passed: 0,
    };

    let base = match api.repository(&repo) {
        Ok(Some(r)) => r.default_branch,
        Ok(None) => {
            println!("FAIL setup: {}/{} is not visible", repo.owner, repo.name);
            std::process::exit(2);
        }
        Err(error) => {
            println!("FAIL setup: {error}");
            std::process::exit(2);
        }
    };
    println!(
        "livecheck: {} {}/{} from {base} on {branch}",
        forge.kind, repo.owner, repo.name
    );

    run.case(
        "guard",
        match guard("main") {
            Err(_) => Ok("a branch without the prefix is refused before any request".into()),
            Ok(()) => Err("main passed the guard".into()),
        },
    );

    // 1. Create: the branch is made from the default branch, the file must not exist yet.
    let c1 = match commit_files(
        api,
        &repo,
        &commit(
            &branch,
            Some(&base),
            "livecheck: create",
            vec![write(FILE, b"one\n", Some(Expected::Absent))],
        ),
    ) {
        Ok(CommitWrite::Committed { commit }) => {
            cleanup.created = true;
            run.case(
                "create",
                Ok(format!("{FILE} on the new branch, commit {commit}")),
            );
            commit
        }
        other => {
            // The branch may exist even when the answer was not understood: try to delete it anyway.
            cleanup.created = true;
            run.case("create", Err(format!("{other:?}")));
            finish(run, cleanup);
        }
    };

    run.case(
        "branches",
        match api.branches(&repo) {
            Ok(list) => match list.iter().find(|b| b.name == branch) {
                Some(b) if b.head == c1 => {
                    Ok(format!("{branch} listed at {c1} among {}", list.len()))
                }
                Some(b) => Err(format!("{branch} listed at {}, expected {c1}", b.head)),
                None => Err(format!("{branch} not in the listing of {}", list.len())),
            },
            Err(error) => Err(error.to_string()),
        },
    );

    run.case(
        "resolve",
        match api.resolve(&repo, &branch) {
            Ok(Some(r)) if r.commit == c1 && r.branch.as_deref() == Some(branch.as_str()) => {
                Ok(format!("{branch} -> {c1}, a branch"))
            }
            other => Err(format!("{other:?}")),
        },
    );

    let (s1, mode1) = match blob_of(api, &repo, &c1, FILE) {
        Ok(found) => found,
        Err(why) => {
            run.case("tree", Err(why));
            finish(run, cleanup);
        }
    };
    let exec_mode = blob_of(api, &repo, &c1, &exec);
    run.case(
        "tree",
        match (&mode1[..], &exec_mode) {
            ("100644", Ok((_, m))) if m == "100755" => {
                Ok(format!("{FILE} 100644 blob {s1}; {exec} 100755"))
            }
            _ => Err(format!("{FILE} mode {mode1}; {exec}: {exec_mode:?}")),
        },
    );

    // 2. Update with the right expected version.
    let c2 = match commit_files(
        api,
        &repo,
        &commit(
            &branch,
            None,
            "livecheck: update",
            vec![write(FILE, b"two\n", Some(Expected::Blob(s1.clone())))],
        ),
    ) {
        Ok(CommitWrite::Committed { commit }) => {
            run.case("update-right-expected", Ok(format!("commit {commit}")));
            commit
        }
        other => {
            run.case("update-right-expected", Err(format!("{other:?}")));
            finish(run, cleanup);
        }
    };

    // 3. Update with a stale expected version: a conflict, nothing written.
    let stale = commit_files(
        api,
        &repo,
        &commit(
            &branch,
            None,
            "livecheck: stale",
            vec![write(FILE, b"three\n", Some(Expected::Blob(s1.clone())))],
        ),
    );
    let after = head(api, &repo, &branch);
    let content = api.file(&repo, FILE, &branch).map_err(|e| e.to_string());
    run.case(
        "update-stale-expected",
        match (&stale, &after, &content) {
            (Err(Error::Conflict(m)), Ok(h), Ok(Some(bytes))) if *h == c2 && bytes == b"two\n" => {
                Ok(format!(
                    "conflict ({m}); head still {c2}, content unchanged"
                ))
            }
            _ => Err(format!("{stale:?}; head {after:?}; content {content:?}")),
        },
    );

    // 4. A create on a path that exists: Expected::Absent conflicts.
    let absent = commit_files(
        api,
        &repo,
        &commit(
            &branch,
            None,
            "livecheck: absent",
            vec![write(FILE, b"four\n", Some(Expected::Absent))],
        ),
    );
    run.case(
        "create-expected-absent-on-existing",
        match (&absent, head(api, &repo, &branch)) {
            (Err(Error::Conflict(_)), Ok(h)) if h == c2 => Ok(format!("conflict; head still {c2}")),
            (_, h) => Err(format!("{absent:?}; head {h:?}")),
        },
    );

    // 5. An executable: Forgejo's batch write cannot keep its mode, so the update is refused and nothing written.
    let exec_bytes = api.file(&repo, &exec, &branch);
    let mode_kept = match exec_bytes {
        Ok(Some(mut bytes)) => {
            bytes.extend_from_slice(b"\n# livecheck\n");
            let outcome = commit_files(
                api,
                &repo,
                &commit(
                    &branch,
                    None,
                    "livecheck: exec",
                    vec![write(&exec, &bytes, None)],
                ),
            );
            let after = head(api, &repo, &branch);
            let mode = blob_of(api, &repo, &c2, &exec).map(|(_, m)| m);
            match (&outcome, &after, &mode) {
                (Err(Error::FileMode { mode: m, .. }), Ok(h), Ok(kept))
                    if m == "100755" && *h == c2 && kept == "100755" =>
                {
                    Ok(format!(
                        "refused as FileMode 100755; head still {c2}; mode still 100755"
                    ))
                }
                _ => Err(format!("{outcome:?}; head {after:?}; mode {mode:?}")),
            }
        }
        other => Err(format!("reading {exec}: {other:?}")),
    };
    run.case("executable-mode-kept", mode_kept);

    // 6. Writing what is already there: unchanged, no commit.
    run.case(
        "unchanged",
        match commit_files(
            api,
            &repo,
            &commit(
                &branch,
                None,
                "livecheck: same",
                vec![write(FILE, b"two\n", None)],
            ),
        ) {
            Ok(CommitWrite::Unchanged) => Ok("no commit".into()),
            other => Err(format!("{other:?}")),
        },
    );

    // 7. History and one commit.
    run.case(
        "history",
        match api.history(&repo, &branch, FILE, Some(10)) {
            Ok(list) if list.len() >= 2 && list[0].commit == c2 && list[1].commit == c1 => {
                Ok(format!(
                    "{} versions, newest {c2} ({}, {})",
                    list.len(),
                    list[0].date,
                    list[0].subject
                ))
            }
            other => Err(format!("{other:?}")),
        },
    );
    run.case(
        "commit",
        match api.commit(&repo, &c2) {
            Ok(Some(v))
                if v.commit == c2 && !v.date.is_empty() && v.subject == "livecheck: update" =>
            {
                Ok(format!("{c2} by {} at {}", v.author, v.date))
            }
            other => Err(format!("{other:?}")),
        },
    );

    // 8. A delete with the right expected version.
    let s2 = blob_of(api, &repo, &c2, FILE).map(|(sha, _)| sha);
    run.case(
        "delete-right-expected",
        match s2 {
            Ok(s2) => match commit_files(
                api,
                &repo,
                &commit(
                    &branch,
                    None,
                    "livecheck: delete",
                    vec![Change::Delete {
                        path: FILE.into(),
                        expected: Some(Expected::Blob(s2)),
                    }],
                ),
            ) {
                Ok(CommitWrite::Committed { commit }) => match api.file(&repo, FILE, &branch) {
                    Ok(None) => Ok(format!("commit {commit}; {FILE} gone")),
                    other => Err(format!("committed {commit} but {FILE}: {other:?}")),
                },
                other => Err(format!("{other:?}")),
            },
            Err(why) => Err(why),
        },
    );

    finish(run, cleanup);
}

fn finish(run: Run, cleanup: Cleanup) -> ! {
    drop(cleanup);
    println!("livecheck: {} ok, {} failed", run.passed, run.failed);
    std::process::exit(if run.failed == 0 { 0 } else { 1 });
}
