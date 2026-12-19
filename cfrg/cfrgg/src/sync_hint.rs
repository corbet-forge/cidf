//! The tag pusher's hint to the forge bridge (operating model R45).
//!
//! A release reaches a copy through the bridge's release module, but only once its tag is on the copy. A tag that
//! arrives late (a held or paced push) would leave the release `pending_tag` until a run by hand, so every cfrg
//! pusher, right after a push that brought a tag to a copy, posts `{"repository": "OWNER/REPO", "tag": "TAG"}` to
//! the bridge's `/hooks/sync`, signed like Forgejo's own deliveries: the hex HMAC-SHA256 of the raw body in
//! `X-Forgejo-Signature`, with the Forgejo key of the bridge (`hmac_forgejo`). The request carries no authority:
//! the bridge reads everything else from Forgejo, so a repeated hint only repeats an idempotent sync.
//!
//! A hint that fails never fails the push that preceded it; the pusher reports it.
use crate::{failure, Result};
use cfrgl::hmac::hmac_sha256;
use cidf::http::{Http, Method, Redirects, Request, Roots, Settings};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

/// The longest the hint's exchange may take (the old curl `--max-time`).
const EXCHANGE: Duration = Duration::from_secs(30);
/// The bridge answers `202` with a short body; more than this is not an answer of the bridge.
const ANSWER_LIMIT: u64 = 1024 * 1024;

/// Where the hint goes. Optional in each pusher's configuration: without it no hint is sent.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SyncHint {
    /// The bridge's internal route, `https://<bridge>/hooks/sync`.
    pub url: String,
    /// The environment variable that holds the HMAC key (the bridge's `hmac_forgejo`).
    pub key_env: String,
    /// CA bundle that verifies the bridge's certificate (the cluster's service CA); the system bundle when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<PathBuf>,
}

/// The exact body of one hint.
pub fn body(repository: &str, tag: &str) -> String {
    serde_json::json!({"repository": repository, "tag": tag}).to_string()
}

/// `X-Forgejo-Signature` of a body: lowercase hex HMAC-SHA256.
pub fn signature(key: &[u8], body: &str) -> String {
    hmac_sha256(key, body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl SyncHint {
    pub fn validate(&self) -> Result<()> {
        if !self.url.starts_with("https://") || !self.url.ends_with("/hooks/sync") {
            return Err(failure(
                "sync_hint.url must be the bridge's https://…/hooks/sync",
            ));
        }
        if self.key_env.is_empty()
            || !self
                .key_env
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(failure(
                "sync_hint.key_env must name an environment variable",
            ));
        }
        Ok(())
    }

    /// The settings of the hint's client: HTTPS only, no redirect followed, 10 s to connect, the proxy named by the
    /// environment (the hint inherited the whole environment), and only `ca_file`'s certificates when it is set (the
    /// system's otherwise). An unreadable file or one without a certificate fails the hint.
    pub fn settings(&self) -> Result<Settings> {
        let roots = match &self.ca_file {
            Some(file) => Roots::only_pem(&std::fs::read(file)?)?,
            None => Roots::System,
        };
        Ok(Settings {
            user_agent: concat!("cfrg/", env!("CARGO_PKG_VERSION")).to_owned(),
            timeout: EXCHANGE,
            connect_timeout: Some(Duration::from_secs(10)),
            limit: ANSWER_LIMIT,
            redirects: Redirects::None,
            https_only: true,
            ambient_proxy: true,
            roots,
        })
    }

    /// The one request of a hint: the signature is a header, the body the exact text that was signed.
    fn request(&self, repository: &str, tag: &str, key: &str) -> Request {
        let body = body(repository, tag);
        let mut request = Request::new(Method::Post, self.url.clone())
            .header("Content-Type", "application/json")
            .header("X-Forgejo-Signature", signature(key.as_bytes(), &body));
        request.body = Some(body.into_bytes());
        request
    }

    /// Post one hint on `http` (a client with [`SyncHint::settings`]) and return the HTTP status (202 = queued). The key
    /// is read from the environment here, so a missing key fails only the hint.
    pub fn send(&self, http: &dyn Http, repository: &str, tag: &str) -> Result<u16> {
        self.validate()?;
        let key = std::env::var(&self.key_env)
            .map_err(|_| failure(format!("{} is not set", self.key_env)))?;
        Ok(http.send(&self.request(repository, tag, &key))?.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_and_its_signature_are_what_the_bridge_verifies() {
        let body = body("example-fsl/ccvl", "v0.1.0");
        assert_eq!(body, r#"{"repository":"example-fsl/ccvl","tag":"v0.1.0"}"#);
        // `printf %s "$body" | openssl dgst -sha256 -hmac k -hex`
        assert_eq!(
            signature(b"k", &body),
            "d7012c72f7fab4240d594994744f099704ebf77ca75c76ac6d08274f327ff2f1"
        );
        assert!(cfrgl::hmac::verify_signature(
            b"k",
            body.as_bytes(),
            &signature(b"k", &body)
        ));
    }

    #[test]
    fn the_request_carries_the_signed_body_and_the_signature_only_as_a_header() {
        let hint = SyncHint {
            url: "https://bridge.test/hooks/sync".into(),
            key_env: "CFRG_SYNC_HINT_KEY".into(),
            ca_file: None,
        };
        let request = hint.request("o/r", "v1", "k");
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.url, "https://bridge.test/hooks/sync");
        let body = request.body.clone().unwrap();
        assert_eq!(body, br#"{"repository":"o/r","tag":"v1"}"#);
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        let sig = header("x-forgejo-signature").unwrap();
        assert!(cfrgl::hmac::verify_signature(b"k", &body, &sig));
        assert_eq!(header("content-type").as_deref(), Some("application/json"));
        assert!(!request.url.contains(&sig) && !String::from_utf8_lossy(&body).contains(&sig));
    }

    #[test]
    fn the_client_keeps_what_the_curl_flags_said_and_trusts_only_the_given_ca() {
        let mut hint = SyncHint {
            url: "https://bridge.test/hooks/sync".into(),
            key_env: "CFRG_SYNC_HINT_KEY".into(),
            ca_file: None,
        };
        let s = hint.settings().unwrap();
        assert!(s.https_only, "--proto =https");
        assert_eq!(s.redirects, Redirects::None, "no --location");
        assert!(s.ambient_proxy, "curl inherited the whole environment");
        assert_eq!(s.connect_timeout, Some(Duration::from_secs(10)));
        assert_eq!(s.timeout, Duration::from_secs(30), "--max-time");
        assert!(matches!(s.roots, Roots::System));
        let dir = tempfile::tempdir().unwrap();
        hint.ca_file = Some(dir.path().join("absent.pem"));
        assert!(hint.settings().is_err(), "an unreadable CA fails the hint");
        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "no certificate here").unwrap();
        hint.ca_file = Some(empty);
        assert!(hint.settings().is_err(), "a CA file without a certificate");
    }

    #[test]
    fn only_an_https_bridge_route_and_a_plain_variable_are_accepted() {
        let ok = SyncHint {
            url: "https://forge-bridge.example:5443/hooks/sync".into(),
            key_env: "CFRG_SYNC_HINT_KEY".into(),
            ca_file: None,
        };
        assert!(ok.validate().is_ok());
        for bad in [
            SyncHint {
                url: "http://forge-bridge.example/hooks/sync".into(),
                ..ok.clone()
            },
            SyncHint {
                url: "https://forge-bridge.example/hooks/release".into(),
                ..ok.clone()
            },
            SyncHint {
                key_env: "key; rm".into(),
                ..ok.clone()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
