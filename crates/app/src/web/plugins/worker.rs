//! Dedicated Web Worker lifecycle, SharedArrayBuffer host-call channel, and CPU/wall-clock limits.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use futures::channel::oneshot;
use js_sys::{Array, Int32Array, Object, Reflect, SharedArrayBuffer, Uint8Array};
use refmd_plugins::PluginError;
use refmd_plugins::browser::{CHANNEL_DATA, CHANNEL_HEADER};
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

use super::{RENDERER_IDLE_MS, Running, WebPlugins};
use crate::shared::plugins::PluginInfo;

/// One running plugin worker.
pub(super) struct Instance {
    worker: Worker,
    state: Rc<RefCell<InstanceState>>,
    next: Cell<u32>,
    pub(super) dead: Rc<Cell<bool>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
}

#[derive(Default)]
struct InstanceState {
    loaded: Option<oneshot::Sender<Result<(), PluginError>>>,
    ready: Option<oneshot::Sender<Result<(), PluginError>>>,
    pending: Option<(u32, oneshot::Sender<Result<Value, PluginError>>)>,
    /// The CPU time left for the current request, in milliseconds, as of
    /// `resumed`.
    budget: f64,
    resumed: f64,
    timer: Option<(i32, Closure<dyn FnMut()>)>,
    /// The wall-clock deadline of the current request, host calls included.
    deadline: Option<(i32, Closure<dyn FnMut()>)>,
    /// The answer to the worker's host call, and how much of it was sent.
    answer: Vec<u8>,
    sent: usize,
    /// The documents given to the plugin in the current request.
    context: Vec<String>,
}

fn now() -> f64 {
    js_sys::Date::now()
}

pub(super) fn window() -> web_sys::Window {
    web_sys::window().expect("a window")
}

impl Instance {
    pub(super) async fn start(
        plugins: &Rc<WebPlugins>,
        info: &PluginInfo,
        module: &[u8],
    ) -> Result<Rc<Self>, PluginError> {
        let isolated = Reflect::get(&js_sys::global(), &"crossOriginIsolated".into())
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !isolated {
            return Err(PluginError::failed(
                "plugins need the page to be cross-origin isolated",
            ));
        }
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let url = crate::web::bridge::worker_url("plugin").map_err(PluginError::failed)?;
        let worker = Worker::new_with_options(&url, &options)
            .map_err(|error| PluginError::failed(format!("{error:?}")))?;
        let channel = SharedArrayBuffer::new((CHANNEL_HEADER + CHANNEL_DATA) as u32);
        let state = Rc::new(RefCell::new(InstanceState::default()));
        let dead = Rc::new(Cell::new(false));
        let (ready, started) = oneshot::channel();
        let (loaded, listening) = oneshot::channel();
        {
            let mut state = state.borrow_mut();
            state.ready = Some(ready);
            state.loaded = Some(loaded);
        }

        let on_message = {
            let (state, dead, worker, channel) =
                (state.clone(), dead.clone(), worker.clone(), channel.clone());
            let plugins = Rc::downgrade(plugins);
            let plugin = info.id.clone();
            Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
                handle(
                    &plugin,
                    &event.data(),
                    &state,
                    &dead,
                    &worker,
                    &channel,
                    &plugins,
                );
            })
        };
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        let on_error = {
            let (state, dead, worker) = (state.clone(), dead.clone(), worker.clone());
            Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
                if let Ok(err_event) = event.clone().dyn_into::<web_sys::Event>() {
                    err_event.prevent_default();
                }
                let detail = field(&event, "message")
                    .as_string()
                    .map(|m| m.trim().to_owned())
                    .filter(|m| !m.is_empty());
                let message = match detail {
                    Some(detail) => format!("the plugin worker failed: {detail}"),
                    None => "the plugin worker failed".to_owned(),
                };
                dead.set(true);
                disarm(&state);
                clear_deadline(&state);
                worker.terminate();
                let (loaded, ready, pending) = {
                    let mut state = state.borrow_mut();
                    (
                        state.loaded.take(),
                        state.ready.take(),
                        state.pending.take(),
                    )
                };
                if let Some(loaded) = loaded {
                    let _ = loaded.send(Err(PluginError::failed(message.clone())));
                }
                if let Some(ready) = ready {
                    let _ = ready.send(Err(PluginError::failed(message.clone())));
                }
                if let Some((_, sender)) = pending {
                    let _ = sender.send(Err(PluginError::failed(message)));
                }
            })
        };
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        // The worker listens once its module has loaded (bounded by a startup
        // timeout so a broken or hanging worker never blocks forever).
        const START_TIMEOUT_MS: i32 = 10_000;
        match await_with_timeout(listening, START_TIMEOUT_MS).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                worker.set_onmessage(None);
                worker.set_onerror(None);
                worker.terminate();
                return Err(error);
            }
            Ok(Err(_)) => {
                worker.set_onmessage(None);
                worker.set_onerror(None);
                worker.terminate();
                return Err(PluginError::failed("the plugin worker did not start"));
            }
            Err(()) => {
                worker.set_onmessage(None);
                worker.set_onerror(None);
                worker.terminate();
                return Err(PluginError::limit(
                    "the plugin worker took too long to load",
                ));
            }
        }

        let message = Object::new();
        let set = |name: &str, value: &JsValue| {
            let _ = Reflect::set(&message, &JsValue::from_str(name), value);
        };
        set("kind", &"start".into());
        set("plugin", &info.id.as_str().into());
        set(
            "grants",
            &info
                .grants
                .0
                .iter()
                .map(|grant| JsValue::from(String::from(grant.clone())))
                .collect::<Array>(),
        );
        let module_buf = Uint8Array::from(module).buffer();
        set("module", &module_buf);
        set("channel", &channel);
        let transfer = Array::of1(&module_buf);
        worker
            .post_message_with_transfer(&message, &transfer)
            .map_err(|error| PluginError::failed(format!("{error:?}")))?;
        let started = match await_with_timeout(started, START_TIMEOUT_MS).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err(PluginError::failed("the plugin worker stopped")),
            Err(()) => Err(PluginError::limit("the plugin took too long to initialize")),
        };
        if let Err(error) = started {
            worker.set_onmessage(None);
            worker.set_onerror(None);
            worker.terminate();
            return Err(error);
        }
        Ok(Rc::new(Self {
            worker,
            state,
            next: Cell::new(0),
            dead,
            _on_message: on_message,
            _on_error: on_error,
        }))
    }

    pub(super) async fn request(
        &self,
        method: &str,
        params: &Value,
        documents: &[String],
        limit: f64,
    ) -> Result<Value, PluginError> {
        if self.dead.get() {
            return Err(PluginError::failed("the plugin stopped"));
        }
        let id = self.next.get() + 1;
        self.next.set(id);
        let (sender, receiver) = oneshot::channel();
        {
            let mut state = self.state.borrow_mut();
            state.pending = Some((id, sender));
            state.budget = limit;
            state.context = documents.to_vec();
        }
        let message = Object::new();
        let _ = Reflect::set(&message, &"kind".into(), &"request".into());
        let _ = Reflect::set(&message, &"id".into(), &id.into());
        let _ = Reflect::set(
            &message,
            &"request".into(),
            &json!({ "method": method, "params": params })
                .to_string()
                .into(),
        );
        let _ = Reflect::set(
            &message,
            &"documents".into(),
            &documents
                .iter()
                .map(|document| JsValue::from_str(document))
                .collect::<Array>(),
        );
        self.worker
            .post_message(&message)
            .map_err(|error| PluginError::failed(format!("{error:?}")))?;
        arm(&self.state, &self.dead, &self.worker);
        set_deadline(&self.state, &self.dead, &self.worker);
        let result = receiver
            .await
            .unwrap_or_else(|_| Err(PluginError::failed("the plugin stopped")));
        if let Some((handle, _)) = self.state.borrow_mut().deadline.take() {
            window().clear_timeout_with_handle(handle);
        }
        result
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        disarm(&self.state);
        clear_deadline(&self.state);
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.terminate();
    }
}

/// Awaits `receiver`, returning `Err(())` if `timeout_ms` elapses first.
/// Uses a `Drop` guard so the JS `setTimeout` handle is cleared even if the
/// future is dropped mid-await.
async fn await_with_timeout<T>(
    receiver: oneshot::Receiver<T>,
    timeout_ms: i32,
) -> Result<Result<T, oneshot::Canceled>, ()> {
    use futures::future::{Either, select};
    struct TimeoutGuard {
        handle: i32,
        _closure: Closure<dyn FnMut()>,
    }
    impl Drop for TimeoutGuard {
        fn drop(&mut self) {
            window().clear_timeout_with_handle(self.handle);
        }
    }
    let (tx, rx) = oneshot::channel::<()>();
    let tx = Rc::new(RefCell::new(Some(tx)));
    let on_timeout = {
        let tx = tx.clone();
        Closure::<dyn FnMut()>::new(move || {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(());
            }
        })
    };
    let handle = window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            on_timeout.as_ref().unchecked_ref(),
            timeout_ms,
        )
        .unwrap_or_default();
    let _guard = TimeoutGuard {
        handle,
        _closure: on_timeout,
    };
    match select(receiver, rx).await {
        Either::Left((value, _)) => Ok(value),
        Either::Right((_, _)) => Err(()),
    }
}

/// Starts or resumes the CPU time limit of the current request.
fn arm(state: &Rc<RefCell<InstanceState>>, dead: &Rc<Cell<bool>>, worker: &Worker) {
    let budget = {
        let mut state = state.borrow_mut();
        state.resumed = now();
        state.budget
    };
    let expired = {
        let (state, dead, worker) = (state.clone(), dead.clone(), worker.clone());
        Closure::<dyn FnMut()>::new(move || {
            // The plugin ran out of CPU time: its worker is discarded, and a
            // new one starts for the next request (section 2.6).
            dead.set(true);
            worker.terminate();
            let pending = state.borrow_mut().pending.take();
            if let Some((_, sender)) = pending {
                let _ = sender.send(Err(PluginError::limit("CPU time limit")));
            }
        })
    };
    let handle = window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            expired.as_ref().unchecked_ref(),
            budget.ceil().max(1.) as i32,
        )
        .unwrap_or_default();
    disarm(state);
    state.borrow_mut().timer = Some((handle, expired));
}

/// Ends the current request after a minute of wall-clock time, however its
/// time was spent, discarding the worker (section 6).
fn set_deadline(state: &Rc<RefCell<InstanceState>>, dead: &Rc<Cell<bool>>, worker: &Worker) {
    let expired = {
        let (state, dead, worker) = (state.clone(), dead.clone(), worker.clone());
        Closure::<dyn FnMut()>::new(move || {
            dead.set(true);
            worker.terminate();
            disarm(&state);
            let pending = state.borrow_mut().pending.take();
            if let Some((_, sender)) = pending {
                let _ = sender.send(Err(PluginError::limit(
                    "the request ran longer than a minute",
                )));
            }
        })
    };
    let handle = window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            expired.as_ref().unchecked_ref(),
            refmd_plugins::browser::REQUEST_DEADLINE as i32,
        )
        .unwrap_or_default();
    state.borrow_mut().deadline = Some((handle, expired));
}

/// Pauses the CPU time limit, keeping what is left of it.
fn disarm(state: &Rc<RefCell<InstanceState>>) {
    let mut state = state.borrow_mut();
    if let Some((handle, _)) = state.timer.take() {
        window().clear_timeout_with_handle(handle);
        let elapsed = now() - state.resumed;
        state.budget = (state.budget - elapsed).max(0.);
    }
}

/// Clears the wall-clock deadline timer of the current request, if armed.
fn clear_deadline(state: &Rc<RefCell<InstanceState>>) {
    if let Some((handle, _)) = state.borrow_mut().deadline.take() {
        window().clear_timeout_with_handle(handle);
    }
}

fn field(object: &JsValue, name: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn handle(
    plugin: &str,
    data: &JsValue,
    state: &Rc<RefCell<InstanceState>>,
    dead: &Rc<Cell<bool>>,
    worker: &Worker,
    channel: &SharedArrayBuffer,
    plugins: &Weak<WebPlugins>,
) {
    match field(data, "kind").as_string().as_deref() {
        Some("loaded") => {
            if let Some(loaded) = state.borrow_mut().loaded.take() {
                let _ = loaded.send(Ok(()));
            }
        }
        Some("ready") => {
            if let Some(ready) = state.borrow_mut().ready.take() {
                let _ = ready.send(Ok(()));
            }
        }
        Some("failed") => {
            let message = field(data, "message").as_string().unwrap_or_default();
            if let Some(ready) = state.borrow_mut().ready.take() {
                let _ = ready.send(Err(PluginError::invalid(message)));
            }
        }
        Some("response") => {
            disarm(state);
            let response = field(data, "response").as_string().unwrap_or_default();
            let pending = state.borrow_mut().pending.take();
            if let Some((_, sender)) = pending {
                let _ = sender.send(parse_response(&response));
            }
        }
        Some("crashed") => {
            disarm(state);
            dead.set(true);
            worker.terminate();
            let message = field(data, "message").as_string().unwrap_or_default();
            let pending = state.borrow_mut().pending.take();
            if let Some((_, sender)) = pending {
                let _ = sender.send(Err(PluginError::failed(message)));
            }
        }
        Some("paused") => disarm(state),
        Some("logs") => {
            let Some(plugins) = plugins.upgrade() else {
                return;
            };
            if let Some(raw) = field(data, "entries").as_string()
                && let Ok(items) = serde_json::from_str::<Vec<Value>>(&raw)
            {
                let entries: Vec<refmd_plugins::wasi::LogEntry> = items
                    .into_iter()
                    .filter_map(|item| {
                        let stream = match item["stream"].as_str() {
                            Some("stdout") => refmd_plugins::wasi::LogStream::Stdout,
                            Some("stderr") => refmd_plugins::wasi::LogStream::Stderr,
                            _ => return None,
                        };
                        let message = item["message"].as_str()?.to_owned();
                        Some(refmd_plugins::wasi::LogEntry { stream, message })
                    })
                    .collect();
                plugins.push_logs(plugin, entries);
            }
        }
        Some("resumed") => {
            if state.borrow().pending.is_some() {
                arm(state, dead, worker);
            }
        }
        Some("host") => {
            let call: Value = field(data, "call")
                .as_string()
                .and_then(|call| serde_json::from_str(&call).ok())
                .unwrap_or(Value::Null);
            let Some(plugins) = plugins.upgrade() else {
                return;
            };
            let (state, channel, plugin) = (state.clone(), channel.clone(), plugin.to_owned());
            let context = state.borrow().context.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let answer = plugins.host_call(plugin, context, call).await;
                {
                    let mut state = state.borrow_mut();
                    state.answer = answer.into_bytes();
                    state.sent = 0;
                }
                write_part(&state, &channel);
            });
        }
        Some("more") => write_part(state, channel),
        _ => {}
    }
}

/// Writes the next part of the host call's answer to the channel and wakes
/// the worker.
fn write_part(state: &Rc<RefCell<InstanceState>>, channel: &SharedArrayBuffer) {
    let mut state = state.borrow_mut();
    let total = state.answer.len();
    let start = state.sent.min(total);
    let end = (start + CHANNEL_DATA).min(total);
    let header = Int32Array::new_with_byte_offset_and_length(channel, 0, 3);
    let data = Uint8Array::new_with_byte_offset_and_length(
        channel,
        CHANNEL_HEADER as u32,
        CHANNEL_DATA as u32,
    );
    data.subarray(0, (end - start) as u32)
        .copy_from(&state.answer[start..end]);
    state.sent = end;
    let _ = js_sys::Atomics::store(&header, 1, total as i32);
    let _ = js_sys::Atomics::store(&header, 2, (end - start) as i32);
    let _ = js_sys::Atomics::store(&header, 0, 1);
    let _ = js_sys::Atomics::notify(&header, 0);
}

fn parse_response(response: &str) -> Result<Value, PluginError> {
    let response: Value =
        serde_json::from_str(response).map_err(|error| PluginError::invalid(error.to_string()))?;
    if let Some(result) = response.get("result") {
        return Ok(result.clone());
    }
    let message = response["error"]["message"]
        .as_str()
        .unwrap_or("no result or error")
        .to_owned();
    Err(PluginError::failed(message))
}

/// Terminates a stateless renderer plugin's worker after [`RENDERER_IDLE_MS`]
/// of inactivity so the browser reclaims its V8 isolate and WASM linear memory.
pub(super) fn schedule_idle_terminate(running: Weak<Running>, ticket: u64) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let callback = Closure::once_into_js(move || {
        let Some(running) = running.upgrade() else {
            return;
        };
        if running.activity.get() != ticket {
            return;
        }
        if running.busy.try_lock().is_some() {
            // Dropping the `Rc<Instance>` calls `worker.terminate()`.
            running.instance.borrow_mut().take();
        }
    });
    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
        callback.unchecked_ref(),
        RENDERER_IDLE_MS,
    );
}
