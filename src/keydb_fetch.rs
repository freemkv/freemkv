//! TLS-capable keydb fetch for `freemkv update-keys`.
//!
//! `fetch(url)` retrieves keydb bytes over `http://` or `https://` via
//! `ureq` and returns the raw response body; hand it to
//! `freemkv_keysources::KeydbSource::save` for verify + atomic save.
//!
//! Hardened like the online key service: resolves the host, refuses
//! unreachable addresses (LAN is fine), pins the validated addresses into the agent,
//! and bounds the connect/read timeouts and the response body size. Redirects are
//! followed by hand, a few hops at most, each re-guarded and re-pinned like the first.
//!

use libfreemkv::{Error, Result};
use std::io::Read;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::Duration;
use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport, time,
};

/// Connect timeout — a dead mirror must fail fast, not hang the CLI.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Header timeout — how long to wait for the response head to arrive.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Rolling idle/stall bound on body reads, re-armed per read by
/// [`IdleReCapConnector`] since ureq 3 exposes no such knob. A genuine stall
/// trips it; a slow-but-progressing body does not.
pub(crate) const STALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Bounded DNS resolution so a wedged resolver can't hang the CLI.
const DNS_TIMEOUT: Duration = Duration::from_secs(10);

/// Upper bound on the fetched body: the size `KeydbSource::save` and a load accept (keysources'
/// private `MAX_KEYDB_BYTES`), since a mirror may serve the uncompressed keydb, some 62 MiB.
/// It keeps a hostile server from streaming an unbounded body to OOM the client.
const MAX_BODY_BYTES: u64 = 128 * 1024 * 1024;

/// Redirect hops one fetch follows (FindVUK answers its download link with a 302 to the ZIP).
pub(crate) const MAX_REDIRECTS: usize = 5;

/// Fetch keydb bytes from `url` over HTTP or HTTPS via `ureq`, with the same
/// SSRF / timeout hardening as the online key service, following up to
/// [`MAX_REDIRECTS`] redirects (never https to http). The returned bytes are the raw
/// response body (plain text, `.zip`, or `.gz`) — hand them to
/// `freemkv_keysources::KeydbSource::save` for verify + atomic save.
pub fn fetch(url: &str) -> Result<Vec<u8>> {
    // Pasted like the key service's URL, and cleaned like it.
    let mut url = freemkv_keysources::clean_pasted(url);
    for _ in 0..=MAX_REDIRECTS {
        let pinned = resolve_and_guard(&url).map_err(|r| {
            tracing::warn!(host = %host_of(&url), reason = %r, "keydb URL refused before connecting");
            r.into_error(&url)
        })?;
        match get_hop(&hardened_agent(pinned), &url, MAX_BODY_BYTES)? {
            Hop::Body(body) => return Ok(body),
            Hop::Redirect { status, to } => {
                if is_downgrade(&url, &to) {
                    tracing::warn!(host = %host_of(&to), "keydb redirect from https to http refused");
                    return Err(Error::KeydbUnsupportedScheme {
                        scheme: "http".to_string(),
                    });
                }
                tracing::info!(status, from = %host_of(&url), to = %host_of(&to), "keydb URL redirected");
                url = to;
            }
        }
    }
    Err(Error::KeydbTooManyRedirects)
}

// What one GET produced: the body, or a redirect to follow (already made absolute).
#[derive(Debug, PartialEq)]
enum Hop {
    Body(Vec<u8>),
    Redirect { status: u16, to: String },
}

// One GET through `agent`. The agent follows no redirect itself: a 3xx with a usable
// `Location` comes back as [`Hop::Redirect`]; any other non-2xx is the HTTP-status error.
fn get_hop(agent: &ureq::Agent, url: &str, cap: u64) -> Result<Hop> {
    let resp = agent.get(url).call().map_err(|e| map_ureq_err(url, &e))?;
    let status = resp.status();
    if status.is_redirection()
        && let Some(to) = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .and_then(|l| redirect_target(url, l))
    {
        return Ok(Hop::Redirect {
            status: status.as_u16(),
            to,
        });
    }
    if !status.is_success() {
        return Err(Error::KeydbHttp {
            status: status.as_u16(),
        });
    }
    read_capped(resp.into_body().into_reader(), cap)
        .map(Hop::Body)
        .map_err(|e| cap_error(&e, url))
}

// Whether following `from` → `to` would drop TLS.
pub(crate) fn is_downgrade(from: &str, to: &str) -> bool {
    matches!(
        (split_http_scheme(from), split_http_scheme(to)),
        (Some(("https", _)), Some(("http", _)))
    )
}

// `location` resolved against `base` (RFC 3986 §5.2): absolute, scheme-relative, absolute-path
// or relative-path, dot segments removed. `None` for a non-HTTP scheme or an empty value.
pub(crate) fn redirect_target(base: &str, location: &str) -> Option<String> {
    let location = location.trim().split('#').next()?;
    if location.is_empty() {
        return None;
    }
    // A scheme can only precede the first path/query/fragment delimiter. URI
    // text in a query (for example `?source=https://cdn.test/k`) is not a scheme.
    if location.split(['/', '?', '#']).next()?.contains(':') {
        return split_http_scheme(location).map(|_| location.to_string());
    }
    let (scheme, rest) = split_http_scheme(base)?;
    if let Some(net) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{net}"));
    }
    let auth_len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_len);
    let base_path = tail.split(['?', '#']).next().unwrap_or("");
    let (path, query) = match location.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (location, None),
    };
    let merged = if path.starts_with('/') {
        path.to_string()
    } else if path.is_empty() {
        if base_path.is_empty() { "/" } else { base_path }.to_string()
    } else {
        let dir = base_path.rfind('/').map_or("/", |i| &base_path[..=i]);
        format!("{dir}{path}")
    };
    let query = query.map(|q| format!("?{q}")).unwrap_or_default();
    Some(format!(
        "{scheme}://{authority}{}{query}",
        remove_dot_segments(&merged)
    ))
}

// RFC 3986 §5.2.4 on an absolute path: `.` dropped, `..` pops a segment.
fn remove_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    for (i, seg) in segments.iter().enumerate() {
        let last = i + 1 == segments.len();
        match *seg {
            "." | ".." => {
                if *seg == ".." {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    format!("/{}", out.join("/"))
}

// Which keydb error a capped read's failure is: an over-large body is E8002 (content), a dead
// socket is E8000 (network, retry).
fn cap_error(e: &CapError, url: &str) -> Error {
    match e {
        CapError::TooLarge => Error::KeydbInvalid,
        CapError::Io => Error::KeydbConnect { host: host_of(url) },
    }
}

// Why a capped read did not produce a body — the two outcomes [`cap_error`] tells apart.
#[derive(Debug)]
pub(crate) enum CapError {
    /// The body ran past the cap. A statement about the response.
    TooLarge,
    /// The socket failed part-way. A statement about the network.
    Io,
}

// Read at most `cap` bytes, rejecting anything larger. Split out of [`fetch`] so the cap is
// directly testable without real network I/O.
pub(crate) fn read_capped(
    r: impl std::io::Read,
    cap: u64,
) -> std::result::Result<Vec<u8>, CapError> {
    let mut buf = Vec::new();
    // One byte past the cap, so an over-cap body is DETECTABLE rather than
    // silently truncated to exactly the limit.
    r.take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|_| CapError::Io)?;
    if buf.len() as u64 > cap {
        return Err(CapError::TooLarge);
    }
    Ok(buf)
}

// Why [`resolve_and_guard`] refused a URL. A policy refusal must not read as a dead server.
#[derive(Debug)]
enum Refusal {
    /// Not `http://` / `https://`; carries the scheme.
    Scheme(String),
    /// The host resolved to an address no connection can reach.
    Blocked(IpAddr),
    /// The text after the host is no port, or an IPv6 host is not closed: the URL is wrong.
    BadAddress,
    /// No usable host, or it did not resolve: a connect-class failure.
    Unreachable(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Scheme(s) => write!(f, "unsupported scheme '{s}'"),
            Refusal::Blocked(ip) => write!(f, "refusing invalid address {ip}"),
            Refusal::BadAddress => f.write_str("invalid port or host"),
            Refusal::Unreachable(why) => f.write_str(why),
        }
    }
}

impl Refusal {
    // E8006 is "...isn't allowed ({detail})", which already reads as a
    // policy refusal for a bare IP. `{detail}` must stay locale-neutral — do
    // not inject English words here; the raw address is the whole payload.
    fn into_error(self, url: &str) -> Error {
        match self {
            Refusal::Scheme(scheme) => Error::KeydbUnsupportedScheme { scheme },
            Refusal::Blocked(ip) => Error::KeydbUnsupportedScheme {
                scheme: ip.to_string(),
            },
            Refusal::BadAddress => Error::KeydbUnsupportedScheme {
                scheme: host_of(url),
            },
            Refusal::Unreachable(_) => Error::KeydbConnect { host: host_of(url) },
        }
    }
}

/// Map a `ureq` transport/HTTP error to a libfreemkv keydb error so the CLI
/// renders it through the existing `error.E8xxx` locale strings.
fn map_ureq_err(url: &str, e: &ureq::Error) -> Error {
    match e {
        // A non-2xx HTTP status (the server answered, but not 200-ish).
        ureq::Error::StatusCode(code) => Error::KeydbHttp { status: *code },
        // Everything else is transport-level (DNS, connect, TLS, timeout, dropped
        // conn). ureq 3 splits these across several non_exhaustive variants, so a
        // catch-all stays correct; the CLI only distinguishes "answered" (above).
        _ => Error::KeydbConnect { host: host_of(url) },
    }
}

/// Best-effort `host[:port]` of `url` for logs and error messages. An `@` after the first
/// `/`, `?` or `#` may end credentials holding one of them unencoded: the text before it is
/// then part of a user name or password, so the host is not shown.
fn host_of(url: &str) -> String {
    let rest = split_http_scheme(url).map_or(url, |(_, rest)| rest);
    let tail = rest
        .split_once(['/', '?', '#'])
        .map_or("", |(_, tail)| tail);
    if tail.contains('@') {
        return "\u{2026}".to_string();
    }
    authority_of(rest).to_string()
}

// The `http`/`https` scheme of `url` (matched case-insensitively, RFC 3986 §3.1) and the rest
// after `://`; the scheme comes back lowercase.
fn split_http_scheme(url: &str) -> Option<(&'static str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.eq_ignore_ascii_case("https") {
        Some(("https", rest))
    } else if scheme.eq_ignore_ascii_case("http") {
        Some(("http", rest))
    } else {
        None
    }
}

// `host[:port]` of the text after `://`, without any userinfo, path, query or fragment.
fn authority_of(rest: &str) -> &str {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    authority.rsplit('@').next().unwrap_or(authority)
}

// ureq's `ResolvedSocketAddrs` is a fixed 16-slot array, and a 17th push panics.
const MAX_PINNED_ADDRS: usize = 16;

// The addresses a pinned resolve answers with: the vetted ones, capped to ureq's array.
fn pinned_addrs(addrs: &[SocketAddr]) -> &[SocketAddr] {
    &addrs[..addrs.len().min(MAX_PINNED_ADDRS)]
}

// The pinned-address resolver behind [`pinned_agent`], mirroring the one in
// `freemkv-keysources::online`. Must be wired via `Agent::with_parts`, never `new_with_config`
// (which compiles but silently uses the default, re-resolving resolver).
#[derive(Debug)]
struct PinnedResolver(Vec<SocketAddr>);

impl Resolver for PinnedResolver {
    fn resolve(
        &self,
        _uri: &Uri,
        _config: &Config,
        _timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        // NOT this module's `Result` alias (which is libfreemkv's, and fixes
        // the error type) — the trait's signature is the std two-parameter one.
        let mut out = self.empty();
        for addr in pinned_addrs(&self.0) {
            out.push(*addr);
        }
        if out.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(out)
    }
}

/// An agent whose body reads re-arm `idle` (T25 shares T20's connector, stop design §2.7).
// The update check is GUI-only; the CLI binary builds this module without it.
#[allow(dead_code)]
pub(crate) fn idle_agent(config: Config, idle: Duration) -> ureq::Agent {
    agent_with(config, idle, DefaultResolver::default())
}

// `with_parts`, never `new_with_config` (see [`PinnedResolver`]). DefaultConnector opens the
// (TLS) socket; IdleReCapConnector wraps its transport.
fn agent_with(config: Config, idle: Duration, resolver: impl Resolver) -> ureq::Agent {
    ureq::Agent::with_parts(
        config,
        DefaultConnector::new().chain(IdleReCapConnector { idle }),
        resolver,
    )
}

// Chained after DefaultConnector to re-arm a ROLLING per-read idle bound on every body read,
// restoring the stall detection ureq 3.4.1 removed (#1194).
#[derive(Debug)]
struct IdleReCapConnector {
    idle: Duration,
}

impl<In: Transport> Connector<In> for IdleReCapConnector {
    type Out = IdleReCapTransport<In>;

    fn connect(
        &self,
        _details: &ConnectionDetails,
        chained: Option<In>,
    ) -> std::result::Result<Option<Self::Out>, ureq::Error> {
        Ok(chained.map(|inner| IdleReCapTransport {
            inner,
            idle: self.idle,
        }))
    }
}

#[derive(Debug)]
struct IdleReCapTransport<In> {
    inner: In,
    idle: Duration,
}

impl<In> IdleReCapTransport<In> {
    // Cap body reads, and any wait ureq leaves unbounded (`NotHappening`: no body total), at the
    // idle bound; connect and headers keep ureq's own. `Global` and `PerCall` mask the phase
    // (ureq reports the earliest deadline), so under such a ceiling every wait is capped.
    fn cap(&self, mut timeout: NextTimeout) -> NextTimeout {
        use ureq::Timeout::{Global, PerCall, RecvBody};
        if timeout.after.is_not_happening() {
            timeout.reason = RecvBody;
        } else if !matches!(timeout.reason, RecvBody | Global | PerCall) {
            return timeout;
        }
        let idle = time::Duration::from_millis(self.idle.as_millis() as u64);
        if idle < timeout.after {
            timeout.after = idle;
        }
        timeout
    }
}

impl<In: Transport> Transport for IdleReCapTransport<In> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(
        &mut self,
        amount: usize,
        timeout: NextTimeout,
    ) -> std::result::Result<(), ureq::Error> {
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> std::result::Result<bool, ureq::Error> {
        let capped = self.cap(timeout);
        self.inner.await_input(capped)
    }

    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

// A ureq agent that follows zero redirects and pins DNS resolution to `pinned` (addresses
// already validated by [`resolve_and_guard`]).
fn hardened_agent(pinned: Vec<SocketAddr>) -> ureq::Agent {
    hardened_agent_with_timeouts(pinned, CONNECT_TIMEOUT, READ_TIMEOUT, STALL_TIMEOUT)
}

// The agent builder with caller-chosen timeouts so the rolling-idle behaviour
// is testable with short bounds. `response` bounds header arrival; `idle` is the
// rolling stall bound via IdleReCapConnector.
fn hardened_agent_with_timeouts(
    pinned: Vec<SocketAddr>,
    connect: Duration,
    response: Duration,
    idle: Duration,
) -> ureq::Agent {
    // Stop design v5 §2.7 (T20): "keep each no-answer bound and each rolling idle bound,
    // and **drop every total**". The body is bounded by `idle` and the byte cap only.
    pinned_agent(pinned, connect, response, None, idle)
}

/// The DNS-pinned, redirect-blocking agent behind every guarded fetch, the server's too.
/// `response` bounds header arrival, `body` the whole transfer (if it has a total), `idle` each
/// wait for more of it. ureq sets no defaults, so an unresponsive peer would block forever.
pub(crate) fn pinned_agent(
    pinned: Vec<SocketAddr>,
    connect: Duration,
    response: Duration,
    body: Option<Duration>,
    idle: Duration,
) -> ureq::Agent {
    let config = Config::builder()
        .max_redirects(0)
        .timeout_connect(Some(connect))
        .timeout_recv_response(Some(response))
        .timeout_recv_body(body)
        // Never the env proxy: PinnedResolver would answer the proxy's lookup with the pinned
        // address, and a real proxy re-resolves the host, bypassing the guard.
        .proxy(None)
        .build();
    agent_with(config, idle, PinnedResolver(pinned))
}

/// Resolve `url`'s host and refuse unreachable addresses (LAN is allowed). Returns the pinned socket addresses on success, or why it refused.
fn resolve_and_guard(url: &str) -> std::result::Result<Vec<SocketAddr>, Refusal> {
    let no_route = |why: &str| Refusal::Unreachable(why.to_string());
    let (rest, default_port) = if let Some((scheme, r)) = split_http_scheme(url) {
        (r, if scheme == "https" { 443u16 } else { 80u16 })
    } else {
        return Err(match url.split_once("://") {
            Some((scheme, _)) if !scheme.is_empty() => Refusal::Scheme(scheme.to_string()),
            _ => no_route("URL must start with http:// or https://"),
        });
    };
    let authority = authority_of(rest);
    if authority.is_empty() {
        return Err(no_route("URL has no host"));
    }
    let (host, port): (String, u16) = if let Some(stripped) = authority.strip_prefix('[') {
        match stripped.split_once(']') {
            Some((h, after)) => {
                let p = match after.strip_prefix(':') {
                    Some(p) => p.parse::<u16>().map_err(|_| Refusal::BadAddress)?,
                    None if after.is_empty() => default_port,
                    None => return Err(Refusal::BadAddress),
                };
                (h.to_string(), p)
            }
            None => return Err(Refusal::BadAddress),
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| Refusal::BadAddress)?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err(no_route("URL has no host"));
    }
    // Bounded DNS: resolution runs on its own thread; we stop WAITING after
    // `DNS_TIMEOUT` without joining (can't cancel a parked resolver thread). Cap
    // threads in flight so repeated GUI clicks in an outage can't leak them.
    static DNS_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    const MAX_DNS_IN_FLIGHT: usize = 4;

    // An IP literal needs no lookup, so it never waits on (or takes) a DNS slot.
    let literal = host
        .parse::<IpAddr>()
        .ok()
        .map(|ip| vec![SocketAddr::new(ip, port)]);
    let addrs: Vec<SocketAddr> = if let Some(addrs) = literal {
        addrs
    } else {
        use std::sync::atomic::Ordering;
        use std::sync::mpsc;
        // Check-and-increment in one atomic op — a separate load-then-add left a
        // window where concurrent callers could all pass the check together.
        if DNS_IN_FLIGHT.fetch_add(1, Ordering::Relaxed) >= MAX_DNS_IN_FLIGHT {
            DNS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
            return Err(no_route("DNS resolution timed out"));
        }
        let host = host.clone();
        let (tx, rx) = mpsc::channel();
        let lookup = move || {
            let res = (host.as_str(), port)
                .to_socket_addrs()
                .map(|it| it.collect::<Vec<SocketAddr>>());
            // Decremented by the RESOLVER thread, not the waiter: the slot is
            // occupied until the lookup actually returns, which is the whole
            // resource being bounded.
            DNS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
            let _ = tx.send(res);
        };
        // No thread, no lookup: nothing else gives the slot back.
        if std::thread::Builder::new().spawn(lookup).is_err() {
            DNS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
            return Err(no_route("could not start the DNS lookup"));
        }
        match rx.recv_timeout(DNS_TIMEOUT) {
            Ok(Ok(addrs)) => addrs,
            Ok(Err(e)) => return Err(Refusal::Unreachable(format!("could not resolve host: {e}"))),
            Err(_) => return Err(no_route("DNS resolution timed out")),
        }
    };
    if addrs.is_empty() {
        return Err(no_route("host did not resolve to any address"));
    }
    for a in &addrs {
        if libfreemkv::mux::is_blocked_ip(a.ip()) {
            return Err(Refusal::Blocked(a.ip()));
        }
    }
    Ok(addrs)
}

#[cfg(test)]
#[path = "keydb_fetch_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "keydb_fetch_dns_tests.rs"]
mod dns_tests;
