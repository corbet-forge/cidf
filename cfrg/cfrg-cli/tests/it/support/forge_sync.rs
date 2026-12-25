use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

pub fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// Starts `git daemon` for `base` on a free loopback port and returns it once it serves THIS base.
///
/// A free port is only known by binding it and letting it go, so another process (on a CI host, a
/// parallel test's own daemon) may take it first. The second daemon then exits with "Address already
/// in use" while a connect to the port still succeeds, and the test would talk to someone else's
/// repositories (seen on the runners: a test read another fixture's repository and got its answer).
/// So readiness is a marker repository that only this base holds, and a daemon that died is
/// restarted on a new port.
pub fn git_daemon(base: &Path, extra: &[&str]) -> (Child, u16) {
    let marker = format!(
        "ready-{}.git",
        base.file_name()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches('.')
    );
    git(base, &["init", "-q", "--bare", &marker]);
    for _ in 0..20 {
        // no free port at all (a host short of ephemeral ports): wait for one, as a test of ours must not fail on the host's load
        let port = {
            let until = Instant::now() + Duration::from_secs(30);
            loop {
                match TcpListener::bind("127.0.0.1:0") {
                    Ok(listener) => break listener.local_addr().unwrap().port(),
                    Err(error) => {
                        assert!(Instant::now() < until, "no free loopback port: {error}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        };
        let mut daemon = Command::new("git")
            .process_group(0)
            .args([
                "daemon",
                "--reuseaddr",
                "--export-all",
                "--listen=127.0.0.1",
            ])
            .args(extra)
            .arg(format!("--port={port}"))
            .arg(format!("--base-path={}", base.display()))
            .arg(base)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let served = Command::new("git")
                .args(["ls-remote", &format!("git://127.0.0.1:{port}/{marker}")])
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            if served {
                return (daemon, port);
            }
            if daemon.try_wait().unwrap().is_some() {
                break; // the port was taken: a new one
            }
            assert!(Instant::now() < until, "git daemon did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    panic!("git daemon found no free port in 20 tries");
}

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub source: PathBuf,
    pub replica: PathBuf,
    pub policy: PathBuf,
    daemon: Child,
    port: u16,
}

impl Fixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.git");
        let replica = root.path().join("replica.git");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&replica).unwrap();
        git(&source, &["init", "-qb", "main"]);
        git(&source, &["config", "user.name", "Fixture"]);
        git(
            &source,
            &["config", "user.email", "fixture@example.invalid"],
        );
        git(&source, &["config", "commit.gpgsign", "false"]);
        git(&source, &["config", "tag.gpgsign", "false"]);
        git(&replica, &["init", "--bare", "-q"]);
        let (daemon, port) = git_daemon(root.path(), &["--enable=receive-pack"]);
        let policy = root.path().join("policy.json");
        fs::write(&policy, serde_json::to_vec(&json!({
            "schema":1,"free_only":true,
            "forges":{"source":{"kind":"gitlab","url":"https://source.example"},"replica":{"kind":"forgejo","url":"https://replica.example"},"offline":{"kind":"github","url":"https://offline.example"}},
            "ci":{"build":{"driver":"crow","forge":"source","execution":"owned","capabilities":["linux-x86_64"]}},
            "repositories":{"widget":{"ci":"build","visibility":"private","sensitive":true,"locations":{"source":"team/source","replica":"team/replica","offline":"team/missing"},"clone_fallbacks":["replica","offline"],"promotion":"manual"}}
        })).unwrap()).unwrap();
        Self {
            root,
            source,
            replica,
            policy,
            daemon,
            port,
        }
    }

    pub fn commit(&self, text: &str) -> String {
        fs::write(self.source.join("value"), text).unwrap();
        git(&self.source, &["add", "value"]);
        git(&self.source, &["commit", "-qm", text]);
        git(&self.source, &["rev-parse", "HEAD"])
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cfrg"));
        command
            .args(["sync", "--policy"])
            .arg(&self.policy)
            .args(["--repository", "widget", "--timeout", "15"])
            .args(args)
            .env("GIT_CONFIG_COUNT", "4")
            .env("GIT_CONFIG_KEY_3", "protocol.git.allow")
            .env("GIT_CONFIG_VALUE_3", "always")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for (index, name) in ["source", "replica", "offline"].iter().enumerate() {
            command
                .env(
                    format!("GIT_CONFIG_KEY_{index}"),
                    format!("url.git://127.0.0.1:{}/.insteadOf", self.port),
                )
                .env(
                    format!("GIT_CONFIG_VALUE_{index}"),
                    format!("https://{name}.example/team/"),
                );
        }
        command
    }

    pub fn report(&self, args: &[&str]) -> (Output, Value) {
        let output = self.run(args);
        let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "{error}: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        (output, value)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-TERM", "--", &format!("-{}", self.daemon.id())])
            .status();
        let _ = self.daemon.wait();
    }
}
