//! Signing in to a server from a native client: OAuth 2.0 authorization code
//! flow with Pushed Authorization Requests (RFC 9126), PKCE S256 (RFC 7636),
//! loopback redirect (RFC 8252), Issuer Identification (RFC 9207), and
//! DPoP sender-constrained tokens (RFC 9449) signed with ML-DSA-87 (RFC 9964)
//! or ES384 fallback (sync, sections 2 and 11).

use std::time::{Duration, Instant};

use base64ct::{Base64UrlUnpadded, Encoding};
use refmd_protocol::wire::Id;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;
use zeroize::Zeroizing;

use super::dpop::{DpopAlg, DpopKey};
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

/// Discovered RFC 8414 authorization server capabilities.
struct Discovery {
    /// Canonical origin used for DPoP `htu` and RFC 9207 `iss` verification.
    /// On `https://` servers this is always pinned to `server.origin()`.
    dpop_origin: String,
    dpop_alg: DpopAlg,
    use_par: bool,
    expect_iss: bool,
}

async fn discover(server: &Server) -> Discovery {
    let fallback = Discovery {
        dpop_origin: server.origin(),
        dpop_alg: DpopAlg::MlDsa87,
        use_par: false,
        expect_iss: false,
    };
    let Ok(response) = http::request(
        "GET",
        &server.endpoint("/.well-known/oauth-authorization-server"),
        &[],
        None,
    )
    .await
    else {
        return fallback;
    };
    if response.status != 200 {
        return fallback;
    }
    let Some(json) = response.json() else {
        return fallback;
    };
    let supported: Vec<String> = json["dpop_signing_alg_values_supported"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let dpop_alg = DpopAlg::select(&supported);
    let use_par = json["pushed_authorization_request_endpoint"].is_string()
        || json["require_pushed_authorization_requests"].as_bool() == Some(true);
    let expect_iss = json["authorization_response_iss_parameter_supported"].as_bool() == Some(true);
    let dpop_origin = if server.url().scheme() == "https" {
        server.origin()
    } else {
        json["issuer"]
            .as_str()
            .map(|issuer| issuer.trim_end_matches('/').to_owned())
            .filter(|issuer| !issuer.is_empty())
            .unwrap_or_else(|| server.origin())
    };
    Discovery {
        dpop_origin,
        dpop_alg,
        use_par,
        expect_iss,
    }
}

fn dpop_htu(dpop_origin: &str, path_and_query: &str) -> String {
    let path = path_and_query
        .split('#')
        .next()
        .unwrap_or(path_and_query)
        .split('?')
        .next()
        .unwrap_or(path_and_query);
    let base = dpop_origin.trim_end_matches('/');
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

fn is_use_dpop_nonce_json(response: &http::Response) -> bool {
    response.status == 400
        && response.dpop_nonce.is_some()
        && response
            .json()
            .and_then(|json| json["error"].as_str().map(|err| err == "use_dpop_nonce"))
            .unwrap_or(false)
}

fn is_use_dpop_nonce_challenge(response: &http::Response, sent_nonce: Option<&str>) -> bool {
    let Some(fresh) = response.dpop_nonce.as_deref() else {
        return false;
    };
    if response.status != 401 {
        return false;
    }
    if response
        .www_authenticate
        .as_deref()
        .is_some_and(|hdr| hdr.contains("use_dpop_nonce"))
    {
        return true;
    }
    sent_nonce != Some(fresh)
}

/// An access token, the refresh token that renews it, and the DPoP key bound
/// to them.
pub struct Tokens {
    access: Zeroizing<String>,
    expires: Instant,
    refresh: Option<Zeroizing<String>>,
    dpop_key: DpopKey,
    dpop_origin: String,
    dpop_nonce: Option<String>,
}

impl Tokens {
    /// Tokens restored from encrypted local storage between runs.
    pub fn from_stored(refresh: &str, dpop_key: DpopKey, dpop_origin: String) -> Self {
        Self {
            access: Zeroizing::new(String::new()),
            expires: Instant::now(),
            refresh: Some(Zeroizing::new(refresh.to_owned())),
            dpop_key,
            dpop_origin,
            dpop_nonce: None,
        }
    }

    /// Tokens that hold only a refresh token with a fresh ephemeral DPoP key,
    /// used in tests without a persisted store.
    #[cfg(test)]
    pub fn from_refresh_token(refresh: &str) -> Self {
        Self::from_stored(
            refresh,
            DpopKey::generate(DpopAlg::MlDsa87).expect("ephemeral DPoP key"),
            String::new(),
        )
    }

    /// The refresh token to store between runs.
    pub fn refresh_token(&self) -> Option<&str> {
        self.refresh.as_deref().map(String::as_str)
    }

    fn from_response(
        response: &http::Response,
        dpop_key: DpopKey,
        dpop_origin: String,
        dpop_nonce: Option<String>,
    ) -> Result<Self, AuthError> {
        let state = parse_token_fields(response)?;
        Ok(Self {
            access: state.access,
            expires: state.expires,
            refresh: state.refresh,
            dpop_key,
            dpop_origin,
            dpop_nonce: response.dpop_nonce.clone().or(dpop_nonce),
        })
    }
}

fn is_terminal_oauth_token_error(error: &str) -> bool {
    matches!(
        error,
        "invalid_grant"
            | "invalid_client"
            | "unauthorized_client"
            | "unsupported_grant_type"
            | "invalid_scope"
    )
}

fn parse_token_fields(response: &http::Response) -> Result<TokenState, AuthError> {
    if response.status == 400 || response.status == 401 {
        let terminal = response
            .json()
            .and_then(|json| json["error"].as_str().map(is_terminal_oauth_token_error))
            .unwrap_or(false);
        return if terminal {
            Err(AuthError::SignedOut)
        } else {
            Err(AuthError::Server(response.status))
        };
    }
    if response.status != 200 {
        return Err(AuthError::Server(response.status));
    }
    let json = response.json().ok_or(AuthError::Server(response.status))?;
    let access = json["access_token"]
        .as_str()
        .ok_or(AuthError::Server(response.status))?;
    let lifetime = json["expires_in"].as_u64().unwrap_or(300);
    let refresh = json["refresh_token"]
        .as_str()
        .map(|token| Zeroizing::new(token.to_owned()));
    Ok(TokenState {
        access: Zeroizing::new(access.to_owned()),
        expires: Instant::now() + Duration::from_secs(lifetime),
        refresh,
    })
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
    dpop_key: DpopKey,
    dpop_origin: String,
    dpop_nonce: Option<String>,
    expect_iss: bool,
    listener: TcpListener,
}

impl Authorization {
    /// Prepares a sign-in: discovers server capabilities, pushes a PAR
    /// authorization request with a DPoP proof when supported, listens on a
    /// loopback port, and builds the URL to open in the system browser.
    pub async fn begin(server: &Server, client: &'static str) -> Result<Self, AuthError> {
        let discovery = discover(server).await;
        let dpop_key = DpopKey::generate(discovery.dpop_alg)?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let redirect = format!("http://127.0.0.1:{port}/oauth/callback");
        let state = random_text(16)?;
        let verifier = Zeroizing::new(random_text(32)?);
        let challenge = code_challenge(&verifier);

        let (url, dpop_nonce) = if discovery.use_par {
            let jkt = dpop_key.jkt();
            let form = http::form(&[
                ("response_type", "code"),
                ("client_id", client),
                ("redirect_uri", &redirect),
                ("scope", "refmd offline_access"),
                ("state", &state),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("dpop_jkt", &jkt),
            ]);
            let (response, nonce) = post_form_with_dpop(
                server,
                "/oauth/par",
                &form,
                &dpop_key,
                &discovery.dpop_origin,
                None,
            )
            .await?;
            if response.status != 201 {
                return Err(AuthError::Server(response.status));
            }
            let json = response.json().ok_or(AuthError::Server(response.status))?;
            let request_uri = json["request_uri"]
                .as_str()
                .ok_or(AuthError::Server(response.status))?;
            let mut url = server.endpoint("/oauth/authorize");
            url.query_pairs_mut()
                .append_pair("client_id", client)
                .append_pair("request_uri", request_uri);
            (url.to_string(), nonce)
        } else {
            let mut url = server.endpoint("/oauth/authorize");
            url.query_pairs_mut()
                .append_pair("response_type", "code")
                .append_pair("client_id", client)
                .append_pair("redirect_uri", &redirect)
                .append_pair("scope", "refmd offline_access")
                .append_pair("state", &state)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
            (url.to_string(), None)
        };

        Ok(Self {
            server: server.clone(),
            client,
            url,
            redirect,
            state,
            verifier,
            dpop_key,
            dpop_origin: discovery.dpop_origin,
            dpop_nonce,
            expect_iss: discovery.expect_iss,
            listener,
        })
    }

    /// The URL to open in the system browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits for the browser to return to the loopback address, then
    /// exchanges the authorization code for DPoP-bound tokens.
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
        let (response, nonce) = post_form_with_dpop(
            &self.server,
            "/oauth/token",
            &body,
            &self.dpop_key,
            &self.dpop_origin,
            self.dpop_nonce.as_deref(),
        )
        .await?;
        Tokens::from_response(&response, self.dpop_key, self.dpop_origin, nonce)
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
                    // RFC 9207: verify the authorization server's `iss` parameter.
                    match get("iss") {
                        Some(iss) if iss.trim_end_matches('/') == self.dpop_origin => {}
                        Some(_) => {
                            let _ = respond(&mut socket, 400, PAGE_FAILED).await;
                            return Err(AuthError::Denied("issuer mismatch".into()));
                        }
                        None if self.expect_iss => {
                            let _ = respond(&mut socket, 400, PAGE_FAILED).await;
                            return Err(AuthError::Denied("missing issuer".into()));
                        }
                        None => {}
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

/// Sends a form POST carrying a `DPoP` proof, retrying once on a RFC 9449
/// `use_dpop_nonce` challenge.
async fn post_form_with_dpop(
    server: &Server,
    path: &str,
    body: &str,
    dpop_key: &DpopKey,
    dpop_origin: &str,
    initial_nonce: Option<&str>,
) -> Result<(http::Response, Option<String>), AuthError> {
    let htu = dpop_htu(dpop_origin, path);
    let url = server.endpoint(path);
    let proof = dpop_key.proof("POST", &htu, None, initial_nonce)?;
    let response = http::request(
        "POST",
        &url,
        &[("DPoP", &proof)],
        Some(("application/x-www-form-urlencoded", body.as_bytes())),
    )
    .await?;
    let mut nonce = response
        .dpop_nonce
        .clone()
        .or_else(|| initial_nonce.map(str::to_owned));
    if is_use_dpop_nonce_json(&response)
        && let Some(fresh) = response.dpop_nonce.as_deref()
    {
        let retry_proof = dpop_key.proof("POST", &htu, None, Some(fresh))?;
        let retry = http::request(
            "POST",
            &url,
            &[("DPoP", &retry_proof)],
            Some(("application/x-www-form-urlencoded", body.as_bytes())),
        )
        .await?;
        nonce = retry.dpop_nonce.clone().or_else(|| Some(fresh.to_owned()));
        return Ok((retry, nonce));
    }
    Ok((response, nonce))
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

/// Decodes an identifier encoded as base64url without padding.
pub fn decode_id(text: &str) -> Option<Id> {
    crate::decode_id(text)
}

/// Encodes an identifier as base64url without padding.
pub fn encode_id(id: &Id) -> String {
    crate::encode_id(id)
}

struct TokenState {
    access: Zeroizing<String>,
    expires: Instant,
    refresh: Option<Zeroizing<String>>,
}

impl TokenState {
    fn expired(&self) -> bool {
        self.access.is_empty() || Instant::now() + EXPIRY_MARGIN >= self.expires
    }
}

type RefreshCallback = Box<dyn Fn(Option<&str>) + Send + Sync>;

/// The signed-in credentials of a client, which renew themselves, bind every
/// API request with a DPoP proof, and report each new refresh token so that it
/// can be stored.
pub struct Credentials {
    server: Server,
    client: &'static str,
    dpop_key: DpopKey,
    dpop_origin: String,
    dpop_nonce: tokio::sync::Mutex<Option<String>>,
    tokens: tokio::sync::Mutex<TokenState>,
    on_refresh: RefreshCallback,
}

impl Credentials {
    pub fn new(
        server: Server,
        client: &'static str,
        tokens: Tokens,
        on_refresh: impl Fn(Option<&str>) + Send + Sync + 'static,
    ) -> Self {
        let dpop_origin = if tokens.dpop_origin.is_empty() {
            server.origin()
        } else {
            tokens.dpop_origin
        };
        Self {
            server,
            client,
            dpop_key: tokens.dpop_key,
            dpop_origin,
            dpop_nonce: tokio::sync::Mutex::new(tokens.dpop_nonce),
            tokens: tokio::sync::Mutex::new(TokenState {
                access: tokens.access,
                expires: tokens.expires,
                refresh: tokens.refresh,
            }),
            on_refresh: Box::new(on_refresh),
        }
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    pub(crate) fn dpop_key(&self) -> &DpopKey {
        &self.dpop_key
    }

    pub(crate) fn dpop_origin(&self) -> &str {
        &self.dpop_origin
    }

    /// Sends an authenticated HTTP API request carrying `Authorization: DPoP`
    /// and a fresh `DPoP` proof, handling `DPoP-Nonce` challenges and access
    /// token refresh automatically.
    pub async fn authorized_request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<http::Response, AuthError> {
        let access = self.ensure_access_token().await?;
        let response = self
            .send_dpop_request(method, path_and_query, body, &access)
            .await?;
        if response.status != 401 {
            return Ok(response);
        }
        // Refresh the access token once and retry.
        let renewed = self.force_refresh_access_token().await?;
        let retry = self
            .send_dpop_request(method, path_and_query, body, &renewed)
            .await?;
        if retry.status == 401 {
            return Err(AuthError::SignedOut);
        }
        Ok(retry)
    }

    /// Obtains a socket token, refreshing the access token first when it has
    /// expired or the server refuses it.
    pub async fn socket_token(&self) -> Result<SocketToken, AuthError> {
        let response = self
            .authorized_request("POST", "/api/socket-token", None)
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

    async fn send_dpop_request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<(&str, &[u8])>,
        access: &str,
    ) -> Result<http::Response, AuthError> {
        let url = self
            .server
            .url()
            .join(path_and_query)
            .map_err(|error| AuthError::Http(HttpError::Url(error.to_string())))?;
        let htu = dpop_htu(&self.dpop_origin, path_and_query);
        let authorization = format!("DPoP {access}");

        let initial_nonce = self.dpop_nonce.lock().await.clone();
        let proof = self
            .dpop_key
            .proof(method, &htu, Some(access), initial_nonce.as_deref())?;
        let response = http::request(
            method,
            &url,
            &[("Authorization", &authorization), ("DPoP", &proof)],
            body,
        )
        .await?;
        if let Some(fresh) = response.dpop_nonce.clone() {
            *self.dpop_nonce.lock().await = Some(fresh);
        }
        if is_use_dpop_nonce_challenge(&response, initial_nonce.as_deref())
            && let Some(fresh) = response.dpop_nonce.as_deref()
        {
            let retry_proof = self
                .dpop_key
                .proof(method, &htu, Some(access), Some(fresh))?;
            let retry = http::request(
                method,
                &url,
                &[("Authorization", &authorization), ("DPoP", &retry_proof)],
                body,
            )
            .await?;
            if let Some(next) = retry.dpop_nonce.clone() {
                *self.dpop_nonce.lock().await = Some(next);
            }
            return Ok(retry);
        }
        Ok(response)
    }

    async fn ensure_access_token(&self) -> Result<Zeroizing<String>, AuthError> {
        let mut tokens = self.tokens.lock().await;
        if tokens.expired() {
            self.renew(&mut tokens).await?;
        }
        Ok(tokens.access.clone())
    }

    async fn force_refresh_access_token(&self) -> Result<Zeroizing<String>, AuthError> {
        let mut tokens = self.tokens.lock().await;
        self.renew(&mut tokens).await?;
        Ok(tokens.access.clone())
    }

    async fn renew(&self, tokens: &mut TokenState) -> Result<(), AuthError> {
        let refresh_token = tokens.refresh.clone().ok_or(AuthError::SignedOut)?;
        let body = http::form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            ("client_id", self.client),
        ]);
        let initial_nonce = self.dpop_nonce.lock().await.clone();
        let (response, nonce) = post_form_with_dpop(
            &self.server,
            "/oauth/token",
            &body,
            &self.dpop_key,
            &self.dpop_origin,
            initial_nonce.as_deref(),
        )
        .await?;
        if let Some(next_nonce) = nonce {
            *self.dpop_nonce.lock().await = Some(next_nonce);
        }
        let renewed = match parse_token_fields(&response) {
            Ok(renewed) => renewed,
            Err(AuthError::SignedOut) => {
                tokens.refresh = None;
                tokens.access.clear();
                (self.on_refresh)(None);
                return Err(AuthError::SignedOut);
            }
            Err(error) => return Err(error),
        };
        if let Some(next) = renewed.refresh.as_deref() {
            (self.on_refresh)(Some(next));
        }
        let keep = renewed.refresh.or(Some(refresh_token));
        *tokens = TokenState {
            access: renewed.access,
            expires: renewed.expires,
            refresh: keep,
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

    /// A server that advertises PAR + DPoP (ML-DSA-87), enforces `DPoP-Nonce`
    /// challenges, and checks `Authorization: DPoP` + `DPoP` headers.
    async fn par_dpop_server(
        listener: TcpListener,
        issuer: String,
        last_par: std::sync::Arc<
            std::sync::Mutex<Option<std::collections::BTreeMap<String, String>>>,
        >,
    ) {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut request = vec![0; 32 * 1024];
            let read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            let (status, extra_headers, body) = if request
                .starts_with("GET /.well-known/oauth-authorization-server")
            {
                (
                    "200 OK",
                    String::new(),
                    serde_json::json!({
                        "issuer": issuer,
                        "pushed_authorization_request_endpoint": format!("{issuer}/oauth/par"),
                        "require_pushed_authorization_requests": true,
                        "dpop_bound_access_tokens_required": true,
                        "authorization_response_iss_parameter_supported": true,
                        "dpop_signing_alg_values_supported": ["ML-DSA-87"]
                    })
                    .to_string(),
                )
            } else if request.starts_with("POST /oauth/par") {
                assert!(request.contains("DPoP: "));
                let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
                let params: std::collections::BTreeMap<String, String> =
                    url::form_urlencoded::parse(body.as_bytes())
                        .into_owned()
                        .collect();
                assert_eq!(
                    params.get("code_challenge_method").map(String::as_str),
                    Some("S256")
                );
                assert!(params.contains_key("dpop_jkt"));
                *last_par.lock().unwrap() = Some(params);
                (
                    "201 Created",
                    "DPoP-Nonce: nonce-1\r\n".to_owned(),
                    r#"{"request_uri":"urn:ietf:params:oauth:request_uri:par-1","expires_in":600}"#
                        .to_owned(),
                )
            } else if request.starts_with("POST /oauth/token") {
                assert!(request.contains("DPoP: "));
                let proof = request
                    .lines()
                    .find_map(|line| line.strip_prefix("DPoP: "))
                    .unwrap();
                let payload_json: serde_json::Value = serde_json::from_slice(
                    &Base64UrlUnpadded::decode_vec(proof.split('.').nth(1).unwrap()).unwrap(),
                )
                .unwrap();
                if payload_json.get("nonce").and_then(|v| v.as_str()) != Some("nonce-1") {
                    (
                        "400 Bad Request",
                        "DPoP-Nonce: nonce-1\r\n".to_owned(),
                        r#"{"error":"use_dpop_nonce"}"#.to_owned(),
                    )
                } else {
                    assert!(
                        request.contains("code_verifier=")
                            || request.contains("grant_type=refresh_token")
                    );
                    (
                        "200 OK",
                        String::new(),
                        r#"{"access_token":"access-1","token_type":"DPoP","expires_in":900,"refresh_token":"refresh-2"}"#
                            .to_owned(),
                    )
                }
            } else if request.starts_with("POST /api/socket-token") {
                assert!(request.contains("Authorization: DPoP access-1"));
                let proof = request
                    .lines()
                    .find_map(|line| line.strip_prefix("DPoP: "))
                    .unwrap();
                let payload_json: serde_json::Value = serde_json::from_slice(
                    &Base64UrlUnpadded::decode_vec(proof.split('.').nth(1).unwrap()).unwrap(),
                )
                .unwrap();
                if payload_json.get("nonce").and_then(|v| v.as_str()) != Some("api-nonce-1") {
                    (
                        "401 Unauthorized",
                        "DPoP-Nonce: api-nonce-1\r\nWWW-Authenticate: DPoP error=\"use_dpop_nonce\"\r\n"
                            .to_owned(),
                        r#"{"error":"use_dpop_nonce"}"#.to_owned(),
                    )
                } else {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"token":"socket-1","account":"BwcHBwcHBwcHBwcHBwcHBw","expires_in":3600}"#
                            .to_owned(),
                    )
                }
            } else {
                ("404 Not Found", String::new(), "{}".to_owned())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn signs_in_through_par_dpop_and_loopback_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let issuer = "https://localhost:4000".to_owned();
        let last_par = std::sync::Arc::new(std::sync::Mutex::new(None));
        tokio::spawn(par_dpop_server(listener, issuer.clone(), last_par.clone()));
        let server = Server::parse(&format!("http://127.0.0.1:{}", address.port())).unwrap();

        let authorization = Authorization::begin(&server, DESKTOP_CLIENT).await.unwrap();
        let url = Url::parse(authorization.url()).unwrap();
        let query: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["client_id"], DESKTOP_CLIENT);
        assert_eq!(
            query["request_uri"],
            "urn:ietf:params:oauth:request_uri:par-1"
        );

        let par_params = last_par.lock().unwrap().clone().expect("PAR pushed");
        assert_eq!(
            par_params["code_challenge"],
            code_challenge(&authorization.verifier)
        );
        let redirect = par_params["redirect_uri"].clone();
        let state = par_params["state"].clone();
        assert!(redirect.starts_with("http://127.0.0.1:"));

        // The browser returns to the loopback address with `iss` (RFC 9207).
        let encoded_iss =
            url::form_urlencoded::byte_serialize(issuer.as_bytes()).collect::<String>();
        let browser = tokio::spawn(async move {
            let callback = Url::parse(&format!(
                "{redirect}?code=abc&state={state}&iss={encoded_iss}"
            ))
            .unwrap();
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
            Tokens::from_stored(
                "refresh-1",
                DpopKey::generate(DpopAlg::MlDsa87).unwrap(),
                issuer,
            ),
            move |token| {
                if let Some(token) = token {
                    seen.lock().unwrap().push(token.to_owned());
                }
            },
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
        let issuer = "https://localhost:4000".to_owned();
        let last_par = std::sync::Arc::new(std::sync::Mutex::new(None));
        tokio::spawn(par_dpop_server(listener, issuer.clone(), last_par.clone()));
        let server = Server::parse(&format!("http://127.0.0.1:{}", address.port())).unwrap();
        let authorization = Authorization::begin(&server, CLI_CLIENT).await.unwrap();
        let par_params = last_par.lock().unwrap().clone().expect("PAR pushed");
        let redirect = par_params["redirect_uri"].clone();
        let state = par_params["state"].clone();
        let port = Url::parse(&redirect).unwrap().port().unwrap();
        let encoded_iss =
            url::form_urlencoded::byte_serialize(issuer.as_bytes()).collect::<String>();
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
            let callback = Url::parse(&format!(
                "{redirect}?code=abc&state={state}&iss={encoded_iss}"
            ))
            .unwrap();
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

    #[tokio::test(flavor = "current_thread")]
    async fn classifies_terminal_vs_transient_oauth_token_errors() {
        for (status, headers, body, expect_signed_out, expect_cleared) in [
            (
                "400 Bad Request",
                "",
                r#"{"error":"invalid_grant"}"#,
                true,
                true,
            ),
            (
                "401 Unauthorized",
                "",
                r#"{"error":"invalid_client"}"#,
                true,
                true,
            ),
            (
                "400 Bad Request",
                "",
                r#"{"error":"unauthorized_client"}"#,
                true,
                true,
            ),
            (
                "400 Bad Request",
                "",
                r#"{"error":"unsupported_grant_type"}"#,
                true,
                true,
            ),
            (
                "400 Bad Request",
                "",
                r#"{"error":"invalid_scope"}"#,
                true,
                true,
            ),
            (
                "400 Bad Request",
                "",
                r#"{"error":"invalid_dpop_proof"}"#,
                false,
                false,
            ),
            (
                "400 Bad Request",
                "",
                r#"{"error":"invalid_request"}"#,
                false,
                false,
            ),
            (
                "400 Bad Request",
                "",
                "<html><body>400 Bad Request</body></html>",
                false,
                false,
            ),
            (
                "400 Bad Request",
                "DPoP-Nonce: fresh-nonce\r\n",
                r#"{"error":"use_dpop_nonce"}"#,
                false,
                false,
            ),
            (
                "503 Service Unavailable",
                "",
                r#"{"error":"temporarily_unavailable"}"#,
                false,
                false,
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let server_hits = hits.clone();
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let mut buf = vec![0; 16 * 1024];
                    let _ = socket.read(&mut buf).await;
                    server_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let response = format!(
                        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });

            let server = Server::parse(&format!("http://127.0.0.1:{port}")).unwrap();
            let callbacks =
                std::sync::Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
            let seen = callbacks.clone();
            let credentials = Credentials::new(
                server,
                DESKTOP_CLIENT,
                Tokens::from_refresh_token("refresh-initial"),
                move |token| seen.lock().unwrap().push(token.map(str::to_owned)),
            );

            let err = credentials.socket_token().await.unwrap_err();
            if expect_signed_out {
                assert!(
                    matches!(err, AuthError::SignedOut),
                    "expected SignedOut for {body}, got {err:?}"
                );
            } else {
                assert!(
                    matches!(err, AuthError::Server(_)),
                    "expected transient Server(_) for {body}, got {err:?}"
                );
            }
            if expect_cleared {
                assert_eq!(*callbacks.lock().unwrap(), vec![None]);
                // In-memory refresh token is cleared: a second call fails immediately
                // with 0 further HTTP requests.
                let before = hits.load(std::sync::atomic::Ordering::SeqCst);
                let second = credentials.socket_token().await.unwrap_err();
                assert!(matches!(second, AuthError::SignedOut));
                assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), before);
            } else {
                assert!(callbacks.lock().unwrap().is_empty());
            }
        }
    }
}
