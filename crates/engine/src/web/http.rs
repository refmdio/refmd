//! Requests to the server from the web client, authenticated by the page's
//! session cookie: socket tokens (sync, section 2), the server's retention
//! bounds, account lookup and invitations (section 11.3), and attachment
//! chunks (section 12).

use base64ct::{Base64, Base64Unpadded, Encoding};
use js_sys::Reflect;
use refmd_protocol::sync::ObjectBatch;
use refmd_protocol::wire::{Id, decode};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Request, RequestCredentials, RequestInit, Response};
use zeroize::Zeroizing;

use super::keys::describe;
use super::messages::{decode_id, encode_id};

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

/// Sends a request to the page's origin with its session cookie. A 401 or
/// 403 answer means the session has ended.
pub async fn request(
    method: &str,
    path_and_query: &str,
    body: Option<(&str, &[u8])>,
) -> Result<Reply, TokenError> {
    let reply = send(method, path_and_query, body).await?;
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
    send_with_bearer(method, path_and_query, None, body).await
}

/// Sends a request to the page's origin with an optional Bearer token.
async fn send_with_bearer(
    method: &str,
    path_and_query: &str,
    bearer: Option<&str>,
    body: Option<(&str, &[u8])>,
) -> Result<Reply, TokenError> {
    let init = RequestInit::new();
    init.set_method(method);
    init.set_credentials(RequestCredentials::SameOrigin);
    if let Some((_, bytes)) = body {
        init.set_body(&js_sys::Uint8Array::from(bytes).into());
    }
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
    let response = fetch(&request).await?;
    let status = response.status();
    let buffer = JsFuture::from(
        response
            .array_buffer()
            .map_err(|_| TokenError::Server(status))?,
    )
    .await
    .map_err(|_| TokenError::Server(status))?;
    Ok(Reply {
        status,
        body: js_sys::Uint8Array::new(&buffer).to_vec(),
    })
}

/// Obtains a socket token with the session cookie of the page's origin.
pub async fn socket_token() -> Result<SocketToken, TokenError> {
    let reply = request("POST", "/api/socket-token", None).await?;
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

/// The retention periods and attachment size limit the server accepts
/// (sync, section 2.2).
pub async fn server_info() -> Result<(crate::Retention, Option<u64>), TokenError> {
    let reply = request("GET", "/api/server", None).await?;
    let json = reply
        .json()
        .filter(|_| reply.status == 200)
        .ok_or(TokenError::Server(reply.status))?;
    let bounds = |value: &serde_json::Value, fallback: crate::DayBounds| {
        let field = |name: &str, default: u32| {
            value[name]
                .as_u64()
                .and_then(|days| u32::try_from(days).ok())
                .unwrap_or(default)
        };
        crate::DayBounds {
            min: field("min", fallback.min),
            max: field("max", fallback.max),
            default: field("default", fallback.default),
        }
    };
    let fallback = crate::Retention::default();
    let retention = crate::Retention {
        trash_days: bounds(&json["retention"]["trash_days"], fallback.trash_days),
        history_days: bounds(&json["retention"]["history_days"], fallback.history_days),
    };
    let attachment_bytes = json["limits"]["attachment_bytes"].as_u64();
    Ok((retention, attachment_bytes))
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
    let reply = request("GET", &query, None).await?;
    if reply.status == 404 {
        return Ok(None);
    }
    let status = reply.status;
    let json = reply
        .json()
        .filter(|_| status == 200)
        .ok_or(TokenError::Server(status))?;
    let account = json["account"]
        .as_str()
        .and_then(decode_id)
        .ok_or(TokenError::Server(status))?;
    let log = json["log"].as_str().unwrap_or("");
    let bytes = Base64::decode_vec(log)
        .or_else(|_| Base64Unpadded::decode_vec(log))
        .map_err(|_| TokenError::Server(status))?;
    let batch = decode(&bytes).map_err(|_| TokenError::Server(status))?;
    Ok(Some((account, batch)))
}

/// Hands the server a signed invitation of an address without an account,
/// which it holds and emails (sync, section 11.3).
pub async fn invite(invitation: &refmd_protocol::sync::Invitation) -> Result<(), TokenError> {
    let body = invitation_body(invitation).to_string();
    let reply = request(
        "POST",
        "/api/invitations",
        Some(("application/json", body.as_bytes())),
    )
    .await?;
    if (200..300).contains(&reply.status) {
        Ok(())
    } else {
        Err(TokenError::Server(reply.status))
    }
}

/// The signed-in user's configured and server-enabled sign-in methods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthMethods {
    pub email: String,
    pub has_password: bool,
    pub passkey_count: u32,
    pub methods: Vec<String>,
    pub oidc_provider: Option<String>,
}

/// Fetches the signed-in user's configured and available sign-in methods.
pub async fn auth_methods() -> Result<AuthMethods, TokenError> {
    let reply = request("GET", "/api/account/auth", None).await?;
    let status = reply.status;
    let json = reply
        .json()
        .filter(|_| status == 200)
        .ok_or(TokenError::Server(status))?;
    Ok(AuthMethods {
        email: json["email"].as_str().unwrap_or_default().to_owned(),
        has_password: json["has_password"].as_bool().unwrap_or(false),
        passkey_count: json["passkey_count"].as_u64().unwrap_or(0) as u32,
        methods: json["methods"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        oidc_provider: json["oidc_provider"].as_str().map(str::to_owned),
    })
}

/// Sets or changes the signed-in user's password. Returns a structured error
/// code (e.g. `"current_password_invalid"`, `"password_too_short"`,
/// `"password_mismatch"`) on validation failure.
pub async fn set_password(
    current_password: Option<&str>,
    password: &str,
    password_confirmation: &str,
) -> Result<(), String> {
    let mut body = serde_json::json!({
        "password": password,
        "password_confirmation": password_confirmation,
    });
    if let Some(current) = current_password {
        body["current_password"] = serde_json::Value::String(current.to_owned());
    }
    let bytes = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
    let reply = request(
        "POST",
        "/api/account/password",
        Some(("application/json", &bytes)),
    )
    .await
    .map_err(|error| error.to_string())?;
    if (200..300).contains(&reply.status) {
        return Ok(());
    }
    if let Some(code) = reply
        .json()
        .and_then(|json| json["error"].as_str().map(str::to_owned))
    {
        return Err(code);
    }
    Err(TokenError::Server(reply.status).to_string())
}

/// The body of an invitation request (sync, section 11.3): the workspace,
/// whose managers the server checks the caller against, and the signed
/// invitation, both in base64url without padding.
pub(crate) fn invitation_body(invitation: &refmd_protocol::sync::Invitation) -> serde_json::Value {
    serde_json::json!({
        "workspace": encode_id(&invitation.tbs.workspace),
        "invitation": base64ct::Base64UrlUnpadded::encode_string(
            &refmd_protocol::wire::encode(invitation)
        ),
    })
}

/// The invitations the server holds for a workspace, as (email, signed
/// invitation, whether the address has an account), which the caller checks.
pub async fn held_invitations(
    workspace: Id,
) -> Result<Vec<(String, refmd_protocol::sync::Invitation, bool)>, TokenError> {
    let reply = request(
        "GET",
        &format!("/api/invitations?workspace={}", encode_id(&workspace)),
        None,
    )
    .await?;
    let status = reply.status;
    let json = reply
        .json()
        .filter(|_| status == 200)
        .ok_or(TokenError::Server(status))?;
    Ok(json["invitations"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let bytes =
                        base64ct::Base64UrlUnpadded::decode_vec(item["invitation"].as_str()?)
                            .ok()?;
                    Some((
                        item["email"].as_str()?.to_owned(),
                        decode(&bytes).ok()?,
                        item["accepted"].as_bool().unwrap_or(false),
                    ))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Uploads one encrypted attachment chunk (sync, section 12).
pub async fn upload_chunk(
    workspace: Id,
    attachment: Id,
    index: u32,
    bytes: &[u8],
) -> Result<(), TokenError> {
    let path = format!(
        "/api/workspaces/{}/attachments/{}/chunks/{index}",
        encode_id(&workspace),
        encode_id(&attachment)
    );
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
    let path = format!(
        "/api/workspaces/{}/attachments/{}/chunks/{index}",
        encode_id(&workspace),
        encode_id(&attachment)
    );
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
    let path = format!(
        "/api/guests/workspaces/{}/attachments/{}/chunks/{index}",
        encode_id(&workspace),
        encode_id(&attachment)
    );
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
    let path = format!(
        "/api/guests/workspaces/{}/attachments/{}/chunks/{index}",
        encode_id(&workspace),
        encode_id(&attachment)
    );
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

/// A share link's level and expiry, which the guest certificate states.
pub struct LinkInfo {
    pub level: crate::ShareLevel,
    pub expires: Option<u64>,
}

/// Why a share link cannot be opened.
fn link_error(reply: &Reply) -> String {
    let reason = reply
        .json()
        .and_then(|json| json["error"].as_str().map(str::to_owned))
        .unwrap_or_default();
    match reason.as_str() {
        "revoked" => "This link was turned off by the people who shared it.".to_owned(),
        "expired" => "This link has expired.".to_owned(),
        "full" => "This link has been opened by as many people as it allows.".to_owned(),
        "registered" => {
            "This browser's access to the link can't be renewed. Open the link in a new private window to join again.".to_owned()
        }
        "not_found" => "This link doesn't exist, or it was copied incompletely.".to_owned(),
        _ => format!("The server answered with status {}.", reply.status),
    }
}

fn guest_body(workspace: Id, link: Id, access_token: &[u8; 32]) -> serde_json::Value {
    use base64ct::Base64UrlUnpadded;
    serde_json::json!({
        "workspace": encode_id(&workspace),
        "link": encode_id(&link),
        "access_token": Base64UrlUnpadded::encode_string(access_token),
    })
}

/// Asks for a share link's level and expiry (sync, section 9.1).
pub async fn link_info(
    workspace: Id,
    link: Id,
    access_token: &[u8; 32],
) -> Result<LinkInfo, String> {
    let body = guest_body(workspace, link, access_token).to_string();
    let reply = send(
        "POST",
        "/api/guests/link",
        Some(("application/json", body.as_bytes())),
    )
    .await
    .map_err(|error| error.to_string())?;
    if reply.status != 200 {
        return Err(link_error(&reply));
    }
    let json = reply.json().ok_or_else(|| link_error(&reply))?;
    let level = match json["level"].as_str() {
        Some("view") => crate::ShareLevel::View,
        Some("comment") => crate::ShareLevel::Comment,
        Some("edit") => crate::ShareLevel::Edit,
        _ => return Err(link_error(&reply)),
    };
    Ok(LinkInfo {
        level,
        expires: json["expires"].as_u64(),
    })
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
    use base64ct::Base64UrlUnpadded;
    let mut body = guest_body(workspace, link, access_token);
    body["certificate"] = Base64UrlUnpadded::encode_string(certificate).into();
    body["renewal"] = Base64UrlUnpadded::encode_string(renewal).into();
    let body = body.to_string();
    let reply = send(
        "POST",
        "/api/guests",
        Some(("application/json", body.as_bytes())),
    )
    .await
    .map_err(|error| error.to_string())?;
    if reply.status != 200 {
        return Err(link_error(&reply));
    }
    reply
        .json()
        .and_then(|json| {
            json["token"]
                .as_str()
                .map(|token| Zeroizing::new(token.to_owned()))
        })
        .ok_or_else(|| link_error(&reply))
}

/// The URL of the server's guest socket.
pub fn guest_socket_url() -> Result<String, String> {
    Ok(socket_url()?.replacen("/socket", "/guest_socket", 1))
}
