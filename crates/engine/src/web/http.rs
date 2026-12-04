//! Socket tokens for the web client, obtained with the page's session cookie
//! (sync, section 2).

use js_sys::Reflect;
use refmd_protocol::wire::Id;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Request, RequestCredentials, RequestInit, Response};
use zeroize::Zeroizing;

use super::keys::describe;
use super::messages::decode_id;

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

/// Obtains a socket token with the session cookie of the page's origin.
pub async fn socket_token() -> Result<SocketToken, TokenError> {
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_credentials(RequestCredentials::SameOrigin);
    let url = format!(
        "{}/api/socket-token",
        origin().map_err(TokenError::Network)?
    );
    let request = Request::new_with_str_and_init(&url, &init)
        .map_err(|error| TokenError::Network(describe(&error)))?;
    request
        .headers()
        .set("Accept", "application/json")
        .map_err(|error| TokenError::Network(describe(&error)))?;
    let response = fetch(&request).await?;
    let status = response.status();
    if status == 401 || status == 403 {
        return Err(TokenError::SignedOut);
    }
    if status != 200 {
        return Err(TokenError::Server(status));
    }
    let text = JsFuture::from(response.text().map_err(|_| TokenError::Server(status))?)
        .await
        .ok()
        .and_then(|text| text.as_string())
        .ok_or(TokenError::Server(status))?;
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| TokenError::Server(status))?;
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

impl From<JsValue> for TokenError {
    fn from(value: JsValue) -> Self {
        Self::Network(describe(&value))
    }
}
