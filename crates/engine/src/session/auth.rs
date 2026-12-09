//! Signing in to a server from a native client: the OAuth 2.0 authorization
//! code flow with PKCE and a loopback redirect (RFC 8252), access token
//! refresh, and socket tokens (sync, sections 2 and 11).

use std::time::{Duration, Instant};

use base64ct::{Base64UrlUnpadded, Encoding};
use refmd_protocol::wire::Id;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;
use zeroize::Zeroizing;

use super::http::{self, HttpError};

/// The OAuth client of the desktop application.
pub const DESKTOP_CLIENT: &str = "refmd-desktop";
/// The OAuth client of the command-line client.
pub const CLI_CLIENT: &str = "refmd-cli";

/// How long the browser has to complete the sign-in.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);
/// Access tokens are refreshed this long before they expire.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// A failure to sign in or to obtain a token.
#[derive(Debug)]
pub enum AuthError {
    Http(HttpError),
    /// The server refused the request; the user must sign in again.
    SignedOut,
    /// The server answered with an unexpected status or body.
    Server(u16),
    /// The browser returned an error or a mismatched state.
    Denied(String),
    /// The sign-in was not completed in time.
    TimedOut,
}

impl core::fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Http(error) => write!(formatter, "{error}"),
            Self::SignedOut => formatter.write_str("the sign-in has expired"),
            Self::Server(status) => write!(formatter, "the server answered with status {status}"),
            Self::Denied(reason) => write!(formatter, "the sign-in was not completed: {reason}"),
            Self::TimedOut => formatter.write_str("the sign-in was not completed in time"),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<HttpError> for AuthError {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

impl From<std::io::Error> for AuthError {
    fn from(error: std::io::Error) -> Self {
        Self::Http(HttpError::Io(error))
    }
}

/// A RefMD server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    base: Url,
}

impl Server {
    /// Parses a server address such as `refmd.example` or
    /// `https://refmd.example`. Plain `http` is accepted only for loopback
    /// addresses, for development.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim().trim_end_matches('/');
        let with_scheme = if text.contains("://") {
            text.to_owned()
        } else {
            format!("https://{text}")
        };
        let base = Url::parse(&with_scheme).map_err(|error| error.to_string())?;
        let host = base.host_str().ok_or("the address has no host")?;
        match base.scheme() {
            "https" => {}
            "http" if matches!(host, "localhost" | "127.0.0.1" | "[::1]") => {}
            _ => return Err("use an https address".into()),
        }
        if !matches!(base.path(), "" | "/") || base.query().is_some() {
            return Err("give the server address without a path".into());
        }
        Ok(Self { base })
    }

    /// The address, such as `https://refmd.example`.
    pub fn url(&self) -> &Url {
        &self.base
    }

    /// The address without a trailing slash, for display and storage.
    pub fn origin(&self) -> String {
        self.base.as_str().trim_end_matches('/').to_owned()
    }

    fn endpoint(&self, path: &str) -> Url {
        self.base.join(path).expect("absolute path")
    }

    /// The WebSocket endpoint of the server's sockets.
    pub fn socket_url(&self) -> String {
        let mut url = self.endpoint("/socket");
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme).expect("ws scheme");
        url.to_string()
    }
}

/// An access token and the refresh token that renews it.
pub struct Tokens {
    access: Zeroizing<String>,
    expires: Instant,
    refresh: Option<Zeroizing<String>>,
}

impl Tokens {
    /// Tokens that hold only a refresh token, as stored between runs.
    pub fn from_refresh_token(refresh: &str) -> Self {
        Self {
            access: Zeroizing::new(String::new()),
            expires: Instant::now(),
            refresh: Some(Zeroizing::new(refresh.to_owned())),
        }
    }

    /// The refresh token to store between runs.
    pub fn refresh_token(&self) -> Option<&str> {
        self.refresh.as_deref().map(String::as_str)
    }

    fn expired(&self) -> bool {
        self.access.is_empty() || Instant::now() + EXPIRY_MARGIN >= self.expires
    }

    fn from_response(response: &http::Response) -> Result<Self, AuthError> {
        if response.status == 400 || response.status == 401 {
            return Err(AuthError::SignedOut);
        }
        if response.status != 200 {
            return Err(AuthError::Server(response.status));
        }
        let json = response.json().ok_or(AuthError::Server(response.status))?;
        let access = json["access_token"]
            .as_str()
            .ok_or(AuthError::Server(response.status))?;
        let lifetime = json["expires_in"].as_u64().unwrap_or(300);
        Ok(Self {
            access: Zeroizing::new(access.to_owned()),
            expires: Instant::now() + Duration::from_secs(lifetime),
            refresh: json["refresh_token"]
                .as_str()
                .map(|token| Zeroizing::new(token.to_owned())),
        })
    }
}

/// A credential for the server's sockets.
#[derive(Clone)]
pub struct SocketToken {
    pub token: Zeroizing<String>,
    /// The account bound to the user, if the user has created one.
    pub account: Option<Id>,
}

impl core::fmt::Debug for SocketToken {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SocketToken")
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

fn random_text(bytes: usize) -> Result<String, AuthError> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).map_err(|error| AuthError::Denied(error.to_string()))?;
    Ok(Base64UrlUnpadded::encode_string(&buffer))
}

/// The PKCE code challenge of a verifier (RFC 7636, `S256`).
pub fn code_challenge(verifier: &str) -> String {
    Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()))
}

/// A sign-in waiting for the browser.
pub struct Authorization {
    server: Server,
    client: &'static str,
    url: String,
    redirect: String,
    state: String,
    verifier: Zeroizing<String>,
    listener: TcpListener,
}

impl Authorization {
    /// Prepares a sign-in: listens on a loopback port and builds the URL to
    /// open in the system browser.
    pub async fn begin(server: &Server, client: &'static str) -> Result<Self, AuthError> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let redirect = format!("http://127.0.0.1:{port}/oauth/callback");
        let state = random_text(16)?;
        let verifier = Zeroizing::new(random_text(32)?);
        let mut url = server.endpoint("/oauth/authorize");
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client)
            .append_pair("redirect_uri", &redirect)
            .append_pair("scope", "refmd offline_access")
            .append_pair("state", &state)
            .append_pair("code_challenge", &code_challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
        Ok(Self {
            server: server.clone(),
            client,
            url: url.to_string(),
            redirect,
            state,
            verifier,
            listener,
        })
    }

    /// The URL to open in the system browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits for the browser to return to the loopback address, then
    /// exchanges the authorization code for tokens.
    pub async fn finish(self) -> Result<Tokens, AuthError> {
        let code = tokio::time::timeout(SIGN_IN_TIMEOUT, self.callback())
            .await
            .map_err(|_| AuthError::TimedOut)??;
        let body = http::form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &self.redirect),
            ("client_id", self.client),
            ("code_verifier", &self.verifier),
        ]);
        let response = http::request(
            "POST",
            &self.server.endpoint("/oauth/token"),
            &[],
            Some(("application/x-www-form-urlencoded", body.as_bytes())),
        )
        .await?;
        Tokens::from_response(&response)
    }

    /// Waits for the browser's request to the redirect address. Requests
    /// without this sign-in's state, which any program on the computer can
    /// send, are answered and otherwise ignored; connections are read
    /// concurrently, each for at most a few seconds, so that a connection
    /// that sends nothing holds up no other.
    async fn callback(&self) -> Result<Zeroizing<String>, AuthError> {
        use futures::StreamExt as _;
        use futures::stream::FuturesUnordered;

        let mut reading = FuturesUnordered::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (socket, _) = accepted?;
                    if reading.len() < MAX_CALLBACK_CONNECTIONS {
                        reading.push(read_request(socket));
                    }
                }
                Some((mut socket, target)) = reading.next(), if !reading.is_empty() => {
                    let Some(target) = target else { continue };
                    let Some(query) = target.strip_prefix("/oauth/callback?") else {
                        let _ = respond(&mut socket, 404, "Not found").await;
                        continue;
                    };
                    let params: Vec<(String, String)> =
                        url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
                    let get = |name: &str| {
                        params
                            .iter()
                            .find(|(key, _)| key == name)
                            .map(|(_, value)| value.clone())
                    };
                    if get("state").as_deref() != Some(self.state.as_str()) {
                        let _ = respond(&mut socket, 400, PAGE_FAILED).await;
                        continue;
                    }
                    if let Some(error) = get("error") {
                        let _ = respond(&mut socket, 400, PAGE_FAILED).await;
                        return Err(AuthError::Denied(error));
                    }
                    let Some(code) = get("code") else {
                        let _ = respond(&mut socket, 400, PAGE_FAILED).await;
                        return Err(AuthError::Denied("no authorization code".into()));
                    };
                    let page = signed_in_page();
                    let _ = respond(&mut socket, 200, page).await;
                    return Ok(Zeroizing::new(code));
                }
            }
        }
    }
}

/// How many connections to the redirect address are read at once, and how
/// long each may take to send its request.
const MAX_CALLBACK_CONNECTIONS: usize = 16;
const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads the request target of a connection to the redirect address, or
/// `None` if it sends no request in time.
async fn read_request(
    mut socket: tokio::net::TcpStream,
) -> (tokio::net::TcpStream, Option<String>) {
    let read = async {
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).await.ok()?;
            if read == 0 || request.len() > 16 * 1024 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        let line = String::from_utf8_lossy(&request);
        line.lines()
            .next()
            .and_then(|line| line.strip_prefix("GET "))
            .and_then(|rest| rest.split(' ').next())
            .map(str::to_owned)
    };
    let target = tokio::time::timeout(CALLBACK_READ_TIMEOUT, read)
        .await
        .ok()
        .flatten();
    (socket, target)
}

const PAGE_FAILED: &str = "<!doctype html><meta charset=utf-8><title>RefMD</title>\
<p>The sign-in was not completed. Return to RefMD and try again.</p>";

fn signed_in_page() -> &'static str {
    "<!doctype html><meta charset=utf-8><title>RefMD</title>\
     <style>body{font-family:system-ui,sans-serif;max-width:34rem;margin:4rem auto;padding:0 1.25rem;line-height:1.65;color:#1f2328}h1{font-size:1.35rem;margin-bottom:.75rem}.muted{color:#59636e;font-size:.92rem}</style>\
     <h1>Step 1 of 2 complete — Connection allowed</h1>\
     <p>If this is a new device, <strong>it is not ready yet</strong>. Return to your existing RefMD desktop app or signed-in browser tab and approve the device prompt (matching the emoji) to share your encryption keys.</p>\
     <p class=\"muted\">ステップ 1 / 2 完了（接続許可済み）：新しいデバイスの場合、まだ利用できません。すでにログイン済みの RefMD（デスクトップアプリまたは開いているブラウザタブ）に戻り、表示される承認ダイアログで絵文字を確認して承認してください。このタブは閉じて構いません。</p>"
}

async fn respond(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    body: &str,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await?;
    socket.shutdown().await
}

/// Exchanges a refresh token for new tokens. Refresh tokens are single use.
pub async fn refresh(
    server: &Server,
    client: &'static str,
    refresh_token: &str,
) -> Result<Tokens, AuthError> {
    let body = http::form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", client),
    ]);
    let response = http::request(
        "POST",
        &server.endpoint("/oauth/token"),
        &[],
        Some(("application/x-www-form-urlencoded", body.as_bytes())),
    )
    .await?;
    Tokens::from_response(&response)
}

/// Obtains a socket token with an access token.
pub async fn socket_token(server: &Server, access: &str) -> Result<SocketToken, AuthError> {
    let authorization = format!("Bearer {access}");
    let response = http::request(
        "POST",
        &server.endpoint("/api/socket-token"),
        &[("Authorization", &authorization)],
        None,
    )
    .await?;
    if response.status == 401 || response.status == 403 {
        return Err(AuthError::SignedOut);
    }
    let json = response
        .json()
        .filter(|_| response.status == 200)
        .ok_or(AuthError::Server(response.status))?;
    let token = json["token"]
        .as_str()
        .ok_or(AuthError::Server(response.status))?;
    let account = match json["account"].as_str() {
        Some(text) => Some(decode_id(text).ok_or(AuthError::Server(response.status))?),
        None => None,
    };
    Ok(SocketToken {
        token: Zeroizing::new(token.to_owned()),
        account,
    })
}

/// Decodes an identifier encoded as base64url without padding.
pub fn decode_id(text: &str) -> Option<Id> {
    let bytes = Base64UrlUnpadded::decode_vec(text).ok()?;
    Some(Id(bytes.try_into().ok()?))
}

/// Encodes an identifier as base64url without padding.
pub fn encode_id(id: &Id) -> String {
    Base64UrlUnpadded::encode_string(&id.0)
}

/// The signed-in credentials of a client, which renew themselves and report
/// each new refresh token so that it can be stored.
pub struct Credentials {
    server: Server,
    client: &'static str,
    tokens: tokio::sync::Mutex<Tokens>,
    on_refresh: Box<dyn Fn(&str) + Send + Sync>,
}

impl Credentials {
    pub fn new(
        server: Server,
        client: &'static str,
        tokens: Tokens,
        on_refresh: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        Self {
            server,
            client,
            tokens: tokio::sync::Mutex::new(tokens),
            on_refresh: Box::new(on_refresh),
        }
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    /// An access token for the server's HTTP API, refreshed first when it has
    /// expired.
    pub async fn access_token(&self) -> Result<Zeroizing<String>, AuthError> {
        let mut tokens = self.tokens.lock().await;
        if tokens.expired() {
            self.renew(&mut tokens).await?;
        }
        Ok(tokens.access.clone())
    }

    /// Obtains a socket token, refreshing the access token first when it has
    /// expired or the server refuses it.
    pub async fn socket_token(&self) -> Result<SocketToken, AuthError> {
        let mut tokens = self.tokens.lock().await;
        if tokens.expired() {
            self.renew(&mut tokens).await?;
        }
        match socket_token(&self.server, &tokens.access).await {
            Err(AuthError::SignedOut) => {
                self.renew(&mut tokens).await?;
                socket_token(&self.server, &tokens.access).await
            }
            other => other,
        }
    }

    async fn renew(&self, tokens: &mut Tokens) -> Result<(), AuthError> {
        let refresh_token = tokens.refresh.clone().ok_or(AuthError::SignedOut)?;
        let renewed = refresh(&self.server, self.client, &refresh_token).await?;
        if let Some(next) = renewed.refresh_token() {
            (self.on_refresh)(next);
        }
        let keep = renewed.refresh.clone().or(Some(refresh_token));
        *tokens = Tokens {
            refresh: keep,
            ..renewed
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_server_addresses() {
        let server = Server::parse("refmd.example").unwrap();
        assert_eq!(server.origin(), "https://refmd.example");
        assert_eq!(server.socket_url(), "wss://refmd.example/socket");
        let local = Server::parse("http://localhost:4000/").unwrap();
        assert_eq!(local.socket_url(), "ws://localhost:4000/socket");
        assert!(Server::parse("http://refmd.example").is_err());
        assert!(Server::parse("https://refmd.example/app").is_err());
        assert!(Server::parse("ftp://refmd.example").is_err());
    }

    #[test]
    fn computes_the_rfc_7636_challenge() {
        // RFC 7636, appendix B.
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let id = Id([7; 16]);
        assert_eq!(decode_id(&encode_id(&id)), Some(id));
    }

    /// A server that answers the token and socket token endpoints.
    async fn token_server(listener: TcpListener) {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut request = vec![0; 8192];
            let read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            let body = if request.starts_with("POST /oauth/token") {
                assert!(
                    request.contains("code_verifier=")
                        || request.contains("grant_type=refresh_token")
                );
                r#"{"access_token":"access-1","token_type":"Bearer","expires_in":900,"refresh_token":"refresh-2"}"#
            } else if request.starts_with("POST /api/socket-token") {
                assert!(request.contains("Authorization: Bearer access-1"));
                r#"{"token":"socket-1","account":"BwcHBwcHBwcHBwcHBwcHBw","expires_in":3600}"#
            } else {
                "{}"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn signs_in_through_the_loopback_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(token_server(listener));
        let server = Server::parse(&format!("http://127.0.0.1:{}", address.port())).unwrap();

        let authorization = Authorization::begin(&server, DESKTOP_CLIENT).await.unwrap();
        let url = Url::parse(authorization.url()).unwrap();
        let query: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["client_id"], DESKTOP_CLIENT);
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(
            query["code_challenge"],
            code_challenge(&authorization.verifier)
        );
        let redirect = query["redirect_uri"].clone();
        assert!(redirect.starts_with("http://127.0.0.1:"));

        // The browser returns to the loopback address after the login.
        let state = query["state"].clone();
        let browser = tokio::spawn(async move {
            let callback = Url::parse(&format!("{redirect}?code=abc&state={state}")).unwrap();
            http::request("GET", &callback, &[], None).await.unwrap()
        });
        let tokens = authorization.finish().await.unwrap();
        let reply = browser.await.unwrap();
        assert_eq!(reply.status, 200);
        let body = String::from_utf8_lossy(&reply.body);
        assert!(body.contains("Step 1 of 2 complete"));
        assert_eq!(tokens.refresh_token(), Some("refresh-2"));

        let refreshed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = refreshed.clone();
        let credentials = Credentials::new(
            server,
            DESKTOP_CLIENT,
            Tokens::from_refresh_token("refresh-1"),
            move |token| seen.lock().unwrap().push(token.to_owned()),
        );
        let socket = credentials.socket_token().await.unwrap();
        assert_eq!(socket.token.as_str(), "socket-1");
        assert_eq!(socket.account, Some(Id([7; 16])));
        assert_eq!(*refreshed.lock().unwrap(), vec!["refresh-2".to_owned()]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ignores_forged_callbacks_and_stalled_connections() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(token_server(listener));
        let server = Server::parse(&format!("http://127.0.0.1:{}", address.port())).unwrap();
        let authorization = Authorization::begin(&server, CLI_CLIENT).await.unwrap();
        let query: std::collections::BTreeMap<_, _> = Url::parse(authorization.url())
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        let redirect = query["redirect_uri"].clone();
        let state = query["state"].clone();
        let port = Url::parse(&redirect).unwrap().port().unwrap();
        let browser = tokio::spawn(async move {
            // A connection that never sends a request.
            let stalled = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            // Another program's requests, without this sign-in's state.
            for forged in ["?code=abc&state=forged", "?error=access_denied"] {
                let callback = Url::parse(&format!("{redirect}{forged}")).unwrap();
                let response = http::request("GET", &callback, &[], None).await.unwrap();
                assert_eq!(response.status, 400);
            }
            let callback = Url::parse(&format!("{redirect}?code=abc&state={state}")).unwrap();
            let response = http::request("GET", &callback, &[], None).await.unwrap();
            drop(stalled);
            response.status
        });
        let tokens = tokio::time::timeout(Duration::from_secs(20), authorization.finish())
            .await
            .expect("the sign-in finishes")
            .unwrap();
        assert_eq!(tokens.refresh_token(), Some("refresh-2"));
        assert_eq!(browser.await.unwrap(), 200);
    }
}
