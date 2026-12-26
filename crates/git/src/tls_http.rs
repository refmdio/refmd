//! Pure-Rust TLS 1.3 (with post-quantum hybrid `X25519MLKEM768`) + HTTP/1.1
//! client over any [`ByteStream`].
//!
//! Uses `rustls::client::UnbufferedClientConnection` + `rustls-pq-rustcrypto`
//! so it compiles identically on native and `wasm32-unknown-unknown` without
//! C/assembly or `std::time` dependencies. Used on Web to terminate TLS
//! directly inside browser WASM over the zero-knowledge WebSocket-to-TCP relay
//! so neither PAT credentials nor Git packfiles are ever visible to the relay.

use std::io::Write;
use std::sync::Arc;

use rustls::client::UnbufferedClientConnection;
use rustls::time_provider::TimeProvider;
use rustls::unbuffered::{ConnectionState, EncodeError, EncryptError, UnbufferedStatus};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{ServerName, UnixTime};

use crate::{ByteStream, MAX_TRANSFER_BYTES, TransportError};

#[derive(Debug)]
struct PlatformTimeProvider;

impl TimeProvider for PlatformTimeProvider {
    fn current_time(&self) -> Option<UnixTime> {
        #[cfg(target_arch = "wasm32")]
        {
            let ms = js_sys::Date::now();
            if ms.is_finite() && ms >= 0.0 {
                Some(UnixTime::since_unix_epoch(
                    std::time::Duration::from_millis(ms as u64),
                ))
            } else {
                None
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(UnixTime::since_unix_epoch)
        }
    }
}

/// An HTTP/1.1 request to send over a TLS connection.
#[derive(Clone, Debug)]
pub struct TlsHttpRequest {
    pub method: String,
    pub host: String,
    pub port: u16,
    /// Path and optional query string, starting with `/`.
    pub path_and_query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// An HTTP/1.1 response returned from a TLS connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsHttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Builds a `rustls::ClientConfig` using the pure-Rust post-quantum provider
/// (`X25519MLKEM768` offered first) and Mozilla's WebPKI root certificates.
pub fn default_tls_config() -> Result<Arc<ClientConfig>, TransportError> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    tls_config_with_roots(roots)
}

/// Builds a `rustls::ClientConfig` using a custom root store (e.g. tests).
pub fn tls_config_with_roots(roots: RootCertStore) -> Result<Arc<ClientConfig>, TransportError> {
    let provider = Arc::new(rustls_pq_rustcrypto::provider());
    let config = ClientConfig::builder_with_details(provider, Arc::new(PlatformTimeProvider))
        .with_safe_default_protocol_versions()
        .map_err(|e| TransportError::Tls(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Executes a single HTTP/1.1 request over TLS on `stream`.
///
/// Does not automatically follow redirects (redirects are returned as-is so
/// the plugin capability layer can check cross-origin redirects).
pub async fn https_request<S: ByteStream>(
    stream: &mut S,
    request: &TlsHttpRequest,
    tls_config: Arc<ClientConfig>,
) -> Result<TlsHttpResponse, TransportError> {
    let server_name = ServerName::try_from(request.host.clone())
        .map_err(|e| TransportError::InvalidInput(format!("invalid TLS host: {e}")))?;
    let mut conn = UnbufferedClientConnection::new(tls_config, server_name)
        .map_err(|e| TransportError::Tls(e.to_string()))?;

    let wire_req = encode_http1_request(request);
    let mut req_pos = 0usize;
    let mut close_queued = false;

    let mut incoming = Vec::<u8>::new();
    let mut outgoing = Vec::<u8>::new();
    let mut scratch = vec![0u8; 32 * 1024];

    let mut raw = Vec::<u8>::new();
    let mut header_end: Option<usize> = None;
    let mut parsed_head: Option<ParsedHead> = None;
    let mut peer_eof = false;

    loop {
        if let Some(ref head) = parsed_head
            && let Some(end) = header_end
            && is_response_complete(head, &raw[end..])
        {
            break;
        }

        let UnbufferedStatus { discard, state } = conn.process_tls_records(&mut incoming);
        let state = state.map_err(|e| TransportError::Tls(e.to_string()))?;

        let mut need_read = false;
        let mut flush_out = false;
        let mut done = false;

        match state {
            ConnectionState::EncodeTlsData(mut enc) => loop {
                match enc.encode(&mut scratch) {
                    Ok(n) => {
                        outgoing.extend_from_slice(&scratch[..n]);
                        break;
                    }
                    Err(EncodeError::InsufficientSize(e)) => {
                        scratch.resize(e.required_size, 0);
                    }
                    Err(e) => return Err(TransportError::Tls(e.to_string())),
                }
            },
            ConnectionState::TransmitTlsData(tx) => {
                flush_out = true;
                tx.done();
            }
            ConnectionState::BlockedHandshake => {
                need_read = true;
            }
            ConnectionState::WriteTraffic(mut wt) => {
                if req_pos < wire_req.len() {
                    let chunk = &wire_req[req_pos..(req_pos + 16 * 1024).min(wire_req.len())];
                    let n = loop {
                        match wt.encrypt(chunk, &mut scratch) {
                            Ok(n) => break n,
                            Err(EncryptError::InsufficientSize(e)) => {
                                scratch.resize(e.required_size, 0);
                            }
                            Err(e) => return Err(TransportError::Tls(e.to_string())),
                        }
                    };
                    outgoing.extend_from_slice(&scratch[..n]);
                    req_pos += chunk.len();
                    flush_out = true;
                } else if !outgoing.is_empty() {
                    flush_out = true;
                } else if peer_eof {
                    if !close_queued {
                        close_queued = true;
                        if let Ok(n) = wt.queue_close_notify(&mut scratch) {
                            outgoing.extend_from_slice(&scratch[..n]);
                            flush_out = true;
                        }
                    }
                    done = true;
                } else {
                    need_read = true;
                }
            }
            ConnectionState::ReadTraffic(mut rt) => {
                while let Some(rec) = rt.next_record() {
                    let rec = rec.map_err(|e| TransportError::Tls(e.to_string()))?;
                    if raw.len().saturating_add(rec.payload.len()) > MAX_TRANSFER_BYTES + 64 * 1024
                    {
                        return Err(TransportError::Limit(
                            "HTTP response exceeded 64 MiB".into(),
                        ));
                    }
                    raw.extend_from_slice(rec.payload);
                    if header_end.is_none()
                        && let Some(pos) = find_header_end(&raw)
                    {
                        let head = parse_http1_head(&raw[..pos - 4])?;
                        header_end = Some(pos);
                        parsed_head = Some(head);
                    }
                }
            }
            ConnectionState::PeerClosed | ConnectionState::Closed => {
                done = true;
            }
            ConnectionState::ReadEarlyData(_) => {}
            _ => {
                need_read = true;
            }
        }

        if discard > 0 {
            incoming.drain(..discard);
        }

        if flush_out && !outgoing.is_empty() {
            stream.write_all(&outgoing).await?;
            outgoing.clear();
        }

        if done {
            break;
        }

        if need_read {
            match stream.read_chunk().await? {
                Some(chunk) => incoming.extend_from_slice(&chunk),
                None => {
                    peer_eof = true;
                    if req_pos < wire_req.len() || parsed_head.is_none() {
                        break;
                    }
                }
            }
        }
    }

    let _ = stream.close().await;

    let head = parsed_head.ok_or_else(|| TransportError::Http("incomplete HTTP headers".into()))?;
    let body_raw = &raw[header_end.unwrap_or(raw.len())..];
    let body = if request.method.eq_ignore_ascii_case("HEAD")
        || matches!(head.status, 204 | 304)
        || (100..200).contains(&head.status)
    {
        Vec::new()
    } else if head.chunked {
        decode_chunked(body_raw)?
    } else if let Some(len) = head.content_length {
        if body_raw.len() < len {
            return Err(TransportError::Http(format!(
                "truncated HTTP body: got {} of {len} bytes",
                body_raw.len()
            )));
        }
        body_raw[..len].to_vec()
    } else {
        body_raw.to_vec()
    };

    if body.len() > MAX_TRANSFER_BYTES {
        return Err(TransportError::Limit(
            "HTTP response body exceeded 64 MiB".into(),
        ));
    }

    Ok(TlsHttpResponse {
        status: head.status,
        headers: head.headers,
        body,
    })
}

fn encode_http1_request(req: &TlsHttpRequest) -> Vec<u8> {
    let mut buf = Vec::with_capacity(256 + req.body.len());
    let path = if req.path_and_query.starts_with('/') {
        req.path_and_query.as_str()
    } else {
        "/"
    };
    let host_header = if req.port == 443 {
        req.host.clone()
    } else {
        format!("{}:{}", req.host, req.port)
    };
    let _ = write!(
        buf,
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        req.method, path, host_header
    );
    let mut has_ua = false;
    for (name, value) in &req.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding" | "cookie"
        ) {
            continue;
        }
        if lower == "user-agent" {
            has_ua = true;
        }
        let clean_name: String = name
            .chars()
            .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
            .collect();
        let clean_val: String = value
            .chars()
            .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
            .collect();
        let _ = write!(buf, "{clean_name}: {clean_val}\r\n");
    }
    if !has_ua {
        let _ = write!(buf, "User-Agent: git/2.0 (refmd-git)\r\n");
    }
    if !req.body.is_empty() || matches!(req.method.as_str(), "POST" | "PUT" | "PATCH") {
        let _ = write!(buf, "Content-Length: {}\r\n", req.body.len());
    }
    buf.extend_from_slice(b"\r\n");
    buf.extend_from_slice(&req.body);
    buf
}

struct ParsedHead {
    status: u16,
    headers: Vec<(String, String)>,
    content_length: Option<usize>,
    chunked: bool,
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

fn parse_http1_head(head_bytes: &[u8]) -> Result<ParsedHead, TransportError> {
    let text = std::str::from_utf8(head_bytes)
        .map_err(|_| TransportError::Http("non-UTF8 HTTP response headers".into()))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| TransportError::Http("missing HTTP status line".into()))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(TransportError::Http(format!(
            "unexpected HTTP version: {version}"
        )));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| TransportError::Http(format!("invalid HTTP status line: {status_line}")))?;

    let mut headers = Vec::new();
    let mut content_length = None;
    let mut chunked = false;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            let val = val.trim().to_owned();
            if lower == "content-length" {
                content_length = val.parse::<usize>().ok();
            } else if lower == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            headers.push((lower, val));
        }
    }
    Ok(ParsedHead {
        status,
        headers,
        content_length,
        chunked,
    })
}

fn is_response_complete(head: &ParsedHead, body: &[u8]) -> bool {
    if matches!(head.status, 204 | 304) || (100..200).contains(&head.status) {
        return true;
    }
    if head.chunked {
        return has_complete_chunked(body);
    }
    if let Some(len) = head.content_length {
        return body.len() >= len;
    }
    false
}

fn has_complete_chunked(mut data: &[u8]) -> bool {
    loop {
        let Some(crlf) = data.windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let Ok(size_str) = std::str::from_utf8(&data[..crlf]) else {
            return false;
        };
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            return false;
        };
        data = &data[crlf + 2..];
        if size == 0 {
            return data.starts_with(b"\r\n") || data.windows(4).any(|w| w == b"\r\n\r\n");
        }
        if data.len() < size + 2 {
            return false;
        }
        data = &data[size + 2..];
    }
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, TransportError> {
    let mut out = Vec::new();
    loop {
        let crlf = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| TransportError::Http("truncated chunked encoding".into()))?;
        let size_str = std::str::from_utf8(&data[..crlf])
            .map_err(|_| TransportError::Http("invalid chunk size".into()))?;
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| TransportError::Http(format!("invalid chunk size: {size_hex}")))?;
        data = &data[crlf + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size + 2 || &data[size..size + 2] != b"\r\n" {
            return Err(TransportError::Http("truncated chunk payload".into()));
        }
        if out.len().saturating_add(size) > MAX_TRANSFER_BYTES {
            return Err(TransportError::Limit("chunked body exceeded 64 MiB".into()));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    Ok(out)
}
