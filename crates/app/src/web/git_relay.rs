//! On-demand client for the Web `git-transport-worker`.
//!
//! Spawns `worker_url("git")` ONLY the first time a Web user invokes built-in
//! Git synchronization (HTTPS fetch, SSH exec, or SSH keygen), keeping
//! `app.wasm` completely free of TLS/SSH/WebPKI dependencies (0 KB overhead
//! for users who never enable Git sync).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::oneshot;
use js_sys::{Object, Reflect};
use refmd_plugins::PluginError;
use serde_json::{Value, json};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    Headers, MessageEvent, RequestCredentials, RequestInit, Response, Worker, WorkerOptions,
    WorkerType,
};

const WORKER: &str = "git";

/// Lazily started handle to the on-demand `git-transport-worker`.
pub struct GitTransportClient {
    worker: Worker,
    next_id: Cell<u64>,
    pending: Rc<RefCell<HashMap<u64, oneshot::Sender<Value>>>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
}

impl GitTransportClient {
    pub async fn start() -> Result<Rc<Self>, PluginError> {
        let url = super::bridge::worker_url(WORKER).map_err(PluginError::failed)?;
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options(&url, &options).map_err(|e| {
            PluginError::failed(format!("failed to start git-transport worker: {e:?}"))
        })?;

        let pending: Rc<RefCell<HashMap<u64, oneshot::Sender<Value>>>> = Default::default();
        let (loaded_tx, loaded_rx) = oneshot::channel::<Result<(), String>>();
        let loaded_tx = Rc::new(RefCell::new(Some(loaded_tx)));

        let pending_cb = pending.clone();
        let loaded_cb = loaded_tx.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let data = event.data();
            if Reflect::get(&data, &JsValue::from_str("kind"))
                .ok()
                .and_then(|v| v.as_string())
                .as_deref()
                == Some("loaded")
            {
                if let Some(tx) = loaded_cb.borrow_mut().take() {
                    let _ = tx.send(Ok(()));
                }
                return;
            }
            let Some(raw) = Reflect::get(&data, &JsValue::from_str("json"))
                .ok()
                .and_then(|v| v.as_string())
            else {
                return;
            };
            let Ok(reply) = serde_json::from_str::<Value>(&raw) else {
                return;
            };
            let id = reply["id"].as_u64().unwrap_or(0);
            if let Some(tx) = pending_cb.borrow_mut().remove(&id) {
                let _ = tx.send(reply);
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let err_loaded = loaded_tx.clone();
        let err_pending = pending.clone();
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            let detail = Reflect::get(&event, &JsValue::from_str("message"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            let msg = if detail.is_empty() {
                "git-transport worker failed to load".to_owned()
            } else {
                format!("git-transport worker failed: {detail}")
            };
            if let Some(tx) = err_loaded.borrow_mut().take() {
                let _ = tx.send(Err(msg.clone()));
            }
            for (_, tx) in err_pending.borrow_mut().drain() {
                let _ = tx.send(json!({ "ok": false, "code": "failed", "message": msg }));
            }
        });
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let client = Rc::new(Self {
            worker,
            next_id: Cell::new(1),
            pending,
            _on_message: on_message,
            _on_error: on_error,
        });

        loaded_rx
            .await
            .map_err(|_| PluginError::failed("git-transport worker did not start"))?
            .map_err(PluginError::failed)?;

        Ok(client)
    }

    async fn call_worker(&self, mut payload: Value) -> Result<Value, PluginError> {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        payload["id"] = json!(id);

        let (tx, rx) = oneshot::channel();
        self.pending.borrow_mut().insert(id, tx);

        let msg = Object::new();
        let _ = Reflect::set(
            &msg,
            &JsValue::from_str("json"),
            &JsValue::from_str(&payload.to_string()),
        );
        if let Err(err) = self.worker.post_message(&msg) {
            self.pending.borrow_mut().remove(&id);
            return Err(PluginError::failed(format!(
                "git-transport worker postMessage failed: {err:?}"
            )));
        }

        let reply = rx
            .await
            .map_err(|_| PluginError::failed("git-transport worker closed unexpectedly"))?;
        if reply["ok"].as_bool() == Some(true) {
            return Ok(reply["result"].clone());
        }
        let code = reply["code"].as_str().unwrap_or("failed");
        match code {
            "untrusted_host_key" => Err(PluginError::new(
                "untrusted_host_key",
                json!({
                    "algorithm": reply["algorithm"],
                    "fingerprint": reply["fingerprint"],
                    "well_known_host": reply["well_known_host"],
                })
                .to_string(),
            )),
            "host_key_mismatch" => Err(PluginError::new(
                "host_key_mismatch",
                json!({
                    "expected": reply["expected"],
                    "actual": reply["actual"],
                    "algorithm": reply["algorithm"],
                })
                .to_string(),
            )),
            "auth_failed" => Err(PluginError::new(
                "auth_failed",
                reply["message"]
                    .as_str()
                    .unwrap_or("SSH authentication failed"),
            )),
            "invalid" => Err(PluginError::invalid(
                reply["message"].as_str().unwrap_or("invalid request"),
            )),
            "limit" => Err(PluginError::limit(
                reply["message"].as_str().unwrap_or("limit exceeded"),
            )),
            _ => Err(PluginError::failed(
                reply["message"].as_str().unwrap_or("git transport failed"),
            )),
        }
    }

    pub async fn https_fetch(&self, params: &Value) -> Result<Value, PluginError> {
        let raw_url = params["url"]
            .as_str()
            .ok_or_else(|| PluginError::invalid("missing url"))?;
        let parsed = url::Url::parse(raw_url).map_err(|_| PluginError::invalid("invalid URL"))?;
        if parsed.scheme() != "https"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(PluginError::invalid(
                "an https:// URL without user information",
            ));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| PluginError::invalid("URL missing host"))?
            .to_owned();
        let port = parsed.port().unwrap_or(443);
        let mut path_and_query = parsed.path().to_owned();
        if let Some(q) = parsed.query() {
            path_and_query.push('?');
            path_and_query.push_str(q);
        }

        let (relay_url, relay_token) = request_relay_token(&host, port, "tls").await?;
        self.call_worker(json!({
            "kind": "https",
            "relay_url": relay_url,
            "relay_token": relay_token,
            "host": host,
            "port": port,
            "method": params["method"].as_str().unwrap_or("GET"),
            "path_and_query": path_and_query,
            "headers": params.get("headers").cloned().unwrap_or_else(|| json!({})),
            "body": params.get("body").cloned().unwrap_or(Value::Null),
        }))
        .await
    }

    pub async fn ssh_exec(&self, params: &Value) -> Result<Value, PluginError> {
        let host = params["host"]
            .as_str()
            .ok_or_else(|| PluginError::invalid("missing SSH host"))?;
        let port = params["port"].as_u64().unwrap_or(22) as u16;
        let (relay_url, relay_token) = request_relay_token(host, port, "ssh").await?;
        self.call_worker(json!({
            "kind": "ssh_exec",
            "relay_url": relay_url,
            "relay_token": relay_token,
            "username": params["username"],
            "private_key": params["private_key"],
            "expected_host_fingerprint": params["expected_host_fingerprint"],
            "service": params["service"],
            "repo_path": params["repo_path"],
            "protocol_v2": params["protocol_v2"],
            "stdin": params["stdin"],
        }))
        .await
    }

    pub async fn ssh_keygen(&self, params: &Value) -> Result<Value, PluginError> {
        self.call_worker(json!({
            "kind": "ssh_keygen",
            "algorithm": params["algorithm"],
            "comment": params["comment"],
        }))
        .await
    }
}

impl Drop for GitTransportClient {
    fn drop(&mut self) {
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.terminate();
    }
}

/// Requests a 60-second single-use zero-knowledge relay token from this RefMD
/// server using the user's authenticated browser session.
async fn request_relay_token(
    host: &str,
    port: u16,
    proto: &str,
) -> Result<(String, String), PluginError> {
    let window = web_sys::window().ok_or_else(|| PluginError::failed("no browser window"))?;
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_credentials(RequestCredentials::SameOrigin);

    let headers = Headers::new().map_err(|e| PluginError::failed(format!("{e:?}")))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|e| PluginError::failed(format!("{e:?}")))?;
    headers
        .set("Accept", "application/json")
        .map_err(|e| PluginError::failed(format!("{e:?}")))?;
    init.set_headers(&headers);

    let body = json!({
        "host": host,
        "port": port,
        "proto": proto,
    })
    .to_string();
    init.set_body(&JsValue::from_str(&body));

    let resp_val = JsFuture::from(window.fetch_with_str_and_init("/api/git-relay/token", &init))
        .await
        .map_err(|e| PluginError::failed(format!("failed to request git relay token: {e:?}")))?;
    let resp: Response = resp_val
        .dyn_into()
        .map_err(|_| PluginError::failed("unexpected fetch response"))?;
    let status = resp.status();
    let text_promise = resp
        .text()
        .map_err(|e| PluginError::failed(format!("failed to read relay token body: {e:?}")))?;
    let text = JsFuture::from(text_promise)
        .await
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default();
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);

    if status == 401 {
        return Err(PluginError::denied(
            "Sign in to a RefMD account to use the Web Git relay",
        ));
    }
    if !(200..300).contains(&status) {
        let code = parsed["error"].as_str().unwrap_or("relay_unavailable");
        return Err(PluginError::failed(format!(
            "Git relay refused connection ({status}: {code})"
        )));
    }
    let url = parsed["url"]
        .as_str()
        .ok_or_else(|| PluginError::failed("relay response missing url"))?
        .to_owned();
    let token = parsed["token"]
        .as_str()
        .ok_or_else(|| PluginError::failed("relay response missing token"))?
        .to_owned();
    Ok((url, token))
}
