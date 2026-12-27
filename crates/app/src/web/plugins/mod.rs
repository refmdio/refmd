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

mod renderers;
mod store;
mod worker;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::{Rc, Weak};

use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use gpui_kit::App;
use refmd_plugins::PluginError;
use refmd_plugins::manifest::Manifest;
use serde_json::{Value, json};

use crate::shared::plugins::manager::{Installed, Official, Registry};
use crate::shared::plugins::{Insertion, PluginHost, PluginInfo, PluginReply};

pub use renderers::{WebAdmin, WebRenderers};
pub(super) use store::PLUGIN_SYNC_KEY;
use store::{
    WebStore, clear_task_run_timestamps, record_task_ran, run_under_web_lock,
    task_recently_ran_in_any_tab,
};
use worker::{Instance, schedule_idle_terminate};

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
const RENDERER_IDLE_MS: i32 = 180_000;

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
        let client_calls = crate::shared::plugins::client::ClientCalls::default();
        let store = WebStore::new(bridge.clone(), running.clone(), client_calls.clone());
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
            client_calls,
            logs: RefCell::default(),
            active_workspace_allows_personal: Cell::new(true),
        })
    }

    pub(super) fn shared_client_calls(&self) -> &crate::shared::plugins::client::ClientCalls {
        &self.client_calls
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
        let request = bridge.call(refmd_model::Call::PluginState);
        let this = self.clone();
        Box::pin(async move {
            let Ok(refmd_model::Reply::PluginState { records, modules }) = request.await else {
                return;
            };
            let records = Registry::parse_records(
                records
                    .and_then(|records| refmd_model::decode_bytes(&records))
                    .as_deref(),
            );
            let modules: HashMap<String, Vec<u8>> = modules
                .into_iter()
                .filter_map(|(hash, module)| Some((hash, refmd_model::decode_bytes(&module)?)))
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
    ///
    /// Returns raw JSON text so engine responses pass straight to the plugin
    /// worker without an extra UI-thread parse/re-serialize cycle.
    async fn host_call(
        self: Rc<Self>,
        plugin: String,
        context: Vec<String>,
        call: Value,
    ) -> String {
        let method = call["method"].as_str().unwrap_or_default().to_owned();
        let failed = |error: PluginError| {
            json!({ "error": { "code": error.code, "message": error.message } }).to_string()
        };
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
            return r#"{"result":null}"#.to_owned();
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
            })
            .to_string();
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
                    "not an HTTPS or explicit-port loopback HTTP URL without user information",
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
            if refmd_plugins::capability::is_forbidden_target_origin(url, &own_origin) {
                return failed(PluginError::denied(
                    "plugins cannot reach the client's server",
                ));
            }
            return match super::extension_bridge::fetch(&call["params"]).await {
                Ok(value) => json!({ "result": value }).to_string(),
                Err(error) => failed(error),
            };
        }
        if method == "network.stream" {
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
                    "not an HTTPS or explicit-port loopback HTTP URL without user information",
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
            if refmd_plugins::capability::is_forbidden_target_origin(url, &own_origin) {
                return failed(PluginError::denied(
                    "plugins cannot reach the client's server",
                ));
            }
            return match self.start_web_stream(&plugin, context, &call["params"]) {
                Ok(value) => json!({ "result": value }).to_string(),
                Err(error) => failed(error),
            };
        }
        if method == "network.cancel" {
            let Some(stream) = call["params"]["stream"].as_str() else {
                return failed(PluginError::invalid("no stream"));
            };
            self.client_calls.cancel_stream(&plugin, stream);
            return r#"{"result":{}}"#.to_owned();
        }
        if matches!(
            method.as_str(),
            "view.update"
                | "view.timer"
                | "view.presence"
                | "workspace.tabs"
                | "commands.list"
                | "commands.run"
                | "settings.get"
                | "settings.set"
                | "progress.set"
        ) {
            if method == "view.presence"
                && access.personal
                && !self.active_workspace_allows_personal.get()
            {
                return failed(PluginError::denied(
                    "personal plugins with presence access are not permitted in this workspace",
                ));
            }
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
                Ok(value) => json!({ "result": value }).to_string(),
                Err(error) => failed(error),
            };
        }
        let Some(bridge) = self.bridge.borrow().clone() else {
            return failed(PluginError::failed("the account is closed"));
        };
        let grants = &access.grants;
        let request = refmd_model::Call::PluginHost {
            plugin: plugin.clone(),
            types: entry.document_types(),
            workspaces: access.workspaces.iter().cloned().collect(),
            reads: grants.allows(&refmd_plugins::capability::Capability::ReadDocuments),
            writes: grants.allows(&refmd_plugins::capability::Capability::WriteDocuments),
            writes_comments: grants.allows(&refmd_plugins::capability::Capability::WriteComments),
            personal: access.personal,
            context,
            method,
            params: call["params"].to_string(),
        };
        match bridge.call(request).await {
            Ok(refmd_model::Reply::PluginHost {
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
                response
            }
            Ok(_) => failed(PluginError::failed("the engine answered unexpectedly")),
            Err(error) => failed(PluginError::failed(error)),
        }
    }

    fn start_web_stream(
        self: &Rc<Self>,
        plugin: &str,
        context: Vec<String>,
        request: &Value,
    ) -> Result<Value, PluginError> {
        use refmd_plugins::stream::RequestedStreamFormat;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let requested_format =
            RequestedStreamFormat::parse(request.get("format")).map_err(PluginError::invalid)?;
        let instance = match request.get("instance") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => {
                return Err(PluginError::invalid(
                    "instance must be a non-empty string when provided",
                ));
            }
        };

        let cancelled = Arc::new(AtomicBool::new(false));
        let abort_controller = web_sys::AbortController::new().ok();
        let ext_stream_id: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));

        let cancel_flag = cancelled.clone();
        let stream_id = self.client_calls.register_stream(
            plugin,
            instance.as_deref(),
            Arc::new(move || {
                cancel_flag.store(true, Ordering::Relaxed);
            }),
        )?;

        let plugins = self.clone();
        let plugin_id = plugin.to_owned();
        let sid = stream_id.clone();
        let req_val = request.clone();
        wasm_bindgen_futures::spawn_local(async move {
            super::extension_bridge::run_web_stream_task(
                plugins,
                plugin_id,
                sid,
                instance,
                context,
                req_val,
                requested_format,
                cancelled,
                abort_controller,
                ext_stream_id,
            )
            .await;
        });

        Ok(json!({ "stream": stream_id }))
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
