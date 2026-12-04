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
    fn json(&self) -> Option<serde_json::Value> {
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
    let init = RequestInit::new();
    init.set_method(method);
    init.set_credentials(RequestCredentials::SameOrigin);
    if let Some((_, bytes)) = body {
        init.set_body(&js_sys::Uint8Array::from(bytes).into());
    }
    let url = format!("{}{path_and_query}", origin().map_err(TokenError::Network)?);
    let request = Request::new_with_str_and_init(&url, &init)?;
    request.headers().set("Accept", "application/json")?;
    if let Some((content_type, _)) = body {
        request.headers().set("Content-Type", content_type)?;
    }
    let response = fetch(&request).await?;
    let status = response.status();
    if status == 401 || status == 403 {
        return Err(TokenError::SignedOut);
    }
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
    let account = match json["account"].as_str() {
        Some(text) => Some(decode_id(text).ok_or(TokenError::Server(status))?),
        None => None,
    };
    Ok(SocketToken {
        token: Zeroizing::new(token.to_owned()),
        account,
    })
}

/// The retention periods the server accepts (sync, section 2.2).
pub async fn server_retention() -> Result<crate::Retention, TokenError> {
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
    Ok(crate::Retention {
        trash_days: bounds(&json["retention"]["trash_days"], fallback.trash_days),
        history_days: bounds(&json["retention"]["history_days"], fallback.history_days),
    })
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

/// Asks the server to email an invitation to an address without an
/// account.
pub async fn invite(email: &str, workspace: Id) -> Result<(), TokenError> {
    let body = serde_json::json!({
        "email": email.trim(),
        "workspace": encode_id(&workspace),
    })
    .to_string();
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

impl From<JsValue> for TokenError {
    fn from(value: JsValue) -> Self {
        Self::Network(describe(&value))
    }
}
