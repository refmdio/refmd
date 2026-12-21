//! Main-thread `window.postMessage` bridge to the optional RefMD Companion
//! browser extension (`extension/`).
//!
//! When the extension is active on the current RefMD origin, plugin
//! `network.fetch` calls are forwarded to the extension's background worker,
//! which performs the HTTPS request directly from the user's browser with
//! `credentials: "omit"` and without CORS restrictions — never routing plugin
//! traffic through RefMD servers.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::channel::oneshot;
use js_sys::{JSON, Object, Reflect};
use refmd_plugins::PluginError;
use serde_json::{Value, json};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use web_sys::{MessageEvent, Window};

const CHANNEL: &str = "refmd-extension";
const VERSION: u32 = 1;
const READY_ATTR: &str = "data-refmd-extension";
const TIMEOUT_MS: i32 = 35_000;

pub(super) const CHROME_WEB_STORE_URL: &str =
    "https://chromewebstore.google.com/detail/iicffcahloghagglpipjgdnegbefpeod";
pub(super) const FIREFOX_AMO_URL: &str =
    "https://addons.mozilla.org/firefox/addon/refmd-companion/";

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Returns `true` when the RefMD Companion content script has marked this
/// document as ready for protocol v1.
pub(super) fn is_available() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
        .and_then(|el| el.get_attribute(READY_ATTR))
        .as_deref()
        == Some("1")
}

struct BridgeGuard {
    window: Window,
    on_message: Closure<dyn FnMut(MessageEvent)>,
    timer_id: Option<i32>,
    _on_timeout: Closure<dyn FnMut()>,
}

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        let _ = self.window.remove_event_listener_with_callback(
            "message",
            self.on_message.as_ref().unchecked_ref(),
        );
        if let Some(id) = self.timer_id.take() {
            self.window.clear_timeout_with_handle(id);
        }
    }
}

/// Forwards a validated `network.fetch` request to the RefMD Companion
/// extension and awaits its response.
pub(super) async fn fetch(request: &Value) -> Result<Value, PluginError> {
    if !is_available() {
        return Err(PluginError::new(
            "unavailable",
            format!(
                "RefMD Companion browser extension is not installed or not enabled for this site (Chrome Web Store: {CHROME_WEB_STORE_URL} / Firefox Add-ons: {FIREFOX_AMO_URL})"
            ),
        ));
    }
    let window =
        web_sys::window().ok_or_else(|| PluginError::new("unavailable", "no browser window"))?;
    let origin = window
        .location()
        .origin()
        .map_err(|_| PluginError::new("unavailable", "cannot read window origin"))?;

    let req_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel::<Result<Value, PluginError>>();
    let tx = Rc::new(RefCell::new(Some(tx)));

    let expected_window = window.clone();
    let expected_origin = origin.clone();
    let tx_msg = tx.clone();
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        if event.origin() != expected_origin {
            return;
        }
        let Some(source) = event.source() else {
            return;
        };
        if !Object::is(source.as_ref(), expected_window.as_ref()) {
            return;
        }
        let data = event.data();
        if !data.is_object() {
            return;
        }
        let channel = Reflect::get(&data, &JsValue::from_str("channel"))
            .ok()
            .and_then(|v| v.as_string());
        if channel.as_deref() != Some(CHANNEL) {
            return;
        }
        let kind = Reflect::get(&data, &JsValue::from_str("kind"))
            .ok()
            .and_then(|v| v.as_string());
        if kind.as_deref() != Some("fetch_result") {
            return;
        }
        let id = Reflect::get(&data, &JsValue::from_str("id"))
            .ok()
            .and_then(|v| v.as_f64())
            .map(|n| n as u64);
        if id != Some(req_id) {
            return;
        }

        let parsed = JSON::stringify(&data)
            .ok()
            .and_then(|s| s.as_string())
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());

        let outcome = match parsed {
            Some(msg) if msg["ok"].as_bool() == Some(true) => Ok(msg["result"].clone()),
            Some(msg) => {
                let code = match msg["error"]["code"].as_str() {
                    Some("denied") => "denied",
                    Some("invalid") => "invalid",
                    Some("limit") => "limit",
                    Some("unavailable") => "unavailable",
                    _ => "failed",
                };
                let message = msg["error"]["message"]
                    .as_str()
                    .unwrap_or("RefMD Companion fetch failed");
                Err(PluginError::new(code, message))
            }
            None => Err(PluginError::failed(
                "RefMD Companion returned an unreadable response",
            )),
        };

        if let Some(sender) = tx_msg.borrow_mut().take() {
            let _ = sender.send(outcome);
        }
    });

    window
        .add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref())
        .map_err(|_| PluginError::new("unavailable", "could not listen for extension replies"))?;

    let tx_timeout = tx.clone();
    let on_timeout = Closure::<dyn FnMut()>::new(move || {
        if let Some(sender) = tx_timeout.borrow_mut().take() {
            let _ = sender.send(Err(PluginError::failed(
                "RefMD Companion did not answer within 35 seconds",
            )));
        }
    });

    let timer_id = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            on_timeout.as_ref().unchecked_ref(),
            TIMEOUT_MS,
        )
        .ok();

    let _guard = BridgeGuard {
        window: window.clone(),
        on_message,
        timer_id,
        _on_timeout: on_timeout,
    };

    let payload_str = json!({
        "channel": CHANNEL,
        "version": VERSION,
        "kind": "fetch",
        "id": req_id,
        "request": request,
    })
    .to_string();
    let payload = JSON::parse(&payload_str)
        .map_err(|_| PluginError::failed("could not serialize extension request"))?;

    window
        .post_message(&payload, &origin)
        .map_err(|_| PluginError::new("unavailable", "could not post message to extension"))?;

    match rx.await {
        Ok(result) => result,
        Err(_) => Err(PluginError::new(
            "unavailable",
            "RefMD Companion bridge channel closed",
        )),
    }
}
