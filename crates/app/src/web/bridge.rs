//! The user interface's connection to the engine worker (docs/storage.md,
//! section 3): requests answered by the worker, and the worker's reports of
//! the connection state and changes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::{mpsc, oneshot};
use refmd_web_api::{Call, Reply, Request, WorkerMessage};
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

/// The name of the engine worker in the build configuration.
const WORKER: &str = "store";

#[derive(Default)]
struct Shared {
    pending: RefCell<HashMap<u32, oneshot::Sender<Result<Reply, String>>>>,
    ready: Cell<bool>,
    /// Requests written before the worker listened.
    queued: RefCell<Vec<String>>,
    events: RefCell<Option<mpsc::UnboundedSender<WorkerMessage>>>,
}

/// The engine worker of the page.
pub struct Bridge {
    worker: Worker,
    shared: Rc<Shared>,
    next_id: Cell<u32>,
    events: RefCell<Option<mpsc::UnboundedReceiver<WorkerMessage>>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
    _network: Vec<Closure<dyn FnMut()>>,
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
    /// Starts the engine worker.
    pub fn start() -> Result<Rc<Self>, String> {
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
                    state.ready.set(true);
                    for request in state.queued.borrow_mut().drain(..) {
                        let _ = target.post_message(&JsValue::from_str(&request));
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
        let error_state = shared.clone();
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            let message = js_sys::Reflect::get(&event, &JsValue::from_str("message"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            let reason = if message.is_empty() {
                "the engine worker failed".to_owned()
            } else {
                format!("the engine worker failed: {message}")
            };
            error_state.queued.borrow_mut().clear();
            for (_, sender) in error_state.pending.borrow_mut().drain() {
                let _ = sender.send(Err(reason.clone()));
            }
        });
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        let bridge = Rc::new_cyclic(|this: &std::rc::Weak<Self>| {
            // The worker hears of the network from the page too, which every
            // browser tells: it then drops or renews its connection at once.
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
                let _ = window.add_event_listener_with_callback(
                    "online",
                    network[0].as_ref().unchecked_ref(),
                );
                let _ = window.add_event_listener_with_callback(
                    "offline",
                    network[1].as_ref().unchecked_ref(),
                );
            }
            Self {
                worker,
                shared,
                next_id: Cell::new(1),
                events: RefCell::new(Some(receiver)),
                _on_message: on_message,
                _on_error: on_error,
                _network: network,
            }
        });
        if let Some(window) = web_sys::window() {
            drop(bridge.call(Call::Network {
                online: window.navigator().on_line(),
            }));
        }
        Ok(bridge)
    }

    /// Sends a request and returns its answer.
    pub fn call(&self, call: Call) -> impl Future<Output = Result<Reply, String>> + 'static {
        let id = self.next_id.get();
        self.next_id.set(id.wrapping_add(1));
        let (sender, receiver) = oneshot::channel();
        self.shared.pending.borrow_mut().insert(id, sender);
        match serde_json::to_string(&Request { id, call }) {
            Ok(text) if self.shared.ready.get() => {
                let _ = self.worker.post_message(&JsValue::from_str(&text));
            }
            Ok(text) => self.shared.queued.borrow_mut().push(text),
            Err(error) => {
                if let Some(sender) = self.shared.pending.borrow_mut().remove(&id) {
                    let _ = sender.send(Err(error.to_string()));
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
        }
        self.shared.queued.borrow_mut().clear();
        for (_, sender) in self.shared.pending.borrow_mut().drain() {
            let _ = sender.send(Err("the engine stopped".to_owned()));
        }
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

/// Ends the page's session with the server: posts the sign-out form with the
/// page's CSRF token, which returns to the sign-in page.
pub fn end_server_session() {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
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
