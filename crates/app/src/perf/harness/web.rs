//! Opt-in browser performance bridge for the Web client
//! (`--features perf-harness-web`), exposing `window.__refmdPerfCall(jsonStr)`
//! returning a JS `Promise<string>` driving `perf::harness::handle_command`.
//!
//! Accesses `WebShell` strictly via its thin `#[cfg(feature = "perf-harness-web")]`
//! facade methods so `web.rs` keeps its private encapsulation intact.

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use futures::channel::oneshot;
use gpui_kit::*;
use serde_json::{Value, json};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

use super::{handle_command, next_frame};
use crate::web::WebShell;

pub(crate) fn install(any_handle: AnyWindowHandle, shell: Entity<WebShell>, cx: &mut App) {
    let (cmd_tx, mut cmd_rx) = unbounded::<(String, oneshot::Sender<String>)>();

    let closure = Closure::<dyn Fn(String) -> js_sys::Promise>::new(move |payload: String| {
        let tx = cmd_tx.clone();
        wasm_bindgen_futures::future_to_promise(async move {
            let (reply_tx, reply_rx) = oneshot::channel::<String>();
            if tx.unbounded_send((payload, reply_tx)).is_err() {
                return Ok(JsValue::from_str(
                    r#"{"ok":false,"error":"perf harness loop stopped"}"#,
                ));
            }
            let reply = reply_rx
                .await
                .unwrap_or_else(|_| r#"{"ok":false,"error":"perf harness dropped reply"}"#.into());
            Ok(JsValue::from_str(&reply))
        })
    });

    if let Some(window) = web_sys::window() {
        let _ = js_sys::Reflect::set(
            &window,
            &JsValue::from_str("__refmdPerfCall"),
            closure.as_ref().unchecked_ref(),
        );
    }
    closure.forget();

    cx.spawn(async move |cx| {
        while let Some((raw, reply_tx)) = cmd_rx.next().await {
            let msg: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    let _ = reply_tx.send(
                        json!({"ok": false, "error": format!("invalid json: {e}")}).to_string(),
                    );
                    continue;
                }
            };
            let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or("");
            let outcome = match cmd {
                "status" => Ok(cx.update(|cx| shell.read(cx).perf_status(cx))),

                "complete_onboarding" => {
                    let display_name = msg["display_name"]
                        .as_str()
                        .unwrap_or("Perf User")
                        .to_owned();
                    let trigger = any_handle.update(cx, |_, window, cx| {
                        shell.update(cx, |sh, cx| {
                            sh.perf_complete_onboarding(display_name, window, cx)
                        })
                    });
                    match trigger {
                        Ok(Ok(state)) => {
                            next_frame(any_handle, cx).await;
                            Ok(json!({ "state": state }))
                        }
                        Ok(Err(e)) => Err(e),
                        Err(e) => Err(format!("onboarding update failed: {e}")),
                    }
                }

                _ => match cx.update(|cx| shell.read(cx).perf_workbench()) {
                    Ok(workbench) => handle_command(any_handle, &workbench, &msg, cx).await,
                    Err(e) => Err(e),
                },
            };

            let resp = match outcome {
                Ok(result) => json!({ "ok": true, "result": result }),
                Err(error) => json!({ "ok": false, "error": error }),
            };
            let _ = reply_tx.send(resp.to_string());
        }
    })
    .detach();
}
