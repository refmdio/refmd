//! Passkeys in the web client: signing in with one, and adding one to the
//! signed-in account. The server's JSON endpoints run the WebAuthn ceremonies
//! (`/login/passkey` and `/account/passkeys`); the browser's
//! `navigator.credentials` talks to the authenticator. Binary fields travel
//! as base64url.

use js_sys::{Array, ArrayBuffer, JSON, Object, Reflect, Uint8Array};
use refmd_web_api::{decode_bytes, encode_bytes};
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{RequestCredentials, RequestInit};

use crate::i18n::tr;

/// Whether the page was opened to sign in with a passkey: `/?passkey=1`.
pub fn requested() -> bool {
    web_sys::window()
        .and_then(|window| window.location().search().ok())
        .is_some_and(|search| {
            search
                .trim_start_matches('?')
                .split('&')
                .any(|pair| pair == "passkey=1")
        })
}

/// Starts signing in with a passkey: the server's challenge and options,
/// fetched before the user asks, so that the browser asks the authenticator
/// within the user's click.
pub async fn sign_in_options() -> Result<Value, String> {
    post("/login/passkey/options", &json!({})).await
}

/// Signs in with a passkey and returns where to go next: the page that sent
/// the user to sign in, such as an application's authorization.
pub async fn sign_in(options: Value) -> Result<String, String> {
    let public_key = public_key(&options, &[&["challenge"]], &[])?;
    let request = Object::new();
    set(&request, "publicKey", &public_key)?;
    let credentials = window()?.navigator().credentials();
    let credential = JsFuture::from(
        credentials
            .get_with_options(request.unchecked_ref())
            .map_err(describe)?,
    )
    .await
    .map_err(describe)?;
    let response = get(&credential, "response")?;
    let result = post(
        "/login/passkey",
        &json!({
            "id": bytes(&credential, "rawId")?,
            "response": {
                "authenticatorData": bytes(&response, "authenticatorData")?,
                "clientDataJSON": bytes(&response, "clientDataJSON")?,
                "signature": bytes(&response, "signature")?,
            },
        }),
    )
    .await?;
    let redirect = result["redirect"].as_str().unwrap_or("/");
    // Only a page of this origin, as an absolute address, so that a path the
    // browser would read as another host never becomes one.
    let origin = window()?.location().origin().map_err(describe)?;
    Ok(crate::web_backend::same_origin_url(redirect, &origin)
        .unwrap_or_else(|| format!("{origin}/")))
}

/// Adds a passkey to the signed-in account.
pub async fn register() -> Result<(), String> {
    let options = post("/account/passkeys/options", &json!({})).await?;
    let public_key = public_key(
        &options,
        &[&["challenge"], &["user", "id"]],
        &["excludeCredentials"],
    )?;
    let request = Object::new();
    set(&request, "publicKey", &public_key)?;
    let credentials = window()?.navigator().credentials();
    let credential = JsFuture::from(
        credentials
            .create_with_options(request.unchecked_ref())
            .map_err(describe)?,
    )
    .await
    .map_err(describe)?;
    let response = get(&credential, "response")?;
    post(
        "/account/passkeys",
        &json!({
            "response": {
                "attestationObject": bytes(&response, "attestationObject")?,
                "clientDataJSON": bytes(&response, "clientDataJSON")?,
            },
        }),
    )
    .await?;
    Ok(())
}

/// The `publicKey` options of a server's answer, with the base64url fields at
/// `paths` and the `id` of each credential in the lists at `lists` turned
/// into bytes.
fn public_key(options: &Value, paths: &[&[&str]], lists: &[&str]) -> Result<JsValue, String> {
    let public_key = JSON::parse(&options["publicKey"].to_string()).map_err(describe)?;
    for path in paths {
        let (last, parents) = path.split_last().ok_or("empty path")?;
        let mut object = public_key.clone();
        for parent in parents {
            object = get(&object, parent)?;
        }
        let text = get(&object, last)?.as_string().ok_or("not a string")?;
        set(&object, last, &buffer(&text)?)?;
    }
    for list in lists {
        let Ok(items) = get(&public_key, list) else {
            continue;
        };
        for item in Array::from(&items).iter() {
            if let Some(text) = get(&item, "id")?.as_string() {
                set(&item, "id", &buffer(&text)?)?;
            }
        }
    }
    Ok(public_key)
}

fn buffer(text: &str) -> Result<JsValue, String> {
    let bytes = decode_bytes(text).ok_or("the server sent malformed options")?;
    Ok(Uint8Array::from(bytes.as_slice()).buffer().into())
}

/// A binary field of a credential, in base64url.
fn bytes(object: &JsValue, name: &str) -> Result<String, String> {
    let buffer: ArrayBuffer = get(object, name)?
        .dyn_into()
        .map_err(|_| format!("the authenticator sent no {name}"))?;
    Ok(encode_bytes(&Uint8Array::new(&buffer).to_vec()))
}

fn get(object: &JsValue, name: &str) -> Result<JsValue, String> {
    Reflect::get(object, &JsValue::from_str(name))
        .ok()
        .filter(|value| !value.is_undefined() && !value.is_null())
        .ok_or_else(|| format!("{name} is missing"))
}

fn set(object: &JsValue, name: &str, value: &JsValue) -> Result<(), String> {
    Reflect::set(object, &JsValue::from_str(name), value)
        .map(|_| ())
        .map_err(describe)
}

fn window() -> Result<web_sys::Window, String> {
    web_sys::window().ok_or_else(|| "no window".to_owned())
}

/// Posts JSON to the server with the page's CSRF token, and returns its
/// answer.
async fn post(path: &str, body: &Value) -> Result<Value, String> {
    let window = window()?;
    let token = window
        .document()
        .and_then(|document| {
            document
                .query_selector("meta[name='csrf-token']")
                .ok()
                .flatten()
        })
        .and_then(|meta| meta.get_attribute("content"))
        .unwrap_or_default();
    let timeout = super::browser::FetchTimeout::new(&window, super::browser::FETCH_TIMEOUT_MS)
        .map_err(describe)?;
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_credentials(RequestCredentials::SameOrigin);
    init.set_body(&JsValue::from_str(&body.to_string()));
    init.set_signal(Some(timeout.signal()));
    let request = web_sys::Request::new_with_str_and_init(path, &init).map_err(describe)?;
    let headers = request.headers();
    headers
        .set("content-type", "application/json")
        .map_err(describe)?;
    headers.set("x-csrf-token", &token).map_err(describe)?;
    let response: web_sys::Response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(describe)?
        .dyn_into()
        .map_err(|_| "not a response")?;
    let text = JsFuture::from(response.text().map_err(describe)?)
        .await
        .map_err(describe)?
        .as_string()
        .unwrap_or_default();
    if !response.ok() {
        return Err(tr("passkey.refused").to_string());
    }
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

/// A message for a failure: the user cancelling, or what the browser said.
fn describe(error: JsValue) -> String {
    let name = Reflect::get(&error, &"name".into())
        .ok()
        .and_then(|name| name.as_string());
    if name.as_deref() == Some("NotAllowedError") {
        return tr("passkey.cancelled").to_string();
    }
    error
        .dyn_ref::<js_sys::Error>()
        .map(|error| String::from(error.message()))
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}
