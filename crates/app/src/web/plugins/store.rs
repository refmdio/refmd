//! Browser-persisted plugin store and cross-tab background task coordination.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use js_sys::{Object, Reflect};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use super::{Running, Shared};
use crate::shared::plugins::manager::PluginStore;

/// Local-storage key touched whenever plugin state is persisted so other
/// open browser tabs immediately reload plugin state from the engine worker.
pub(in super::super) const PLUGIN_SYNC_KEY: &str = "refmd.sync.plugins";

/// The web client keeps plugins in its engine worker's device settings, and
/// runs each in a worker of its own.
pub(super) struct WebStore {
    bridge: Shared<Option<Rc<crate::web::bridge::Bridge>>>,
    running: Shared<HashMap<String, Rc<Running>>>,
    client_calls: crate::shared::plugins::client::ClientCalls,
}

impl WebStore {
    pub(super) fn new(
        bridge: Shared<Option<Rc<crate::web::bridge::Bridge>>>,
        running: Shared<HashMap<String, Rc<Running>>>,
        client_calls: crate::shared::plugins::client::ClientCalls,
    ) -> Self {
        Self {
            bridge,
            running,
            client_calls,
        }
    }

    fn send(&self, call: refmd_model::Call, notify_tabs: bool) {
        if let Some(bridge) = self.bridge.borrow().clone() {
            let reply = bridge.call(call);
            wasm_bindgen_futures::spawn_local(async move {
                match reply.await {
                    Ok(_) if notify_tabs => notify_other_tabs_plugin_changed(),
                    Ok(_) => {}
                    Err(error) => {
                        web_sys::console::warn_1(
                            &format!("couldn't keep a plugin: {error}").into(),
                        );
                    }
                }
            });
        }
    }
}

impl PluginStore for WebStore {
    fn write(&self, name: &str, value: Option<&[u8]>) {
        self.send(
            refmd_model::Call::SetPluginSetting {
                name: name.to_owned(),
                value: value.map(refmd_model::encode_bytes),
            },
            true,
        );
    }

    fn delete_secrets(&self, plugin: &str) {
        self.send(
            refmd_model::Call::DeletePluginSecrets {
                plugin: plugin.to_owned(),
            },
            true,
        );
    }

    fn stop(&self, plugin: &str) {
        self.client_calls.cancel_plugin_streams(plugin);
        // Dropping the instance terminates its worker.
        self.running.borrow_mut().remove(plugin);
    }
}

fn notify_other_tabs_plugin_changed() {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(PLUGIN_SYNC_KEY, &js_sys::Date::now().to_string());
    }
}

fn task_last_run_key(plugin: &str, task: &str) -> String {
    format!("refmd.plugin_task_run.{plugin}.{task}")
}

pub(super) fn task_recently_ran_in_any_tab(
    plugin: &str,
    task: &str,
    interval_ms: f64,
    now_ms: f64,
) -> bool {
    let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else {
        return false;
    };
    let Ok(Some(raw)) = storage.get_item(&task_last_run_key(plugin, task)) else {
        return false;
    };
    let Ok(last_ms) = raw.parse::<f64>() else {
        return false;
    };
    now_ms >= last_ms && (now_ms - last_ms) < interval_ms * 0.9
}

pub(super) fn record_task_ran(plugin: &str, task: &str, now_ms: f64) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(&task_last_run_key(plugin, task), &now_ms.to_string());
    }
}

pub(super) fn clear_task_run_timestamps() {
    let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) else {
        return;
    };
    let len = storage.length().unwrap_or(0);
    let mut keys = Vec::new();
    for i in 0..len {
        if let Ok(Some(k)) = storage.key(i)
            && k.starts_with("refmd.plugin_task_run.")
        {
            keys.push(k);
        }
    }
    for k in keys {
        let _ = storage.remove_item(&k);
    }
}

/// Runs `work` exclusively across all tabs of this origin using the Web Locks
/// API (`navigator.locks.request(name, { ifAvailable: true }, ...)`) when
/// available; if another tab already holds the lock, skips `work`.
///
/// The JS callback cleans itself up inside a shared `Rc<RefCell<Option<Closure>>>`
/// so cancelling the Rust future (e.g. on sign-out) never drops a Closure while
/// LockManager still holds a reference to it.
pub(super) async fn run_under_web_lock<F>(name: &str, work: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    let locks = web_sys::window()
        .and_then(|w| Reflect::get(&w.navigator(), &JsValue::from_str("locks")).ok())
        .filter(|v| !v.is_undefined() && !v.is_null());
    let Some(locks) = locks else {
        work.await;
        return;
    };
    let Ok(request_fn) = Reflect::get(&locks, &JsValue::from_str("request"))
        .and_then(|v| v.dyn_into::<js_sys::Function>())
    else {
        work.await;
        return;
    };
    let options = Object::new();
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("ifAvailable"),
        &JsValue::from_bool(true),
    );
    type LockCallbackSlot = Rc<RefCell<Option<Closure<dyn FnMut(JsValue) -> JsValue>>>>;
    let work_cell = Rc::new(RefCell::new(Some(work)));
    let cb_work = work_cell.clone();
    let holder: LockCallbackSlot = Rc::new(RefCell::new(None));
    let holder_for_cb = holder.clone();
    let callback = Closure::<dyn FnMut(JsValue) -> JsValue>::new(move |lock: JsValue| -> JsValue {
        // Defer dropping this Closure until after returning to JS.
        let self_drop = holder_for_cb.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = self_drop.borrow_mut().take();
        });
        if lock.is_null() || lock.is_undefined() {
            return JsValue::UNDEFINED;
        }
        if let Some(fut) = cb_work.borrow_mut().take() {
            wasm_bindgen_futures::future_to_promise(async move {
                fut.await;
                Ok(JsValue::UNDEFINED)
            })
            .into()
        } else {
            JsValue::UNDEFINED
        }
    });
    let js_fn: JsValue = callback.as_ref().clone();
    *holder.borrow_mut() = Some(callback);
    let promise = request_fn.call3(&locks, &JsValue::from_str(name), &options.into(), &js_fn);
    if let Ok(p) = promise
        && let Ok(p) = p.dyn_into::<js_sys::Promise>()
    {
        let _ = wasm_bindgen_futures::JsFuture::from(p).await;
    } else {
        let _ = holder.borrow_mut().take();
    }
}
