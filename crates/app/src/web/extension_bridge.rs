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

    let clamped_wall = request
        .get("clamped_wall")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let effective_timeout_ms =
        request
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(TIMEOUT_MS, |ms| {
                let padded = if clamped_wall {
                    ms
                } else {
                    ms.saturating_add(2_000)
                };
                (padded as i32).clamp(1, TIMEOUT_MS)
            });

    let tx_timeout = tx.clone();
    let on_timeout = Closure::<dyn FnMut()>::new(move || {
        if let Some(sender) = tx_timeout.borrow_mut().take() {
            let err = if clamped_wall {
                PluginError::limit("request wall-clock deadline exceeded")
            } else {
                PluginError::failed("the server did not answer within 30 seconds")
            };
            let _ = sender.send(Err(err));
        }
    });

    let timer_id = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            on_timeout.as_ref().unchecked_ref(),
            effective_timeout_ms,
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

const STREAM_HEAD_TIMEOUT_MS: i32 = 30_000;
const STREAM_IDLE_TIMEOUT_MS: i32 = 60_000;
const STREAM_MAX_LIFETIME_MS: f64 = 300_000.0;
const STREAM_COALESCE_MS: f64 = 25.0;
const STREAM_COALESCE_BYTES: usize = 64 * 1024;

enum RawStreamEvent {
    Head(u16, serde_json::Map<String, Value>),
    Chunk(Vec<u8>),
    End(Option<&'static str>),
    Unavailable,
}

async fn sleep_ms(window: &Window, ms: i32) {
    let (tx, rx) = oneshot::channel::<()>();
    let cb = Closure::once_into_js(move || {
        let _ = tx.send(());
    });
    let _ =
        window.set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), ms.max(1));
    let _ = rx.await;
}

/// Runs a `network.stream` task on the web main thread (via RefMD Companion
/// Port streaming when available, falling back to browser-direct `window.fetch`
/// `ReadableStream`), delivering batched `network.chunk` and `network.end`
/// requests sequentially to the plugin worker.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_web_stream_task(
    plugins: Rc<super::plugins::WebPlugins>,
    plugin_id: String,
    stream_id: String,
    instance: Option<String>,
    context: Vec<String>,
    request: Value,
    requested_format: refmd_plugins::stream::RequestedStreamFormat,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    abort_controller: Option<web_sys::AbortController>,
    ext_stream_id: Rc<std::cell::Cell<Option<u64>>>,
) {
    use futures::StreamExt as _;
    use refmd_plugins::stream::{StreamFrameError, StreamFramer};
    use std::sync::atomic::Ordering;

    let Some(window) = web_sys::window() else {
        plugins.shared_client_calls().finish_stream(&stream_id);
        return;
    };

    let (mut rx, _cleanup) = if is_available() {
        match open_extension_stream(&window, &request, &cancelled, &ext_stream_id).await {
            Ok((rx, guard)) => (rx, Some(guard)),
            Err(()) => (
                open_direct_fetch_stream(&window, &request, &cancelled, abort_controller.clone()),
                None,
            ),
        }
    } else {
        (
            open_direct_fetch_stream(&window, &request, &cancelled, abort_controller.clone()),
            None,
        )
    };

    let started_at = js_sys::Date::now();
    let mut last_activity = started_at;
    let mut status_code: Option<u16> = None;
    let mut header_map: Option<serde_json::Map<String, Value>> = None;
    let mut headers_sent = false;
    let mut framer: Option<StreamFramer> = None;
    let mut stream_err: Option<&'static str> = None;
    let mut last_flush = started_at;

    loop {
        if cancelled.load(Ordering::Relaxed) {
            if let Some(ctrl) = &abort_controller {
                ctrl.abort();
            }
            if let Some(eid) = ext_stream_id.take() {
                post_extension_cancel(&window, eid);
            }
            break;
        }
        let now_loop = js_sys::Date::now();
        if now_loop - started_at > STREAM_MAX_LIFETIME_MS {
            stream_err = Some("timeout");
            if let Some(ctrl) = &abort_controller {
                ctrl.abort();
            }
            if let Some(eid) = ext_stream_id.take() {
                post_extension_cancel(&window, eid);
            }
            break;
        }

        let has_buffered_ready = framer.as_ref().is_some_and(StreamFramer::has_ready);
        let idle_limit_ms = if status_code.is_none() {
            STREAM_HEAD_TIMEOUT_MS as f64
        } else {
            STREAM_IDLE_TIMEOUT_MS as f64
        };
        let remaining_idle_ms = idle_limit_ms - (now_loop - last_activity);
        if remaining_idle_ms <= 0.0 {
            stream_err = Some("timeout");
            if let Some(ctrl) = &abort_controller {
                ctrl.abort();
            }
            if let Some(eid) = ext_stream_id.take() {
                post_extension_cancel(&window, eid);
            }
            break;
        }
        let wait_ms = if has_buffered_ready {
            let flush_left = (STREAM_COALESCE_MS - (now_loop - last_flush)).max(1.0);
            flush_left.min(remaining_idle_ms) as i32
        } else {
            remaining_idle_ms.max(1.0) as i32
        };

        let next_ev =
            futures::future::select(rx.next(), Box::pin(sleep_ms(&window, wait_ms))).await;

        let item = match next_ev {
            futures::future::Either::Left((Some(ev), _)) => {
                last_activity = js_sys::Date::now();
                ev
            }
            futures::future::Either::Left((None, _)) => RawStreamEvent::End(None),
            futures::future::Either::Right((_, _)) => {
                if has_buffered_ready
                    && let Some(active) = framer.as_mut()
                    && active.has_ready()
                {
                    last_flush = js_sys::Date::now();
                    let first_hdrs = (!headers_sent).then_some(header_map.as_ref()).flatten();
                    if let Some(payload) = active.take_chunk_payload(
                        &stream_id,
                        instance.as_deref(),
                        status_code.unwrap_or(200),
                        first_hdrs,
                    ) {
                        headers_sent = true;
                        match plugins
                            .send(
                                &plugin_id,
                                "network.chunk",
                                payload,
                                context.clone(),
                                2_000.0,
                            )
                            .await
                        {
                            Ok(answer) => {
                                plugins.shared_client_calls().wake_interface();
                                if let Some(inst) = instance.as_deref()
                                    && let Some(updates) = answer.get("updates")
                                {
                                    plugins.shared_client_calls().push_view_updates(
                                        &plugin_id,
                                        inst,
                                        updates.clone(),
                                    );
                                }
                                if answer.get("cancel").and_then(Value::as_bool) == Some(true) {
                                    cancelled.store(true, Ordering::Relaxed);
                                    if let Some(ctrl) = &abort_controller {
                                        ctrl.abort();
                                    }
                                    if let Some(eid) = ext_stream_id.take() {
                                        post_extension_cancel(&window, eid);
                                    }
                                    break;
                                }
                            }
                            Err(_) => {
                                cancelled.store(true, Ordering::Relaxed);
                                if let Some(ctrl) = &abort_controller {
                                    ctrl.abort();
                                }
                                if let Some(eid) = ext_stream_id.take() {
                                    post_extension_cancel(&window, eid);
                                }
                                break;
                            }
                        }
                    }
                    continue;
                }
                stream_err = Some("timeout");
                if let Some(ctrl) = &abort_controller {
                    ctrl.abort();
                }
                if let Some(eid) = ext_stream_id.take() {
                    post_extension_cancel(&window, eid);
                }
                break;
            }
        };

        match item {
            RawStreamEvent::Unavailable => {
                // Companion lacked permission or IPv6 match pattern; fall back
                // seamlessly to browser-direct fetch stream.
                rx = open_direct_fetch_stream(
                    &window,
                    &request,
                    &cancelled,
                    abort_controller.clone(),
                );
                continue;
            }
            RawStreamEvent::Head(st, hdrs) => {
                let ct = hdrs
                    .get("content-type")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                status_code = Some(st);
                header_map = Some(hdrs);
                framer = Some(StreamFramer::new(requested_format.resolve(ct.as_deref())));
            }
            RawStreamEvent::Chunk(bytes) => {
                let Some(active) = framer.as_mut() else {
                    continue;
                };
                if let Err(err) = active.push(&bytes) {
                    stream_err = Some(match err {
                        StreamFrameError::Limit => "limit",
                        StreamFrameError::InvalidUtf8 => "failed",
                    });
                    if let Some(ctrl) = &abort_controller {
                        ctrl.abort();
                    }
                    if let Some(eid) = ext_stream_id.take() {
                        post_extension_cancel(&window, eid);
                    }
                    break;
                }
                let now = js_sys::Date::now();
                if active.has_ready()
                    && (active.ready_bytes_estimate() >= STREAM_COALESCE_BYTES
                        || now - last_flush >= STREAM_COALESCE_MS)
                {
                    last_flush = now;
                    let first_hdrs = (!headers_sent).then_some(header_map.as_ref()).flatten();
                    if let Some(payload) = active.take_chunk_payload(
                        &stream_id,
                        instance.as_deref(),
                        status_code.unwrap_or(200),
                        first_hdrs,
                    ) {
                        headers_sent = true;
                        match plugins
                            .send(
                                &plugin_id,
                                "network.chunk",
                                payload,
                                context.clone(),
                                2_000.0,
                            )
                            .await
                        {
                            Ok(answer) => {
                                plugins.shared_client_calls().wake_interface();
                                if let Some(inst) = instance.as_deref()
                                    && let Some(updates) = answer.get("updates")
                                {
                                    plugins.shared_client_calls().push_view_updates(
                                        &plugin_id,
                                        inst,
                                        updates.clone(),
                                    );
                                }
                                if answer.get("cancel").and_then(Value::as_bool) == Some(true) {
                                    cancelled.store(true, Ordering::Relaxed);
                                    if let Some(ctrl) = &abort_controller {
                                        ctrl.abort();
                                    }
                                    if let Some(eid) = ext_stream_id.take() {
                                        post_extension_cancel(&window, eid);
                                    }
                                    break;
                                }
                            }
                            Err(_) => {
                                cancelled.store(true, Ordering::Relaxed);
                                if let Some(ctrl) = &abort_controller {
                                    ctrl.abort();
                                }
                                if let Some(eid) = ext_stream_id.take() {
                                    post_extension_cancel(&window, eid);
                                }
                                break;
                            }
                        }
                    }
                }
            }
            RawStreamEvent::End(err_code) => {
                stream_err = err_code;
                break;
            }
        }
    }

    plugins.shared_client_calls().finish_stream(&stream_id);

    if !cancelled.load(Ordering::Relaxed)
        && stream_err.is_none()
        && let Some(active) = framer.as_mut()
    {
        if let Err(err) = active.finish() {
            stream_err = Some(match err {
                StreamFrameError::Limit => "limit",
                StreamFrameError::InvalidUtf8 => "failed",
            });
        } else if active.has_ready() {
            let first_hdrs = (!headers_sent).then_some(header_map.as_ref()).flatten();
            if let Some(payload) = active.take_chunk_payload(
                &stream_id,
                instance.as_deref(),
                status_code.unwrap_or(200),
                first_hdrs,
            ) {
                headers_sent = true;
                if let Ok(answer) = plugins
                    .send(
                        &plugin_id,
                        "network.chunk",
                        payload,
                        context.clone(),
                        2_000.0,
                    )
                    .await
                {
                    plugins.shared_client_calls().wake_interface();
                    if let Some(inst) = instance.as_deref()
                        && let Some(updates) = answer.get("updates")
                    {
                        plugins.shared_client_calls().push_view_updates(
                            &plugin_id,
                            inst,
                            updates.clone(),
                        );
                    }
                    if answer.get("cancel").and_then(Value::as_bool) == Some(true) {
                        cancelled.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    let final_error = if cancelled.load(Ordering::Relaxed) {
        Some("cancelled")
    } else {
        stream_err
    };
    let reason = final_error.unwrap_or("eof");
    let mut end_obj = serde_json::Map::new();
    end_obj.insert("stream".into(), Value::String(stream_id));
    if let Some(inst) = &instance {
        end_obj.insert("instance".into(), Value::String(inst.clone()));
    }
    if let Some(st) = status_code {
        end_obj.insert("status".into(), Value::from(st));
    }
    if !headers_sent && let Some(hdrs) = header_map {
        end_obj.insert("headers".into(), Value::Object(hdrs));
    }
    end_obj.insert("done".into(), Value::Bool(final_error.is_none()));
    end_obj.insert("reason".into(), Value::String(reason.to_owned()));
    end_obj.insert(
        "error".into(),
        final_error.map_or(Value::Null, |c| Value::String(c.to_owned())),
    );
    if let Ok(answer) = plugins
        .send(
            &plugin_id,
            "network.end",
            Value::Object(end_obj),
            context,
            2_000.0,
        )
        .await
    {
        plugins.shared_client_calls().wake_interface();
        if let Some(inst) = instance.as_deref()
            && let Some(updates) = answer.get("updates")
        {
            plugins
                .shared_client_calls()
                .push_view_updates(&plugin_id, inst, updates.clone());
        }
    }
}

struct StreamListenerGuard {
    window: Window,
    listener: Closure<dyn FnMut(MessageEvent)>,
}

impl Drop for StreamListenerGuard {
    fn drop(&mut self) {
        let _ = self
            .window
            .remove_event_listener_with_callback("message", self.listener.as_ref().unchecked_ref());
    }
}

fn post_extension_cancel(window: &Window, req_id: u64) {
    if let Ok(origin) = window.location().origin()
        && let Ok(payload) = JSON::parse(
            &json!({
                "channel": CHANNEL,
                "version": VERSION,
                "kind": "stream_cancel",
                "id": req_id,
            })
            .to_string(),
        )
    {
        let _ = window.post_message(&payload, &origin);
    }
}

async fn open_extension_stream(
    window: &Window,
    request: &Value,
    cancelled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ext_stream_id: &Rc<std::cell::Cell<Option<u64>>>,
) -> Result<
    (
        futures::channel::mpsc::UnboundedReceiver<RawStreamEvent>,
        StreamListenerGuard,
    ),
    (),
> {
    use base64ct::{Base64, Encoding as _};
    use std::sync::atomic::Ordering;

    if cancelled.load(Ordering::Relaxed) {
        return Err(());
    }
    let origin = window.location().origin().map_err(|_| ())?;
    let req_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    ext_stream_id.set(Some(req_id));
    let (tx, rx) = futures::channel::mpsc::unbounded::<RawStreamEvent>();
    let expected_window = window.clone();
    let expected_origin = origin.clone();

    let listener = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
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
        if Reflect::get(&data, &JsValue::from_str("channel"))
            .ok()
            .and_then(|v| v.as_string())
            .as_deref()
            != Some(CHANNEL)
        {
            return;
        }
        let id = Reflect::get(&data, &JsValue::from_str("id"))
            .ok()
            .and_then(|v| v.as_f64())
            .map(|n| n as u64);
        if id != Some(req_id) {
            return;
        }
        let Some(parsed) = JSON::stringify(&data)
            .ok()
            .and_then(|s| s.as_string())
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        else {
            return;
        };
        match parsed["kind"].as_str() {
            Some("stream_head") => {
                let status = parsed["status"].as_u64().unwrap_or(200) as u16;
                let hdrs = parsed["headers"].as_object().cloned().unwrap_or_default();
                let _ = tx.unbounded_send(RawStreamEvent::Head(status, hdrs));
            }
            Some("stream_chunk") => {
                if let Some(b64) = parsed["data"].as_str()
                    && let Ok(bytes) = Base64::decode_vec(b64)
                {
                    let _ = tx.unbounded_send(RawStreamEvent::Chunk(bytes));
                }
            }
            Some("stream_end") => {
                let err_code = match parsed["error"]["code"].as_str() {
                    None => None,
                    Some("unavailable") => {
                        let _ = tx.unbounded_send(RawStreamEvent::Unavailable);
                        return;
                    }
                    Some("limit") => Some("limit"),
                    Some("cancelled") => Some("cancelled"),
                    Some("timeout") => Some("timeout"),
                    _ => Some("failed"),
                };
                let _ = tx.unbounded_send(RawStreamEvent::End(err_code));
            }
            _ => {}
        }
    });

    window
        .add_event_listener_with_callback("message", listener.as_ref().unchecked_ref())
        .map_err(|_| ())?;
    let guard = StreamListenerGuard {
        window: window.clone(),
        listener,
    };
    let payload = JSON::parse(
        &json!({
            "channel": CHANNEL,
            "version": VERSION,
            "kind": "stream_open",
            "id": req_id,
            "request": request,
        })
        .to_string(),
    )
    .map_err(|_| ())?;
    window.post_message(&payload, &origin).map_err(|_| ())?;
    Ok((rx, guard))
}

fn open_direct_fetch_stream(
    window: &Window,
    request: &Value,
    cancelled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    abort_controller: Option<web_sys::AbortController>,
) -> futures::channel::mpsc::UnboundedReceiver<RawStreamEvent> {
    use base64ct::{Base64, Encoding as _};
    use std::sync::atomic::Ordering;

    let (tx, rx) = futures::channel::mpsc::unbounded::<RawStreamEvent>();
    let window = window.clone();
    let request = request.clone();
    let cancelled = cancelled.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let url = request["url"].as_str().unwrap_or_default().to_owned();
        let method = request["method"].as_str().unwrap_or("GET").to_owned();
        let init = web_sys::RequestInit::new();
        init.set_method(&method);
        init.set_credentials(web_sys::RequestCredentials::Omit);
        if let Some(ctrl) = &abort_controller {
            init.set_signal(Some(&ctrl.signal()));
        }
        if let Ok(headers) = web_sys::Headers::new() {
            if let Some(obj) = request["headers"].as_object() {
                for (k, v) in obj {
                    if let Some(val) = v.as_str() {
                        let _ = headers.set(k, val);
                    }
                }
            }
            init.set_headers(&headers);
        }
        if !matches!(method.as_str(), "GET" | "HEAD")
            && let Some(raw_b64) = request["body"].as_str()
            && let Ok(bytes) = Base64::decode_vec(raw_b64)
        {
            let arr = js_sys::Uint8Array::from(bytes.as_slice());
            init.set_body(&arr);
        }

        let resp_val =
            match wasm_bindgen_futures::JsFuture::from(window.fetch_with_str_and_init(&url, &init))
                .await
            {
                Ok(v) => v,
                Err(_) => {
                    let _ = tx.unbounded_send(RawStreamEvent::End(Some("failed")));
                    return;
                }
            };
        let Ok(resp) = resp_val.dyn_into::<web_sys::Response>() else {
            let _ = tx.unbounded_send(RawStreamEvent::End(Some("failed")));
            return;
        };

        let final_url = resp.url();
        if refmd_plugins::browser::redirected_away(&url, &final_url) {
            let mut hdrs = serde_json::Map::new();
            hdrs.insert("location".into(), Value::String(final_url));
            let _ = tx.unbounded_send(RawStreamEvent::Head(302, hdrs));
            let _ = tx.unbounded_send(RawStreamEvent::End(None));
            return;
        }

        let mut hdrs = serde_json::Map::new();
        if let Ok(iter) = js_sys::try_iter(&resp.headers())
            && let Some(iter) = iter
        {
            for entry in iter.flatten() {
                let pair = js_sys::Array::from(&entry);
                if let (Some(k), Some(v)) = (pair.get(0).as_string(), pair.get(1).as_string()) {
                    let lower = k.to_ascii_lowercase();
                    hdrs.insert(lower, Value::String(v));
                }
            }
        }
        let _ = tx.unbounded_send(RawStreamEvent::Head(resp.status(), hdrs));

        let body_js = Reflect::get(&resp, &JsValue::from_str("body")).unwrap_or(JsValue::NULL);
        if body_js.is_null() || body_js.is_undefined() {
            let _ = tx.unbounded_send(RawStreamEvent::End(None));
            return;
        }
        let Ok(get_reader_fn) = Reflect::get(&body_js, &JsValue::from_str("getReader"))
            .and_then(|v| v.dyn_into::<js_sys::Function>())
        else {
            let _ = tx.unbounded_send(RawStreamEvent::End(None));
            return;
        };
        let Ok(reader) = get_reader_fn.call0(&body_js) else {
            let _ = tx.unbounded_send(RawStreamEvent::End(Some("failed")));
            return;
        };
        let Ok(read_fn) = Reflect::get(&reader, &JsValue::from_str("read"))
            .and_then(|v| v.dyn_into::<js_sys::Function>())
        else {
            let _ = tx.unbounded_send(RawStreamEvent::End(Some("failed")));
            return;
        };

        loop {
            if cancelled.load(Ordering::Relaxed) {
                if let Ok(cancel_fn) = Reflect::get(&reader, &JsValue::from_str("cancel"))
                    .and_then(|v| v.dyn_into::<js_sys::Function>())
                {
                    let _ = cancel_fn.call0(&reader);
                }
                let _ = tx.unbounded_send(RawStreamEvent::End(Some("cancelled")));
                return;
            }
            let Ok(promise_val) = read_fn.call0(&reader) else {
                let _ = tx.unbounded_send(RawStreamEvent::End(Some("failed")));
                return;
            };
            let step = match wasm_bindgen_futures::JsFuture::from(js_sys::Promise::from(
                promise_val,
            ))
            .await
            {
                Ok(v) => v,
                Err(_) => {
                    let code = if cancelled.load(Ordering::Relaxed) {
                        "cancelled"
                    } else {
                        "failed"
                    };
                    let _ = tx.unbounded_send(RawStreamEvent::End(Some(code)));
                    return;
                }
            };
            let done = Reflect::get(&step, &JsValue::from_str("done"))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if done {
                let _ = tx.unbounded_send(RawStreamEvent::End(None));
                return;
            }
            let val = Reflect::get(&step, &JsValue::from_str("value")).unwrap_or(JsValue::NULL);
            if !val.is_null() && !val.is_undefined() {
                let bytes = js_sys::Uint8Array::new(&val).to_vec();
                if !bytes.is_empty() && tx.unbounded_send(RawStreamEvent::Chunk(bytes)).is_err() {
                    return;
                }
            }
        }
    });
    rx
}
