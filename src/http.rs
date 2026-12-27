//! HTTP: one trait every driver speaks through, and one in-process client for it. Tests and programs with their own
//! client implement [`Http`]; the crate never shells out.
use crate::{Error, Result, TransportKind};
#[cfg(feature = "blocking")]
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Put,
    Delete,
    Head,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
            Method::Head => "HEAD",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// The headers that carry a credential: never printed, never sent on to another origin after a redirect.
pub const SECRET_HEADERS: [&str; 3] = ["authorization", "private-token", "cookie"];

fn is_secret(name: &str) -> bool {
    SECRET_HEADERS.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// The values of [`SECRET_HEADERS`] are never printed.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let v = if is_secret(k) { "<hidden>" } else { v.as_str() };
                (k.as_str(), v)
            })
            .collect();
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

impl Request {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    pub fn json(self, value: &serde_json::Value) -> Self {
        let mut r = self.header("Content-Type", "application/json");
        r.body = Some(value.to_string().into_bytes());
        r
    }

    /// The request with raw bytes as its body.
    pub fn bytes(self, content_type: &str, body: Vec<u8>) -> Self {
        let mut r = self.header("Content-Type", content_type);
        r.body = Some(body);
        r
    }

    pub fn form(self, fields: &[(&str, &str)]) -> Self {
        let text = fields
            .iter()
            .map(|(k, v)| format!("{}={}", crate::url::encode(k), crate::url::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut r = self.header("Content-Type", "application/x-www-form-urlencoded");
        r.body = Some(text.into_bytes());
        r
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The address that answered, after redirects.
    pub url: String,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Result<serde_json::Value> {
        serde_json::from_slice(&self.body).map_err(|e| Error::Answer(format!("not JSON: {e}")))
    }

    /// The words a forge gave for a refused exchange: a top-level `message`, Bitbucket's `error.message`, or the start of the body.
    pub fn message(&self) -> String {
        self.json()
            .ok()
            .and_then(|v| {
                v.get("message")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        v.pointer("/error/message")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
            })
            .unwrap_or_else(|| self.excerpt())
    }

    /// The start of the body, for an error message.
    pub fn excerpt(&self) -> String {
        let text = String::from_utf8_lossy(&self.body);
        let text = text.trim();
        match text.char_indices().nth(300) {
            Some((i, _)) => format!("{}...", &text[..i]),
            None => text.to_owned(),
        }
    }

    /// The `rel="next"` target of a `Link` header, if any.
    pub fn next_link(&self) -> Option<String> {
        let link = self.header("link")?;
        link.split(',').find_map(|part| {
            let (target, params) = part.split_once(';')?;
            params
                .split(';')
                .any(|p| p.trim() == "rel=\"next\"")
                .then(|| {
                    target
                        .trim()
                        .trim_start_matches('<')
                        .trim_end_matches('>')
                        .to_owned()
                })
        })
    }
}

/// The transport. One call, one exchange; whether redirects are followed is the implementation's setting.
pub trait Http: Send + Sync {
    fn send(&self, request: &Request) -> Result<Response>;

    /// Send `request` and write the answer body into `sink` as it arrives, returning the status and headers
    /// with an empty body. No size cap of this crate's applies to a 2xx body: it streams (a host that cannot may
    /// buffer it, which keeps its own limit); a non-2xx answer is not streamed but read as an error body, up to
    /// the transport's limit, as [`Http::send`] reads it. Bytes already written stay written when an error ends
    /// the transfer, so a caller that needs all-or-nothing writes to a temporary place and keeps it only on
    /// success.
    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        let answer = self.send(request)?;
        if (200..300).contains(&answer.status) {
            sink.write_all(&answer.body).map_err(io_error)?;
            Ok(Response {
                body: Vec::new(),
                ..answer
            })
        } else {
            Ok(answer)
        }
    }
}

/// A sink's failure, as the crate's one error type: the words the sink gave, under the transport kind for a
/// local write (`Other`).
pub(crate) fn io_error(error: std::io::Error) -> Error {
    Error::Transport {
        kind: TransportKind::Other,
        detail: format!("writing the answer: {error}"),
    }
}

/// An [`Http`] that sends reads (GET and HEAD) and refuses everything else with [`Error::ReadOnly`], before anything
/// reaches the wire. A program that must only look (a plan of what it would change) builds its client over this, so a
/// write is impossible by construction, whatever the code above it asks for.
#[derive(Debug, Clone)]
pub struct ReadOnly<H>(pub H);

impl<H: Http> Http for ReadOnly<H> {
    fn send(&self, request: &Request) -> Result<Response> {
        match request.method {
            Method::Get | Method::Head => self.0.send(request),
            other => Err(Error::ReadOnly {
                method: other.as_str(),
            }),
        }
    }

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        match request.method {
            Method::Get | Method::Head => self.0.send_to(request, sink),
            other => Err(Error::ReadOnly {
                method: other.as_str(),
            }),
        }
    }
}

/// A shared transport is a transport: one `Arc` of an [`Http`] goes wherever an `Http` is asked for.
impl<T: Http + ?Sized> Http for std::sync::Arc<T> {
    fn send(&self, request: &Request) -> Result<Response> {
        (**self).send(request)
    }

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        (**self).send_to(request, sink)
    }
}

/// A transport that repeats an exchange that failed on the way, so a program need not.
///
/// What it repeats follows from what the failure proves: a `Timeout`, a `Connect` or a `Reset` of a GET or HEAD (they change
/// nothing), and only a `Connect` failure of any other method (nothing was sent; after a reset or a timeout the request may
/// have been applied, so the caller looks at the result before it repeats). A certificate failure, a limit and every
/// other kind end the exchange at once, as does any answer: a 5xx is an answer. `attempts` tries in all, and `delay` times
/// the number of the attempt just failed between them.
///
/// One layer retries per failure kind: this wrapper owns the transport failures (five attempts by default) and never
/// repeats an answer. A caller that retries itself (for instance also on a 5xx) must build its client without `Retry`
/// or with `.attempts(1)`: a loop of three tries around the default five would try a broken exchange 15 times.
pub struct Retry<H> {
    inner: H,
    attempts: u32,
    delay: std::time::Duration,
    away: Option<Away>,
}

/// How [`Retry`] tells that the forge itself is away.
struct Away {
    pause: std::time::Duration,
    answers: Box<dyn Fn() -> bool + Send + Sync>,
}

impl<H: Http> Retry<H> {
    /// Five attempts, a pause of `delay` times the attempt between them.
    pub fn new(inner: H, delay: std::time::Duration) -> Self {
        Self {
            inner,
            attempts: 5,
            delay,
            away: None,
        }
    }

    /// Wait for one forge, without a bound, for as long as it is away: where an exchange which may be repeated failed
    /// on the way (or a read got a `5xx`) and `answers` then says no, it is asked again every `pause` until it says
    /// yes, and the exchange is made anew with no attempt used up. A write whose answer was lost is not repeated, as
    /// without this. Name the program's own forge only.
    pub fn while_away_asking(
        mut self,
        pause: std::time::Duration,
        answers: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.away = Some(Away {
            pause,
            answers: Box::new(answers),
        });
        self
    }

    /// Waits out an absence of the forge; `false`: it was there, or there is none to wait for.
    fn waited(&self) -> bool {
        let Some(away) = &self.away else {
            return false;
        };
        if (away.answers)() {
            return false;
        }
        eprintln!("the forge does not answer: waiting until it does");
        while !(away.answers)() {
            std::thread::sleep(away.pause);
        }
        true
    }

    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts.max(1);
        self
    }

    fn repeatable(request: &Request, error: &Error) -> bool {
        let Error::Transport { kind, .. } = error else {
            return false;
        };
        match kind {
            TransportKind::Connect => true,
            TransportKind::Timeout | TransportKind::Reset => {
                matches!(request.method, Method::Get | Method::Head)
            }
            _ => false,
        }
    }
}

impl<H: Http> Http for Retry<H> {
    fn send(&self, request: &Request) -> Result<Response> {
        let mut attempt = 1;
        loop {
            let read = matches!(request.method, Method::Get | Method::Head);
            match self.inner.send(request) {
                Err(error) if Self::repeatable(request, &error) && self.waited() => {}
                Ok(answer) if read && answer.status >= 500 && self.waited() => {}
                Err(error) if attempt < self.attempts && Self::repeatable(request, &error) => {
                    if !self.delay.is_zero() {
                        std::thread::sleep(self.delay * attempt);
                    }
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        // Bytes already streamed cannot be un-sent, so only a failure before the first byte is repeated —
        // the same rule `send` proves from the failure's kind, narrowed by the sink's word.
        struct Counted<'a> {
            sink: &'a mut dyn std::io::Write,
            seen: u64,
        }
        impl std::io::Write for Counted<'_> {
            fn flush(&mut self) -> std::io::Result<()> {
                self.sink.flush()
            }
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let written = self.sink.write(buf)?;
                self.seen += written as u64;
                Ok(written)
            }
        }
        let mut attempt = 1;
        loop {
            let mut counted = Counted { sink, seen: 0 };
            match self.inner.send_to(request, &mut counted) {
                Err(error)
                    if counted.seen == 0 && Self::repeatable(request, &error) && self.waited() => {}
                Err(error)
                    if attempt < self.attempts
                        && counted.seen == 0
                        && Self::repeatable(request, &error) =>
                {
                    if !self.delay.is_zero() {
                        std::thread::sleep(self.delay * attempt);
                    }
                    attempt += 1;
                }
                other => return other,
            }
        }
    }
}

#[cfg(feature = "blocking")]
/// What [`Client`] does with a redirect (301, 302, 303, 307, 308 with a `Location`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redirects {
    /// Return the redirect itself: its status and its `Location` header.
    None,
    /// Follow at most this many; one more is an error. A credential header ([`SECRET_HEADERS`]) goes only to the
    /// origin (scheme, host, port) it was written for. 307 and 308 keep the method and the body; 301, 302 and 303
    /// turn every method but HEAD into a GET without a body.
    Follow(u8),
}

#[cfg(feature = "blocking")]
/// The certificates a [`Client`] trusts.
#[derive(Clone, Default)]
pub enum Roots {
    /// The system's: its verifier on macOS and Windows; on Linux its certificate store, or the files named by
    /// `SSL_CERT_FILE` / `SSL_CERT_DIR` when they are set.
    #[default]
    System,
    /// Only these (a private CA); the system's are not trusted.
    Only(Vec<ureq::tls::Certificate<'static>>),
}

#[cfg(feature = "blocking")]
impl Roots {
    /// Only the certificates of a PEM text; a text with none is an error.
    pub fn only_pem(pem: &[u8]) -> Result<Self> {
        let mut certs = Vec::new();
        for item in ureq::tls::parse_pem(pem) {
            match item.map_err(|e| Error::Address(format!("certificate: {e}")))? {
                ureq::tls::PemItem::Certificate(c) => certs.push(c),
                _ => continue,
            }
        }
        if certs.is_empty() {
            return Err(Error::Address("no certificate in the PEM text".into()));
        }
        Ok(Roots::Only(certs))
    }
}

#[cfg(feature = "blocking")]
impl std::fmt::Debug for Roots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Roots::System => f.write_str("System"),
            Roots::Only(c) => write!(f, "Only({} certificate(s))", c.len()),
        }
    }
}

#[cfg(feature = "blocking")]
/// The lookup and connect bound of a client with no cap on total time (`timeout: Duration::MAX`) and no
/// `connect_timeout` of its own: "no total cap" never leaves opening a connection to the operating system alone.
pub const CONNECT_UNCAPPED: Duration = Duration::from_secs(30);

/// The longest a read may go without a byte.
#[cfg(feature = "blocking")]
pub const SILENT: Duration = Duration::from_secs(60);
/// The same for an exchange which sends: what was written last still waits in the socket while the answer is awaited
/// (some megabytes, minutes on a slow line), and the program sees none of it leave.
#[cfg(feature = "blocking")]
pub const SILENT_SENDING: Duration = Duration::from_secs(300);
/// The pause before a forge which is away is asked again.
#[cfg(feature = "blocking")]
pub const PAUSE: Duration = Duration::from_secs(10);

#[cfg(feature = "blocking")]
/// The settings of a [`Client`].
#[derive(Debug, Clone)]
pub struct Settings {
    pub user_agent: String,
    /// The longest one request may take in total: every redirect hop the client follows, and the whole body.
    /// `Duration::MAX` means no limit on total time: a request is then bounded only by `stall` and the connect bound
    /// (`connect_timeout`, or [`CONNECT_UNCAPPED`] when that is `None`).
    pub timeout: Duration,
    /// The longest time no byte moves on the connection, reading the answer or sending the body. `None` (the default):
    /// no such bound, so `timeout` alone bounds an exchange. A connection that keeps moving bytes is never cut by it,
    /// however long it takes.
    pub stall: Option<Duration>,
    /// The same for an exchange which sends (any method but GET and HEAD), whose answer is awaited while what was
    /// written last still leaves: [`SILENT_SENDING`] unless set. `None`: `stall`.
    pub stall_sending: Option<Duration>,
    /// The longest the name lookup may take, and then, separately, the longest the connection may take to open (TCP,
    /// a proxy's handshake, TLS). `None`: bounded by `timeout` only, or by [`CONNECT_UNCAPPED`] when `timeout` is
    /// `Duration::MAX`. Not covered: a lookup done by a proxy (it is part of the proxy's answer, so `stall` bounds it),
    /// and a lookup the operating system will not abandon (the client stops waiting for it at the bound, the lookup
    /// itself may go on in the background).
    pub connect_timeout: Option<Duration>,
    /// The largest body the client reads.
    pub limit: u64,
    pub redirects: Redirects,
    /// Refuse every address (and every redirect target) that is not https.
    pub https_only: bool,
    /// Use the proxy named by the environment (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, ...).
    pub ambient_proxy: bool,
    pub roots: Roots,
}

#[cfg(feature = "blocking")]
impl Settings {
    /// The bound the client puts on the name lookup and, separately, on opening the connection: `connect_timeout`,
    /// else [`CONNECT_UNCAPPED`] when there is no total cap (`timeout` is `Duration::MAX`), else none (the total
    /// `timeout` bounds them). A bound on the lookup makes the client wait for it on a thread of its own.
    pub fn connect_bound(&self) -> Option<Duration> {
        self.connect_timeout
            .or((self.timeout == Duration::MAX).then_some(CONNECT_UNCAPPED))
    }

    /// The strictest settings for a hermetic probe: no ambient proxy, no redirects, https only, and the system
    /// roots. Write `Settings { what you need, ..Settings::hermetic() }`: a field added to `Settings` later takes
    /// its hermetic value from here, never a permissive default. This is a full struct literal with no `..`, so
    /// adding a field to `Settings` fails to compile here until someone decides its hermetic value.
    pub fn hermetic() -> Settings {
        Settings {
            // As default: the client names itself the same way.
            user_agent: concat!("cidf/", env!("CARGO_PKG_VERSION")).to_owned(),
            // As default: 60 s in total bounds every exchange (and, with `stall` and `connect_timeout` below, the
            // lookup, the connect and any stall), so no bound here is unbounded.
            timeout: Duration::from_secs(60),
            // No stall bound of its own, unlike the default: the 60 s total `timeout` above bounds every exchange.
            stall: None,
            stall_sending: None,
            // As default: no connect bound of its own; the 60 s total `timeout` above bounds lookup and connect.
            connect_timeout: None,
            // As default: the largest body read is still 64 MiB.
            limit: 64 * 1024 * 1024,
            // No redirects: a 3xx comes back with its `Location` (the strictest `Redirects` allows; the type has
            // no same-origin-only variant, and a followed redirect could carry a request off the checked origin).
            redirects: Redirects::None,
            // Https only: refuse every non-https address and redirect target.
            https_only: true,
            // No ambient proxy: the environment's `HTTPS_PROXY` and the like are never used.
            ambient_proxy: false,
            // The system roots: the strictest choice that still works against public forges (`Only` trusts only
            // pinned certificates and would refuse public forges unless every one were pinned).
            roots: Roots::System,
        }
    }
}

#[cfg(feature = "blocking")]
impl Default for Settings {
    /// For a person's program: 60 s, 64 MiB, up to 5 redirects, the environment's proxy; 60 s of silence, 300 s
    /// where the exchange sends, which count where the total is raised.
    fn default() -> Self {
        Self {
            user_agent: concat!("cidf/", env!("CARGO_PKG_VERSION")).to_owned(),
            timeout: Duration::from_secs(60),
            stall: Some(SILENT),
            stall_sending: Some(SILENT_SENDING),
            connect_timeout: None,
            limit: 64 * 1024 * 1024,
            redirects: Redirects::Follow(5),
            https_only: false,
            ambient_proxy: true,
            roots: Roots::System,
        }
    }
}

#[cfg(feature = "blocking")]
/// The in-process client: rustls, the certificates of [`Settings::roots`] (the system's unless set), gzip, the [`Settings`].
#[cfg(feature = "blocking")]
pub struct Client {
    agent: ureq::Agent,
    /// For [`Http::send_to`]: a stream is bounded by idleness, never by its total time (a total cap would be
    /// a size cap on a large object). Its per-read and per-write bound is `stall`, or `timeout` when no stall is
    /// set, so a stream that stops moving still ends.
    stream_agent: ureq::Agent,
    settings: Settings,
}

#[cfg(feature = "blocking")]
impl Client {
    pub fn with(settings: Settings) -> Self {
        let idle = settings
            .stall
            .or((settings.timeout != Duration::MAX).then_some(settings.timeout));
        let stream_agent = Self::agent(&settings, None, idle);
        let uncapped = settings.timeout == Duration::MAX;
        Self {
            agent: Self::agent(
                &settings,
                (!uncapped).then_some(settings.timeout),
                settings.stall,
            ),
            stream_agent,
            settings,
        }
    }

    fn agent(settings: &Settings, total: Option<Duration>, idle: Option<Duration>) -> ureq::Agent {
        // `Duration::MAX` means no cap on total time (never added to an `Instant`); `stall` is ureq's per-read and
        // per-write timeout, which restarts on every transport read and write, so only idleness is bounded.
        // The name lookup and the connect each get the connect bound (ureq spawns a thread to stop waiting for a
        // lookup when a bound is set).
        let connect = settings.connect_bound();
        let mut config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(total)
            .timeout_per_read(idle)
            .timeout_per_write(idle)
            .timeout_resolve(connect)
            .timeout_connect(connect)
            .user_agent(settings.user_agent.as_str())
            .https_only(settings.https_only)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(match &settings.roots {
                        Roots::System => ureq::tls::RootCerts::PlatformVerifier,
                        Roots::Only(certs) => ureq::tls::RootCerts::new_with_certs(certs),
                    })
                    .build(),
            )
            // redirects are followed below, where every credential header is handled alike
            .max_redirects(0);
        if !settings.ambient_proxy {
            config = config.proxy(None);
        }
        config.build().into()
    }

    pub fn new(user_agent: &str, timeout: Duration) -> Self {
        Self::with(Settings {
            user_agent: user_agent.to_owned(),
            timeout,
            ..Settings::default()
        })
    }

    /// The largest body the client reads (64 MiB unless set).
    pub fn with_limit(mut self, bytes: u64) -> Self {
        self.settings.limit = bytes;
        self
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// `built` by `agent`, with the patience of an exchange which sends where it is one.
    fn run(
        &self,
        agent: &ureq::Agent,
        method: Method,
        built: ureq::http::Request<Vec<u8>>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let built = match self.settings.stall_sending {
            Some(idle) if !matches!(method, Method::Get | Method::Head) => agent
                .configure_request(built)
                .timeout_per_read(Some(idle))
                .timeout_per_write(Some(idle))
                .build(),
            _ => built,
        };
        agent.run(built).map_err(transport)
    }

    fn exchange(&self, request: &Request) -> Result<Response> {
        let mut builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(&request.url);
        for (k, v) in &request.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        let built = builder
            .body(request.body.clone().unwrap_or_default())
            .map_err(|e| Error::Address(format!("{}: {e}", request.url)))?;
        let mut answer = self.run(&self.agent, request.method, built)?;
        let status = answer.status().as_u16();
        let headers = answer
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_ascii_lowercase(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = answer
            .body_mut()
            .with_config()
            .limit(self.settings.limit)
            .read_to_vec()
            .map_err(transport)?;
        Ok(Response {
            status,
            headers,
            body,
            url: request.url.clone(),
        })
    }

    /// One hop streamed into `sink`: a 2xx body with no limit (the reader's `u64::MAX` is no cap of ours), any
    /// other answer read up to `Settings::limit` as an error body. The answer's url is still the request's (the
    /// exchange's own; the redirect loop below rewrites it), as [`Client::exchange`] gives it.
    fn exchange_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        use std::io::Read as _;
        let mut builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(&request.url);
        for (k, v) in &request.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        let built = builder
            .body(request.body.clone().unwrap_or_default())
            .map_err(|e| Error::Address(format!("{}: {e}", request.url)))?;
        let mut answer = self.run(&self.stream_agent, request.method, built)?;
        let status = answer.status().as_u16();
        let headers = answer
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_ascii_lowercase(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let mut body = None;
        if (200..300).contains(&status) {
            // No configured limit: `BodyWithConfig` starts at `u64::MAX`, and reading with `as_reader` never
            // sets one — not the 10 MiB convenience default, and not `Settings::limit`.
            let mut reader = answer.body_mut().as_reader();
            let mut buf = [0u8; 8192];
            loop {
                let read = reader
                    .read(&mut buf)
                    .map_err(ureq::Error::from)
                    .map_err(transport)?;
                if read == 0 {
                    break;
                }
                sink.write_all(&buf[..read]).map_err(io_error)?;
            }
        } else {
            body = Some(
                answer
                    .body_mut()
                    .with_config()
                    .limit(self.settings.limit)
                    .read_to_vec()
                    .map_err(transport)?,
            );
        }
        Ok(Response {
            status,
            headers,
            body: body.unwrap_or_default(),
            url: request.url.clone(),
        })
    }
}

#[cfg(feature = "blocking")]
impl Default for Client {
    fn default() -> Self {
        Self::with(Settings::default())
    }
}

#[cfg(feature = "blocking")]
impl Http for Client {
    fn send(&self, request: &Request) -> Result<Response> {
        let most = match self.settings.redirects {
            Redirects::None => return self.exchange(request),
            Redirects::Follow(n) => n,
        };
        let mut current = request.clone();
        for _ in 0..=most {
            let answer = self.exchange(&current)?;
            let Some(next) = redirected(&current, &answer)? else {
                return Ok(answer);
            };
            current = next;
        }
        Err(Error::Transport {
            kind: TransportKind::Limit,
            detail: format!("more than {most} redirects from {}", request.url),
        })
    }

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        match self.settings.redirects {
            Redirects::None => self.exchange_to(request, sink),
            Redirects::Follow(most) => {
                let mut current = request.clone();
                for _ in 0..=most {
                    // A redirect hop answers outside 2xx, so `exchange_to` reads its body (up to the limit)
                    // and never touches the sink; only the hop that finally answers 2xx streams into it.
                    let answer = self.exchange_to(&current, sink)?;
                    let Some(next) = redirected(&current, &answer)? else {
                        return Ok(answer);
                    };
                    current = next;
                }
                Err(Error::Transport {
                    kind: TransportKind::Limit,
                    detail: format!("more than {most} redirects from {}", request.url),
                })
            }
        }
    }
}

#[cfg(feature = "blocking")]
/// An [`Http`] that keeps a pause between its exchanges: before each request it waits until `interval` has passed since
/// the previous exchange ended (whether that one succeeded or failed). The first request goes at once. One exchange at a
/// time: concurrent callers queue behind each other, which is what a forge's rate limit asks for.
pub struct Paced<H> {
    inner: H,
    interval: Duration,
    last: std::sync::Mutex<Option<std::time::Instant>>,
}

#[cfg(feature = "blocking")]
impl<H: Http> Paced<H> {
    pub fn new(inner: H, interval: Duration) -> Self {
        Self {
            inner,
            interval,
            last: std::sync::Mutex::new(None),
        }
    }
}

#[cfg(feature = "blocking")]
impl<H: Http> Paced<H> {
    /// Wait out the pause since the previous exchange ended, holding the lock until the caller records this
    /// exchange's end in it: one exchange at a time, the pause measured from the end of the one before.
    fn begin(&self) -> std::sync::MutexGuard<'_, Option<std::time::Instant>> {
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ended) = *last {
            let wait = self.interval.saturating_sub(ended.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        last
    }
}

#[cfg(feature = "blocking")]
impl<H: Http> Http for Paced<H> {
    fn send(&self, request: &Request) -> Result<Response> {
        let mut last = self.begin();
        let answer = self.inner.send(request);
        *last = Some(std::time::Instant::now());
        answer
    }

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        let mut last = self.begin();
        let answer = self.inner.send_to(request, sink);
        *last = Some(std::time::Instant::now());
        answer
    }
}

#[cfg(feature = "blocking")]
/// The typed failure of an exchange: the kind from the variant of ureq's error (and the `io::ErrorKind` inside an I/O
/// error), the detail from its Display. Nothing here reads text.
#[cfg(feature = "blocking")]
fn transport(error: ureq::Error) -> Error {
    use std::io::ErrorKind as Io;
    use ureq::Error as U;
    let kind = match &error {
        U::Timeout(_) => TransportKind::Timeout,
        U::HostNotFound | U::ConnectionFailed | U::ConnectProxyFailed(_) => TransportKind::Connect,
        // ureq's rustls transport hands a TLS failure over as an I/O error that carries the rustls error.
        U::Io(e) if e.get_ref().is_some_and(|inner| inner.is::<rustls::Error>()) => {
            TransportKind::Certificate
        }
        U::Io(e) => match e.kind() {
            Io::TimedOut | Io::WouldBlock => TransportKind::Timeout,
            Io::ConnectionRefused
            | Io::NotConnected
            | Io::AddrNotAvailable
            | Io::HostUnreachable
            | Io::NetworkUnreachable
            | Io::NetworkDown => TransportKind::Connect,
            _ => TransportKind::Reset,
        },
        U::BodyStalled => TransportKind::Reset,
        U::Rustls(_) | U::Tls(_) | U::TlsRequired | U::Pem(_) => TransportKind::Certificate,
        U::BodyExceedsLimit(_) | U::LargeResponseHeader(..) | U::TooManyRedirects => {
            TransportKind::Limit
        }
        _ => TransportKind::Other,
    };
    // A per-read or per-write timeout is a stall: no byte moved on the connection within `Settings::stall`.
    let detail = match &error {
        U::Timeout(ureq::Timeout::PerRead | ureq::Timeout::PerWrite) => {
            format!("stalled: {error}")
        }
        _ => error.to_string(),
    };
    Error::Transport { kind, detail }
}

#[cfg(feature = "blocking")]
/// The request a redirect asks for, or `None` when the answer is not a redirect.
#[cfg(feature = "blocking")]
fn redirected(request: &Request, answer: &Response) -> Result<Option<Request>> {
    if !matches!(answer.status, 301 | 302 | 303 | 307 | 308) {
        return Ok(None);
    }
    let Some(location) = answer.header("location") else {
        return Ok(None);
    };
    let url = crate::url::join(&request.url, location)
        .ok_or_else(|| Error::Address(format!("redirect from {} to {location}", request.url)))?;
    let same = crate::url::origin(&request.url) == crate::url::origin(&url);
    let keep = matches!(answer.status, 307 | 308) || request.method == Method::Head;
    let mut next = Request {
        method: if keep { request.method } else { Method::Get },
        url,
        headers: request.headers.clone(),
        body: if keep { request.body.clone() } else { None },
    };
    next.headers.retain(|(k, _)| {
        (same || !is_secret(k))
            && (keep
                || !(k.eq_ignore_ascii_case("content-type")
                    || k.eq_ignore_ascii_case("content-length")))
    });
    Ok(Some(next))
}

/// The transport of a program which moves files: no limit on how long a transfer takes, no size limit, only on
/// silence. A read gives up after [`SILENT`] without a byte, an exchange which sends after [`SILENT_SENDING`]. Put it
/// in a [`Retry`], with [`Retry::while_away`] where there is a forge to wait for.
#[cfg(feature = "blocking")]
pub struct Transfer {
    client: Client,
}

#[cfg(feature = "blocking")]
impl Transfer {
    pub fn new(user_agent: &str) -> Self {
        Self::patient(user_agent, SILENT, SILENT_SENDING)
    }

    /// [`Transfer::new`] with the two times given.
    pub fn patient(user_agent: &str, reading: Duration, sending: Duration) -> Self {
        Self {
            client: Client::with(Settings {
                user_agent: user_agent.to_owned(),
                timeout: Duration::MAX,
                stall: Some(reading),
                stall_sending: Some(sending),
                limit: u64::MAX,
                ..Settings::default()
            }),
        }
    }
}

#[cfg(feature = "blocking")]
impl Http for Transfer {
    fn send(&self, request: &Request) -> Result<Response> {
        self.client.send(request)
    }

    fn send_to(&self, request: &Request, sink: &mut dyn std::io::Write) -> Result<Response> {
        self.client.send_to(request, sink)
    }
}

#[cfg(feature = "blocking")]
impl<H: Http> Retry<H> {
    /// [`Retry::while_away_asking`] for the forge at `url`, asked for its version every [`PAUSE`]: any answer below
    /// `500` says that it is there, and so does a certificate which does not hold, since waiting does not change it.
    pub fn while_away(self, url: &str) -> Self {
        let version = format!("{}/api/v1/version", url.trim_end_matches('/'));
        let client = Client::with(Settings {
            timeout: SILENT,
            ..Settings::default()
        });
        self.while_away_asking(PAUSE, move || {
            match client.send(&Request::new(Method::Get, &version)) {
                Ok(answer) => answer.status < 500,
                Err(Error::Transport { kind, .. }) => kind == TransportKind::Certificate,
                Err(_) => false,
            }
        })
    }
}

#[cfg(all(test, feature = "blocking"))]
mod tests {
    use super::*;
    use std::io;

    fn kind_of(error: ureq::Error) -> TransportKind {
        match transport(error) {
            Error::Transport { kind, .. } => kind,
            other => panic!("not a transport error: {other:?}"),
        }
    }

    #[test]
    fn the_kind_comes_from_the_variant_and_the_io_kind() {
        use ureq::Error as U;
        let io = |kind| U::Io(io::Error::from(kind));
        for (error, want) in [
            (U::Timeout(ureq::Timeout::Global), TransportKind::Timeout),
            (io(io::ErrorKind::TimedOut), TransportKind::Timeout),
            (io(io::ErrorKind::WouldBlock), TransportKind::Timeout),
            (U::HostNotFound, TransportKind::Connect),
            (U::ConnectionFailed, TransportKind::Connect),
            (io(io::ErrorKind::ConnectionRefused), TransportKind::Connect),
            (io(io::ErrorKind::HostUnreachable), TransportKind::Connect),
            (io(io::ErrorKind::ConnectionReset), TransportKind::Reset),
            (io(io::ErrorKind::UnexpectedEof), TransportKind::Reset),
            (io(io::ErrorKind::BrokenPipe), TransportKind::Reset),
            (U::BodyStalled, TransportKind::Reset),
            (U::Tls("handshake"), TransportKind::Certificate),
            (
                U::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    rustls::Error::HandshakeNotComplete,
                )),
                TransportKind::Certificate,
            ),
            (U::BodyExceedsLimit(8), TransportKind::Limit),
            (U::LargeResponseHeader(2, 1), TransportKind::Limit),
            (U::TooManyRedirects, TransportKind::Limit),
            (U::RequireHttpsOnly("http://x".into()), TransportKind::Other),
            (U::BadUri("x".into()), TransportKind::Other),
        ] {
            let shown = format!("{error:?}");
            assert_eq!(kind_of(error), want, "{shown}");
        }
    }

    #[test]
    fn the_detail_and_the_display_keep_the_clients_words() {
        let error = transport(ureq::Error::HostNotFound);
        assert_eq!(
            error.to_string(),
            "the forge could not be reached: host not found"
        );
    }

    #[test]
    fn hermetic_names_every_field_with_its_strictest_value() {
        // `Settings` is not `#[non_exhaustive]`, but the exhaustive destructure lives in this crate test so a new
        // field must be added here with its hermetic value (and in `Settings::hermetic`, or that full literal
        // stops compiling).
        let Settings {
            user_agent,
            timeout,
            stall,
            stall_sending,
            connect_timeout,
            limit,
            redirects,
            https_only,
            ambient_proxy,
            roots,
        } = Settings::hermetic();
        assert_eq!(user_agent, Settings::default().user_agent);
        assert_eq!(timeout, Duration::from_secs(60));
        assert_eq!(stall, None);
        assert_eq!(stall_sending, None);
        assert_eq!(connect_timeout, None);
        assert_eq!(limit, 64 * 1024 * 1024);
        assert_eq!(redirects, Redirects::None);
        assert!(https_only);
        assert!(!ambient_proxy);
        assert!(matches!(roots, Roots::System));
    }
}
