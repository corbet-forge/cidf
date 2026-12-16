//! A person's sign-in: OAuth 2.0 authorization code with PKCE (RFC 7636) to a loopback address (RFC 8252). The program
//! is a public client: no secret, only the client id of the application the forge's operators registered for it, a value
//! the program's settings supply (this crate knows none). Renewal is quiet: the refresh token buys a new access token
//! without the browser, until the forge refuses it.
//!
//! ```no_run
//! # fn main() -> cidf::Result<()> {
//! let http = cidf::http::Client::default();
//! let forge = cidf::detect(&http, "https://forge.example", None)?;
//! let flow = cidf::SignIn::start(&forge, "the-client-id")?;
//! println!("Open {}", flow.url());           // or open the person's browser with it
//! let tokens = flow.finish(&http, std::time::Duration::from_secs(600))?;
//! # Ok(()) }
//! ```
use crate::forge::{Forge, Kind};
use crate::http::{Http, Method, Request};
use crate::url::{encode, query_pairs};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The tokens of one sign-in. Never printed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub access: String,
    /// Absent when the forge gives none: then the sign-in ends with the access token.
    pub refresh: Option<String>,
    /// The Unix second after which the access token is no longer accepted, when the forge says.
    pub expires: Option<u64>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

impl Tokens {
    /// Whether the access token runs out within `margin` seconds.
    pub fn due(&self, margin: u64) -> bool {
        self.expires.is_some_and(|e| e <= now() + margin)
    }

    pub fn token(&self) -> crate::Token {
        crate::Token::new(self.access.clone())
    }
}

/// Why the forge refused a renewal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The refresh token ran out, or the person withdrew the program's access: sign in again.
    SignInAgain,
    /// The forge no longer knows the program's application: its operators removed or disabled it.
    ApplicationGone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Renewal {
    Renewed(Tokens),
    Refused(Refused),
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn b64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn random(n: usize) -> Result<Vec<u8>> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| Error::SignIn(format!("no randomness: {e}")))?;
    Ok(b)
}

/// A PKCE pair: the verifier and its S256 challenge.
pub fn pkce() -> Result<(String, String)> {
    let verifier = b64url(&random(32)?);
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

/// The authorization and token endpoints of a kind of forge. Only kinds whose sign-in has been run are listed.
fn endpoints(forge: &Forge) -> Result<(String, String)> {
    match forge.kind {
        Kind::Forgejo | Kind::Gitea => Ok((
            format!("{}/login/oauth/authorize", forge.base),
            format!("{}/login/oauth/access_token", forge.base),
        )),
        kind => Err(Error::NotSupported {
            kind,
            operation: "signing in",
        }),
    }
}

/// A sign-in under way: the loopback address listens, the browser goes to [`SignIn::url`].
pub struct SignIn {
    listener: TcpListener,
    url: String,
    redirect: String,
    verifier: String,
    state: String,
    token_endpoint: String,
    client_id: String,
}

impl SignIn {
    /// Listen on a free loopback port and build the address the person opens. The application must allow the redirect
    /// `http://127.0.0.1/` (any port, RFC 8252 7.3).
    pub fn start(forge: &Forge, client_id: &str) -> Result<Self> {
        let (authorize, token_endpoint) = endpoints(forge)?;
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| Error::SignIn(format!("no loopback port: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::SignIn(e.to_string()))?
            .port();
        let redirect = format!("http://127.0.0.1:{port}/");
        let (verifier, challenge) = pkce()?;
        let state = b64url(&random(16)?);
        let url = format!(
            "{authorize}?client_id={}&redirect_uri={}&response_type=code&state={}&code_challenge={}&code_challenge_method=S256",
            encode(client_id),
            encode(&redirect),
            encode(&state),
            encode(&challenge)
        );
        Ok(Self {
            listener,
            url,
            redirect,
            verifier,
            state,
            token_endpoint,
            client_id: client_id.to_owned(),
        })
    }

    /// The address the person opens in a browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Wait for the browser's return (at most `timeout`), then trade the code for tokens.
    pub fn finish(self, http: &dyn Http, timeout: Duration) -> Result<Tokens> {
        let deadline = Instant::now() + timeout;
        self.listener
            .set_nonblocking(true)
            .map_err(|e| Error::SignIn(e.to_string()))?;
        loop {
            let (mut stream, _) = match self.listener.accept() {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() > deadline {
                        return Err(Error::SignIn(format!(
                            "not completed within {} seconds",
                            timeout.as_secs()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                Err(e) => return Err(Error::SignIn(e.to_string())),
            };
            let Some(target) = request_target(&stream) else {
                continue;
            };
            let q = query_pairs(&target);
            let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            if get("state").is_none() {
                // Not the return of the sign-in (a browser asking for an icon): wait on.
                reply(&mut stream, 404, "");
                continue;
            }
            if get("state").as_deref() != Some(self.state.as_str()) {
                reply(&mut stream, 400, "This answer does not belong to this sign-in. Close this window and start again.");
                return Err(Error::SignIn("the answer did not match the sign-in".into()));
            }
            let Some(code) = get("code") else {
                reply(
                    &mut stream,
                    200,
                    "The sign-in was not allowed. You can close this window.",
                );
                let why = get("error").unwrap_or_else(|| "no code".into());
                return Err(Error::SignIn(format!("not allowed ({why})")));
            };
            let form = [
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", self.redirect.as_str()),
                ("client_id", self.client_id.as_str()),
                ("code_verifier", self.verifier.as_str()),
            ];
            let answer = http.send(
                &Request::new(Method::Post, &self.token_endpoint)
                    .header("Accept", "application/json")
                    .form(&form),
            )?;
            if answer.status != 200 {
                reply(
                    &mut stream,
                    200,
                    "The forge did not complete the sign-in. Close this window and start again.",
                );
                return Err(Error::SignIn(format!(
                    "the forge answered {}: {}",
                    answer.status,
                    answer.excerpt()
                )));
            }
            reply(
                &mut stream,
                200,
                "You are signed in. You can close this window.",
            );
            return tokens(&answer.json()?);
        }
    }
}

/// The request target of the browser's request (`/?code=...`).
fn request_target(stream: &TcpStream) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    (parts.next()? == "GET").then(|| parts.next().map(str::to_owned))?
}

fn reply(stream: &mut TcpStream, status: u16, text: &str) {
    let body = if text.is_empty() {
        String::new()
    } else {
        format!("<!DOCTYPE html><meta charset=utf-8><title>Sign-in</title><p style=\"font:16px sans-serif\">{text}</p>")
    };
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn tokens(answer: &serde_json::Value) -> Result<Tokens> {
    let access = answer["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::SignIn("the forge gave no access token".into()))?;
    Ok(Tokens {
        access: access.to_owned(),
        refresh: answer["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        expires: answer["expires_in"].as_u64().map(|s| now() + s),
    })
}

/// A new access token from the refresh token, without the browser; or the forge's refusal. A forge that cannot be
/// reached is an error, not a refusal: the kept tokens stay.
pub fn renew(http: &dyn Http, forge: &Forge, client_id: &str, refresh: &str) -> Result<Renewal> {
    let (_, token_endpoint) = endpoints(forge)?;
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh),
        ("client_id", client_id),
    ];
    let answer = http.send(
        &Request::new(Method::Post, token_endpoint)
            .header("Accept", "application/json")
            .form(&form),
    )?;
    match answer.status {
        200 => {
            let mut t = tokens(&answer.json()?)?;
            // A forge that does not rotate the refresh token keeps the old one valid.
            t.refresh = t.refresh.or_else(|| Some(refresh.to_owned()));
            Ok(Renewal::Renewed(t))
        }
        400 | 401 => {
            let error = answer
                .json()
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_owned))
                .unwrap_or_default();
            Ok(Renewal::Refused(match error.as_str() {
                "invalid_client" | "unauthorized_client" => Refused::ApplicationGone,
                _ => Refused::SignInAgain,
            }))
        }
        status => Err(Error::Status {
            status,
            body: answer.excerpt(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_the_s256_of_the_verifier() {
        // RFC 7636, appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            b64url(&Sha256::digest(verifier.as_bytes())),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (v, c) = pkce().unwrap();
        assert_eq!(v.len(), 43);
        assert_eq!(c, b64url(&Sha256::digest(v.as_bytes())));
    }

    #[test]
    fn sign_in_is_typed_unsupported_where_it_has_not_been_run() {
        let f = Forge::new(Kind::Github, "github.com").unwrap();
        assert!(matches!(
            SignIn::start(&f, "x"),
            Err(Error::NotSupported {
                kind: Kind::Github,
                ..
            })
        ));
        let f = Forge::new(Kind::Forgejo, "forge.example").unwrap();
        let s = SignIn::start(&f, "app id").unwrap();
        assert!(s.url().starts_with("https://forge.example/login/oauth/authorize?client_id=app%20id&redirect_uri=http%3A%2F%2F127.0.0.1%3A"));
        assert!(s.url().contains("code_challenge_method=S256"));
    }
}
