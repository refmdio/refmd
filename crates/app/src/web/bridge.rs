//! The user interface's connection to the engine worker (docs/storage.md,
//! section 3): requests answered by the worker, and the worker's reports of
//! the connection state and changes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::{mpsc, oneshot};
use refmd_web_api::{Call, Reply, Request, Status, WorkerMessage};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

/// The name of the engine worker in the build configuration.
const WORKER: &str = "store";
const BUS_CHANNEL: &str = "refmd-store-bus";
const TAB_CHANNEL_PREFIX: &str = "refmd-store-tab:";
const TAB_CLOSE_LOCK_PREFIX: &str = "refmd-tab-close:";

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BusMessage {
    LeaderHere {
        leader: String,
    },
    TabHere {
        tab: String,
    },
    Event {
        message: WorkerMessage,
    },
    EventExcept {
        exclude: String,
        message: WorkerMessage,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TabMessage {
    Connected { leader: String, status: Status },
    Response { message: WorkerMessage },
}

fn open_broadcast_channel(name: &str) -> Result<JsValue, String> {
    let constructor: js_sys::Function =
        js_sys::Reflect::get(&js_sys::global(), &"BroadcastChannel".into())
            .map_err(|e| format!("{e:?}"))?
            .dyn_into()
            .map_err(|_| "BroadcastChannel is not available".to_owned())?;
    js_sys::Reflect::construct(&constructor, &js_sys::Array::of1(&name.into()))
        .map_err(|e| format!("{e:?}"))
}

fn post_broadcast_channel(channel: &JsValue, text: &str) {
    if let Ok(post) = js_sys::Reflect::get(channel, &"postMessage".into())
        && let Ok(post) = post.dyn_into::<js_sys::Function>()
    {
        let _ = post.call1(channel, &JsValue::from_str(text));
    }
}

fn close_broadcast_channel(channel: &JsValue) {
    if let Ok(close) = js_sys::Reflect::get(channel, &"close".into())
        && let Ok(close) = close.dyn_into::<js_sys::Function>()
    {
        let _ = close.call0(channel);
    }
}

fn random_tab_id() -> String {
    if let Some(window) = web_sys::window()
        && let Ok(crypto) = js_sys::Reflect::get(&window, &"crypto".into())
        && let Ok(random_uuid) = js_sys::Reflect::get(&crypto, &"randomUUID".into())
        && let Ok(func) = random_uuid.dyn_into::<js_sys::Function>()
        && let Ok(val) = func.call0(&crypto)
        && let Some(uuid) = val.as_string()
    {
        return uuid;
    }
    let now = js_sys::Date::now() as u64;
    let rand = (js_sys::Math::random() * 1e15) as u64;
    format!("tab-{now:x}-{rand:x}")
}

fn acquire_tab_close_lock(
    tab_id: &str,
    on_acquired: impl FnOnce() + 'static,
) -> Rc<RefCell<Option<js_sys::Function>>> {
    let release_slot: Rc<RefCell<Option<js_sys::Function>>> = Rc::new(RefCell::new(None));
    let Some(window) = web_sys::window() else {
        on_acquired();
        return release_slot;
    };
    let Ok(locks) = js_sys::Reflect::get(&window.navigator(), &"locks".into()) else {
        on_acquired();
        return release_slot;
    };
    let Ok(request) = js_sys::Reflect::get(&locks, &"request".into())
        .and_then(|f| f.dyn_into::<js_sys::Function>())
    else {
        on_acquired();
        return release_slot;
    };
    let lock_name = format!("{TAB_CLOSE_LOCK_PREFIX}{tab_id}");
    let slot = release_slot.clone();
    let callback = Closure::once_into_js(move |_lock: JsValue| -> JsValue {
        let holder = js_sys::Promise::new(&mut |resolve, _| {
            *slot.borrow_mut() = Some(resolve);
        });
        on_acquired();
        holder.into()
    });
    let _ = request.call2(&locks, &JsValue::from_str(&lock_name), &callback);
    release_slot
}

fn worker_error_closure(
    error_state: Rc<Shared>,
    only_before_ready: bool,
) -> Closure<dyn FnMut(JsValue)> {
    Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
        let message = js_sys::Reflect::get(&event, &JsValue::from_str("message"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        let reason = if message.is_empty() {
            "the engine worker failed".to_owned()
        } else {
            format!("the engine worker failed: {message}")
        };
        if !only_before_ready || !error_state.ready.get() {
            error_state.queued.borrow_mut().clear();
            if only_before_ready {
                error_state.in_flight.borrow_mut().clear();
            }
            for (_, sender) in error_state.pending.borrow_mut().drain() {
                let _ = sender.send(Err(reason.clone()));
            }
        }
    })
}

#[derive(Default)]
struct Shared {
    pending: RefCell<HashMap<u32, oneshot::Sender<Result<Reply, String>>>>,
    /// Serialized `Request` strings currently in flight to the leader, so they
    /// can be transparently re-sent if the leader tab closes mid-call.
    in_flight: RefCell<HashMap<u32, String>>,
    ready: Cell<bool>,
    lock_acquired: Cell<bool>,
    connected_leader: RefCell<Option<String>>,
    /// Requests written before the worker or leader listened.
    queued: RefCell<Vec<(u32, String)>>,
    events: RefCell<Option<mpsc::UnboundedSender<WorkerMessage>>>,
    worker_ready: Cell<bool>,
    signed_out: Cell<bool>,
    dropped: Cell<bool>,
}

/// The engine worker of the page (multi-tab leader/follower proxy or direct
/// dedicated worker for guest share links).
pub struct Bridge {
    worker: Worker,
    shared: Rc<Shared>,
    next_id: Cell<u32>,
    events: RefCell<Option<mpsc::UnboundedReceiver<WorkerMessage>>>,
    tab_channel: Option<JsValue>,
    bus_channel: Option<JsValue>,
    tab_close_release: Option<Rc<RefCell<Option<js_sys::Function>>>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
    _on_bus: Option<Closure<dyn FnMut(JsValue)>>,
    _on_tab: Option<Closure<dyn FnMut(JsValue)>>,
    _network: Vec<Closure<dyn FnMut()>>,
    _pagehide: Closure<dyn FnMut(web_sys::Event)>,
}

/// The URL of a worker built with the application.
pub(super) fn worker_url(name: &str) -> Result<String, String> {
    let workers = js_sys::Reflect::get(
        &js_sys::global(),
        &js_sys::Symbol::for_("rekindle.workers").into(),
    )
    .ok()
    .filter(|workers| workers.is_object())
    .ok_or("the application was built without its workers")?;
    js_sys::Reflect::get(&workers, &JsValue::from_str(name))
        .ok()
        .and_then(|url| url.as_string())
        .ok_or_else(|| format!("the application was built without the {name} worker"))
}

impl Bridge {
    /// Starts the multi-tab leader/follower bridge: spawns a local store worker
    /// as a leader candidate (Web Locks) and routes all RPCs over
    /// `BroadcastChannel` to whichever tab currently holds the leader lock.
    pub fn start() -> Result<Rc<Self>, String> {
        let Ok(bus) = open_broadcast_channel(BUS_CHANNEL) else {
            return Self::start_direct();
        };
        let tab_id = random_tab_id();
        let Ok(tab_ch) = open_broadcast_channel(&format!("{TAB_CHANNEL_PREFIX}{tab_id}")) else {
            close_broadcast_channel(&bus);
            return Self::start_direct();
        };
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options(&worker_url(WORKER)?, &options)
            .map_err(|error| format!("{error:?}"))?;
        let shared = Rc::new(Shared::default());
        let (sender, receiver) = mpsc::unbounded();
        *shared.events.borrow_mut() = Some(sender);

        // Once our local worker reports Ready, tell it to enter the Web Locks
        // leader election (the current leader keeps running until closed).
        let worker_for_ready = worker.clone();
        let ready_state = shared.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let Some(message) = event
                .data()
                .as_string()
                .and_then(|text| serde_json::from_str::<WorkerMessage>(&text).ok())
            else {
                return;
            };
            if matches!(message, WorkerMessage::Ready) {
                ready_state.worker_ready.set(true);
                if !ready_state.dropped.get() && !ready_state.signed_out.get() {
                    let _ = worker_for_ready
                        .post_message(&JsValue::from_str(r#"{"__refmd_control":"elect_leader"}"#));
                }
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let on_error = worker_error_closure(shared.clone(), true);
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));

        let send_tab_here = {
            let bus = bus.clone();
            let tab_id = tab_id.clone();
            Rc::new(move || {
                if let Ok(text) = serde_json::to_string(&BusMessage::TabHere {
                    tab: tab_id.clone(),
                }) {
                    post_broadcast_channel(&bus, &text);
                }
            })
        };

        // Shared bus: leader announcements + broadcasted engine events.
        let bus_state = shared.clone();
        let bus_tab_id = tab_id.clone();
        let bus_register = send_tab_here.clone();
        let worker_for_bus = worker.clone();
        let handle_bus_sign_out = move |state: &Rc<Shared>, candidate_worker: &Worker| {
            state.signed_out.set(true);
            state.ready.set(false);
            state.queued.borrow_mut().clear();
            // Cancel any non-leader candidate worker in this tab so it never
            // acquires `"refmd-store"` and re-opens the store during sign-out
            // or account switch. The active leader worker ignores this control
            // message so it can finish delivering the RPC reply and hold the
            // lock until its owning bridge shuts down.
            if state.worker_ready.get() {
                let _ = candidate_worker.post_message(&JsValue::from_str(
                    r#"{"__refmd_control":"cancel_candidate"}"#,
                ));
            } else {
                candidate_worker.terminate();
            }
        };
        let on_bus = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            let Some(text) = js_sys::Reflect::get(&event, &"data".into())
                .ok()
                .and_then(|v| v.as_string())
            else {
                return;
            };
            let Ok(msg) = serde_json::from_str::<BusMessage>(&text) else {
                return;
            };
            match msg {
                BusMessage::LeaderHere { leader } => {
                    if bus_state.signed_out.get() || bus_state.dropped.get() {
                        return;
                    }
                    let changed = bus_state.connected_leader.borrow().as_deref() != Some(&leader);
                    if changed {
                        bus_state.ready.set(false);
                        // Re-queue any in-flight RPCs so they transparently
                        // run on the newly elected leader.
                        let mut queued = bus_state.queued.borrow_mut();
                        for (id, req) in bus_state.in_flight.borrow_mut().drain() {
                            queued.push((id, req));
                        }
                        drop(queued);
                        if bus_state.lock_acquired.get() {
                            bus_register();
                        }
                    }
                }
                BusMessage::Event { message } => {
                    if matches!(
                        message,
                        WorkerMessage::Status {
                            status: Status::SignedOut
                        }
                    ) {
                        handle_bus_sign_out(&bus_state, &worker_for_bus);
                    }
                    if let Some(events) = bus_state.events.borrow().as_ref() {
                        let _ = events.unbounded_send(message);
                    }
                }
                BusMessage::EventExcept { exclude, message } => {
                    if exclude != bus_tab_id {
                        if matches!(
                            message,
                            WorkerMessage::Status {
                                status: Status::SignedOut
                            }
                        ) {
                            handle_bus_sign_out(&bus_state, &worker_for_bus);
                        }
                        if let Some(events) = bus_state.events.borrow().as_ref() {
                            let _ = events.unbounded_send(message);
                        }
                    }
                }
                BusMessage::TabHere { .. } => {}
            }
        });
        let _ = js_sys::Reflect::set(&bus, &"onmessage".into(), on_bus.as_ref());

        // Per-tab channel: connection handshake + RPC responses.
        let tab_state = shared.clone();
        let tab_ch_for_flush = tab_ch.clone();
        let on_tab = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            let Some(text) = js_sys::Reflect::get(&event, &"data".into())
                .ok()
                .and_then(|v| v.as_string())
            else {
                return;
            };
            let Ok(msg) = serde_json::from_str::<TabMessage>(&text) else {
                return;
            };
            match msg {
                TabMessage::Connected { leader, status } => {
                    *tab_state.connected_leader.borrow_mut() = Some(leader);
                    tab_state.ready.set(true);
                    let mut in_flight = tab_state.in_flight.borrow_mut();
                    for (id, req) in tab_state.queued.borrow_mut().drain(..) {
                        in_flight.insert(id, req.clone());
                        post_broadcast_channel(&tab_ch_for_flush, &req);
                    }
                    drop(in_flight);
                    if let Some(events) = tab_state.events.borrow().as_ref() {
                        let _ = events.unbounded_send(WorkerMessage::Status { status });
                    }
                }
                TabMessage::Response {
                    message: WorkerMessage::Response { id, result },
                } => {
                    tab_state.in_flight.borrow_mut().remove(&id);
                    if let Some(sender) = tab_state.pending.borrow_mut().remove(&id) {
                        let _ = sender.send(result);
                    }
                }
                TabMessage::Response { .. } => {}
            }
        });
        let _ = js_sys::Reflect::set(&tab_ch, &"onmessage".into(), on_tab.as_ref());

        // Acquire the tab-close liveness lock FIRST so the leader's
        // `watch_tab_close` can never grab it before this tab holds it, and
        // only then announce `TabHere` until a leader replies with `Connected`.
        let poll_state = shared.clone();
        let poll_register = send_tab_here.clone();
        let tab_close_release = acquire_tab_close_lock(&tab_id, move || {
            if poll_state.dropped.get() {
                return;
            }
            poll_state.lock_acquired.set(true);
            poll_register();
            wasm_bindgen_futures::spawn_local(async move {
                let mut attempt = 0u32;
                loop {
                    let timeout_ms = if attempt < 40 { 50 } else { 200 };
                    attempt = attempt.saturating_add(1);
                    let delay = js_sys::Promise::new(&mut |resolve, _| {
                        if let Some(window) = web_sys::window() {
                            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
                                &resolve, timeout_ms,
                            );
                        } else {
                            let _ = resolve.call0(&JsValue::NULL);
                        }
                    });
                    let _ = wasm_bindgen_futures::JsFuture::from(delay).await;
                    if poll_state.dropped.get()
                        || poll_state.ready.get()
                        || poll_state.signed_out.get()
                    {
                        break;
                    }
                    poll_register();
                }
            });
        });

        let bridge = Rc::new_cyclic(|this: &std::rc::Weak<Self>| {
            let network = Self::install_network_listeners(this);
            let pagehide = Self::install_pagehide_listener(this);
            Self {
                worker,
                shared,
                next_id: Cell::new(1),
                events: RefCell::new(Some(receiver)),
                tab_channel: Some(tab_ch),
                bus_channel: Some(bus),
                tab_close_release: Some(tab_close_release),
                _on_message: on_message,
                _on_error: on_error,
                _on_bus: Some(on_bus),
                _on_tab: Some(on_tab),
                _network: network,
                _pagehide: pagehide,
            }
        });
        if let Some(window) = web_sys::window() {
            drop(bridge.call(Call::Network {
                online: window.navigator().on_line(),
            }));
        }
        Ok(bridge)
    }

    /// Starts a direct dedicated-worker bridge (used for guest share links and
    /// environments without `BroadcastChannel`).
    pub fn start_direct() -> Result<Rc<Self>, String> {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options(&worker_url(WORKER)?, &options)
            .map_err(|error| format!("{error:?}"))?;
        let shared = Rc::new(Shared::default());
        let (sender, receiver) = mpsc::unbounded();
        *shared.events.borrow_mut() = Some(sender);

        let state = shared.clone();
        let target = worker.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            let Some(message) = event
                .data()
                .as_string()
                .and_then(|text| serde_json::from_str::<WorkerMessage>(&text).ok())
            else {
                return;
            };
            match message {
                WorkerMessage::Ready => {
                    state.worker_ready.set(true);
                    if !state.dropped.get() {
                        state.ready.set(true);
                        for (_, request) in state.queued.borrow_mut().drain(..) {
                            let _ = target.post_message(&JsValue::from_str(&request));
                        }
                    }
                }
                WorkerMessage::Response { id, result } => {
                    if let Some(sender) = state.pending.borrow_mut().remove(&id) {
                        let _ = sender.send(result);
                    }
                }
                other => {
                    if let Some(events) = state.events.borrow().as_ref() {
                        let _ = events.unbounded_send(other);
                    }
                }
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        let on_error = worker_error_closure(shared.clone(), false);
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        let bridge = Rc::new_cyclic(|this: &std::rc::Weak<Self>| {
            let network = Self::install_network_listeners(this);
            let pagehide = Self::install_pagehide_listener(this);
            Self {
                worker,
                shared,
                next_id: Cell::new(1),
                events: RefCell::new(Some(receiver)),
                tab_channel: None,
                bus_channel: None,
                tab_close_release: None,
                _on_message: on_message,
                _on_error: on_error,
                _on_bus: None,
                _on_tab: None,
                _network: network,
                _pagehide: pagehide,
            }
        });
        if let Some(window) = web_sys::window() {
            drop(bridge.call(Call::Network {
                online: window.navigator().on_line(),
            }));
        }
        Ok(bridge)
    }

    fn install_network_listeners(this: &std::rc::Weak<Self>) -> Vec<Closure<dyn FnMut()>> {
        let network = [true, false]
            .map(|online| {
                let this = this.clone();
                Closure::<dyn FnMut()>::new(move || {
                    if let Some(bridge) = this.upgrade() {
                        drop(bridge.call(Call::Network { online }));
                    }
                })
            })
            .into_iter()
            .collect::<Vec<_>>();
        if let Some(window) = web_sys::window() {
            let _ = window
                .add_event_listener_with_callback("online", network[0].as_ref().unchecked_ref());
            let _ = window
                .add_event_listener_with_callback("offline", network[1].as_ref().unchecked_ref());
        }
        network
    }

    fn install_pagehide_listener(this: &std::rc::Weak<Self>) -> Closure<dyn FnMut(web_sys::Event)> {
        let this = this.clone();
        let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            if let Some(bridge) = this.upgrade() {
                bridge.shutdown();
            }
        });
        if let Some(window) = web_sys::window() {
            let _ = window
                .add_event_listener_with_callback("pagehide", closure.as_ref().unchecked_ref());
        }
        closure
    }

    /// Whether this bridge has been shut down (for example on `"pagehide"`).
    pub fn is_shutdown(&self) -> bool {
        self.shared.dropped.get()
    }

    /// Immediately releases tab locks, closes `BroadcastChannel`s, fails
    /// in-flight RPCs, and asks the dedicated store worker to drop its SQLite
    /// session, pause OPFS sync access handles, release the `"refmd-store"`
    /// Web Lock, and close itself.
    ///
    /// Called on browser `"pagehide"` (since Rust `Drop` never runs on `F5` /
    /// `Cmd+R` reload) as well as during `Bridge::drop`.
    pub fn shutdown(&self) {
        if self.shared.dropped.replace(true) {
            return;
        }
        if let Some(release) = &self.tab_close_release
            && let Some(func) = release.borrow_mut().take()
        {
            let _ = func.call0(&JsValue::NULL);
        }
        if let Some(tab_ch) = &self.tab_channel {
            let _ = js_sys::Reflect::set(tab_ch, &"onmessage".into(), &JsValue::NULL);
            close_broadcast_channel(tab_ch);
        }
        if let Some(bus) = &self.bus_channel {
            let _ = js_sys::Reflect::set(bus, &"onmessage".into(), &JsValue::NULL);
            close_broadcast_channel(bus);
        }
        self.shared.queued.borrow_mut().clear();
        self.shared.in_flight.borrow_mut().clear();
        for (_, sender) in self.shared.pending.borrow_mut().drain() {
            let _ = sender.send(Err("the engine stopped".to_owned()));
        }
        let _ = self.shared.events.borrow_mut().take();
        let _ = self
            .worker
            .post_message(&JsValue::from_str(r#"{"__refmd_control":"shutdown"}"#));
        // Only call `Worker.terminate()` immediately when the worker has not
        // even initialized `onmessage` yet (`!worker_ready`), so an active
        // candidate/leader worker always receives `"shutdown"` in `onmessage`
        // and synchronously runs `opfs::pause()` + `tabs::release()`.
        if !self.shared.worker_ready.get() {
            self.worker.terminate();
        }
    }

    /// Sends a request and returns its answer.
    pub fn call(&self, call: Call) -> impl Future<Output = Result<Reply, String>> + 'static {
        let id = self.next_id.get();
        self.next_id.set(id.wrapping_add(1));
        let (sender, receiver) = oneshot::channel();
        if self.shared.dropped.get()
            || (self.shared.signed_out.get()
                && !matches!(
                    call,
                    Call::SignOut | Call::SwitchAccount | Call::RemoveLocalData { .. }
                ))
        {
            let _ = sender.send(Err("the engine stopped".to_owned()));
        } else {
            self.shared.pending.borrow_mut().insert(id, sender);
            match serde_json::to_string(&Request { id, call }) {
                Ok(text) if self.shared.ready.get() => {
                    if let Some(tab_ch) = &self.tab_channel {
                        self.shared.in_flight.borrow_mut().insert(id, text.clone());
                        post_broadcast_channel(tab_ch, &text);
                    } else {
                        let _ = self.worker.post_message(&JsValue::from_str(&text));
                    }
                }
                Ok(text) => self.shared.queued.borrow_mut().push((id, text)),
                Err(error) => {
                    if let Some(sender) = self.shared.pending.borrow_mut().remove(&id) {
                        let _ = sender.send(Err(error.to_string()));
                    }
                }
            }
        }
        async move {
            receiver
                .await
                .unwrap_or_else(|_| Err("the engine stopped".to_owned()))
        }
    }

    /// The worker's reports of the connection state and changes. They can be
    /// taken once.
    pub fn take_events(&self) -> Option<mpsc::UnboundedReceiver<WorkerMessage>> {
        self.events.borrow_mut().take()
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            let _ = window.remove_event_listener_with_callback(
                "online",
                self._network[0].as_ref().unchecked_ref(),
            );
            let _ = window.remove_event_listener_with_callback(
                "offline",
                self._network[1].as_ref().unchecked_ref(),
            );
            let _ = window.remove_event_listener_with_callback(
                "pagehide",
                self._pagehide.as_ref().unchecked_ref(),
            );
        }
        self.shutdown();
        self.worker.terminate();
    }
}

impl crate::web_backend::Transport for Bridge {
    fn call(&self, call: Call) -> futures::future::LocalBoxFuture<'static, Result<Reply, String>> {
        Box::pin(Bridge::call(self, call))
    }
}

/// Registers the service worker that lets the web client start offline
/// (`/sw.js`). Development builds, whose files the development server
/// rebuilds, run without it.
pub fn register_service_worker() {
    if cfg!(debug_assertions) {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let navigator = window.navigator();
    if !js_sys::Reflect::has(&navigator, &JsValue::from_str("serviceWorker")).unwrap_or(false) {
        return;
    }
    let options = web_sys::RegistrationOptions::new();
    options.set_scope("/");
    options.set_update_via_cache(web_sys::ServiceWorkerUpdateViaCache::None);
    let registration = navigator
        .service_worker()
        .register_with_options("/sw.js", &options);
    // A browser that refuses it runs the client without offline start.
    wasm_bindgen_futures::spawn_local(async move {
        let _ = wasm_bindgen_futures::JsFuture::from(registration).await;
    });
}

/// The URL of the page if it is a share link, `/s/{workspace}/{link}` with
/// the secret in its fragment. The fragment is then dropped from the address
/// bar and the history, so that the secret is not shown or kept there; a
/// reload opens the link from this browser's copy.
pub fn share_link() -> Option<String> {
    let window = web_sys::window()?;
    let location = window.location();
    let path = location.pathname().ok()?;
    if !path.starts_with("/s/") {
        return None;
    }
    let url = location.href().ok()?;
    if location
        .hash()
        .ok()
        .is_some_and(|fragment| fragment.len() > 1)
        && let Ok(history) = window.history()
    {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&path));
    }
    Some(url)
}

/// The page's origin, such as `https://refmd.example`.
pub fn origin() -> String {
    web_sys::window()
        .and_then(|window| window.location().origin().ok())
        .unwrap_or_default()
}

/// Asks the browser to keep this origin's storage, which holds the device's
/// keys and unsent changes, when it runs low on space (docs/storage.md,
/// section 3). Returns whether the storage is persistent, or `None` if the
/// browser cannot tell.
pub async fn request_persistence() -> Option<bool> {
    let storage = js_sys::Reflect::get(&web_sys::window()?.navigator(), &"storage".into()).ok()?;
    let call = |name: &str| -> Option<js_sys::Promise> {
        let function: js_sys::Function = js_sys::Reflect::get(&storage, &name.into())
            .ok()?
            .dyn_into()
            .ok()?;
        function.call0(&storage).ok()?.dyn_into().ok()
    };
    let persisted = wasm_bindgen_futures::JsFuture::from(call("persisted")?)
        .await
        .ok()?;
    if persisted.as_bool() == Some(true) {
        return Some(true);
    }
    wasm_bindgen_futures::JsFuture::from(call("persist")?)
        .await
        .ok()?
        .as_bool()
}

/// Extracts PWA Web Share Target parameters handed off locally by the Service
/// Worker inside the URL fragment (`#refmd_share=share_title=...`) — never
/// sent over the network — and clears the fragment so reloading does not
/// re-create the note.
pub fn take_shared_capture() -> Option<(String, String)> {
    let window = web_sys::window()?;
    let hash = window.location().hash().ok()?;
    let encoded = hash.strip_prefix("#refmd_share=")?;
    if encoded.is_empty() {
        return None;
    }
    let mut title = None;
    let mut text = None;
    let mut url = None;
    for (k, v) in url::form_urlencoded::parse(encoded.as_bytes()) {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            continue;
        }
        match k.as_ref() {
            "share_title" => title = Some(trimmed.to_owned()),
            "share_text" => text = Some(trimmed.to_owned()),
            "share_url" => url = Some(trimmed.to_owned()),
            _ => {}
        }
    }
    if title.is_none() && text.is_none() && url.is_none() {
        return None;
    }
    if let Ok(history) = window.history() {
        let path = current_pathname();
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&path));
    }
    let mut parts = Vec::new();
    if let Some(t) = text {
        parts.push(t);
    }
    if let Some(u) = url
        && !parts.iter().any(|p| p.contains(&u))
    {
        parts.push(u);
    }
    Some((title.unwrap_or_default(), parts.join("\n\n")))
}

/// Returns the browser's current URL pathname (defaulting to `"/"`).
pub fn current_pathname() -> String {
    web_sys::window()
        .and_then(|window| window.location().pathname().ok())
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "/".to_owned())
}

/// Updates the browser's URL bar to `path` using the History API.
pub fn set_url_path(path: &str, replace: bool) {
    let Some(window) = web_sys::window() else {
        return;
    };
    if window.location().pathname().ok().as_deref() == Some(path) {
        return;
    }
    let Ok(history) = window.history() else {
        return;
    };
    if replace {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(path));
    } else {
        let _ = history.push_state_with_url(&JsValue::NULL, "", Some(path));
    }
}

/// Goes to the server's sign-in page, returning to the current path after login.
pub fn sign_in() {
    if let Some(window) = web_sys::window() {
        let path = current_pathname();
        let encoded = js_sys::encode_uri_component(&path)
            .as_string()
            .unwrap_or_else(|| "%2F".to_owned());
        let _ = window
            .location()
            .set_href(&format!("/login?return_to={encoded}"));
    }
}

const LOGOUT_TIMEOUT_MS: i32 = 3_000;

/// Ends the page's session with the server via `POST /api/session/logout`
/// (which does not depend on an unexpired HTML CSRF meta token) and replaces
/// the current history entry with `/login`. Falls back to the `/logout` form
/// submission (or `/login`) if the request fails or times out while offline.
pub async fn end_server_session_async() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let signed_out = (async {
        let init = web_sys::RequestInit::new();
        init.set_method("POST");
        init.set_credentials(web_sys::RequestCredentials::SameOrigin);
        init.set_body(&JsValue::from_str("{}"));
        let timeout = super::browser::FetchTimeout::new(&window, LOGOUT_TIMEOUT_MS).ok();
        if let Some(ref guard) = timeout {
            init.set_signal(Some(guard.signal()));
        }
        let request = web_sys::Request::new_with_str_and_init("/api/session/logout", &init).ok()?;
        let _ = request.headers().set("Accept", "application/json");
        let _ = request.headers().set("Content-Type", "application/json");
        let value = wasm_bindgen_futures::JsFuture::from(window.fetch_with_request(&request))
            .await
            .ok()?;
        let response: web_sys::Response = value.dyn_into().ok()?;
        Some(response.ok())
    })
    .await
    .unwrap_or(false);

    if signed_out {
        if window.location().replace("/login").is_err() {
            let _ = window.location().set_href("/login");
        }
    } else {
        submit_logout_form();
    }
}

fn submit_logout_form() {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        sign_in();
        return;
    };
    let token = document
        .query_selector("meta[name='csrf-token']")
        .ok()
        .flatten()
        .and_then(|meta| meta.get_attribute("content"))
        .unwrap_or_default();
    let submitted = (|| -> Result<(), JsValue> {
        let form = document.create_element("form")?;
        form.set_attribute("method", "post")?;
        form.set_attribute("action", "/logout")?;
        let input = document.create_element("input")?;
        input.set_attribute("type", "hidden")?;
        input.set_attribute("name", "_csrf_token")?;
        input.set_attribute("value", &token)?;
        form.append_child(&input)?;
        document
            .body()
            .ok_or_else(|| JsValue::from_str("no body"))?
            .append_child(&form)?;
        form.dyn_into::<web_sys::HtmlFormElement>()?.submit()
    })();
    if submitted.is_err() {
        sign_in();
    }
}
