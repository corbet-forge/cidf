//! The live check of the Forgejo and GitLab drivers' branch calls against a real forge:
//! `cargo run --example livecheck` with three variables set:
//!
//! - `CIDF_LIVECHECK_FORGE`: the forge's address (`https://forge.example.org`);
//! - `CIDF_LIVECHECK_REPO`: `owner/name` of a repository whose default branch has an executable file at
//!   `CIDF_LIVECHECK_EXEC` (default `.ci/run-job.sh`); on GitLab the project in `group/project` form (the owner
//!   holds any subgroups);
//! - `CIDF_LIVECHECK_TOKEN`: a token that may write that repository (never printed).
//!
//! It works only on a branch it creates itself, named `livecheck-<seconds>-<process id>`, from the default branch,
//! and refuses any write or delete on a branch without the `livecheck-` prefix. It prints one line per case
//! (`ok <case>: ...` or `FAIL <case>: ...`), deletes its branch at the end, also when a case fails or panics, and
//! exits 1 when any case failed or its branch could not be deleted (the line names the branch). A fake forge cannot prove
//! the field names a real forge sends; this does.
//!
//! It holds the repository's suite lock (the annotated tag `suite-lock`, as `tests/live.rs` describes) for its whole run,
//! so it never runs beside the live write suite on the same repository.
//!
//! On GitLab (`CIDF_LIVECHECK_FORGE` naming a GitLab address, detected as GitLab) the same cases run through the
//! GitLab driver, except: GitLab records no separate committer, so a case that needs one cannot hold and is
//! skipped (`ok <case>: skipped on GitLab (...)`); and an executable update is not refused (GitLab carries its
//! mode), so that case checks the mode is kept instead. Preconditions on GitLab, beyond the ones above: the token
//! needs the `api` scope to delete branches at the end (`DELETE /projects/:id/repository/branches/:branch`);
//! `write_repository` alone cannot delete branches. (Which scope that endpoint needs is said from GitLab's docs
//! for personal access tokens: branch deletion is not a repository-write operation. Treat `api` as required here
//! and unverified for project access tokens.) The suite lock needs annotated tags through the driver
//! (`tag`/`create_tag`/`delete_tag`); cidf's GitLab driver does not implement them yet, so on GitLab this program
//! refuses to run without `CIDF_LIVECHECK_NO_LOCK=1`, and with it runs without the suite lock.
//!
//! Preconditions: the default branch has no `livecheck/note.txt`, has the executable file at 100755, holds fewer
//! branches than the driver lists (its page bound) and a tree the forge lists whole. Ctrl-C or a kill skips the
//! cleanup: a branch named `livecheck-...` left on the forge is safe to delete, nothing else is ever written.
use cidf::{
    connect, detect, Api, Change, CommitWrite, Error, Expected, Kind, NewCommit, RepoId, Token,
};
use std::sync::Arc;

const PREFIX: &str = "livecheck-";
const FILE: &str = "livecheck/note.txt";
/// A suite lock older than this is taken over (the same age `tests/live.rs` uses).
const LOCK_STALE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

fn guard(branch: &str) -> Result<(), String> {
    if branch.starts_with(PREFIX) && branch.len() > PREFIX.len() {
        Ok(())
    } else {
        Err(format!("refused: {branch} has no {PREFIX} prefix"))
    }
}

/// Deletes the branch: from `finish` (whose exit code counts it), and when dropped otherwise (a panic).
struct Cleanup {
    http: Arc<cidf::http::Client>,
    api_base: String,
    gitlab: bool,
    repo: RepoId,
    branch: String,
    token: String,
    created: bool,
    done: bool,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.done {
            self.run();
        }
    }
}

impl Cleanup {
    /// Delete the branch once; `true` when nothing is left behind.
    fn run(&mut self) -> bool {
        self.done = true;
        if !self.created {
            println!("ok cleanup: no branch was created");
            return true;
        }
        if let Err(why) = guard(&self.branch) {
            println!("FAIL cleanup: {why}");
            return false;
        }
        let (url, auth) = if self.gitlab {
            // GitLab: DELETE /projects/:id/repository/branches/:branch, the project named by its encoded
            // full path as one segment; 204 (or 404 below) means nothing is left.
            (
                format!(
                    "{}/projects/{}/repository/branches/{}",
                    self.api_base,
                    cidf::url::encode(&format!("{}/{}", self.repo.owner, self.repo.name)),
                    cidf::url::encode(&self.branch)
                ),
                format!("Bearer {}", self.token),
            )
        } else {
            (
                format!(
                    "{}/repos/{}/{}/branches/{}",
                    self.api_base,
                    self.repo.owner,
                    self.repo.name,
                    cidf::url::encode_path(&self.branch)
                ),
                format!("token {}", self.token),
            )
        };
        let request =
            cidf::http::Request::new(cidf::http::Method::Delete, url).header("Authorization", auth);
        use cidf::http::Http;
        match self.http.send(&request) {
            Ok(answer) if answer.status == 204 => {
                println!("ok cleanup: branch {} deleted", self.branch);
                true
            }
            Ok(answer) if answer.status == 404 => {
                println!(
                    "ok cleanup: branch {} does not exist, nothing to delete",
                    self.branch
                );
                true
            }
            Ok(answer) => {
                println!(
                    "FAIL cleanup: deleting {} answered {}; the branch is left on the forge",
                    self.branch, answer.status
                );
                false
            }
            Err(error) => {
                println!(
                    "FAIL cleanup: deleting {}: {error}; the branch may be left on the forge",
                    self.branch
                );
                false
            }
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
        expected_head: None,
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
    let setting = std::env::var("CIDF_LIVECHECK_KIND")
        .ok()
        .and_then(|s| Kind::parse(&s).ok());
    let forge = match detect(http.as_ref(), &address, setting) {
        Ok(forge) if matches!(forge.kind, Kind::Forgejo | Kind::Gitea | Kind::Gitlab) => forge,
        Ok(forge) => {
            println!(
                "FAIL setup: {address} is {}, not Forgejo or GitLab",
                forge.kind
            );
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
    let gitlab = forge.kind == Kind::Gitlab;
    let mut cleanup = Cleanup {
        http: http.clone(),
        api_base: forge.api_base(),
        gitlab,
        repo: repo.clone(),
        branch: branch.clone(),
        token,
        created: false,
        done: false,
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
    // The suite lock needs annotated tags through the driver; cidf's GitLab driver does not implement
    // `tag`/`create_tag`/`delete_tag` yet, so on GitLab refuse without `CIDF_LIVECHECK_NO_LOCK=1`.
    if gitlab && std::env::var_os("CIDF_LIVECHECK_NO_LOCK").is_none() {
        println!(
            "FAIL setup: cidf's GitLab driver does not support the suite lock (no annotated tags yet); set CIDF_LIVECHECK_NO_LOCK=1 to run without it"
        );
        std::process::exit(2);
    }
    let lock = if gitlab {
        None
    } else {
        match cidf::RepoLock::take(api, &repo, "suite-lock", "cidf-livecheck", LOCK_STALE) {
            Ok(lock) => Some(lock),
            Err(error) => {
                println!(
                    "FAIL setup: the suite lock of {}/{}: {error}",
                    repo.owner, repo.name
                );
                std::process::exit(2);
            }
        }
    };

    run.case(
        "guard",
        match guard("main") {
            Err(_) => Ok("a branch without the prefix is refused before any request".into()),
            Ok(()) => Err("main passed the guard".into()),
        },
    );

    // 1. Create: the branch is made from the default branch, the file must not exist yet. The cleanup counts the
    // branch as made before the call: a failure or panic inside it after the forge made the branch still deletes it
    // (a branch that was never made answers 404, which the cleanup accepts).
    cleanup.created = true;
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
            run.case(
                "create",
                Ok(format!("{FILE} on the new branch, commit {commit}")),
            );
            commit
        }
        other => {
            run.case("create", Err(format!("{other:?}")));
            finish(run, cleanup, lock);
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
            finish(run, cleanup, lock);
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
            finish(run, cleanup, lock);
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

    // 5. An executable. Forgejo's batch write cannot keep its mode, so the update is refused and nothing
    // written. GitLab carries the mode (`execute_filemode`), so there the update itself must keep 100755:
    // after it, the mode at the new head is still 100755 (and the old commit's tree is unchanged).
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
            if gitlab {
                match &outcome {
                    Ok(CommitWrite::Committed { commit: made }) => {
                        let kept_new = blob_of(api, &repo, made, &exec).map(|(_, m)| m);
                        let kept_old = blob_of(api, &repo, &c2, &exec).map(|(_, m)| m);
                        match (&kept_new, &kept_old) {
                            (Ok(m), Ok(old)) if m == "100755" && old == "100755" => Ok(format!(
                                "GitLab kept mode 100755 through the update (commit {made}); {c2} still 100755"
                            )),
                            _ => Err(format!(
                                "{outcome:?}; mode at the new head {kept_new:?}; at {c2} {kept_old:?}"
                            )),
                        }
                    }
                    _ => Err(format!("{outcome:?}")),
                }
            } else {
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
        }
        other => Err(format!("reading {exec}: {other:?}")),
    };
    run.case("executable-mode-kept", mode_kept);
    // A separate committer cannot hold on GitLab (its commit endpoint records no committer): skipped there.
    if gitlab {
        println!("ok committer: skipped on GitLab (no separate committer)");
        run.passed += 1;
    }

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

    finish(run, cleanup, lock);
}

/// Delete the branch, release the suite lock, print the tally and exit: 0 only when every case passed and nothing is
/// left behind (`process::exit` runs no destructor, so both are released here explicitly).
fn finish(run: Run, mut cleanup: Cleanup, lock: Option<cidf::RepoLock<'_>>) -> ! {
    let clean = cleanup.run();
    drop(cleanup);
    drop(lock);
    println!("livecheck: {} ok, {} failed", run.passed, run.failed);
    std::process::exit(if run.failed == 0 && clean { 0 } else { 1 });
}
