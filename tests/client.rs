//! The in-process client against a small local server: redirects, credential headers, settings.
use cidf::http::{Client, Http, Method, Redirects, Request, Settings};
use cidf::{Error, TransportKind};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::Duration;

/// Serves on 127.0.0.1 and answers by path; `localhost` reaches it as another origin.
fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let method = parts.next().unwrap_or("").to_owned();
            let path = parts.next().unwrap_or("").to_owned();
            let mut headers = Vec::new();
            let mut length = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                let h = h.trim_end().to_owned();
                if h.is_empty() {
                    break;
                }
                let (k, v) = h.split_once(':').unwrap();
                let k = k.to_ascii_lowercase();
                if k == "content-length" {
                    length = v.trim().parse().unwrap();
                }
                headers.push(format!("{k}={}", v.trim()));
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let hop = |status: &str, to: String| {
                format!("HTTP/1.1 {status}\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            };
            let answer = match path.as_str() {
                "/same" => hop("302 Found", "/echo".into()),
                "/other" => hop("302 Found", format!("http://localhost:{port}/echo")),
                "/twice" => hop("302 Found", "/same".into()),
                "/see" => hop("303 See Other", "/echo".into()),
                "/temporary" => hop("307 Temporary Redirect", "echo".into()),
                _ => {
                    headers.sort();
                    let text = format!(
                        "{method} {path}\n{}\nbody={}",
                        headers.join("\n"),
                        String::from_utf8_lossy(&body)
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                        text.len()
                    )
                }
            };
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    port
}

/// The kind of the transport failure an exchange ended in; any other outcome fails the test.
fn kind(outcome: cidf::Result<cidf::http::Response>) -> TransportKind {
    match outcome {
        Err(Error::Transport { kind, .. }) => kind,
        other => panic!("expected a transport failure, got {other:?}"),
    }
}

fn client(redirects: Redirects) -> Client {
    Client::with(Settings {
        timeout: Duration::from_secs(10),
        connect_timeout: Some(Duration::from_secs(5)),
        redirects,
        ambient_proxy: false,
        ..Settings::default()
    })
}

fn with_credentials(method: Method, url: String) -> Request {
    Request::new(method, url)
        .header("Authorization", "token s3cr3t-a")
        .header("PRIVATE-TOKEN", "s3cr3t-b")
        .header("Cookie", "s3cr3t-c")
        .header("X-Kept", "yes")
}

fn text(r: &cidf::http::Response) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

#[test]
fn a_redirect_on_the_same_origin_keeps_the_credential() {
    let port = serve();
    let r = client(Redirects::Follow(5))
        .send(&with_credentials(
            Method::Get,
            format!("http://127.0.0.1:{port}/same"),
        ))
        .unwrap();
    let t = text(&r);
    assert_eq!(r.status, 200);
    assert_eq!(r.url, format!("http://127.0.0.1:{port}/echo"));
    for h in [
        "authorization=token s3cr3t-a",
        "private-token=s3cr3t-b",
        "cookie=s3cr3t-c",
        "x-kept=yes",
    ] {
        assert!(t.contains(h), "{h} missing in {t}");
    }
}

#[test]
fn a_redirect_to_another_origin_drops_every_credential_header() {
    let port = serve();
    let r = client(Redirects::Follow(5))
        .send(&with_credentials(
            Method::Get,
            format!("http://127.0.0.1:{port}/other"),
        ))
        .unwrap();
    let t = text(&r);
    assert_eq!(r.url, format!("http://localhost:{port}/echo"));
    assert!(t.contains("x-kept=yes"), "{t}");
    for h in ["authorization", "private-token", "cookie"] {
        assert!(!t.contains(h), "{h} reached the other origin: {t}");
    }
}

#[test]
fn without_following_the_redirect_comes_back_with_its_location() {
    let port = serve();
    let r = client(Redirects::None)
        .send(&Request::new(
            Method::Head,
            format!("http://127.0.0.1:{port}/same"),
        ))
        .unwrap();
    assert_eq!(r.status, 302);
    assert_eq!(r.header("location"), Some("/echo"));
}

#[test]
fn one_hop_too_many_is_an_error() {
    let port = serve();
    let twice = format!("http://127.0.0.1:{port}/twice");
    assert_eq!(
        kind(client(Redirects::Follow(1)).send(&Request::new(Method::Get, twice.clone()))),
        TransportKind::Limit
    );
    let r = client(Redirects::Follow(2))
        .send(&Request::new(Method::Get, twice))
        .unwrap();
    assert_eq!(r.status, 200);
}

#[test]
fn see_other_turns_a_post_into_a_get_and_307_keeps_it() {
    let port = serve();
    let c = client(Redirects::Follow(5));
    let post = |path: &str| {
        Request::new(Method::Post, format!("http://127.0.0.1:{port}{path}"))
            .json(&serde_json::json!({"a": 1}))
    };
    let t = text(&c.send(&post("/see")).unwrap());
    assert!(t.starts_with("GET /echo\n"), "{t}");
    assert!(!t.contains("content-type") && t.ends_with("body="), "{t}");
    let t = text(&c.send(&post("/temporary")).unwrap());
    assert!(t.starts_with("POST /echo\n"), "{t}");
    assert!(t.ends_with(r#"body={"a":1}"#), "{t}");
}

#[test]
fn https_only_refuses_plain_http() {
    let port = serve();
    let c = Client::with(Settings {
        https_only: true,
        ambient_proxy: false,
        ..Settings::default()
    });
    assert_eq!(
        kind(c.send(&Request::new(
            Method::Get,
            format!("http://127.0.0.1:{port}/echo")
        ))),
        TransportKind::Other
    );
}

#[test]
fn the_body_limit_holds() {
    let port = serve();
    let c = client(Redirects::None).with_limit(8);
    assert_eq!(
        kind(c.send(&Request::new(
            Method::Get,
            format!("http://127.0.0.1:{port}/echo")
        ))),
        TransportKind::Limit
    );
}

#[test]
fn credential_headers_are_never_printed() {
    let shown = format!("{:?}", with_credentials(Method::Get, "https://x/".into()));
    assert!(!shown.contains("s3cr3t"), "{shown}");
    assert!(shown.contains("yes"));
}

#[test]
fn roots_take_only_the_certificates_of_a_pem_text() {
    use cidf::http::Roots;
    let pem = include_bytes!("data/example-ca.pem");
    match Roots::only_pem(pem).unwrap() {
        Roots::Only(certs) => assert_eq!(certs.len(), 1),
        Roots::System => panic!("expected the PEM's certificate"),
    }
    let two = [&pem[..], &pem[..]].concat();
    assert_eq!(
        format!("{:?}", Roots::only_pem(&two).unwrap()),
        "Only(2 certificate(s))"
    );
    assert!(Roots::only_pem(b"").is_err());
    assert!(Roots::only_pem(b"not a certificate").is_err());
    assert!(matches!(Settings::default().roots, Roots::System));
}

/// Accepts connections and runs `behave` on each, on its own thread; returns the port.
fn misbehave(behave: fn(std::net::TcpStream)) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || behave(stream));
        }
    });
    port
}

#[test]
fn a_port_nobody_listens_on_is_a_connect_failure() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let outcome = client(Redirects::None).send(&Request::new(
        Method::Get,
        format!("http://127.0.0.1:{port}/"),
    ));
    assert_eq!(kind(outcome), TransportKind::Connect);
}

#[test]
fn a_connection_closed_before_the_answer_is_a_reset() {
    let port = misbehave(drop);
    let outcome = client(Redirects::None).send(&Request::new(
        Method::Get,
        format!("http://127.0.0.1:{port}/"),
    ));
    assert_eq!(kind(outcome), TransportKind::Reset);
}

#[test]
fn a_server_that_never_answers_is_a_timeout() {
    let port = misbehave(|mut stream| {
        let mut sink = [0u8; 1024];
        let _ = stream.read(&mut sink);
        std::thread::sleep(Duration::from_secs(5));
    });
    let c = Client::with(Settings {
        timeout: Duration::from_millis(300),
        ambient_proxy: false,
        ..Settings::default()
    });
    let outcome = c.send(&Request::new(
        Method::Get,
        format!("http://127.0.0.1:{port}/"),
    ));
    assert_eq!(kind(outcome), TransportKind::Timeout);
}

/// A client bounded by idleness alone: no cap on total time, `stall` per read and write.
fn stalling() -> Client {
    Client::with(Settings {
        timeout: Duration::MAX,
        stall: Some(Duration::from_millis(300)),
        ambient_proxy: false,
        ..Settings::default()
    })
}

#[test]
fn a_stalled_answer_fails_by_idleness_not_by_total_time() {
    // Headers arrive, then nothing: the stall bound ends it, though no total cap applies.
    let port = misbehave(|mut stream| {
        let mut sink = [0u8; 1024];
        let _ = stream.read(&mut sink);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n");
        std::thread::sleep(Duration::from_secs(5));
    });
    let started = std::time::Instant::now();
    let outcome = stalling().send(&Request::new(
        Method::Get,
        format!("http://127.0.0.1:{port}/"),
    ));
    assert!(started.elapsed() < Duration::from_secs(3), "{outcome:?}");
    match outcome {
        Err(Error::Transport { kind, detail }) => {
            assert_eq!(kind, TransportKind::Timeout);
            assert!(detail.contains("stall"), "{detail}");
        }
        other => panic!("expected a stalled transport failure, got {other:?}"),
    }
}

#[test]
fn a_trickle_that_keeps_moving_is_never_cut_however_long_it_takes() {
    // A byte every 100 ms for 1.5 s: well past `stall` in total, never idle for `stall`.
    let port = misbehave(|mut stream| {
        let mut sink = [0u8; 1024];
        let _ = stream.read(&mut sink);
        let body = b"0123456789abcde";
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        );
        for byte in body {
            std::thread::sleep(Duration::from_millis(100));
            if stream.write_all(std::slice::from_ref(byte)).is_err() {
                return;
            }
        }
    });
    let started = std::time::Instant::now();
    let r = stalling()
        .send(&Request::new(
            Method::Get,
            format!("http://127.0.0.1:{port}/"),
        ))
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1400));
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"0123456789abcde");
}

#[test]
fn a_peer_that_does_not_speak_tls_is_a_certificate_failure_not_a_reset() {
    let port = misbehave(|mut stream| {
        let mut sink = [0u8; 1024];
        let _ = stream.read(&mut sink);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    });
    let outcome = client(Redirects::None).send(&Request::new(
        Method::Get,
        format!("https://127.0.0.1:{port}/"),
    ));
    assert_eq!(kind(outcome), TransportKind::Certificate);
}

/// A throwaway CA and a server certificate for 127.0.0.1, made fresh for each run: (CA PEM, server certificate, server key).
fn throwaway_pki() -> (
    String,
    rustls::pki_types::CertificateDer<'static>,
    rustls::pki_types::PrivateKeyDer<'static>,
) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    let key = rustls::pki_types::PrivateKeyDer::try_from(leaf_key.serialize_der()).unwrap();
    (ca.pem(), leaf.der().clone(), key)
}

/// A TLS server on 127.0.0.1 (the aws-lc-rs provider cidf links) with a certificate from [`throwaway_pki`]; returns its
/// port and the PEM of the CA that signed it.
fn serve_tls() -> (u16, String) {
    let (ca_pem, cert, key) = throwaway_pki();
    let certs = vec![cert];
    let config = std::sync::Arc::new(
        rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let config = config.clone();
            std::thread::spawn(move || {
                let Ok(conn) = rustls::ServerConnection::new(config) else {
                    return;
                };
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut seen = Vec::new();
                let mut byte = [0u8; 1];
                while !seen.ends_with(b"\r\n\r\n") {
                    match tls.read(&mut byte) {
                        Ok(1) => seen.push(byte[0]),
                        _ => return,
                    }
                }
                let body = "secure";
                let _ = tls.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            });
        }
    });
    (port, ca_pem)
}

#[test]
fn https_through_a_private_ca_works_and_the_system_roots_refuse_it() {
    let (port, ca_pem) = serve_tls();
    let url = format!("https://127.0.0.1:{port}/");
    let trusting = Client::with(Settings {
        timeout: Duration::from_secs(10),
        ambient_proxy: false,
        roots: cidf::http::Roots::only_pem(ca_pem.as_bytes()).unwrap(),
        ..Settings::default()
    });
    let answer = trusting
        .send(&Request::new(Method::Get, url.clone()))
        .unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, b"secure");
    let outcome = client(Redirects::None).send(&Request::new(Method::Get, url));
    assert_eq!(kind(outcome), TransportKind::Certificate);
}

#[test]
fn an_address_that_never_answers_ends_at_the_connect_bound_without_a_total_cap() {
    // 192.0.2.1 is TEST-NET-1 (RFC 5737): nothing answers there, so the connect hangs until a bound ends it (a host
    // without a route fails at once, which passes too). No total cap applies; the connect bound must end it.
    let client = Client::with(Settings {
        timeout: Duration::MAX,
        stall: Some(Duration::from_secs(60)),
        connect_timeout: Some(Duration::from_millis(500)),
        ambient_proxy: false,
        ..Settings::default()
    });
    let started = std::time::Instant::now();
    let outcome = client.send(&Request::new(Method::Get, "http://192.0.2.1:9/"));
    assert!(started.elapsed() < Duration::from_secs(5), "{outcome:?}");
    assert!(
        matches!(outcome, Err(Error::Transport { .. })),
        "{outcome:?}"
    );
}

#[test]
fn no_total_cap_and_no_connect_timeout_falls_back_to_the_uncapped_connect_bound() {
    let uncapped = Settings {
        timeout: Duration::MAX,
        connect_timeout: None,
        ..Settings::default()
    };
    assert_eq!(uncapped.connect_bound(), Some(cidf::http::CONNECT_UNCAPPED));
    let own = Settings {
        timeout: Duration::MAX,
        connect_timeout: Some(Duration::from_secs(5)),
        ..Settings::default()
    };
    assert_eq!(own.connect_bound(), Some(Duration::from_secs(5)));
    // With a total cap and no connect timeout, the total cap alone bounds the connect, as before.
    assert_eq!(Settings::default().connect_bound(), None);
}

/// A transport which fails on the way `left` times and then answers.
struct Failing {
    left: std::sync::Mutex<u32>,
}

impl Http for Failing {
    fn send(&self, _: &Request) -> cidf::Result<cidf::http::Response> {
        let mut left = self.left.lock().unwrap();
        if *left > 0 {
            *left -= 1;
            return Err(Error::Transport {
                kind: TransportKind::Connect,
                detail: "away".into(),
            });
        }
        Ok(cidf::http::Response {
            status: 200,
            headers: Vec::new(),
            body: b"back".to_vec(),
            url: String::new(),
        })
    }
}

#[test]
fn an_absence_of_the_forge_is_waited_out_beyond_the_attempts() {
    // seven failures and five attempts: only the wait lets the eighth happen
    let failing = Failing {
        left: std::sync::Mutex::new(7),
    };
    let asked = std::sync::atomic::AtomicU32::new(0);
    let http = cidf::http::Retry::new(failing, Duration::ZERO)
        .while_away_asking(Duration::ZERO, move || {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % 3 == 2
        });
    let answer = http
        .send(&Request::new(Method::Get, "http://forge/x"))
        .unwrap();
    assert_eq!(answer.body, b"back");
}

#[test]
fn a_forge_which_is_there_costs_the_attempts_and_no_more() {
    let failing = Failing {
        left: std::sync::Mutex::new(7),
    };
    let http =
        cidf::http::Retry::new(failing, Duration::ZERO).while_away_asking(Duration::ZERO, || true);
    let outcome = http.send(&Request::new(Method::Get, "http://forge/x"));
    assert!(outcome.is_err());
}

/// An exchange which sends has its own patience, also in a plain [`Client`]: the answer may come long after the last
/// byte was written.
#[test]
fn a_sending_exchange_waits_longer_for_its_answer_than_a_read() {
    use cidf::http::{Client, Http, Method, Request, Settings};
    use std::io::{Read, Write};
    use std::time::Duration;
    assert_eq!(
        Settings::default().stall_sending,
        Some(cidf::http::SILENT_SENDING)
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/file", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            std::thread::spawn(move || {
                let _ = stream.read(&mut [0u8; 4096]);
                std::thread::sleep(Duration::from_millis(600));
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            });
        }
    });
    let client = Client::with(Settings {
        stall: Some(Duration::from_millis(150)),
        stall_sending: Some(Duration::from_secs(20)),
        timeout: Duration::MAX,
        ambient_proxy: false,
        ..Settings::default()
    });
    let mut upload = Request::new(Method::Post, &url);
    upload.body = Some(b"data".to_vec());
    assert_eq!(client.send(&upload).unwrap().body, b"ok");
    assert!(client.send(&Request::new(Method::Get, &url)).is_err());
}
