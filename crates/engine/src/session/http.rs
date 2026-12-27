//! A minimal HTTP/1.1 client for the server's login and token endpoints
//! (sync, sections 2 and 11): one request per connection, over TLS 1.3 with
//! hybrid post-quantum key exchange for `https` URLs.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

/// The largest response body accepted for RefMD server API calls.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
/// How long one RefMD server API request may take in total.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The largest request or response body accepted by general [`fetch`] requests
/// (plugin network calls, git HTTPS transport, updater/Neovim downloads).
pub const MAX_FETCH_BODY: usize = 64 * 1024 * 1024;
/// The largest response head for general [`fetch`] requests.
const MAX_FETCH_HEAD: usize = 64 * 1024;
/// How long one general [`fetch`] request may take in total.
const FETCH_TIMEOUT: Duration = Duration::from_secs(300);
/// Maximum duration of a single plugin `network.fetch` call (docs/plugins.md, §2.5).
pub const PLUGIN_FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum duration to connect and receive response headers for `network.stream`.
pub const STREAM_HEAD_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum idle gap between consecutive chunks in `network.stream`.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum total wall-clock lifetime of a single `network.stream`.
pub const STREAM_MAX_LIFETIME: Duration = Duration::from_secs(300);
/// Maximum redirects followed by [`fetch`] / [`fetch_https_bytes`].
const MAX_REDIRECTS: usize = 5;
/// Headers [`fetch`] sets itself and ignores in caller-supplied headers.
const FETCH_RESERVED_HEADERS: [&str; 5] = [
    "host",
    "content-length",
    "connection",
    "cookie",
    "transfer-encoding",
];

/// A general HTTP/HTTPS request to an external host (plugins, git sync,
/// software updates).
#[derive(Clone, Debug)]
pub struct FetchRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A response from [`fetch`]: headers in lowercase, repeated ones joined with `, `.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl FetchResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A failure of an HTTP request.
#[derive(Debug)]
pub enum HttpError {
    Url(String),
    Io(std::io::Error),
    Tls(String),
    /// The response could not be parsed or was too large.
    Response(&'static str),
    Timeout,
}

impl core::fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Url(error) => write!(formatter, "invalid server address: {error}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Tls(error) => write!(formatter, "TLS: {error}"),
            Self::Response(what) => write!(formatter, "invalid response: {what}"),
            Self::Timeout => formatter.write_str("the server did not respond in time"),
        }
    }
}

impl std::error::Error for HttpError {}

impl From<std::io::Error> for HttpError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// A response.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    /// The `Location` header of a redirect.
    pub location: Option<String>,
    /// The `DPoP-Nonce` header of an OAuth / protected-resource response (RFC 9449).
    pub dpop_nonce: Option<String>,
    /// The `WWW-Authenticate` header of a `401` challenge.
    pub www_authenticate: Option<String>,
}

impl Response {
    /// The body as JSON.
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// The TLS configuration of connections to the RefMD server, by HTTP and the
/// WebSocket: TLS 1.3 only, with hybrid post-quantum key exchange only
/// (synchronization, section 2), so that a connection is never agreed on a
/// key a quantum computer could later recover. A server, or a proxy in front
/// of it, without them is refused.
pub fn server_tls() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
            let provider = rustls::crypto::CryptoProvider {
                kx_groups: vec![kx_group::X25519MLKEM768, kx_group::SECP256R1MLKEM768],
                ..default_provider()
            };
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .expect("TLS 1.3 with the provider's suites")
                .with_root_certificates(roots())
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

/// The TLS configuration of connections to other servers, such as the
/// addresses plugins and themes are installed from and the hosts plugins
/// reach: hybrid post-quantum key exchange and TLS 1.3 first, and what such
/// a server offers otherwise.
pub(crate) fn other_tls() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("default protocol versions")
                .with_root_certificates(roots())
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

/// The trusted roots: the platform's, which include roots an administrator
/// installed for a self-hosted server, and the Web PKI roots.
fn roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let native = rustls_native_certs::load_native_certs();
    for certificate in native.certs {
        let _ = roots.add(certificate);
    }
    roots
}

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Sends a request to the RefMD server and reads the whole response.
pub async fn request(
    method: &str,
    url: &Url,
    headers: &[(&str, &str)],
    body: Option<(&str, &[u8])>,
) -> Result<Response, HttpError> {
    tokio::time::timeout(TIMEOUT, send(method, url, headers, body))
        .await
        .map_err(|_| HttpError::Timeout)?
}

/// Performs a general HTTP/HTTPS request using [`other_tls`], following up to
/// 5 same-origin redirects and returning any cross-origin redirect as the
/// response.
pub async fn fetch(request: FetchRequest) -> Result<FetchResponse, HttpError> {
    fetch_with_timeout(request, FETCH_TIMEOUT).await
}

/// Performs a general HTTP/HTTPS request bounded by `timeout`, following up to
/// 5 same-origin redirects and withholding cross-origin redirect targets.
pub async fn fetch_with_timeout(
    request: FetchRequest,
    timeout: Duration,
) -> Result<FetchResponse, HttpError> {
    tokio::time::timeout(timeout, fetch_following(request))
        .await
        .map_err(|_| HttpError::Timeout)?
}

/// Event emitted during [`fetch_stream`].
pub enum StreamStep<'a> {
    Head(u16, Vec<(String, String)>),
    Chunk(&'a [u8]),
    /// Emitted once after a brief idle pause (~25 ms) while waiting for the
    /// next socket read so coalesced frames can flush promptly.
    Flush,
}

async fn read_stream_chunk_with_flush<F>(
    stream: &mut Box<dyn Stream>,
    buf: &mut [u8],
    total_deadline: tokio::time::Instant,
    cancel_notify: &tokio::sync::Notify,
    on_step: &mut F,
) -> Result<Option<usize>, HttpError>
where
    F: FnMut(StreamStep<'_>) -> Result<bool, HttpError>,
{
    let now = tokio::time::Instant::now();
    let Some(left) = total_deadline.checked_duration_since(now) else {
        return Err(HttpError::Timeout);
    };
    let idle_deadline = now + STREAM_IDLE_TIMEOUT.min(left);
    let flush_deadline = now + Duration::from_millis(25);
    let mut flushed_idle = false;
    let mut read_fut = std::pin::pin!(read_some(stream, buf));
    loop {
        tokio::select! {
            _ = cancel_notify.notified() => return Ok(None),
            _ = tokio::time::sleep_until(idle_deadline) => return Err(HttpError::Timeout),
            _ = tokio::time::sleep_until(flush_deadline), if !flushed_idle => {
                flushed_idle = true;
                if !on_step(StreamStep::Flush)? {
                    return Ok(None);
                }
            }
            res = &mut read_fut => return res.map(Some),
        }
    }
}

/// Performs a streaming HTTP/HTTPS request for `network.stream`, following up
/// to 5 same-origin redirects within [`STREAM_HEAD_TIMEOUT`], invoking `on_step`
/// with [`StreamStep::Head`] and [`StreamStep::Chunk`] until EOF, cancellation
/// (`cancelled` + `cancel_notify`), [`STREAM_IDLE_TIMEOUT`] inactivity, or
/// [`STREAM_MAX_LIFETIME`] total duration.
pub async fn fetch_stream<F>(
    mut request: FetchRequest,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    cancel_notify: Arc<tokio::sync::Notify>,
    mut on_step: F,
) -> Result<(), HttpError>
where
    F: FnMut(StreamStep<'_>) -> Result<bool, HttpError>,
{
    use std::sync::atomic::Ordering;
    if request.body.len() > MAX_FETCH_BODY {
        return Err(HttpError::Response("request body too large"));
    }
    let started = tokio::time::Instant::now();
    let total_deadline = started + STREAM_MAX_LIFETIME;

    let head_phase = async {
        for _ in 0..=MAX_REDIRECTS {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let (stream, status, headers, initial_body) = send_fetch_head(&request).await?;
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Ok(Some((stream, status, headers, initial_body)));
            }
            let location = headers
                .iter()
                .find(|(k, _)| k == "location")
                .map(|(_, v)| v.as_str());
            let Some(target) = location.and_then(|loc| request.url.join(loc).ok()) else {
                return Ok(Some((stream, status, headers, initial_body)));
            };
            if fetch_origin(&target) != fetch_origin(&request.url) {
                // Withhold cross-origin redirect without contacting target.
                return Ok(Some((stream, status, headers, Vec::new())));
            }
            drop(stream);
            if status == 303 || (matches!(status, 301 | 302) && request.method == "POST") {
                request.method = "GET".into();
                request.body.clear();
            }
            request.url = target;
        }
        Err(HttpError::Response("too many redirects"))
    };

    let opened = tokio::select! {
        _ = cancel_notify.notified() => return Ok(()),
        res = tokio::time::timeout(STREAM_HEAD_TIMEOUT, head_phase) => {
            res.map_err(|_| HttpError::Timeout)??
        }
    };
    let Some((mut stream, status, headers, rest)) = opened else {
        return Ok(());
    };
    if cancelled.load(Ordering::Relaxed) {
        return Ok(());
    }

    let is_chunked = headers
        .iter()
        .find(|(k, _)| k == "transfer-encoding")
        .is_some_and(|(_, v)| v.to_ascii_lowercase().contains("chunked"));
    let content_length: Option<usize> = match headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .map(|(_, v)| v.as_str())
    {
        Some(raw) => {
            let len: usize = raw
                .parse()
                .map_err(|_| HttpError::Response("content length"))?;
            if len > MAX_FETCH_BODY {
                return Err(HttpError::Response("response body too large"));
            }
            Some(len)
        }
        None => None,
    };
    let no_body = request.method == "HEAD"
        || matches!(status, 204 | 304 | 301 | 302 | 303 | 307 | 308)
        || status < 200;
    if !on_step(StreamStep::Head(status, headers))? || no_body {
        return Ok(());
    }

    let mut buffer = vec![0u8; 32 * 1024];

    if is_chunked {
        let mut pending = rest;
        let mut start = 0usize;
        let mut total = 0usize;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            let line_end = loop {
                if let Some(pos) = pending[start..].windows(2).position(|w| w == b"\r\n") {
                    break start + pos;
                }
                if pending.len() - start > 1024 {
                    return Err(HttpError::Response("chunk size"));
                }
                let Some(n) = read_stream_chunk_with_flush(
                    &mut stream,
                    &mut buffer,
                    total_deadline,
                    &cancel_notify,
                    &mut on_step,
                )
                .await?
                else {
                    return Ok(());
                };
                if n == 0 {
                    return Err(HttpError::Response("truncated"));
                }
                pending.extend_from_slice(&buffer[..n]);
            };
            let size_text = std::str::from_utf8(&pending[start..line_end])
                .map_err(|_| HttpError::Response("chunk size"))?;
            let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
                .map_err(|_| HttpError::Response("chunk size"))?;
            start = line_end + 2;
            if size == 0 {
                return Ok(());
            }
            total = total
                .checked_add(size)
                .filter(|&sum| sum <= MAX_FETCH_BODY)
                .ok_or(HttpError::Response("response body too large"))?;
            let mut remaining_chunk = size;
            while remaining_chunk > 0 {
                let avail = pending.len().saturating_sub(start);
                if avail > 0 {
                    let take = avail.min(remaining_chunk);
                    if !on_step(StreamStep::Chunk(&pending[start..start + take]))? {
                        return Ok(());
                    }
                    start += take;
                    remaining_chunk -= take;
                    if start > 256 * 1024 {
                        pending.drain(..start);
                        start = 0;
                    }
                } else {
                    let Some(n) = read_stream_chunk_with_flush(
                        &mut stream,
                        &mut buffer,
                        total_deadline,
                        &cancel_notify,
                        &mut on_step,
                    )
                    .await?
                    else {
                        return Ok(());
                    };
                    if n == 0 {
                        return Err(HttpError::Response("truncated"));
                    }
                    pending.extend_from_slice(&buffer[..n]);
                }
            }
            // Consume trailing `\r\n` after chunk payload.
            while pending.len() < start + 2 {
                let Some(n) = read_stream_chunk_with_flush(
                    &mut stream,
                    &mut buffer,
                    total_deadline,
                    &cancel_notify,
                    &mut on_step,
                )
                .await?
                else {
                    return Ok(());
                };
                if n == 0 {
                    return Err(HttpError::Response("truncated"));
                }
                pending.extend_from_slice(&buffer[..n]);
            }
            if &pending[start..start + 2] != b"\r\n" {
                return Err(HttpError::Response("chunk size"));
            }
            start += 2;
            if start > 256 * 1024 {
                pending.drain(..start);
                start = 0;
            }
        }
    } else if let Some(length) = content_length {
        let mut delivered = 0usize;
        if !rest.is_empty() {
            let take = rest.len().min(length);
            delivered += take;
            if !on_step(StreamStep::Chunk(&rest[..take]))? {
                return Ok(());
            }
        }
        while delivered < length {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            let Some(n) = read_stream_chunk_with_flush(
                &mut stream,
                &mut buffer,
                total_deadline,
                &cancel_notify,
                &mut on_step,
            )
            .await?
            else {
                return Ok(());
            };
            if n == 0 {
                return Err(HttpError::Response("truncated"));
            }
            let take = n.min(length - delivered);
            delivered += take;
            if !on_step(StreamStep::Chunk(&buffer[..take]))? {
                return Ok(());
            }
        }
        Ok(())
    } else {
        let mut total = rest.len();
        if total > MAX_FETCH_BODY {
            return Err(HttpError::Response("response body too large"));
        }
        if !rest.is_empty() && !on_step(StreamStep::Chunk(&rest))? {
            return Ok(());
        }
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            let Some(n) = read_stream_chunk_with_flush(
                &mut stream,
                &mut buffer,
                total_deadline,
                &cancel_notify,
                &mut on_step,
            )
            .await?
            else {
                return Ok(());
            };
            if n == 0 {
                return Ok(());
            }
            total = total
                .checked_add(n)
                .filter(|&sum| sum <= MAX_FETCH_BODY)
                .ok_or(HttpError::Response("response body too large"))?;
            if !on_step(StreamStep::Chunk(&buffer[..n]))? {
                return Ok(());
            }
        }
    }
}

async fn send_fetch_head(
    request: &FetchRequest,
) -> Result<(Box<dyn Stream>, u16, Vec<(String, String)>, Vec<u8>), HttpError> {
    let (mut stream, host) = connect_other(&request.url).await?;
    let mut target = request.url.path().to_owned();
    if let Some(query) = request.url.query() {
        target.push('?');
        target.push_str(query);
    }
    let authority = match request.url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    let mut head = format!(
        "{} {target} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n",
        request.method
    );
    let mut agent = false;
    for (name, value) in &request.headers {
        let lower = name.to_ascii_lowercase();
        if FETCH_RESERVED_HEADERS.contains(&lower.as_str())
            || name.contains([':', '\r', '\n'])
            || value.contains(['\r', '\n'])
        {
            continue;
        }
        agent |= lower == "user-agent";
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !agent {
        head.push_str("User-Agent: RefMD\r\n");
    }
    if !request.body.is_empty() || !matches!(request.method.as_str(), "GET" | "HEAD") {
        head.push_str(&format!("Content-Length: {}\r\n", request.body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&request.body).await?;
    stream.flush().await?;

    let mut raw = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let end = loop {
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if raw.len() > MAX_FETCH_HEAD {
            return Err(HttpError::Response("head too large"));
        }
        let read = read_some(&mut stream, &mut buffer).await?;
        if read == 0 {
            return Err(HttpError::Response("truncated"));
        }
        raw.extend_from_slice(&buffer[..read]);
    };
    let text = std::str::from_utf8(&raw[..end]).map_err(|_| HttpError::Response("head"))?;
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(HttpError::Response("status line"))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        match headers.iter_mut().find(|(key, _)| *key == name) {
            Some((_, existing)) => {
                existing.push_str(", ");
                existing.push_str(value);
            }
            None => headers.push((name, value.to_owned())),
        }
    }
    Ok((stream, status, headers, raw[end + 4..].to_vec()))
}

/// Downloads an `https://` resource, following up to 5 HTTPS-only redirects
/// (including cross-origin CDN redirects such as GitHub Releases assets).
pub fn fetch_https_bytes(
    initial_url: &str,
    accept: &str,
    user_agent: &str,
) -> Result<Vec<u8>, String> {
    let mut url: Url = initial_url
        .parse()
        .map_err(|_| "invalid release URL".to_owned())?;
    if url.scheme() != "https" {
        return Err("refusing non-HTTPS URL".to_owned());
    }
    for _ in 0..MAX_REDIRECTS {
        let response = super::run_blocking(fetch(FetchRequest {
            method: "GET".into(),
            url: url.clone(),
            headers: vec![
                ("Accept".into(), accept.into()),
                ("User-Agent".into(), user_agent.into()),
            ],
            body: Vec::new(),
        }))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            let location = response
                .header("location")
                .ok_or_else(|| format!("HTTP {} without Location", response.status))?;
            let next = url
                .join(location)
                .map_err(|_| "invalid redirect URL".to_owned())?;
            if next.scheme() != "https" {
                return Err("refusing non-HTTPS redirect".to_owned());
            }
            url = next;
            continue;
        }
        if response.status != 200 {
            return Err(format!("HTTP {}", response.status));
        }
        return Ok(response.body);
    }
    Err("too many redirects".to_owned())
}

fn fetch_origin(url: &Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_owned(),
        url.host_str().unwrap_or_default().to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}

async fn fetch_following(mut request: FetchRequest) -> Result<FetchResponse, HttpError> {
    if request.body.len() > MAX_FETCH_BODY {
        return Err(HttpError::Response("request body too large"));
    }
    for _ in 0..=MAX_REDIRECTS {
        let response = send_fetch(&request).await?;
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        let Some(target) = response
            .header("location")
            .and_then(|location| request.url.join(location).ok())
        else {
            return Ok(response);
        };
        if fetch_origin(&target) != fetch_origin(&request.url) {
            return Ok(response);
        }
        if response.status == 303
            || (matches!(response.status, 301 | 302) && request.method == "POST")
        {
            request.method = "GET".into();
            request.body.clear();
        }
        request.url = target;
    }
    Err(HttpError::Response("too many redirects"))
}

async fn send_fetch(request: &FetchRequest) -> Result<FetchResponse, HttpError> {
    let (mut stream, host) = connect_other(&request.url).await?;
    let mut target = request.url.path().to_owned();
    if let Some(query) = request.url.query() {
        target.push('?');
        target.push_str(query);
    }
    let authority = match request.url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    let mut head = format!(
        "{} {target} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n",
        request.method
    );
    let mut agent = false;
    for (name, value) in &request.headers {
        let lower = name.to_ascii_lowercase();
        if FETCH_RESERVED_HEADERS.contains(&lower.as_str())
            || name.contains([':', '\r', '\n'])
            || value.contains(['\r', '\n'])
        {
            continue;
        }
        agent |= lower == "user-agent";
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !agent {
        head.push_str("User-Agent: RefMD\r\n");
    }
    if !request.body.is_empty() || !matches!(request.method.as_str(), "GET" | "HEAD") {
        head.push_str(&format!("Content-Length: {}\r\n", request.body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&request.body).await?;
    stream.flush().await?;

    let mut raw = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let end = loop {
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if raw.len() > MAX_FETCH_HEAD {
            return Err(HttpError::Response("head too large"));
        }
        let read = read_some(&mut stream, &mut buffer).await?;
        if read == 0 {
            return Err(HttpError::Response("truncated"));
        }
        raw.extend_from_slice(&buffer[..read]);
    };
    let text = std::str::from_utf8(&raw[..end]).map_err(|_| HttpError::Response("head"))?;
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(HttpError::Response("status line"))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        match headers.iter_mut().find(|(key, _)| *key == name) {
            Some((_, existing)) => {
                existing.push_str(", ");
                existing.push_str(value);
            }
            None => headers.push((name, value.to_owned())),
        }
    }
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let mut rest = raw[end + 4..].to_vec();

    let no_body = request.method == "HEAD" || matches!(status, 204 | 304) || status < 200;
    let body = if no_body {
        Vec::new()
    } else if header("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked(&mut stream, &mut buffer, rest).await?
    } else if let Some(length) = header("content-length") {
        let length: usize = length
            .parse()
            .map_err(|_| HttpError::Response("content length"))?;
        if length > MAX_FETCH_BODY {
            return Err(HttpError::Response("response body too large"));
        }
        while rest.len() < length {
            let read = read_some(&mut stream, &mut buffer).await?;
            if read == 0 {
                return Err(HttpError::Response("truncated"));
            }
            rest.extend_from_slice(&buffer[..read]);
        }
        rest.truncate(length);
        rest
    } else {
        loop {
            let read = read_some(&mut stream, &mut buffer).await?;
            if read == 0 {
                break rest;
            }
            rest.extend_from_slice(&buffer[..read]);
            if rest.len() > MAX_FETCH_BODY {
                return Err(HttpError::Response("response body too large"));
            }
        }
    };
    Ok(FetchResponse {
        status,
        headers,
        body,
    })
}

async fn read_some(stream: &mut Box<dyn Stream>, buffer: &mut [u8]) -> Result<usize, HttpError> {
    match stream.read(buffer).await {
        Ok(read) => Ok(read),
        // Servers often close TLS connections without a close_notify.
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
        Err(error) => Err(error.into()),
    }
}

async fn read_chunked(
    stream: &mut Box<dyn Stream>,
    buffer: &mut [u8],
    mut pending: Vec<u8>,
) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let line_end = loop {
            if let Some(position) = pending[start..].windows(2).position(|w| w == b"\r\n") {
                break start + position;
            }
            if pending.len() - start > 1024 {
                return Err(HttpError::Response("chunk size"));
            }
            let read = read_some(stream, buffer).await?;
            if read == 0 {
                return Err(HttpError::Response("truncated"));
            }
            pending.extend_from_slice(&buffer[..read]);
        };
        let size_text = std::str::from_utf8(&pending[start..line_end])
            .map_err(|_| HttpError::Response("chunk size"))?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| HttpError::Response("chunk size"))?;
        start = line_end + 2;
        if size == 0 {
            return Ok(out);
        }
        if out.len() + size > MAX_FETCH_BODY {
            return Err(HttpError::Response("response body too large"));
        }
        while pending.len() < start + size + 2 {
            let read = read_some(stream, buffer).await?;
            if read == 0 {
                return Err(HttpError::Response("truncated"));
            }
            pending.extend_from_slice(&buffer[..read]);
        }
        out.extend_from_slice(&pending[start..start + size]);
        start += size + 2;
        if start > 1024 * 1024 {
            pending.drain(..start);
            start = 0;
        }
    }
}

/// Opens a connection to any HTTP/HTTPS server using [`other_tls`] (hybrid
/// post-quantum TLS 1.3 preferred, with standard TLS fallback for external
/// hosts).
pub(crate) async fn connect_other(url: &Url) -> Result<(Box<dyn Stream>, String), HttpError> {
    connect(url, other_tls()).await
}

/// Opens a connection to the URL's server, over TLS for `https` with `tls`.
///
/// Loopback hosts (`localhost`, `127.0.0.1`, `[::1]`) are pinned directly to
/// `127.0.0.1` / `::1` socket addresses without invoking system DNS resolution,
/// preventing DNS rebinding against local loopback services.
pub(crate) async fn connect(
    url: &Url,
    tls: Arc<rustls::ClientConfig>,
) -> Result<(Box<dyn Stream>, String), HttpError> {
    let host = url
        .host_str()
        .ok_or_else(|| HttpError::Url("no host".into()))?
        .to_owned();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| HttpError::Url("no port".into()))?;
    let trimmed_lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    let tcp = match trimmed_lower.as_str() {
        "127.0.0.1" => {
            TcpStream::connect(std::net::SocketAddr::from(([127, 0, 0, 1], port))).await?
        }
        "::1" => {
            TcpStream::connect(std::net::SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port))).await?
        }
        "localhost" => {
            let addrs = [
                std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                std::net::SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port)),
            ];
            TcpStream::connect(&addrs[..]).await?
        }
        _ => TcpStream::connect((host.trim_matches(['[', ']']), port)).await?,
    };
    tcp.set_nodelay(true)?;
    let stream: Box<dyn Stream> = match url.scheme() {
        "https" => {
            let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
                .map_err(|error| HttpError::Tls(error.to_string()))?;
            let connector = tokio_rustls::TlsConnector::from(tls);
            Box::new(connector.connect(name, tcp).await?)
        }
        "http" => Box::new(tcp),
        other => return Err(HttpError::Url(format!("unsupported scheme {other}"))),
    };
    Ok((stream, host))
}

async fn send(
    method: &str,
    url: &Url,
    headers: &[(&str, &str)],
    body: Option<(&str, &[u8])>,
) -> Result<Response, HttpError> {
    let (mut stream, host) = connect(url, server_tls()).await?;

    let mut target = url.path().to_owned();
    if let Some(query) = url.query() {
        target.push('?');
        target.push_str(query);
    }
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nUser-Agent: RefMD\r\nAccept: application/json\r\n"
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let payload = match body {
        Some((content_type, bytes)) => {
            head.push_str(&format!(
                "Content-Type: {content_type}\r\nContent-Length: {}\r\n",
                bytes.len()
            ));
            bytes
        }
        None => {
            if method != "GET" {
                head.push_str("Content-Length: 0\r\n");
            }
            &[][..]
        }
    };
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(payload).await?;
    stream.flush().await?;

    let mut raw = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = match stream.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            // Servers often close TLS connections without a close_notify.
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        };
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() > MAX_RESPONSE + 64 * 1024 {
            return Err(HttpError::Response("too large"));
        }
        if let Some(response) = parse(&raw)? {
            return Ok(response);
        }
    }
    parse_final(&raw)
}

/// Parses a response that is complete, or returns `None` if more bytes are
/// needed.
fn parse(raw: &[u8]) -> Result<Option<Response>, HttpError> {
    let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Ok(None);
    };
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| HttpError::Response("head"))?;
    let body = &raw[end + 4..];
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(HttpError::Response("status line"))?;
    let mut length = None;
    let mut chunked = false;
    let mut location = None;
    let mut dpop_nonce = None;
    let mut www_authenticate = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("location") {
            location = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("dpop-nonce") {
            dpop_nonce = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("www-authenticate") {
            www_authenticate = Some(value.to_owned());
        }
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| HttpError::Response("content length"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }
    if chunked {
        return Ok(dechunk(body)?.map(|body| Response {
            status,
            body,
            location,
            dpop_nonce,
            www_authenticate,
        }));
    }
    match length {
        Some(length) if length > MAX_RESPONSE => Err(HttpError::Response("too large")),
        Some(length) if body.len() >= length => Ok(Some(Response {
            status,
            body: body[..length].to_vec(),
            location,
            dpop_nonce,
            www_authenticate,
        })),
        Some(_) => Ok(None),
        // Without a length, the body ends when the connection closes.
        None if status == 204 || status == 304 => Ok(Some(Response {
            status,
            body: Vec::new(),
            location,
            dpop_nonce,
            www_authenticate,
        })),
        None => Ok(None),
    }
}

/// Parses a response whose connection has closed.
fn parse_final(raw: &[u8]) -> Result<Response, HttpError> {
    if let Some(response) = parse(raw)? {
        return Ok(response);
    }
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or(HttpError::Response("truncated"))?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| HttpError::Response("head"))?;
    if head.to_ascii_lowercase().contains("content-length")
        || head.to_ascii_lowercase().contains("chunked")
    {
        return Err(HttpError::Response("truncated"));
    }
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(HttpError::Response("status line"))?;
    let mut location = None;
    let mut dpop_nonce = None;
    let mut www_authenticate = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("location") {
            location = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("dpop-nonce") {
            dpop_nonce = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("www-authenticate") {
            www_authenticate = Some(value.to_owned());
        }
    }
    Ok(Response {
        status,
        body: raw[end + 4..].to_vec(),
        location,
        dpop_nonce,
        www_authenticate,
    })
}

/// Decodes a chunked body, or returns `None` if it is incomplete.
fn dechunk(mut body: &[u8]) -> Result<Option<Vec<u8>>, HttpError> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = body.windows(2).position(|window| window == b"\r\n") else {
            return Ok(None);
        };
        let size_text = std::str::from_utf8(&body[..line_end])
            .map_err(|_| HttpError::Response("chunk size"))?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| HttpError::Response("chunk size"))?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(Some(out));
        }
        if body.len() < size + 2 {
            return Ok(None);
        }
        out.extend_from_slice(&body[..size]);
        if out.len() > MAX_RESPONSE {
            return Err(HttpError::Response("too large"));
        }
        body = &body[size + 2..];
    }
}

/// Encodes form fields as `application/x-www-form-urlencoded`.
pub fn form(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that records the key exchange groups a client offers and
    /// then gives up, having no certificate.
    #[derive(Debug, Default)]
    struct Recorder(std::sync::Mutex<Option<Vec<rustls::NamedGroup>>>);

    impl rustls::server::ResolvesServerCert for Recorder {
        fn resolve(
            &self,
            hello: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<rustls::sign::CertifiedKey>> {
            *self.0.lock().unwrap() = Some(hello.named_groups().unwrap_or_default().to_vec());
            None
        }
    }

    /// Sends the client's first flight to a server of `versions`; what the
    /// client offered, once the server agreed on a version.
    fn offered(
        client: Arc<rustls::ClientConfig>,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> Option<Vec<rustls::NamedGroup>> {
        let recorder = Arc::new(Recorder::default());
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(recorder.clone());
        let mut server = rustls::ServerConnection::new(Arc::new(server)).unwrap();
        let name = ServerName::try_from("refmd.example").unwrap();
        let mut client = rustls::ClientConnection::new(client, name).unwrap();
        let mut flight = Vec::new();
        client.write_tls(&mut flight).unwrap();
        server.read_tls(&mut &flight[..]).unwrap();
        assert!(server.process_new_packets().is_err(), "no certificate");
        recorder.0.lock().unwrap().take()
    }

    /// The RefMD server is offered TLS 1.3 with hybrid post-quantum key
    /// exchange alone, so that a server or proxy without them is refused;
    /// other hosts are offered them first, with what they may offer instead.
    #[test]
    fn the_server_is_reached_only_over_post_quantum_tls_1_3() {
        use rustls::NamedGroup;
        use rustls::version::{TLS12, TLS13};
        assert_eq!(
            offered(server_tls(), &[&TLS13, &TLS12]),
            Some(vec![
                NamedGroup::X25519MLKEM768,
                NamedGroup::secp256r1MLKEM768
            ])
        );
        assert_eq!(offered(server_tls(), &[&TLS12]), None, "TLS 1.2 refused");
        let other = offered(other_tls(), &[&TLS13, &TLS12]).unwrap();
        assert_eq!(other[0], NamedGroup::X25519MLKEM768);
        assert!(other.contains(&NamedGroup::X25519));
        assert!(
            offered(other_tls(), &[&TLS12]).is_some(),
            "TLS 1.2 elsewhere"
        );
    }

    #[test]
    fn parses_lengths_chunks_and_closed_connections() {
        let raw = b"HTTP/1.1 200 OK\r\ncontent-length: 7\r\n\r\n{\"a\":1}";
        let response = parse(raw).unwrap().unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.json().unwrap()["a"], 1);
        assert!(parse(&raw[..raw.len() - 1]).unwrap().is_none());

        let chunked = b"HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
        assert_eq!(parse(chunked).unwrap().unwrap().body, b"abcde");
        assert!(parse(&chunked[..60]).unwrap().is_none());

        let closed = b"HTTP/1.0 400 Bad Request\r\n\r\nno";
        assert!(parse(closed).unwrap().is_none());
        assert_eq!(parse_final(closed).unwrap().body, b"no");
        assert!(parse_final(&raw[..raw.len() - 1]).is_err());
        assert_eq!(form(&[("a b", "c&d")]), "a+b=c%26d");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sends_requests_to_a_local_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}")
                .await
                .unwrap();
            request
        });
        let url = Url::parse(&format!("http://{address}/api/socket-token")).unwrap();
        let response = request(
            "POST",
            &url,
            &[("Authorization", "Bearer t")],
            Some(("application/x-www-form-urlencoded", b"a=1")),
        )
        .await
        .unwrap();
        assert_eq!(response.json().unwrap()["ok"], true);
        let sent = server.await.unwrap();
        assert!(sent.starts_with("POST /api/socket-token HTTP/1.1\r\n"));
        assert!(sent.contains("Authorization: Bearer t\r\n"));
        assert!(sent.ends_with("\r\n\r\na=1"));
    }

    #[tokio::test]
    async fn fetch_sends_requests_and_follows_redirects_within_origin() {
        let big = vec![b'x'; 200_000];
        let mut chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\n\r\n"
                .to_vec();
        for piece in big.chunks(70_000) {
            chunked.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
            chunked.extend_from_slice(piece);
            chunked.extend_from_slice(b"\r\n");
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let responses = vec![
            b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /moved\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
            chunked,
            b"HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example/x\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
        ];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    req.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&req).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find_map(|line| line.strip_prefix("Content-Length: "))
                            .and_then(|length| length.parse::<usize>().ok())
                            .unwrap_or(0);
                        if req.len() >= end + 4 + length {
                            break;
                        }
                    }
                    if read == 0 {
                        break;
                    }
                }
                requests.push(String::from_utf8_lossy(&req).into_owned());
                socket.write_all(&response).await.unwrap();
                socket.shutdown().await.ok();
            }
            requests
        });
        let base: Url = format!("http://{address}/").parse().unwrap();
        let response = fetch(FetchRequest {
            method: "POST".into(),
            url: base.join("start?q=1").unwrap(),
            headers: vec![
                ("Authorization".into(), "Basic abc".into()),
                ("Cookie".into(), "stolen=1".into()),
                ("Host".into(), "evil.example".into()),
            ],
            body: b"payload".to_vec(),
        })
        .await
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, big);
        assert_eq!(response.header("set-cookie"), Some("a=1, b=2"));
        let response = fetch(FetchRequest {
            method: "GET".into(),
            url: base.join("away").unwrap(),
            headers: Vec::new(),
            body: Vec::new(),
        })
        .await
        .unwrap();
        assert_eq!(response.status, 302);
        assert_eq!(
            response.header("location"),
            Some("https://elsewhere.example/x")
        );
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("POST /start?q=1 HTTP/1.1"));
        assert!(requests[0].contains("Authorization: Basic abc"));
        assert!(!requests[0].contains("stolen") && !requests[0].contains("evil.example"));
        assert!(requests[0].ends_with("payload"));
        assert!(requests[1].starts_with("POST /moved HTTP/1.1"));
        assert!(requests[1].ends_with("payload"));
        assert!(requests[2].starts_with("GET /away HTTP/1.1"));
    }
}
