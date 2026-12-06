//! HTTPS requests on behalf of plugins (docs/plugins.md, section 2.5): any
//! method, headers, and body, with the response's headers, following
//! redirects only within the request's origin, and with bodies of up to
//! 64 MiB read as they arrive.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

use super::http::{HttpError, connect};

/// The largest request or response body.
pub const MAX_BODY: usize = 64 * 1024 * 1024;
/// The largest response head.
const MAX_HEAD: usize = 64 * 1024;
/// How long one request may take.
const TIMEOUT: Duration = Duration::from_secs(300);
/// How many redirects within the origin are followed.
const MAX_REDIRECTS: usize = 5;
/// Headers the client sets itself and ignores in a plugin's request.
const RESERVED: [&str; 5] = [
    "host",
    "content-length",
    "connection",
    "cookie",
    "transfer-encoding",
];

/// A request.
#[derive(Clone, Debug)]
pub struct FetchRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A response: headers in lower case, repeated ones joined with `, `.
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

fn origin(url: &Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_owned(),
        url.host_str().unwrap_or_default().to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}

/// Performs a request, following redirects to the same origin and returning
/// a redirect to another origin as the response.
pub async fn fetch(request: FetchRequest) -> Result<FetchResponse, HttpError> {
    tokio::time::timeout(TIMEOUT, fetch_following(request))
        .await
        .map_err(|_| HttpError::Timeout)?
}

async fn fetch_following(mut request: FetchRequest) -> Result<FetchResponse, HttpError> {
    if request.body.len() > MAX_BODY {
        return Err(HttpError::Response("request body too large"));
    }
    for _ in 0..=MAX_REDIRECTS {
        let response = send(&request).await?;
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        let Some(target) = response
            .header("location")
            .and_then(|location| request.url.join(location).ok())
        else {
            return Ok(response);
        };
        if origin(&target) != origin(&request.url) {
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

async fn send(request: &FetchRequest) -> Result<FetchResponse, HttpError> {
    // Plugins reach hosts other than the RefMD server.
    let (mut stream, host) = connect(&request.url, super::http::other_tls()).await?;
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
        if RESERVED.contains(&lower.as_str())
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

    // The head.
    let mut raw = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let end = loop {
        if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if raw.len() > MAX_HEAD {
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

    // The body.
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
        if length > MAX_BODY {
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
            if rest.len() > MAX_BODY {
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

async fn read_some(
    stream: &mut Box<dyn super::http::Stream>,
    buffer: &mut [u8],
) -> Result<usize, HttpError> {
    match stream.read(buffer).await {
        Ok(read) => Ok(read),
        // Servers often close TLS connections without a close_notify.
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
        Err(error) => Err(error.into()),
    }
}

/// Reads a chunked body, starting with the bytes already read.
async fn read_chunked(
    stream: &mut Box<dyn super::http::Stream>,
    buffer: &mut [u8],
    mut pending: Vec<u8>,
) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        // The size line.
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
        if out.len() + size > MAX_BODY {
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
        // Drop what has been consumed, so the buffer stays small.
        if start > 1024 * 1024 {
            pending.drain(..start);
            start = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::{FetchRequest, fetch};

    /// A server that answers each connection with the next response, and
    /// returns the requests it received.
    async fn serve(responses: Vec<Vec<u8>>) -> (url::Url, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text
                            .lines()
                            .find_map(|line| line.strip_prefix("Content-Length: "))
                            .and_then(|length| length.parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                    if read == 0 {
                        break;
                    }
                }
                requests.push(String::from_utf8_lossy(&request).into_owned());
                socket.write_all(&response).await.unwrap();
                socket.shutdown().await.ok();
            }
            requests
        });
        (format!("http://{address}/").parse().unwrap(), handle)
    }

    #[tokio::test]
    async fn sends_requests_and_follows_redirects_within_the_origin() {
        let big = vec![b'x'; 200_000];
        let mut chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\n\r\n".to_vec();
        for piece in big.chunks(70_000) {
            chunked.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
            chunked.extend_from_slice(piece);
            chunked.extend_from_slice(b"\r\n");
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let (base, server) = serve(vec![
            b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /moved\r\nContent-Length: 0\r\n\r\n".to_vec(),
            chunked,
            b"HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example/x\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ])
        .await;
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
        // A redirect to another origin is returned, not followed.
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
        // A 307 keeps the method and body.
        assert!(requests[1].starts_with("POST /moved HTTP/1.1"));
        assert!(requests[1].ends_with("payload"));
        assert!(requests[2].starts_with("GET /away HTTP/1.1"));
    }
}
