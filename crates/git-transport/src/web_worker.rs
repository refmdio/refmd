//! On-demand Web Worker terminating TLS 1.3 (`X25519MLKEM768`) and SSHv2
//! (`mlkem768x25519-sha256`) directly inside the browser over RefMD's
//! zero-knowledge WebSocket-to-TCP relay.
//!
//! Loaded ONLY when a Web user actually invokes Git sync or SSH keygen, so the
//! main `app.wasm` bundle and non-Git plugins incur 0 KB of crypto/root-cert
//! overhead.

use std::sync::Arc;

use base64ct::{Base64, Encoding};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use js_sys::{Array, Object, Reflect, Uint8Array};
use serde_json::{Value, json};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use web_sys::{
    BinaryType, CloseEvent, DedicatedWorkerGlobalScope, ErrorEvent, MessageEvent, WebSocket,
};

use crate::ssh::{GitSshService, SshGitExecRequest, ssh_git_exec};
use crate::ssh_keys::{SshKeyKind, SshKeyPair};
use crate::tls_http::{TlsHttpRequest, default_tls_config, https_request};
use crate::{ByteStream, LocalFuture, TransportError};

const SUBPROTOCOL_PREFIX: &str = "refmd-git-relay.";

fn scope() -> DedicatedWorkerGlobalScope {
    js_sys::global().unchecked_into()
}

fn post_json(value: &Value) {
    let msg = Object::new();
    let _ = Reflect::set(
        &msg,
        &JsValue::from_str("json"),
        &JsValue::from_str(&value.to_string()),
    );
    let _ = scope().post_message(&msg);
}

/// Entry point called from `git_transport_worker.rs` (`wasm_bindgen(start)`).
pub fn start() -> Result<(), JsValue> {
    let tls_config = default_tls_config().map_err(|e| JsValue::from_str(&e.to_string()))?;

    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        let Some(raw) = Reflect::get(&event.data(), &JsValue::from_str("json"))
            .ok()
            .and_then(|v| v.as_string())
        else {
            return;
        };
        let Ok(req) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        let id = req["id"].as_u64().unwrap_or(0);
        let tls_cfg = Arc::clone(&tls_config);
        wasm_bindgen_futures::spawn_local(async move {
            let reply = match handle_request(&req, tls_cfg).await {
                Ok(result) => json!({ "id": id, "ok": true, "result": result }),
                Err(err) => error_reply(id, err),
            };
            post_json(&reply);
        });
    });

    scope().set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    on_message.forget();

    let loaded = Object::new();
    let _ = Reflect::set(
        &loaded,
        &JsValue::from_str("kind"),
        &JsValue::from_str("loaded"),
    );
    let _ = scope().post_message(&loaded);
    Ok(())
}

async fn handle_request(
    req: &Value,
    tls_config: Arc<rustls::ClientConfig>,
) -> Result<Value, TransportError> {
    match req["kind"].as_str().unwrap_or_default() {
        "ssh_keygen" => {
            let kind = req["algorithm"]
                .as_str()
                .and_then(SshKeyKind::from_name)
                .unwrap_or(SshKeyKind::EcdsaP384);
            let comment = req["comment"].as_str().unwrap_or("refmd");
            let pair = SshKeyPair::generate(kind, comment)?;
            let generated = pair.to_generated()?;
            Ok(json!({
                "algorithm": generated.algorithm,
                "private_key": generated.private_key_openssh,
                "public_key": generated.public_key_openssh,
                "fingerprint": generated.fingerprint,
            }))
        }
        "https" => {
            let relay_url = req["relay_url"]
                .as_str()
                .ok_or_else(|| TransportError::InvalidInput("missing relay_url".into()))?;
            let relay_token = req["relay_token"]
                .as_str()
                .ok_or_else(|| TransportError::InvalidInput("missing relay_token".into()))?;
            let host = req["host"]
                .as_str()
                .ok_or_else(|| TransportError::InvalidInput("missing host".into()))?
                .to_owned();
            let port = req["port"].as_u64().unwrap_or(443) as u16;
            let method = req["method"].as_str().unwrap_or("GET").to_owned();
            let path_and_query = req["path_and_query"].as_str().unwrap_or("/").to_owned();
            let headers = req["headers"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            let body = match req["body"].as_str() {
                Some(b64) if !b64.is_empty() => Base64::decode_vec(b64)
                    .map_err(|_| TransportError::InvalidInput("invalid base64 body".into()))?,
                _ => Vec::new(),
            };

            let mut ws = WebSocketByteStream::connect(relay_url, relay_token).await?;
            let resp = https_request(
                &mut ws,
                &TlsHttpRequest {
                    method,
                    host,
                    port,
                    path_and_query,
                    headers,
                    body,
                },
                tls_config,
            )
            .await?;

            let mut hdr_map = serde_json::Map::new();
            for (name, value) in resp.headers {
                match hdr_map.get_mut(&name) {
                    Some(Value::String(existing)) => {
                        existing.push_str(", ");
                        existing.push_str(&value);
                    }
                    _ => {
                        hdr_map.insert(name, Value::String(value));
                    }
                }
            }
            Ok(json!({
                "status": resp.status,
                "headers": hdr_map,
                "body": Base64::encode_string(&resp.body),
            }))
        }
        "ssh_exec" => {
            let relay_url = req["relay_url"]
                .as_str()
                .ok_or_else(|| TransportError::InvalidInput("missing relay_url".into()))?;
            let relay_token = req["relay_token"]
                .as_str()
                .ok_or_else(|| TransportError::InvalidInput("missing relay_token".into()))?;
            let username = req["username"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("git");
            let private_key_pem = req["private_key"]
                .as_str()
                .ok_or_else(|| TransportError::InvalidInput("missing private_key".into()))?;
            let key = SshKeyPair::parse_openssh_private_key(private_key_pem)?;
            let expected_host_fingerprint = req["expected_host_fingerprint"]
                .as_str()
                .filter(|s| !s.trim().is_empty());
            let service = req["service"]
                .as_str()
                .and_then(GitSshService::from_name)
                .ok_or_else(|| TransportError::InvalidInput("invalid Git SSH service".into()))?;
            let repo_path = req["repo_path"]
                .as_str()
                .ok_or_else(|| TransportError::InvalidInput("missing repo_path".into()))?;
            let protocol_v2 = req["protocol_v2"].as_bool().unwrap_or(true);
            let stdin = match req["stdin"].as_str() {
                Some(b64) if !b64.is_empty() => Base64::decode_vec(b64)
                    .map_err(|_| TransportError::InvalidInput("invalid base64 stdin".into()))?,
                _ => Vec::new(),
            };

            let mut ws = WebSocketByteStream::connect(relay_url, relay_token).await?;
            let resp = ssh_git_exec(
                &mut ws,
                &SshGitExecRequest {
                    username,
                    key: &key,
                    expected_host_fingerprint,
                    service,
                    repo_path,
                    protocol_v2,
                    stdin: &stdin,
                },
            )
            .await?;

            Ok(json!({
                "stdout": Base64::encode_string(&resp.stdout),
                "stderr": resp.stderr,
                "exit_status": resp.exit_status,
                "host_key_algorithm": resp.host_key_algorithm,
                "host_key_fingerprint": resp.host_key_fingerprint,
                "kex_algorithm": resp.kex_algorithm,
            }))
        }
        other => Err(TransportError::InvalidInput(format!(
            "unknown git-transport request kind: {other}"
        ))),
    }
}

fn error_reply(id: u64, err: TransportError) -> Value {
    match err {
        TransportError::UntrustedHostKey {
            algorithm,
            fingerprint,
            well_known_host,
        } => json!({
            "id": id,
            "ok": false,
            "code": "untrusted_host_key",
            "message": format!("untrusted SSH host key ({algorithm}): {fingerprint}"),
            "algorithm": algorithm,
            "fingerprint": fingerprint,
            "well_known_host": well_known_host,
        }),
        TransportError::HostKeyMismatch {
            expected,
            actual,
            algorithm,
        } => json!({
            "id": id,
            "ok": false,
            "code": "host_key_mismatch",
            "message": format!("SSH host key mismatch: expected {expected}, got {actual}"),
            "expected": expected,
            "actual": actual,
            "algorithm": algorithm,
        }),
        TransportError::AuthFailed(msg) => json!({
            "id": id,
            "ok": false,
            "code": "auth_failed",
            "message": msg,
        }),
        TransportError::InvalidInput(msg) => json!({
            "id": id,
            "ok": false,
            "code": "invalid",
            "message": msg,
        }),
        TransportError::Limit(msg) => json!({
            "id": id,
            "ok": false,
            "code": "limit",
            "message": msg,
        }),
        other => json!({
            "id": id,
            "ok": false,
            "code": "failed",
            "message": other.to_string(),
        }),
    }
}

/// Async [`ByteStream`] backed by a browser `WebSocket` connected to RefMD's
/// zero-knowledge Git relay using the single-use subprotocol token.
struct WebSocketByteStream {
    ws: WebSocket,
    rx: mpsc::UnboundedReceiver<Result<Option<Vec<u8>>, TransportError>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(ErrorEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

impl WebSocketByteStream {
    async fn connect(relay_url: &str, relay_token: &str) -> Result<Self, TransportError> {
        let protocols = Array::new();
        protocols.push(&JsValue::from_str(&format!(
            "{SUBPROTOCOL_PREFIX}{relay_token}"
        )));
        let ws = WebSocket::new_with_str_sequence(relay_url, &protocols)
            .map_err(|e| TransportError::Io(format!("WebSocket open failed: {e:?}")))?;
        ws.set_binary_type(BinaryType::Arraybuffer);

        let (tx, rx) = mpsc::unbounded();
        let (open_tx, open_rx) = oneshot::channel::<Result<(), TransportError>>();
        let open_tx = std::rc::Rc::new(std::cell::RefCell::new(Some(open_tx)));

        let open_tx_ok = open_tx.clone();
        let on_open = Closure::once(move || {
            if let Some(sender) = open_tx_ok.borrow_mut().take() {
                let _ = sender.send(Ok(()));
            }
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        let tx_msg = tx.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            if let Ok(buf) = event.data().dyn_into::<js_sys::ArrayBuffer>() {
                let bytes = Uint8Array::new(&buf).to_vec();
                if !bytes.is_empty() {
                    let _ = tx_msg.unbounded_send(Ok(Some(bytes)));
                }
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let tx_err = tx.clone();
        let open_tx_err = open_tx.clone();
        let on_error = Closure::<dyn FnMut(ErrorEvent)>::new(move |event: ErrorEvent| {
            let msg = event.message();
            let err = TransportError::Io(if msg.is_empty() {
                "relay WebSocket error".into()
            } else {
                format!("relay WebSocket error: {msg}")
            });
            if let Some(sender) = open_tx_err.borrow_mut().take() {
                let _ = sender.send(Err(err.clone()));
            }
            let _ = tx_err.unbounded_send(Err(err));
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let tx_close = tx;
        let open_tx_close = open_tx;
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
            if let Some(sender) = open_tx_close.borrow_mut().take() {
                let reason = event.reason();
                let msg = if reason.is_empty() {
                    format!("relay closed (code {})", event.code())
                } else {
                    format!("relay closed ({}): {reason}", event.code())
                };
                let _ = sender.send(Err(TransportError::Io(msg)));
            }
            let _ = tx_close.unbounded_send(Ok(None));
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        open_rx
            .await
            .map_err(|_| TransportError::Io("relay WebSocket cancelled".into()))??;
        ws.set_onopen(None);
        drop(on_open);

        Ok(Self {
            ws,
            rx,
            _on_message: on_message,
            _on_error: on_error,
            _on_close: on_close,
        })
    }
}

impl Drop for WebSocketByteStream {
    fn drop(&mut self) {
        self.ws.set_onmessage(None);
        self.ws.set_onerror(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}

impl ByteStream for WebSocketByteStream {
    fn read_chunk(&mut self) -> LocalFuture<'_, Result<Option<Vec<u8>>, TransportError>> {
        Box::pin(async move {
            match self.rx.next().await {
                Some(item) => item,
                None => Ok(None),
            }
        })
    }

    fn write_all<'a>(&'a mut self, data: &'a [u8]) -> LocalFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            for chunk in data.chunks(256 * 1024) {
                self.ws
                    .send_with_u8_array(chunk)
                    .map_err(|e| TransportError::Io(format!("WebSocket send failed: {e:?}")))?;
            }
            Ok(())
        })
    }

    fn close(&mut self) -> LocalFuture<'_, Result<(), TransportError>> {
        Box::pin(async move {
            let _ = self.ws.close();
            Ok(())
        })
    }
}
