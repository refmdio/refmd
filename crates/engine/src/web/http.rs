//! Requests to the server from the web client, authenticated by the page's
//! session cookie: socket tokens (sync, section 2), the server's retention
//! bounds, account lookup and invitations (section 11.3), and attachment
//! chunks (section 12).

use std::cell::Cell;
use std::rc::Rc;

use gloo_timers::callback::Timeout;
use js_sys::Reflect;
use refmd_protocol::sync::ObjectBatch;
use refmd_protocol::wire::Id;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, Request, RequestCredentials, RequestInit, Response};
use zeroize::Zeroizing;

use super::keys::describe;
use super::messages::{decode_id, encode_id};
use crate::api_client::{self, ApiError, ApiTransport, RawResponse};

/// Browser cookie-authenticated transport for [`crate::api_client`].
pub struct WebTransport;

impl ApiTransport for WebTransport {
    type Error = TokenError;

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<RawResponse, TokenError> {
        let reply = request(method, path, body).await?;
        Ok(RawResponse {
            status: reply.status,
            body: reply.body,
        })
    }
}

pub(super) fn map_token_error(error: ApiError<TokenError>) -> TokenError {
    match error {
        ApiError::Transport(err) => err,
        ApiError::Server(status) => TokenError::Server(status),
        ApiError::Code(code) | ApiError::Publication(code) => TokenError::Network(code),
    }
}

pub(super) fn map_web_ui_error(error: ApiError<TokenError>) -> String {
    match error {
        ApiError::Publication(reason) => {
            format!("The server refused the publication ({reason}).")
        }
        other => other.into_ui_error(|status| format!("The server answered with status {status}.")),
    }
}

/// A credential for the server's socket.
pub struct SocketToken {
    pub token: Zeroizing<String>,
    /// The server-side user identifier of the signed-in session.
    pub user: String,
    /// The account bound to the user, if the user has created one.
    pub account: Option<Id>,
}

/// A failure to obtain a socket token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenError {
    /// The browser has no session; the user must sign in.
    SignedOut,
    /// The server answered with this unexpected status.
    Server(u16),
    /// The request did not reach the server.
    Network(String),
}

impl core::fmt::Display for TokenError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::SignedOut => formatter.write_str("the sign-in has expired"),
            Self::Server(status) => write!(formatter, "the server answered with status {status}"),
            Self::Network(error) => write!(formatter, "the server is unreachable: {error}"),
        }
    }
}

impl std::error::Error for TokenError {}

/// The page's origin, such as `https://refmd.example`.
pub fn origin() -> Result<String, String> {
    let location =
        Reflect::get(&js_sys::global(), &"location".into()).map_err(|error| describe(&error))?;
    Reflect::get(&location, &"origin".into())
        .ok()
        .and_then(|origin| origin.as_string())
        .ok_or_else(|| "the page has no origin".into())
}

/// The URL of the server's user socket.
pub fn socket_url() -> Result<String, String> {
    let origin = origin()?;
    let socket = origin
        .strip_prefix("https://")
        .map(|host| format!("wss://{host}/socket"))
        .or_else(|| {
            origin
                .strip_prefix("http://")
                .map(|host| format!("ws://{host}/socket"))
        })
        .ok_or("the page is not served over HTTP")?;
    Ok(socket)
}

async fn fetch(request: &Request) -> Result<Response, TokenError> {
    let fetch = Reflect::get(&js_sys::global(), &"fetch".into())
        .ok()
        .and_then(|fetch| fetch.dyn_into::<js_sys::Function>().ok())
        .ok_or_else(|| TokenError::Network("fetch is not available".into()))?;
    let promise = fetch
        .call1(&js_sys::global(), request)
        .map_err(|error| TokenError::Network(describe(&error)))?;
    JsFuture::from(js_sys::Promise::from(promise))
        .await
        .map_err(|error| TokenError::Network(describe(&error)))?
        .dyn_into::<Response>()
        .map_err(|_| TokenError::Network("fetch returned no response".into()))
}

/// A response of the server.
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Reply {
    pub(super) fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

/// Timeout (ms) applied to socket-token requests so a blackholed or captive
/// network on page reload falls back promptly to local-first offline startup.
pub const SOCKET_TOKEN_TIMEOUT_MS: u32 = 4_000;

/// Sends a request to the page's origin with its session cookie. A 401 or
/// 403 answer means the session has ended.
pub async fn request(
    method: &str,
    path_and_query: &str,
    body: Option<(&str, &[u8])>,
) -> Result<Reply, TokenError> {
    request_with_timeout(method, path_and_query, body, None).await
}

/// Sends a request to the page's origin with its session cookie and an optional
/// `AbortController` deadline in milliseconds. If the deadline expires before
/// the response body completes, the fetch is aborted and mapped to
/// `TokenError::Network("request timed out")`.
pub async fn request_with_timeout(
    method: &str,
    path_and_query: &str,
    body: Option<(&str, &[u8])>,
    timeout_ms: Option<u32>,
) -> Result<Reply, TokenError> {
    let reply =
        send_with_bearer_and_timeout(method, path_and_query, None, body, timeout_ms).await?;
    if reply.status == 401 || reply.status == 403 {
        return Err(TokenError::SignedOut);
    }
    Ok(reply)
}

/// Sends a request to the page's origin and returns any answer.
async fn send(
    method: &str,
    path_and_query: &str,
    body: Option<(&str, &[u8])>,
) -> Result<Reply, TokenError> {
    send_with_bearer_and_timeout(method, path_and_query, None, body, None).await
}

/// Sends a request to the page's origin with an optional Bearer token.
async fn send_with_bearer(
    method: &str,
    path_and_query: &str,
    bearer: Option<&str>,
    body: Option<(&str, &[u8])>,
) -> Result<Reply, TokenError> {
    send_with_bearer_and_timeout(method, path_and_query, bearer, body, None).await
}

/// Sends a request to the page's origin with an optional Bearer token and an
/// optional `AbortController` timeout guard (cleaned up via `clearTimeout` on drop).
async fn send_with_bearer_and_timeout(
    method: &str,
    path_and_query: &str,
    bearer: Option<&str>,
    body: Option<(&str, &[u8])>,
    timeout_ms: Option<u32>,
) -> Result<Reply, TokenError> {
    let init = RequestInit::new();
    init.set_method(method);
    init.set_credentials(RequestCredentials::SameOrigin);
    if let Some((_, bytes)) = body {
        init.set_body(&js_sys::Uint8Array::from(bytes).into());
    }
    let timed_out = Rc::new(Cell::new(false));
    let _timeout_guard = if let Some(ms) = timeout_ms {
        let controller = AbortController::new()?;
        init.set_signal(Some(&controller.signal()));
        let flag = timed_out.clone();
        Some(Timeout::new(
            ms,
            std::panic::AssertUnwindSafe(move || {
                flag.set(true);
                controller.abort();
            }),
        ))
    } else {
        None
    };
    let url = format!("{}{path_and_query}", origin().map_err(TokenError::Network)?);
    let request = Request::new_with_str_and_init(&url, &init)?;
    request.headers().set("Accept", "application/json")?;
    if let Some(token) = bearer {
        request
            .headers()
            .set("Authorization", &format!("Bearer {token}"))?;
    }
    if let Some((content_type, _)) = body {
        request.headers().set("Content-Type", content_type)?;
    }
    let response = fetch(&request).await.map_err(|err| {
        if timed_out.get() {
            TokenError::Network("request timed out".into())
        } else {
            err
        }
    })?;
    let status = response.status();
    let buffer = JsFuture::from(response.array_buffer().map_err(|_| {
        if timed_out.get() {
            TokenError::Network("request timed out".into())
        } else {
            TokenError::Server(status)
        }
    })?)
    .await
    .map_err(|_| {
        if timed_out.get() {
            TokenError::Network("request timed out".into())
        } else {
            TokenError::Server(status)
        }
    })?;
    Ok(Reply {
        status,
        body: js_sys::Uint8Array::new(&buffer).to_vec(),
    })
}

/// Obtains a socket token with the session cookie of the page's origin, bounded
/// by [`SOCKET_TOKEN_TIMEOUT_MS`] so an unreachable or blackholed network never
/// stalls startup or reconnect loops.
///
/// Retries once after a brief delay on `SignedOut` (401/403) so an in-flight
/// browser DBSC cookie refresh or rolling server restart does not spuriously
/// sign out a live tab.
pub async fn socket_token() -> Result<SocketToken, TokenError> {
    socket_token_with_timeout(Some(SOCKET_TOKEN_TIMEOUT_MS)).await
}

/// Obtains a socket token during session startup with a 4,000 ms abort bound so
/// offline or captive-portal reloads fall back cleanly to local OPFS data.
pub async fn socket_token_for_startup() -> Result<SocketToken, TokenError> {
    socket_token_with_timeout(Some(SOCKET_TOKEN_TIMEOUT_MS)).await
}

/// Obtains a socket token with an explicit optional timeout in milliseconds.
pub async fn socket_token_with_timeout(timeout_ms: Option<u32>) -> Result<SocketToken, TokenError> {
    let reply = match request_with_timeout("POST", "/api/socket-token", None, timeout_ms).await {
        Err(TokenError::SignedOut) => {
            gloo_timers::future::TimeoutFuture::new(500).await;
            request_with_timeout("POST", "/api/socket-token", None, timeout_ms).await?
        }
        other => other?,
    };
    let status = reply.status;
    let json = reply
        .json()
        .filter(|_| status == 200)
        .ok_or(TokenError::Server(status))?;
    let token = json["token"].as_str().ok_or(TokenError::Server(status))?;
    let user = json["user"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or(TokenError::Server(status))?;
    let account = match json["account"].as_str() {
        Some(text) => Some(decode_id(text).ok_or(TokenError::Server(status))?),
        None => None,
    };
    Ok(SocketToken {
        token: Zeroizing::new(token.to_owned()),
        user: user.to_owned(),
        account,
    })
}

/// The retention periods, attachment size limit, and capabilities the server
/// accepts (sync, section 2.2).
pub async fn server_info() -> Result<crate::channel_wire::ServerInfo, TokenError> {
    let reply = request("GET", "/api/server", None).await?;
    let json = reply
        .json()
        .filter(|_| reply.status == 200)
        .ok_or(TokenError::Server(reply.status))?;
    Ok(crate::channel_wire::parse_server_info(&json))
}

/// The account of an email address, for adding it to `workspace`, and the
/// records of its log, which the caller verifies. `None` if no account has
/// the address.
pub async fn lookup_account(
    email: &str,
    workspace: Id,
) -> Result<Option<(Id, ObjectBatch)>, TokenError> {
    let query = format!(
        "/api/accounts?email={}&workspace={}",
        String::from(js_sys::encode_uri_component(email.trim())),
        encode_id(&workspace)
    );
    api_client::lookup_account_path(&WebTransport, &query)
        .await
        .map_err(map_token_error)
}

/// Hands the server a signed invitation of an address without an account,
/// which it holds and emails (sync, section 11.3).
pub async fn invite(invitation: &refmd_protocol::sync::Invitation) -> Result<(), TokenError> {
    api_client::submit_invitation(&WebTransport, invitation)
        .await
        .map_err(map_token_error)
}

pub use refmd_model::AuthMethods;

/// Fetches the signed-in user's configured and available sign-in methods.
pub async fn auth_methods() -> Result<AuthMethods, TokenError> {
    api_client::auth_methods(&WebTransport)
        .await
        .map_err(map_token_error)
}

/// The invitations the server holds for a workspace, as (email, signed
/// invitation, whether the address has an account), which the caller checks.
pub async fn held_invitations(
    workspace: Id,
) -> Result<Vec<(String, refmd_protocol::sync::Invitation, bool)>, TokenError> {
    api_client::held_invitations(&WebTransport, workspace)
        .await
        .map_err(map_token_error)
}

/// Uploads one encrypted attachment chunk (sync, section 12).
pub async fn upload_chunk(
    workspace: Id,
    attachment: Id,
    index: u32,
    bytes: &[u8],
) -> Result<(), TokenError> {
    let path = api_client::chunk_path(workspace, attachment, index);
    let reply = request("PUT", &path, Some(("application/octet-stream", bytes))).await?;
    if (200..300).contains(&reply.status) {
        Ok(())
    } else {
        Err(TokenError::Server(reply.status))
    }
}

/// Downloads one encrypted attachment chunk.
pub async fn download_chunk(
    workspace: Id,
    attachment: Id,
    index: u32,
) -> Result<Vec<u8>, TokenError> {
    let path = api_client::chunk_path(workspace, attachment, index);
    let reply = request("GET", &path, None).await?;
    if (200..300).contains(&reply.status) {
        Ok(reply.body)
    } else {
        Err(TokenError::Server(reply.status))
    }
}

/// Uploads one encrypted attachment chunk as an authenticated guest.
pub async fn upload_guest_chunk(
    token: &str,
    workspace: Id,
    attachment: Id,
    index: u32,
    bytes: &[u8],
) -> Result<(), TokenError> {
    let path = api_client::guest_chunk_path(workspace, attachment, index);
    let reply = send_with_bearer(
        "PUT",
        &path,
        Some(token),
        Some(("application/octet-stream", bytes)),
    )
    .await?;
    if (200..300).contains(&reply.status) {
        Ok(())
    } else {
        Err(TokenError::Server(reply.status))
    }
}

/// Downloads one encrypted attachment chunk as an authenticated guest.
pub async fn download_guest_chunk(
    token: &str,
    workspace: Id,
    attachment: Id,
    index: u32,
) -> Result<Vec<u8>, TokenError> {
    let path = api_client::guest_chunk_path(workspace, attachment, index);
    let reply = send_with_bearer("GET", &path, Some(token), None).await?;
    if (200..300).contains(&reply.status) {
        Ok(reply.body)
    } else {
        Err(TokenError::Server(reply.status))
    }
}

impl From<JsValue> for TokenError {
    fn from(value: JsValue) -> Self {
        Self::Network(describe(&value))
    }
}

pub use crate::api_client::LinkInfo;

/// Browser unauthenticated transport for public guest endpoints.
struct PublicWebTransport;

impl ApiTransport for PublicWebTransport {
    type Error = TokenError;

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<RawResponse, TokenError> {
        let reply = send(method, path, body).await?;
        Ok(RawResponse {
            status: reply.status,
            body: reply.body,
        })
    }
}

/// Why a share link cannot be opened.
fn link_error(reply: &RawResponse) -> String {
    let json = reply.json();
    if json.as_ref().and_then(|j| j["error"].as_str()) == Some("registered") {
        return "This browser's access to the link can't be renewed. Open the link in a new private window to join again.".to_owned();
    }
    crate::channel_wire::format_link_error(reply.status, json.as_ref())
}

/// Asks for a share link's level and expiry (sync, section 9.1).
pub async fn link_info(
    workspace: Id,
    link: Id,
    access_token: &[u8; 32],
) -> Result<LinkInfo, String> {
    api_client::link_info(
        &PublicWebTransport,
        workspace,
        link,
        access_token,
        link_error,
    )
    .await
}

/// Registers a guest certificate with a share link and returns the guest
/// token (sync, section 9.1). A registered certificate registers again for a
/// new token with `renewal`, a `GuestRenewal` signed by the guest's key.
pub async fn register_guest(
    workspace: Id,
    link: Id,
    access_token: &[u8; 32],
    certificate: &[u8],
    renewal: &[u8],
) -> Result<Zeroizing<String>, String> {
    api_client::register_guest(
        &PublicWebTransport,
        workspace,
        link,
        access_token,
        certificate,
        renewal,
        link_error,
    )
    .await
}

/// The URL of the server's guest socket.
pub fn guest_socket_url() -> Result<String, String> {
    Ok(socket_url()?.replacen("/socket", "/guest_socket", 1))
}
