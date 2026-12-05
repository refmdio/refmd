//! Plugins in the web client (docs/plugins.md, sections 2, 6, and 7): each
//! plugin runs in its own dedicated worker (`refmd_plugins::worker`), with
//! the browser's WebAssembly engine. The page starts a worker when the
//! plugin is first needed, gives it the module with its memory limited and
//! the plugin's grants, sends requests one at a time, answers the host calls
//! the worker cannot, and terminates the worker when a request runs out of
//! CPU time, not counting time spent in host functions. The official
//! renderers are published beside the client (`packaging/web-plugins.py`) and
//! fetched when a block first needs them, checked against their hashes.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::LocalBoxFuture;
use gpui_kit::App;
use js_sys::{Array, Int32Array, Object, Reflect, SharedArrayBuffer, Uint8Array};
use refmd_plugins::PluginError;
use refmd_plugins::browser::{CHANNEL_DATA, CHANNEL_HEADER};
use refmd_plugins::capability::Grants;
use refmd_plugins::manifest::Manifest;
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

use crate::shared::plugins::{Insertion, PluginHost, PluginInfo, PluginReply};
use crate::shared::preview::{BlockRenderer, RENDER_WIDTH, Rendered, TIME_LIMIT};

/// Where the official plugins are served, by file name.
const PATH: &str = "/plugins/web/";
/// The official plugins, as `packaging/web-plugins.py` published them.
const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/web_plugins.json"));
/// The CPU time of a request other than rendering (section 6).
const REQUEST_LIMIT: f64 = 2_000.;
/// The largest SVG a renderer may return (section 6).
const MAX_SVG: usize = 4 << 20;

/// A plugin the client can run.
struct Plugin {
    info: PluginInfo,
    /// The workspaces whose documents the user lets the plugin use.
    workspaces: RefCell<std::collections::BTreeSet<String>>,
    file: String,
    sha384: String,
    /// The module, fetched, checked, and limited.
    module: RefCell<Option<Rc<Vec<u8>>>>,
    instance: RefCell<Option<Rc<Instance>>>,
    /// Requests run one at a time.
    busy: futures::lock::Mutex<()>,
}

/// The official plugins of the manifest.
fn official() -> Vec<Plugin> {
    let Ok(value) = serde_json::from_str::<Value>(MANIFEST) else {
        return Vec::new();
    };
    value["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let manifest =
                Manifest::from_json(serde_json::to_string(&entry["manifest"]).ok()?.as_bytes())
                    .ok()?;
            Some(Plugin {
                info: PluginInfo {
                    id: manifest.id.clone(),
                    manifest,
                    enabled: true,
                    grants: Grants::default(),
                },
                workspaces: RefCell::default(),
                file: entry["file"].as_str()?.to_owned(),
                sha384: entry["sha384"].as_str()?.to_ascii_lowercase(),
                module: RefCell::new(None),
                instance: RefCell::new(None),
                busy: futures::lock::Mutex::new(()),
            })
        })
        .collect()
}

/// The plugins of the web client and what they may do.
/// A notification a plugin shows: the plugin's name, a title, and a body.
pub type Notice = (String, String, String);

pub struct WebPlugins {
    this: Weak<WebPlugins>,
    plugins: Vec<Plugin>,
    bridge: RefCell<Option<Rc<super::bridge::Bridge>>>,
    wrote: Cell<bool>,
    insertions: RefCell<Vec<Insertion>>,
    notices: mpsc::UnboundedSender<Notice>,
    notice_receiver: RefCell<Option<mpsc::UnboundedReceiver<Notice>>>,
}

impl WebPlugins {
    pub fn new() -> Rc<Self> {
        let (notices, notice_receiver) = mpsc::unbounded();
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            plugins: official(),
            bridge: RefCell::new(None),
            wrote: Cell::new(false),
            insertions: RefCell::default(),
            notices,
            notice_receiver: RefCell::new(Some(notice_receiver)),
        })
    }

    /// Lets plugins' host functions reach the engine worker.
    pub fn set_bridge(&self, bridge: Rc<super::bridge::Bridge>) {
        *self.bridge.borrow_mut() = Some(bridge);
    }

    /// The notifications plugins show; taken once.
    pub fn take_notices(&self) -> Option<mpsc::UnboundedReceiver<Notice>> {
        self.notice_receiver.borrow_mut().take()
    }

    /// The languages the plugins render, and the plugin of each.
    pub fn renderers(&self) -> BTreeMap<String, String> {
        self.plugins
            .iter()
            .filter(|plugin| plugin.info.enabled)
            .flat_map(|plugin| {
                plugin
                    .info
                    .manifest
                    .contributes
                    .renderers
                    .iter()
                    .map(|renderer| {
                        (
                            renderer.language.to_ascii_lowercase(),
                            plugin.info.id.clone(),
                        )
                    })
            })
            .collect()
    }

    fn plugin(&self, id: &str) -> Option<&Plugin> {
        self.plugins.iter().find(|plugin| plugin.info.id == id)
    }

    /// Sends a request to a plugin within `limit` milliseconds of its CPU
    /// time.
    pub fn send(
        self: &Rc<Self>,
        plugin: &str,
        method: &str,
        params: Value,
        documents: Vec<String>,
        limit: f64,
    ) -> LocalBoxFuture<'static, Result<Value, PluginError>> {
        let this = self.clone();
        let (plugin, method) = (plugin.to_owned(), method.to_owned());
        Box::pin(async move {
            let entry = this
                .plugin(&plugin)
                .ok_or_else(|| PluginError::new("not_found", "no such plugin"))?;
            if !entry.info.enabled {
                return Err(PluginError::denied("the plugin is turned off"));
            }
            let _turn = entry.busy.lock().await;
            let instance = this.instance(entry).await?;
            let result = instance.request(&method, &params, &documents, limit).await;
            if instance.dead.get() {
                entry.instance.borrow_mut().take();
            }
            result
        })
    }

    /// The running instance of a plugin, started and activated if needed.
    async fn instance(self: &Rc<Self>, plugin: &Plugin) -> Result<Rc<Instance>, PluginError> {
        if let Some(instance) = plugin.instance.borrow().clone()
            && !instance.dead.get()
        {
            return Ok(instance);
        }
        let cached = plugin.module.borrow().clone();
        let module = match cached {
            Some(module) => module,
            None => {
                let bytes = crate::web::fonts::fetch_verified(
                    &format!("{PATH}{}", plugin.file),
                    &plugin.sha384,
                )
                .await
                .map_err(PluginError::failed)?;
                Rc::new(refmd_plugins::browser::limit_memory(&bytes)?)
            }
        };
        *plugin.module.borrow_mut() = Some(module.clone());
        let instance = Instance::start(self, &plugin.info, &module).await?;
        let activate = json!({
            "capabilities": plugin
                .info
                .grants
                .0
                .iter()
                .map(|grant| String::from(grant.clone()))
                .collect::<Vec<_>>(),
            "settings": {},
            "language": crate::i18n::current().tag(),
        });
        instance
            .request("plugin.activate", &activate, &[], REQUEST_LIMIT)
            .await?;
        *plugin.instance.borrow_mut() = Some(instance.clone());
        Ok(instance)
    }

    /// Performs a host call the worker passed to the page, after the worker
    /// checked the plugin's grants: the engine worker performs those that
    /// use the engine with the same rules as the desktop
    /// (`refmd_engine::plugin_host`), and the page shows notifications.
    async fn host_call(self: Rc<Self>, plugin: String, context: Vec<String>, call: Value) -> Value {
        let method = call["method"].as_str().unwrap_or_default().to_owned();
        let failed = |error: PluginError| json!({ "error": { "code": error.code, "message": error.message } });
        if method == "notify" {
            let name = self
                .plugin(&plugin)
                .map(|plugin| plugin.info.name())
                .unwrap_or_else(|| plugin.clone());
            let text = |field: &str| crate::shared::plugins::localized(&call["params"][field]);
            let _ = self
                .notices
                .unbounded_send((name, text("title"), text("body")));
            return json!({ "result": null });
        }
        let Some(entry) = self.plugin(&plugin) else {
            return failed(PluginError::new("not_found", "no such plugin"));
        };
        let Some(bridge) = self.bridge.borrow().clone() else {
            return failed(PluginError::failed("the account is closed"));
        };
        let types = entry
            .info
            .manifest
            .contributes
            .document_types
            .iter()
            .filter_map(|kind| kind["id"].as_str().map(str::to_owned))
            .collect();
        let request = refmd_web_api::Call::PluginHost {
            plugin: plugin.clone(),
            types,
            workspaces: entry.workspaces.borrow().iter().cloned().collect(),
            context,
            method,
            params: call["params"].to_string(),
        };
        match bridge.call(request).await {
            Ok(refmd_web_api::Reply::PluginHost {
                response,
                wrote,
                insertion,
            }) => {
                if wrote {
                    self.wrote.set(true);
                }
                if let Some((document, end)) = insertion {
                    self.insertions.borrow_mut().push(Insertion {
                        plugin,
                        document,
                        end: end as usize,
                    });
                }
                serde_json::from_str(&response).unwrap_or(Value::Null)
            }
            Ok(_) => failed(PluginError::failed("the engine answered unexpectedly")),
            Err(error) => failed(PluginError::failed(error)),
        }
    }
}

impl PluginHost for WebPlugins {
    fn installed(&self) -> Vec<PluginInfo> {
        self.plugins
            .iter()
            .map(|plugin| plugin.info.clone())
            .collect()
    }

    fn request(
        &self,
        plugin: &str,
        method: &str,
        params: Value,
        documents: Vec<String>,
        _: &App,
    ) -> PluginReply {
        let Some(this) = self.this.upgrade() else {
            return Box::pin(futures::future::ready(Err(PluginError::failed(
                "plugins are not running",
            ))));
        };
        this.send(plugin, method, params, documents, REQUEST_LIMIT)
    }

    fn take_wrote(&self) -> bool {
        self.wrote.replace(false)
    }

    fn take_insertions(&self) -> Vec<Insertion> {
        std::mem::take(&mut self.insertions.borrow_mut())
    }
}

/// One running plugin worker.
struct Instance {
    worker: Worker,
    state: Rc<RefCell<InstanceState>>,
    next: Cell<u32>,
    dead: Rc<Cell<bool>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
}

#[derive(Default)]
struct InstanceState {
    loaded: Option<oneshot::Sender<()>>,
    ready: Option<oneshot::Sender<Result<(), PluginError>>>,
    pending: Option<(u32, oneshot::Sender<Result<Value, PluginError>>)>,
    /// The CPU time left for the current request, in milliseconds, as of
    /// `resumed`.
    budget: f64,
    resumed: f64,
    timer: Option<(i32, Closure<dyn FnMut()>)>,
    /// The answer to the worker's host call, and how much of it was sent.
    answer: Vec<u8>,
    sent: usize,
    /// The documents given to the plugin in the current request.
    context: Vec<String>,
}

fn now() -> f64 {
    js_sys::Date::now()
}

fn window() -> web_sys::Window {
    web_sys::window().expect("a window")
}

impl Instance {
    async fn start(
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
        let url = super::bridge::worker_url("plugin").map_err(PluginError::failed)?;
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
        // The worker listens once its module has loaded.
        if listening.await.is_err() {
            worker.terminate();
            return Err(PluginError::failed("the plugin worker did not start"));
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
        set("module", &Uint8Array::from(module).buffer());
        set("channel", &channel);
        worker
            .post_message(&message)
            .map_err(|error| PluginError::failed(format!("{error:?}")))?;
        let started = started
            .await
            .unwrap_or_else(|_| Err(PluginError::failed("the plugin worker stopped")));
        if let Err(error) = started {
            worker.terminate();
            return Err(error);
        }
        Ok(Rc::new(Self {
            worker,
            state,
            next: Cell::new(0),
            dead,
            _on_message: on_message,
        }))
    }

    async fn request(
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
        receiver
            .await
            .unwrap_or_else(|_| Err(PluginError::failed("the plugin stopped")))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.worker.terminate();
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

/// Pauses the CPU time limit, keeping what is left of it.
fn disarm(state: &Rc<RefCell<InstanceState>>) {
    let mut state = state.borrow_mut();
    if let Some((handle, _)) = state.timer.take() {
        window().clear_timeout_with_handle(handle);
        let elapsed = now() - state.resumed;
        state.budget = (state.budget - elapsed).max(0.);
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
                let _ = loaded.send(());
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
                    state.answer = answer.to_string().into_bytes();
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    language: String,
    source: String,
    dark: bool,
}

/// The renderings of the web client's renderer plugins, for previews. The
/// preview's Markdown view reads them on any thread; the page renders.
pub struct WebRenderers {
    languages: BTreeMap<String, String>,
    cache: Arc<Mutex<HashMap<Key, Rendered>>>,
    generation: Arc<AtomicU64>,
    jobs: mpsc::UnboundedSender<Key>,
}

impl WebRenderers {
    /// Starts rendering with `plugins` as blocks ask for it.
    pub fn start(plugins: &Rc<WebPlugins>, cx: &mut App) -> Arc<Self> {
        let app = cx.to_async();
        let (jobs, mut queued) = mpsc::unbounded::<Key>();
        let renderers = Arc::new(Self {
            languages: plugins.renderers(),
            cache: Arc::default(),
            generation: Arc::new(AtomicU64::new(0)),
            jobs,
        });
        let (plugins, cache, generation, languages) = (
            plugins.clone(),
            renderers.cache.clone(),
            renderers.generation.clone(),
            renderers.languages.clone(),
        );
        wasm_bindgen_futures::spawn_local(async move {
            while let Some(key) = queued.next().await {
                let Some(plugin) = languages.get(&key.language) else {
                    continue;
                };
                let result = plugins
                    .send(
                        plugin,
                        "render",
                        json!({
                            "language": key.language,
                            "source": key.source,
                            "theme": if key.dark { "dark" } else { "light" },
                            "width": RENDER_WIDTH,
                        }),
                        Vec::new(),
                        TIME_LIMIT.as_millis() as f64,
                    )
                    .await;
                let rendered = match result {
                    Ok(result) => match result["svg"].as_str() {
                        Some(svg) if svg.len() > MAX_SVG => {
                            Rendered::Failed("the drawing is larger than 4 MiB".to_owned())
                        }
                        // Text beyond the bundled font is drawn with the
                        // subsets that cover it, as outlines.
                        Some(svg) if !svg.is_ascii() => {
                            let loaded = app.update(|cx| crate::web::fonts::ensure(svg, cx));
                            loaded.await;
                            let svg = app.update(|cx| crate::web::fonts::outline_text(svg, cx));
                            Rendered::from_svg(&svg)
                        }
                        Some(svg) => Rendered::from_svg(svg),
                        None => Rendered::Failed("the plugin returned no drawing".to_owned()),
                    },
                    Err(error) => Rendered::Failed(error.to_string()),
                };
                if let Ok(mut cache) = cache.lock() {
                    cache.insert(key, rendered);
                }
                generation.fetch_add(1, Ordering::Relaxed);
            }
        });
        renderers
    }

    /// The languages that are rendered.
    pub fn languages(&self) -> Vec<String> {
        self.languages.keys().cloned().collect()
    }
}

impl BlockRenderer for WebRenderers {
    fn renders(&self, language: &str) -> bool {
        self.languages.contains_key(language)
    }

    fn get(&self, language: &str, source: &str, dark: bool) -> Rendered {
        let key = Key {
            language: language.to_owned(),
            source: source.to_owned(),
            dark,
        };
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rendered) = cache.get(&key) {
            return rendered.clone();
        }
        cache.insert(key.clone(), Rendered::Pending);
        let _ = self.jobs.unbounded_send(key);
        Rendered::Pending
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    fn busy(&self) -> bool {
        self.cache
            .lock()
            .map(|cache| {
                cache
                    .values()
                    .any(|rendered| matches!(rendered, Rendered::Pending))
            })
            .unwrap_or(false)
    }
}
