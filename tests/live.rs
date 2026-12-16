//! Against a real forge. The target is a setting: without `CIDF_LIVE_FORGE` every test here returns at once.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `CIDF_LIVE_FORGE` | the forge's address |
//! | `CIDF_LIVE_KIND` | the kind it must be detected as (optional) |
//! | `CIDF_LIVE_CREDENTIAL_FILE` | a file holding the person's token (optional: without it, anonymous reads) |
//! | `CIDF_LIVE_LOGIN` | the login the token must belong to (optional) |
//! | `CIDF_LIVE_REPO` | `owner/name` of a repository the credential reads, listed among its repositories unless it is public |
//! | `CIDF_LIVE_FILE` | a file at the root or below of that repository's default branch |
//! | `CIDF_LIVE_RELEASE` | `owner/name tag file` of a release file (optional) |
//! | `CIDF_LIVE_WRITE` | `1` allows the writes in `CIDF_LIVE_REPO`: a commit status, a branch, a pull request opened and closed |
//!
//! Run them one at a time (`--test-threads 1`): the requests are few and paced by the order of the tests.
//!
//! The writes hold the repository's suite lock: the annotated tag `suite-lock`, created (once only: the forge refuses
//! a second) with the message `<suite> <unix seconds>` and deleted at the end, also when the test fails. Every suite
//! that writes to the same test repository honours it; a lock older than 30 minutes is taken over.
use cidf::http::{Client, Http, Method, Request};
use cidf::*;
use std::sync::Arc;

struct Live {
    http: Arc<Client>,
    forge: Forge,
    api: Box<dyn Api>,
    token: Option<String>,
    repo: RepoId,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn live() -> Option<Live> {
    let address = var("CIDF_LIVE_FORGE")?;
    let http = Arc::new(Client::default());
    let forge = detect(http.as_ref(), &address, None).expect("detect");
    if let Some(k) = var("CIDF_LIVE_KIND") {
        assert_eq!(
            forge.kind,
            Kind::parse(&k).unwrap(),
            "the kind detected from {address}"
        );
    }
    let token = var("CIDF_LIVE_CREDENTIAL_FILE").map(|f| {
        std::fs::read_to_string(f)
            .expect("credential file")
            .trim()
            .to_owned()
    });
    let api = connect(forge.clone(), http.clone(), token.clone().map(Token::new));
    let repo = RepoId::parse(&var("CIDF_LIVE_REPO").expect("CIDF_LIVE_REPO")).unwrap();
    Some(Live {
        http,
        forge,
        api,
        token,
        repo,
    })
}

impl Live {
    /// A request outside the model (setting up a test's ground), with the person's credential.
    fn raw(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> cidf::http::Response {
        let mut r = Request::new(method, format!("{}{path}", self.forge.api_base()))
            .header("Accept", "application/json");
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        self.http.send(&r).expect("raw request")
    }

    fn head(&self, branch: &str) -> String {
        let v = self
            .raw(
                Method::Get,
                &format!("/repos/{}/branches/{branch}", self.repo),
                None,
            )
            .json()
            .unwrap();
        v["commit"]["id"]
            .as_str()
            .or(v["commit"]["sha"].as_str())
            .expect("branch head")
            .to_owned()
    }
}

#[test]
fn a_who_am_i_and_my_repositories() {
    let Some(l) = live() else { return };
    let me = l.api.whoami().expect("who am I");
    if let Some(login) = var("CIDF_LIVE_LOGIN") {
        assert_eq!(me.login, login);
    }
    let theirs = l
        .api
        .repository(&l.repo)
        .unwrap()
        .expect("the repository is readable");
    let mut page = Some(PageRequest::first(50));
    let (mut seen, mut pages) = (Vec::new(), 0);
    while let Some(p) = page {
        let got = l.api.repositories(p).expect("a page of repositories");
        seen.extend(got.items.into_iter().map(|r| r.id));
        page = got.next;
        pages += 1;
        assert!(pages < 100, "the listing ends");
    }
    if theirs.private {
        assert!(
            seen.contains(&l.repo),
            "{} among {} repositories",
            l.repo,
            seen.len()
        );
    }
    let missing = RepoId::new(l.repo.owner.clone(), "cidf-no-such-repository");
    assert_eq!(l.api.repository(&missing).unwrap(), None);
    eprintln!(
        "who: {} ({}); repositories: {} on {pages} page(s)",
        me.login,
        me.id,
        seen.len()
    );
}

#[test]
fn b_files_at_a_revision() {
    let Some(l) = live() else { return };
    let file = var("CIDF_LIVE_FILE").expect("CIDF_LIVE_FILE");
    let branch = l.api.repository(&l.repo).unwrap().unwrap().default_branch;
    assert!(
        l.api.file_exists(&l.repo, &file, &branch).unwrap(),
        "{file} at {branch}"
    );
    let bytes = l
        .api
        .file(&l.repo, &file, &branch)
        .unwrap()
        .expect("its bytes");
    assert!(!bytes.is_empty());
    assert!(!l
        .api
        .file_exists(&l.repo, "cidf-no-such-file", &branch)
        .unwrap());
    assert_eq!(
        l.api.file(&l.repo, "cidf-no-such-file", &branch).unwrap(),
        None
    );
    if let Some((dir, _)) = file.rsplit_once('/') {
        assert!(
            !l.api.file_exists(&l.repo, dir, &branch).unwrap(),
            "a directory is not a file"
        );
    }
    let sha = l.head(&branch);
    assert_eq!(
        l.api.file(&l.repo, &file, &sha).unwrap().as_deref(),
        Some(&bytes[..]),
        "at the commit as at the branch"
    );
    eprintln!("file: {file}, {} bytes at {branch} = {sha}", bytes.len());
    eprintln!(
        "link: {}",
        l.forge.file_url(
            &l.repo,
            &Rev::Commit(sha),
            &file,
            Some(Lines { start: 1, end: 2 })
        )
    );
}

#[test]
fn c_pull_requests_and_statuses_read() {
    let Some(l) = live() else { return };
    let page = l
        .api
        .pulls(&l.repo, PullFilter::All, PageRequest::first(10))
        .unwrap();
    for p in &page.items {
        assert_eq!(l.api.pull(&l.repo, p.number).unwrap().as_ref(), Some(p));
    }
    assert_eq!(l.api.pull(&l.repo, 999_999).unwrap(), None);
    let branch = l.api.repository(&l.repo).unwrap().unwrap().default_branch;
    let statuses = l.api.statuses(&l.repo, &l.head(&branch)).unwrap();
    eprintln!(
        "pull requests (first page): {}; statuses of the head: {}",
        page.items.len(),
        statuses.len()
    );
}

#[test]
fn d_release_file() {
    let Some(l) = live() else { return };
    let Some(spec) = var("CIDF_LIVE_RELEASE") else {
        return;
    };
    let parts: Vec<&str> = spec.split_whitespace().collect();
    let [repo, tag, name] = parts[..] else {
        panic!("CIDF_LIVE_RELEASE: owner/name tag file")
    };
    let repo = RepoId::parse(repo).unwrap();
    let asset = l
        .api
        .release_asset(&repo, &Release::Tag(tag.into()), name)
        .unwrap()
        .expect("the release file");
    assert!(asset.size > 0);
    assert_eq!(
        l.api
            .release_asset(&repo, &Release::Tag(tag.into()), "cidf-no-such-file")
            .unwrap(),
        None
    );
    assert_eq!(
        l.api
            .release_asset(&repo, &Release::Tag("cidf-no-such-tag".into()), name)
            .unwrap(),
        None
    );
    let mut r = Request::new(Method::Get, &asset.download_url).header("Range", "bytes=0-0");
    if let Some(t) = &l.token {
        r = r.header("Authorization", format!("Bearer {t}"));
    }
    let got = l.http.send(&r).unwrap();
    assert!(
        matches!(got.status, 200 | 206),
        "the address answers: {}",
        got.status
    );
    eprintln!(
        "release file: {} ({} bytes) at {}",
        asset.name, asset.size, asset.download_url
    );
}

const LOCK: &str = "suite-lock";
const STALE: u64 = 30 * 60;

/// The suite lock of the test repository, released on drop.
struct Lock<'a>(&'a Live);

impl<'a> Lock<'a> {
    fn take(l: &'a Live, base: &str) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        for _ in 0..2 {
            let made = l.raw(
                Method::Post,
                &format!("/repos/{}/tags", l.repo),
                Some(serde_json::json!({"tag_name": LOCK, "target": base, "message": format!("cidf {now}")})),
            );
            if made.status == 201 {
                return Lock(l);
            }
            let held = l.raw(Method::Get, &format!("/repos/{}/tags/{LOCK}", l.repo), None);
            assert_eq!(held.status, 200, "suite lock: {}", made.excerpt());
            let message = held.json().unwrap()["message"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_owned();
            let since = message
                .rsplit(' ')
                .next()
                .and_then(|t| t.parse::<u64>().ok())
                .unwrap_or(0);
            assert!(
                now.saturating_sub(since) > STALE,
                "{} is in use by another test suite ({message}); run again when it is done",
                l.repo
            );
            l.raw(
                Method::Delete,
                &format!("/repos/{}/tags/{LOCK}", l.repo),
                None,
            );
        }
        panic!("the suite lock of {} could not be taken", l.repo);
    }
}

impl Drop for Lock<'_> {
    fn drop(&mut self) {
        self.0.raw(
            Method::Delete,
            &format!("/repos/{}/tags/{LOCK}", self.0.repo),
            None,
        );
    }
}

/// Branches a test made, deleted on drop.
struct Branches<'a>(&'a Live, Vec<String>);

impl Drop for Branches<'_> {
    fn drop(&mut self) {
        for b in &self.1 {
            self.0.raw(
                Method::Delete,
                &format!("/repos/{}/branches/{b}", self.0.repo),
                None,
            );
        }
    }
}

#[test]
fn e_writes_status_and_pull_request() {
    let Some(l) = live() else { return };
    if var("CIDF_LIVE_WRITE").as_deref() != Some("1") {
        return;
    }
    let base = l.api.repository(&l.repo).unwrap().unwrap().default_branch;
    let _lock = Lock::take(&l, &base);
    let sha = l.head(&base);
    let context = format!("cidf-live-{}", std::process::id());
    let set = NewStatus {
        state: StatusState::Success,
        context: context.clone(),
        description: "cidf live test".into(),
        target_url: None,
    };
    assert_eq!(
        l.api.set_status(&l.repo, &sha, &set).unwrap().state,
        StatusState::Success
    );
    assert!(
        l.api
            .statuses(&l.repo, &sha)
            .unwrap()
            .iter()
            .any(|s| s.context == context),
        "the status reads back"
    );

    // a branch with one commit, and a throwaway base it is merged into: the default branch never changes
    let branch = format!("cidf-live-{}", std::process::id());
    let target = format!("{branch}-base");
    let branches = Branches(&l, vec![branch.clone(), target.clone()]);
    for name in &branches.1 {
        let made = l.raw(
            Method::Post,
            &format!("/repos/{}/branches", l.repo),
            Some(serde_json::json!({"new_branch_name": name, "old_ref_name": base})),
        );
        assert_eq!(made.status, 201, "branch: {}", made.excerpt());
    }
    let file = l.raw(
        Method::Post,
        &format!("/repos/{}/contents/cidf-live.txt", l.repo),
        Some(serde_json::json!({"branch": branch, "content": "Y2lkZgo=", "message": "cidf live test"})),
    );
    assert_eq!(file.status, 201, "commit: {}", file.excerpt());
    let pull = |into: &str, verb: &str| NewPull {
        title: format!("cidf live test: {verb}"),
        body: format!("Opened and {verb} by cidf's live test."),
        head: branch.clone(),
        base: into.to_owned(),
    };

    let opened = l.api.open_pull(&l.repo, &pull(&base, "closed")).unwrap();
    assert_eq!(
        (
            opened.state,
            opened.head.branch.as_str(),
            opened.base.branch.as_str()
        ),
        (PullState::Open, branch.as_str(), base.as_str())
    );
    assert_eq!(
        l.api.close_pull(&l.repo, opened.number).unwrap().state,
        PullState::Closed
    );
    assert_eq!(
        l.api.pull(&l.repo, opened.number).unwrap().unwrap().state,
        PullState::Closed
    );

    let merging = l.api.open_pull(&l.repo, &pull(&target, "merged")).unwrap();
    l.api
        .merge_pull(&l.repo, merging.number, MergeStyle::Squash)
        .unwrap();
    assert_eq!(
        l.api.pull(&l.repo, merging.number).unwrap().unwrap().state,
        PullState::Merged
    );
    assert!(l
        .api
        .file_exists(&l.repo, "cidf-live.txt", &target)
        .unwrap());
    assert_eq!(l.head(&base), sha, "the default branch did not move");
    drop(branches);
    eprintln!(
        "status {context} on {sha}; pull request #{} closed, #{} merged into {target}: {}",
        opened.number, merging.number, merging.web_url
    );
}
