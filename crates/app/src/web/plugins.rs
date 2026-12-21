//! Plugins in the web client (docs/plugins.md, sections 2, 7, and 8): each
//! plugin runs in its own dedicated worker (`refmd_plugins::worker`), with
//! the browser's WebAssembly engine. The page starts a worker when the
//! plugin is first needed, gives it the module with its memory limited and
//! the plugin's grants, sends requests one at a time, answers the host calls
//! the worker cannot, and terminates the worker when a request runs out of
//! CPU time, not counting time spent in host functions. The official
//! renderers are published beside the client (`mix refmd.web_plugins`) and
//! fetched when a block first needs them, checked against their hashes;
//! plugins the user installs are kept in the engine worker's device
//! settings, in the shared registry.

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
use refmd_plugins::manifest::Manifest;
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

use crate::shared::plugins::manager::{Installed, Official, PluginStore, Registry};
use crate::shared::plugins::{Insertion, PluginHost, PluginInfo, PluginReply};
use crate::shared::preview::{
    BlockRenderer, RENDER_WIDTH, RenderCache, RenderKey, Rendered, TIME_LIMIT,
};

/// Where the official plugins are served, by file name.
const PATH: &str = "/plugins/web/";
/// The official plugins, as `mix refmd.web_plugins` published them.
const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/web_plugins.json"));
/// The CPU time of a request other than rendering (section 6).
const REQUEST_LIMIT: f64 = 2_000.;
/// The largest SVG a renderer may return (section 6).
const MAX_SVG: usize = 4 << 20;

/// Maximum number of rendered plugin drawings kept in memory in the web client.
const MAX_RENDER_CACHE: usize = 64;

/// Idle duration (ms) after which a stateless renderer plugin worker is
/// terminated so the browser can reclaim its V8 isolate and WASM linear memory.
const RENDERER_IDLE_MS: i32 = 30_000;

/// What the page keeps of a plugin while it runs.
#[derive(Default)]
struct Running {
    instance: RefCell<Option<Rc<Instance>>>,
    /// Monotonic counter incremented on every request; used by idle cleanup.
    activity: Cell<u64>,
    /// Requests run one at a time.
    busy: futures::lock::Mutex<()>,
}

type Shared<T> = Rc<RefCell<T>>;

/// The web client keeps plugins in its engine worker's device settings, and
/// runs each in a worker of its own.
struct WebStore {
    bridge: Shared<Option<Rc<super::bridge::Bridge>>>,
    running: Shared<HashMap<String, Rc<Running>>>,
}

impl WebStore {
    fn send(&self, call: refmd_web_api::Call, notify_tabs: bool) {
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

/// Local-storage key touched whenever plugin state is persisted so other
/// open browser tabs immediately reload plugin state from the engine worker.
pub(super) const PLUGIN_SYNC_KEY: &str = "refmd.sync.plugins";

fn notify_other_tabs_plugin_changed() {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(PLUGIN_SYNC_KEY, &js_sys::Date::now().to_string());
    }
}

fn task_last_run_key(plugin: &str, task: &str) -> String {
    format!("refmd.plugin_task_run.{plugin}.{task}")
}

fn task_recently_ran_in_any_tab(plugin: &str, task: &str, interval_ms: f64, now_ms: f64) -> bool {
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

fn record_task_ran(plugin: &str, task: &str, now_ms: f64) {
    if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = storage.set_item(&task_last_run_key(plugin, task), &now_ms.to_string());
    }
}

fn clear_task_run_timestamps() {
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
async fn run_under_web_lock<F>(name: &str, work: F)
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

impl PluginStore for WebStore {
    fn write(&self, name: &str, value: Option<&[u8]>) {
        self.send(
            refmd_web_api::Call::SetPluginSetting {
                name: name.to_owned(),
                value: value.map(refmd_web_api::encode_bytes),
            },
            true,
        );
    }

    fn delete_secrets(&self, plugin: &str) {
        self.send(
            refmd_web_api::Call::DeletePluginSecrets {
                plugin: plugin.to_owned(),
            },
            true,
        );
    }

    fn stop(&self, plugin: &str) {
        // Dropping the instance terminates its worker.
        self.running.borrow_mut().remove(plugin);
    }
}

/// The official plugins of the manifest, and where each module is served.
fn official() -> (Vec<Official>, HashMap<String, String>) {
    let Ok(value) = serde_json::from_str::<Value>(MANIFEST) else {
        return Default::default();
    };
    let mut files = HashMap::new();
    let official = value["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let mut manifest =
                Manifest::from_json(serde_json::to_string(&entry["manifest"]).ok()?.as_bytes())
                    .ok()?;
            let templates = serde_json::to_vec(&entry["templates"]).ok();
            manifest
                .set_views(
                    templates.as_deref().filter(|json| *json != b"null"),
                    entry["style"].as_str().map(str::as_bytes),
                )
                .ok()?;
            files.insert(manifest.id.clone(), entry["file"].as_str()?.to_owned());
            let enabled = crate::shared::plugins::is_personal_default_official(&manifest.id);
            Some(Official {
                manifest,
                hash: entry["sha384"].as_str()?.to_ascii_lowercase(),
                module: None,
                enabled,
            })
        })
        .collect();
    (official, files)
}

/// A notification a plugin shows: the plugin's name, a title, and a body.
pub type Notice = (String, String, String);

/// The plugins of the web client and what they may do.
///
/// While a workbench is open, the background tasks of enabled plugins run in
/// their workers at their intervals, one after another, as on the desktop
/// (section 5.7).
pub struct WebPlugins {
    this: Weak<WebPlugins>,
    registry: Registry,
    /// Where each official module is served.
    files: HashMap<String, String>,
    running: Shared<HashMap<String, Rc<Running>>>,
    bridge: Shared<Option<Rc<super::bridge::Bridge>>>,
    wrote: Cell<bool>,
    insertions: RefCell<Vec<Insertion>>,
    openings: RefCell<Vec<crate::shared::plugins::Opened>>,
    notices: mpsc::UnboundedSender<Notice>,
    notice_receiver: RefCell<Option<mpsc::UnboundedReceiver<Notice>>>,
    client_calls: crate::shared::plugins::client::ClientCalls,
    logs: RefCell<HashMap<String, std::collections::VecDeque<refmd_plugins::wasi::LogEntry>>>,
    active_workspace_allows_personal: Cell<bool>,
}

impl WebPlugins {
    pub fn new() -> Rc<Self> {
        let (notices, notice_receiver) = mpsc::unbounded();
        let (official, files) = official();
        let (bridge, running): (Shared<_>, Shared<_>) = Default::default();
        let store = WebStore {
            bridge: bridge.clone(),
            running: running.clone(),
        };
        let registry = Registry::load_deferred(Box::new(store), official);
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            registry,
            files,
            running,
            bridge,
            wrote: Cell::new(false),
            insertions: RefCell::default(),
            openings: RefCell::default(),
            notices,
            notice_receiver: RefCell::new(Some(notice_receiver)),
            client_calls: Default::default(),
            logs: RefCell::default(),
            active_workspace_allows_personal: Cell::new(true),
        })
    }

    /// The device's installed plugins.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn push_logs(&self, plugin: &str, entries: Vec<refmd_plugins::wasi::LogEntry>) {
        if entries.is_empty() {
            return;
        }
        let mut map = self.logs.borrow_mut();
        let buf = map.entry(plugin.to_owned()).or_default();
        for entry in entries {
            if buf.len() >= refmd_plugins::wasi::MAX_LOG_LINES {
                buf.pop_front();
            }
            buf.push_back(entry);
        }
    }

    pub fn logs(&self, plugin: &str) -> Vec<refmd_plugins::wasi::LogEntry> {
        self.logs
            .borrow()
            .get(plugin)
            .map(|buf| buf.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear_logs(&self, plugin: &str) {
        self.logs.borrow_mut().remove(plugin);
    }

    /// Lets plugins reach the engine worker, and reads the plugins this
    /// browser recorded; resolves once they are read.
    pub fn set_bridge(
        self: &Rc<Self>,
        bridge: Rc<super::bridge::Bridge>,
    ) -> LocalBoxFuture<'static, ()> {
        *self.bridge.borrow_mut() = Some(bridge.clone());
        clear_task_run_timestamps();
        self.reload_state(bridge)
    }

    /// Re-reads persisted plugin records and modules from the engine worker so
    /// changes made in another browser tab or synced device take effect live.
    pub fn reload_state(
        self: &Rc<Self>,
        bridge: Rc<super::bridge::Bridge>,
    ) -> LocalBoxFuture<'static, ()> {
        // Send `Call::PluginState` eagerly before the caller spawns the future
        // so it reaches the engine worker ahead of workbench startup queries.
        let request = bridge.call(refmd_web_api::Call::PluginState);
        let this = self.clone();
        Box::pin(async move {
            let Ok(refmd_web_api::Reply::PluginState { records, modules }) = request.await else {
                return;
            };
            let records = Registry::parse_records(
                records
                    .and_then(|records| refmd_web_api::decode_bytes(&records))
                    .as_deref(),
            );
            let modules: HashMap<String, Vec<u8>> = modules
                .into_iter()
                .filter_map(|(hash, module)| Some((hash, refmd_web_api::decode_bytes(&module)?)))
                .collect();
            this.registry
                .restore(records, |hash| modules.get(hash).cloned());
            for plugin in this.registry.plugins() {
                this.client_calls
                    .set_settings(&plugin.manifest.id, plugin.record.settings.clone());
            }
            this.running.borrow_mut().clear();
        })
    }

    /// Runs the background tasks of enabled plugins at their intervals for
    /// as long as the returned task is kept, within the CPU time of a task.
    /// Coordinated across open tabs via the Web Locks API and shared last-run
    /// timestamps so multiple tabs do not duplicate background task runs.
    pub fn run_tasks(self: &Rc<Self>, cx: &mut App) -> gpui_kit::Task<()> {
        let this = Rc::downgrade(self);
        cx.spawn(async move |cx| {
            let mut schedule = crate::shared::plugins::manager::TaskSchedule::default();
            let start = js_sys::Date::now();
            loop {
                cx.background_executor()
                    .timer(crate::shared::plugins::manager::TASK_CHECK)
                    .await;
                let Some(plugins) = this.upgrade() else {
                    return;
                };
                let now_epoch = js_sys::Date::now();
                let now = std::time::Duration::from_millis((now_epoch - start) as u64);
                let configured = plugins.registry.tasks();
                let due = schedule.due(now, &configured);
                if due.is_empty() {
                    continue;
                }
                let intervals: HashMap<(String, String), f64> = configured
                    .into_iter()
                    .map(|(p, t, d)| ((p, t), d.as_millis() as f64))
                    .collect();
                let plugins_for_lock = plugins.clone();
                run_under_web_lock("refmd-plugin-tasks", async move {
                    let limit = crate::shared::plugins::manager::TASK_LIMIT.as_millis() as f64;
                    for (plugin, task) in due {
                        let interval_ms = intervals
                            .get(&(plugin.clone(), task.clone()))
                            .copied()
                            .unwrap_or(60_000.0);
                        let now_ms = js_sys::Date::now();
                        if task_recently_ran_in_any_tab(&plugin, &task, interval_ms, now_ms) {
                            continue;
                        }
                        // A task that fails is tried again at its next interval.
                        if plugins_for_lock
                            .send(
                                &plugin,
                                "task.run",
                                json!({ "task": task }),
                                Vec::new(),
                                limit,
                            )
                            .await
                            .is_ok()
                        {
                            record_task_ran(&plugin, &task, js_sys::Date::now());
                        }
                        // Its changes reach the interface through the engine
                        // worker's reports.
                        plugins_for_lock.wrote.set(false);
                    }
                })
                .await;
            }
        })
    }

    /// The notifications plugins show; taken once.
    pub fn take_notices(&self) -> Option<mpsc::UnboundedReceiver<Notice>> {
        self.notice_receiver.borrow_mut().take()
    }

    /// The languages the enabled plugins render, and the plugin of each.
    pub fn renderers(&self) -> BTreeMap<String, String> {
        self.registry
            .plugins()
            .into_iter()
            .filter(|plugin| self.registry.is_enabled(&plugin.manifest.id))
            .flat_map(|plugin| {
                let id = plugin.manifest.id.clone();
                plugin
                    .manifest
                    .contributes
                    .renderers
                    .iter()
                    .map(|renderer| (renderer.language.to_ascii_lowercase(), id.clone()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn running(&self, id: &str) -> Rc<Running> {
        self.running
            .borrow_mut()
            .entry(id.to_owned())
            .or_default()
            .clone()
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
                .registry
                .plugin(&plugin)
                .ok_or_else(|| PluginError::new("not_found", "no such plugin"))?;
            if !this.registry.is_enabled(&plugin) {
                return Err(PluginError::denied("the plugin is turned off"));
            }
            let running = this.running(&plugin);
            let _turn = running.busy.lock().await;
            let ticket = running.activity.get().wrapping_add(1);
            running.activity.set(ticket);
            let instance = this.instance(&entry, &running).await?;
            let result = instance.request(&method, &params, &documents, limit).await;
            this.client_calls.clear_progress(&plugin);
            if instance.dead.get() {
                running.instance.borrow_mut().take();
            } else if method == "render" && entry.manifest.contributes.document_types.is_empty() {
                schedule_idle_terminate(Rc::downgrade(&running), ticket);
            }
            result
        })
    }

    /// The running instance of a plugin, started and activated if needed.
    async fn instance(
        self: &Rc<Self>,
        plugin: &Installed,
        running: &Running,
    ) -> Result<Rc<Instance>, PluginError> {
        if let Some(instance) = running.instance.borrow().clone()
            && !instance.dead.get()
        {
            return Ok(instance);
        }
        // Fetch and limit the module on demand without retaining the raw bytes
        // in main-thread WASM linear memory (official plugins are served from
        // the browser HTTP / Service Worker cache).
        let bytes = match (&plugin.module, self.files.get(&plugin.manifest.id)) {
            (Some(module), _) => module.to_vec(),
            (None, Some(file)) => {
                crate::web::fonts::fetch_verified(&format!("{PATH}{file}"), &plugin.hash)
                    .await
                    .map_err(PluginError::failed)?
            }
            (None, None) => return Err(PluginError::failed("the module is missing")),
        };
        let module = refmd_plugins::browser::limit_memory(&bytes)?;
        drop(bytes);
        let access = self.registry.effective_access(&plugin.manifest.id);
        let mut info = plugin.info();
        info.grants = access.grants.clone();
        let instance = Instance::start(self, &info, &module).await?;
        drop(module);
        let activate = json!({
            "capabilities": access
                .grants
                .0
                .iter()
                .map(|grant| String::from(grant.clone()))
                .collect::<Vec<_>>(),
            "settings": plugin.record.settings,
            "language": crate::i18n::current().tag(),
        });
        instance
            .request("plugin.activate", &activate, &[], REQUEST_LIMIT)
            .await?;
        *running.instance.borrow_mut() = Some(instance.clone());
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
                .registry
                .plugin(&plugin)
                .map(|plugin| plugin.name())
                .unwrap_or_else(|| plugin.clone());
            let text = |field: &str| crate::shared::plugins::localized(&call["params"][field]);
            let _ = self
                .notices
                .unbounded_send((name, text("title"), text("body")));
            return json!({ "result": null });
        }
        let Some(entry) = self.registry.plugin(&plugin) else {
            return failed(PluginError::new("not_found", "no such plugin"));
        };
        let access = self.registry.effective_access(&plugin);
        if method == "network.check" {
            if access.personal && !self.active_workspace_allows_personal.get() {
                return failed(PluginError::denied(
                    "personal plugins with network access are not permitted in this workspace",
                ));
            }
            return json!({
                "result": {
                    "extension": super::extension_bridge::is_available(),
                }
            });
        }
        if method == "network.fetch" {
            if access.personal && !self.active_workspace_allows_personal.get() {
                return failed(PluginError::denied(
                    "personal plugins with network access are not permitted in this workspace",
                ));
            }
            let Some(url) = call["params"]["url"].as_str() else {
                return failed(PluginError::invalid("no url"));
            };
            let Some(cap) = refmd_plugins::capability::Capability::network_for(url) else {
                return failed(PluginError::invalid(
                    "not an HTTPS URL without user information",
                ));
            };
            if !access.grants.allows(&cap) {
                return failed(PluginError::denied(format!(
                    "{} is not granted",
                    String::from(cap)
                )));
            }
            let own_origin = web_sys::window()
                .and_then(|w| w.location().origin().ok())
                .unwrap_or_default();
            if String::from(cap).strip_prefix("network:") == Some(own_origin.as_str()) {
                return failed(PluginError::denied(
                    "plugins cannot reach the client's server",
                ));
            }
            return match super::extension_bridge::fetch(&call["params"]).await {
                Ok(value) => json!({ "result": value }),
                Err(error) => failed(error),
            };
        }
        if matches!(
            method.as_str(),
            "view.update"
                | "workspace.tabs"
                | "commands.list"
                | "commands.run"
                | "settings.get"
                | "settings.set"
                | "progress.set"
        ) {
            let types = entry.document_types();
            let context: std::collections::BTreeSet<String> = context.into_iter().collect();
            let caller = crate::shared::plugins::client::Caller {
                plugin: &plugin,
                types: &types,
                workspaces: &access.workspaces,
                context: &context,
                reads: call["params"]["reads"].as_bool().unwrap_or(false),
            };
            return match self
                .client_calls
                .call(&caller, &method, &call["params"]["params"])
            {
                Ok(value) => json!({ "result": value }),
                Err(error) => failed(error),
            };
        }
        let Some(bridge) = self.bridge.borrow().clone() else {
            return failed(PluginError::failed("the account is closed"));
        };
        let grants = &access.grants;
        let request = refmd_web_api::Call::PluginHost {
            plugin: plugin.clone(),
            types: entry.document_types(),
            workspaces: access.workspaces.iter().cloned().collect(),
            reads: grants.allows(&refmd_plugins::capability::Capability::ReadDocuments),
            writes: grants.allows(&refmd_plugins::capability::Capability::WriteDocuments),
            personal: access.personal,
            context,
            method,
            params: call["params"].to_string(),
        };
        match bridge.call(request).await {
            Ok(refmd_web_api::Reply::PluginHost {
                response,
                wrote,
                insertion,
                opening,
            }) => {
                if let Some(opening) = opening
                    .and_then(|opening| serde_json::from_str::<Value>(&opening).ok())
                    .and_then(|opening| crate::shared::plugins::Opening::from_json(&opening))
                {
                    self.openings
                        .borrow_mut()
                        .push(crate::shared::plugins::Opened {
                            plugin: plugin.clone(),
                            opening,
                        });
                }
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
        self.registry.infos()
    }

    fn is_loaded(&self) -> bool {
        self.registry.is_loaded()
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

    fn take_openings(&self) -> Vec<crate::shared::plugins::Opened> {
        std::mem::take(&mut self.openings.borrow_mut())
    }

    fn client_calls(&self) -> Option<crate::shared::plugins::client::ClientCalls> {
        Some(self.client_calls.clone())
    }

    fn save_settings(&self, plugin: &str, value: Value) {
        self.registry.keep_settings(plugin, value);
    }

    fn set_active_workspace(
        &self,
        workspace: Option<String>,
        plugins: std::collections::BTreeMap<String, bool>,
        allows_personal_plugins: bool,
    ) {
        self.active_workspace_allows_personal
            .set(allows_personal_plugins);
        self.registry.set_active_workspace(workspace, plugins);
    }

    fn grant_capabilities(
        &self,
        plugin: &str,
        workspace: Option<&str>,
        capabilities: &[refmd_plugins::capability::Capability],
    ) -> Result<(), String> {
        self.registry
            .grant_capabilities(plugin, workspace, capabilities)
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
        // The worker listens once its module has loaded (bounded by a startup
        // timeout so a broken or hanging worker never blocks forever).
        const START_TIMEOUT_MS: i32 = 10_000;
        match await_with_timeout(listening, START_TIMEOUT_MS).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                worker.set_onmessage(None);
                worker.terminate();
                return Err(PluginError::failed("the plugin worker did not start"));
            }
            Err(()) => {
                worker.set_onmessage(None);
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

type Key = RenderKey;

/// Terminates a stateless renderer plugin's worker after [`RENDERER_IDLE_MS`]
/// of inactivity so the browser reclaims its V8 isolate and WASM linear memory.
fn schedule_idle_terminate(running: std::rc::Weak<Running>, ticket: u64) {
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

/// preview's Markdown view reads them on any thread; the page renders.
pub struct WebRenderers {
    /// The languages rendered, and the plugin of each, which follow the
    /// plugins turned on and off.
    languages: Arc<Mutex<BTreeMap<String, String>>>,
    cache: Arc<Mutex<RenderCache>>,
    generation: Arc<AtomicU64>,
    jobs: mpsc::UnboundedSender<Key>,
}

impl WebRenderers {
    /// Starts rendering with `plugins` as blocks ask for it.
    pub fn start(plugins: &Rc<WebPlugins>, cx: &mut App) -> Arc<Self> {
        let app = cx.to_async();
        let (jobs, mut queued) = mpsc::unbounded::<Key>();
        let renderers = Arc::new(Self {
            languages: Arc::new(Mutex::new(plugins.renderers())),
            cache: Arc::new(Mutex::new(RenderCache::new(MAX_RENDER_CACHE))),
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
            // One sequential task per plugin so a slow renderer never stalls
            // other plugins, and `self.cache` deduplicates pending keys without
            // permanently failing documents that contain >32 code blocks.
            let mut per_plugin: HashMap<String, mpsc::UnboundedSender<Key>> = HashMap::new();
            while let Some(key) = queued.next().await {
                let plugin = languages
                    .lock()
                    .ok()
                    .and_then(|languages| languages.get(&key.language).cloned());
                let Some(plugin) = plugin else {
                    continue;
                };
                let sender = per_plugin.entry(plugin.clone()).or_insert_with(|| {
                    let (tx, mut rx) = mpsc::unbounded::<Key>();
                    let (plugins, cache, generation, app, plugin_id) = (
                        plugins.clone(),
                        cache.clone(),
                        generation.clone(),
                        app.clone(),
                        plugin.clone(),
                    );
                    wasm_bindgen_futures::spawn_local(async move {
                        while let Some(key) = rx.next().await {
                            let result = plugins
                                .send(
                                    &plugin_id,
                                    "render",
                                    json!({
                                        "language": key.language,
                                        "source": key.source,
                                        "theme": serde_json::from_str::<Value>(&key.theme)
                                            .unwrap_or(Value::Null),
                                        "width": RENDER_WIDTH,
                                    }),
                                    Vec::new(),
                                    TIME_LIMIT.as_millis() as f64,
                                )
                                .await;
                            let rendered = match result {
                                Ok(result) => match result["svg"].as_str() {
                                    Some(svg) if svg.len() > MAX_SVG => Rendered::Failed(
                                        "the drawing is larger than 4 MiB".to_owned(),
                                    ),
                                    // Text beyond the bundled font is drawn with the
                                    // subsets that cover it, as outlines.
                                    Some(svg) if !svg.is_ascii() => {
                                        let loaded =
                                            app.update(|cx| crate::web::fonts::ensure(svg, cx));
                                        loaded.await;
                                        let svg = app
                                            .update(|cx| crate::web::fonts::outline_text(svg, cx));
                                        Rendered::from_svg(&svg)
                                    }
                                    Some(svg) => Rendered::from_svg(svg),
                                    None if result["template"].is_string() => Rendered::View {
                                        plugin: plugin_id.clone(),
                                        view: key.language.clone(),
                                        answer: result,
                                    },
                                    None => Rendered::Failed(
                                        "the plugin returned no drawing".to_owned(),
                                    ),
                                },
                                Err(error) => Rendered::Failed(error.to_string()),
                            };
                            if let Ok(mut cache) = cache.lock() {
                                cache.insert(key, rendered);
                            }
                            generation.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                    tx
                });
                let _ = sender.unbounded_send(key);
            }
        });
        renderers
    }

    /// The languages that are rendered.
    pub fn languages(&self) -> Vec<String> {
        self.languages
            .lock()
            .map(|languages| languages.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Renders the languages of the plugins that are turned on now, drawing
    /// their blocks again.
    pub fn follow(&self, plugins: &WebPlugins) {
        if let Ok(mut languages) = self.languages.lock() {
            *languages = plugins.renderers();
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

impl BlockRenderer for WebRenderers {
    fn renders(&self, language: &str) -> bool {
        self.languages
            .lock()
            .is_ok_and(|languages| languages.contains_key(language))
    }

    fn get(&self, language: &str, source: &str, theme: &str) -> Rendered {
        let key = Key {
            language: language.to_owned(),
            source: source.to_owned(),
            theme: theme.to_owned(),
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

/// The plugins sheet in the web client: the page's registry, the engine
/// worker's workspaces and recommendations, downloads with the browser, which
/// the module's server must allow, and module files the user picks.
pub struct WebAdmin {
    pub plugins: Rc<WebPlugins>,
    pub renderers: Arc<WebRenderers>,
    pub bridge: Rc<super::bridge::Bridge>,
}

impl crate::shared::plugins::panel::PluginAdmin for WebAdmin {
    fn registry(&self) -> &Registry {
        self.plugins.registry()
    }

    fn workspaces(&self) -> crate::shared::Reply<Vec<(String, String)>> {
        let reply = self.bridge.call(refmd_web_api::Call::Workspaces);
        Box::pin(async move {
            match reply.await? {
                refmd_web_api::Reply::Workspaces { workspaces } => {
                    let items: Vec<crate::shared::WorkspaceItem> = workspaces
                        .into_iter()
                        .filter_map(|workspace| {
                            Some(crate::shared::WorkspaceItem {
                                workspace: crate::shared::ItemId::decode(&workspace.id)?,
                                name: workspace.name,
                                pending: workspace.pending,
                                can_edit: workspace.can_edit,
                                personal: workspace.personal,
                                permissions: workspace.permissions,
                                owned_by_other: workspace.owned_by_other,
                                owner_name: workspace.owner_name,
                            })
                        })
                        .collect();
                    Ok(items
                        .iter()
                        .map(|workspace| {
                            (
                                workspace.workspace.encode(),
                                crate::shared::workbench::workspace_display_name(workspace, &items)
                                    .to_string(),
                            )
                        })
                        .collect())
                }
                _ => Err(crate::i18n::tr("web.unexpected").to_string()),
            }
        })
    }

    fn download(&self, url: url::Url, _: &mut App) -> crate::shared::Reply<Vec<u8>> {
        Box::pin(async move { download(url.as_str()).await })
    }

    fn pick_module(
        &self,
        _: &mut gpui_kit::Window,
        _: &mut App,
    ) -> crate::shared::Reply<Option<Vec<u8>>> {
        Box::pin(async move {
            Ok(crate::web_backend::pick_file()
                .await?
                .map(|(_, module)| module))
        })
    }

    fn enabled_changed(&self, _: &Installed, _: bool, _: &mut App) {
        self.renderers.follow(&self.plugins);
        crate::web_backend::set_rendered_languages(self.renderers.languages());
    }

    fn logs(&self, plugin: &str) -> Vec<refmd_plugins::wasi::LogEntry> {
        self.plugins.logs(plugin)
    }

    fn clear_logs(&self, plugin: &str) {
        self.plugins.clear_logs(plugin);
    }
}

/// Downloads a module with the browser.
async fn download(url: &str) -> Result<Vec<u8>, String> {
    use wasm_bindgen_futures::JsFuture;
    let failed = |error: JsValue| {
        crate::i18n::tr_with(
            "plugins.download_failed",
            &[("error", &format!("{error:?}"))],
        )
        .to_string()
    };
    let response: web_sys::Response = JsFuture::from(window().fetch_with_str(url))
        .await
        .map_err(failed)?
        .dyn_into()
        .map_err(failed)?;
    if response.status() != 200 {
        return Err(crate::i18n::tr_with(
            "plugins.download_status",
            &[("status", &response.status().to_string())],
        )
        .to_string());
    }
    let buffer = JsFuture::from(response.array_buffer().map_err(failed)?)
        .await
        .map_err(failed)?;
    Ok(Uint8Array::new(&buffer).to_vec())
}
