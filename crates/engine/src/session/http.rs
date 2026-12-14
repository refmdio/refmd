//! A minimal HTTP/1.1 client for the server's login and token endpoints
//! (sync, sections 2 and 11): one request per connection, over TLS 1.3 with
//! hybrid post-quantum key exchange for `https` URLs.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

/// The largest response body accepted.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
/// How long a request may take in total.
const TIMEOUT: Duration = Duration::from_secs(30);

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
pub fn other_tls() -> Arc<rustls::ClientConfig> {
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

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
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

/// Opens a connection to any HTTP/HTTPS server using [`other_tls`] (hybrid
/// post-quantum TLS 1.3 preferred, with standard TLS fallback for external
/// hosts).
pub async fn connect_other(url: &Url) -> Result<(Box<dyn Stream>, String), HttpError> {
    connect(url, other_tls()).await
}

/// Opens a connection to the URL's server, over TLS for `https` with `tls`.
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
    let tcp = TcpStream::connect((host.trim_matches(['[', ']']), port)).await?;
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
}
