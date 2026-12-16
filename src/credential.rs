//! Where a person's sign-in is kept, and the quiet renewal on top of it. [`CredentialStore`] is the trait a program
//! hands its store through; [`system`] gives the system's: the keychain on macOS (`security`), the secret service on
//! Linux (`secret-tool`), and only where neither exists a file its owner alone can read. Secrets travel through standard
//! input and private files, never through a command line.
use crate::forge::Forge;
use crate::http::Http;
use crate::signin::{now, renew, Refused, Renewal, Tokens};
use crate::{Error, Result};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// A store of secrets by account. The account names what the secret is for (the forge's address); the store's own
/// name for the program (its service) is the store's setting.
pub trait CredentialStore: Send + Sync {
    fn load(&self, account: &str) -> Result<Option<String>>;
    fn save(&self, account: &str, secret: &str) -> Result<()>;
    /// True when something was removed.
    fn forget(&self, account: &str) -> Result<bool>;
    /// How the store is named to a person ("the keychain").
    fn describe(&self) -> String;
}

fn store_error(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Store(format!("{what}: {e}"))
}

fn run_with_stdin(mut cmd: Command, input: &str) -> Result<std::process::Output> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| store_error("cannot start the store's tool", e))?;
    child
        .stdin
        .take()
        .ok_or_else(|| Error::Store("no input to the store's tool".into()))?
        .write_all(input.as_bytes())
        .map_err(|e| store_error("cannot hand the secret over", e))?;
    child
        .wait_with_output()
        .map_err(|e| store_error("the store's tool failed", e))
}

/// The macOS keychain, through `security`.
pub struct Keychain {
    pub service: String,
}

impl CredentialStore for Keychain {
    fn load(&self, account: &str) -> Result<Option<String>> {
        let out = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                &self.service,
                "-a",
                account,
                "-w",
            ])
            .output()
            .map_err(|e| store_error("security", e))?;
        Ok(out.status.success().then(|| {
            String::from_utf8_lossy(&out.stdout)
                .trim_end_matches('\n')
                .to_owned()
        }))
    }

    fn save(&self, account: &str, secret: &str) -> Result<()> {
        // `security -i` reads its commands from standard input: the secret never appears in a command line.
        let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let line = format!(
            "add-generic-password -U -s \"{}\" -a \"{}\" -w \"{}\"\n",
            q(&self.service),
            q(account),
            q(secret)
        );
        let mut cmd = Command::new("security");
        cmd.arg("-i");
        let out = run_with_stdin(cmd, &line)?;
        if out.status.success() && out.stderr.is_empty() {
            Ok(())
        } else {
            Err(Error::Store(format!(
                "the keychain did not keep it: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }

    fn forget(&self, account: &str) -> Result<bool> {
        let out = Command::new("security")
            .args([
                "delete-generic-password",
                "-s",
                &self.service,
                "-a",
                account,
            ])
            .output()
            .map_err(|e| store_error("security", e))?;
        Ok(out.status.success())
    }

    fn describe(&self) -> String {
        "the keychain".into()
    }
}

/// The secret service (GNOME Keyring, KWallet), through `secret-tool`.
pub struct SecretService {
    pub service: String,
}

impl CredentialStore for SecretService {
    fn load(&self, account: &str) -> Result<Option<String>> {
        let out = Command::new("secret-tool")
            .args(["lookup", "service", &self.service, "account", account])
            .output()
            .map_err(|e| store_error("secret-tool", e))?;
        Ok((out.status.success() && !out.stdout.is_empty()).then(|| {
            String::from_utf8_lossy(&out.stdout)
                .trim_end_matches('\n')
                .to_owned()
        }))
    }

    fn save(&self, account: &str, secret: &str) -> Result<()> {
        let mut cmd = Command::new("secret-tool");
        cmd.args([
            "store",
            "--label",
            &format!("{} {account}", self.service),
            "service",
            &self.service,
            "account",
            account,
        ]);
        let out = run_with_stdin(cmd, secret)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(Error::Store("the secret service did not keep it".into()))
        }
    }

    fn forget(&self, account: &str) -> Result<bool> {
        let out = Command::new("secret-tool")
            .args(["clear", "service", &self.service, "account", account])
            .output()
            .map_err(|e| store_error("secret-tool", e))?;
        Ok(out.status.success())
    }

    fn describe(&self) -> String {
        "the secret service".into()
    }
}

/// Files only their owner can read, one per account, in a directory the program names.
pub struct FileStore {
    pub dir: PathBuf,
}

impl FileStore {
    fn file(&self, account: &str) -> PathBuf {
        let name: String = account
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.dir.join(format!("{name}.secret"))
    }
}

impl CredentialStore for FileStore {
    fn load(&self, account: &str) -> Result<Option<String>> {
        match std::fs::read_to_string(self.file(account)) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(store_error("cannot read the secret file", e)),
        }
    }

    fn save(&self, account: &str, secret: &str) -> Result<()> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| store_error("cannot make the directory", e))?;
        let path = self.file(account);
        let tmp = path.with_extension("tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options
            .open(&tmp)
            .map_err(|e| store_error("cannot write the secret file", e))?;
        f.write_all(secret.as_bytes())
            .map_err(|e| store_error("cannot write the secret file", e))?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| store_error("cannot write the secret file", e))
    }

    fn forget(&self, account: &str) -> Result<bool> {
        Ok(std::fs::remove_file(self.file(account)).is_ok())
    }

    fn describe(&self) -> String {
        "a file only you can read".into()
    }
}

/// The system's store for `service` (the program's name in it); `fallback` is the directory of the file store where the
/// system has none.
pub fn system(service: &str, fallback: PathBuf) -> Box<dyn CredentialStore> {
    if cfg!(target_os = "macos") {
        return Box::new(Keychain {
            service: service.to_owned(),
        });
    }
    let secret_service = cfg!(unix)
        && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
        && Command::new("secret-tool")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
    if secret_service {
        Box::new(SecretService {
            service: service.to_owned(),
        })
    } else {
        Box::new(FileStore { dir: fallback })
    }
}

/// The sign-in to one forge, kept in a store: the access token handed out, renewed quietly before it runs out.
pub struct Session<'a> {
    pub forge: &'a Forge,
    /// The application's client id at this forge (the program's setting).
    pub client_id: &'a str,
    pub store: &'a dyn CredentialStore,
    pub http: &'a dyn Http,
}

/// Renew this many seconds before the access token runs out, so no request meets an expired one.
pub const MARGIN: u64 = 300;

impl Session<'_> {
    fn account(&self) -> &str {
        &self.forge.base
    }

    pub fn keep(&self, tokens: &Tokens) -> Result<()> {
        let text =
            serde_json::to_string(tokens).map_err(|e| store_error("cannot write the tokens", e))?;
        self.store.save(self.account(), &text)
    }

    pub fn kept(&self) -> Result<Option<Tokens>> {
        Ok(self
            .store
            .load(self.account())?
            .and_then(|t| serde_json::from_str(&t).ok()))
    }

    pub fn forget(&self) -> Result<bool> {
        self.store.forget(self.account())
    }

    /// Valid tokens: the kept ones, or renewed ones (kept again); or why there are none. Nothing kept reads as
    /// [`Refused::SignInAgain`].
    pub fn current(&self) -> Result<std::result::Result<Tokens, Refused>> {
        let Some(t) = self.kept()? else {
            return Ok(Err(Refused::SignInAgain));
        };
        if !t.due(MARGIN) {
            return Ok(Ok(t));
        }
        let Some(refresh) = t.refresh.as_deref() else {
            return Ok(Err(Refused::SignInAgain));
        };
        match renew(self.http, self.forge, self.client_id, refresh)? {
            Renewal::Renewed(fresh) => {
                self.keep(&fresh)?;
                Ok(Ok(fresh))
            }
            Renewal::Refused(r) => Ok(Err(r)),
        }
    }
}

/// Seconds the access token still lives; `None` when the forge did not say.
pub fn remaining(t: &Tokens) -> Option<u64> {
    t.expires.map(|e| e.saturating_sub(now()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_store_keeps_forgets_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileStore {
            dir: dir.path().join("s"),
        };
        assert_eq!(s.load("https://f.example").unwrap(), None);
        s.save("https://f.example", "secret").unwrap();
        assert_eq!(
            s.load("https://f.example").unwrap().as_deref(),
            Some("secret")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(s.file("https://f.example"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(s.forget("https://f.example").unwrap());
        assert!(!s.forget("https://f.example").unwrap());
    }
}
