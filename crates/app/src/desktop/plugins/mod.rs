//! Plugins on the desktop (docs/plugins.md): the installed modules, the
//! capabilities granted to each on this device and the workspaces whose
//! documents it may use, its settings, and one instance of each enabled
//! plugin running on its own thread. Official plugins are installed when
//! bundled at build time (`REFMD_BUNDLED_PLUGINS_DIR`) or loaded from
//! `REFMD_PLUGIN_DIR`.

pub mod host;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::channel::oneshot;
use refmd_engine::session::auth::decode_id;
use refmd_engine::{Engine, Id};
use refmd_plugins::PluginError;
use refmd_plugins::manifest::Manifest;
use refmd_plugins::native::{Instance, Runtime};
use serde_json::{Value, json};

use crate::i18n::tr_with;
pub use crate::shared::plugins::manager::{Installed, Registry, hash_hex};
use crate::shared::plugins::manager::{Official, PluginStore, SETTING, module_setting};
use host::{HostServices, Notice};

/// The CPU time of a request (docs/plugins.md, section 7).
pub const TIME_LIMIT: Duration = Duration::from_secs(2);
pub use crate::shared::plugins::manager::TASK_LIMIT;

/// Downloads a module; blocks, so it runs on a background thread.
pub fn download(url: &url::Url) -> Result<Vec<u8>, String> {
    let response = refmd_engine::session::run_blocking(refmd_engine::session::http::fetch(
        refmd_engine::session::http::FetchRequest {
            method: "GET".into(),
            url: url.clone(),
            headers: vec![("Accept".into(), "application/wasm".into())],
            body: Vec::new(),
        },
    ))
    .map_err(|error| error.to_string())?
    .map_err(|error| {
        tr_with("plugins.download_failed", &[("error", &error.to_string())]).to_string()
    })?;
    if response.status != 200 {
        return Err(tr_with(
            "plugins.download_status",
            &[("status", &response.status.to_string())],
        )
        .to_string());
    }
    Ok(response.body)
}

pub(super) struct DesktopJob {
    pub(super) method: String,
    pub(super) params: Value,
    pub(super) documents: Vec<String>,
    pub(super) limit: Duration,
    pub(super) reply: oneshot::Sender<Result<Value, PluginError>>,
}

/// The dedicated worker task of a running plugin.
struct Worker {
    jobs: UnboundedSender<DesktopJob>,
    _task: gpui_kit::Task<()>,
}

type Workers = Rc<RefCell<HashMap<String, Worker>>>;

/// The desktop keeps plugins in the engine's device settings, and runs each
/// on a thread of its own.
struct DesktopStore {
    engine: Arc<Mutex<Engine>>,
    workers: Workers,
    client_calls: crate::shared::plugins::client::ClientCalls,
}

impl DesktopStore {
    fn engine(&self) -> std::sync::MutexGuard<'_, Engine> {
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl PluginStore for DesktopStore {
    fn write(&self, name: &str, value: Option<&[u8]>) {
        let _ = self.engine().set_device_setting(name, value);
    }

    fn delete_secrets(&self, plugin: &str) {
        let _ = self.engine().delete_plugin_secrets(plugin);
    }

    fn stop(&self, plugin: &str) {
        self.client_calls.cancel_plugin_streams(plugin);
        self.workers.borrow_mut().remove(plugin);
    }
}

/// The plugins of this device: the shared registry, which it derefs to, and
/// the threads of the running ones.
pub struct PluginManager {
    engine: Arc<Mutex<Engine>>,
    registry: Registry,
    runtime: RefCell<Option<Arc<Runtime>>>,
    workers: Workers,
    notices: UnboundedSender<Notice>,
    notice_receiver: RefCell<Option<UnboundedReceiver<Notice>>>,
    /// Set when a plugin changed documents or data, which must be sent.
    wrote: Arc<AtomicBool>,
    /// Text plugins inserted in documents given to them.
    insertions: Arc<Mutex<Vec<crate::shared::plugins::Insertion>>>,
    openings: Arc<Mutex<Vec<crate::shared::plugins::Opened>>>,
    /// What the interface shares with plugins' host functions.
    client_calls: crate::shared::plugins::client::ClientCalls,
    /// The client's own RefMD server origin (if configured), forbidden as a
    /// plugin network target.
    forbidden_origin: Option<String>,
    /// Captured Micro-WASI stdout/stderr diagnostic logs per plugin.
    logs: Arc<Mutex<HashMap<String, std::collections::VecDeque<refmd_plugins::wasi::LogEntry>>>>,
}

impl std::ops::Deref for PluginManager {
    type Target = Registry;

    fn deref(&self) -> &Registry {
        &self.registry
    }
}

/// Disk cache directory for compiled Wasmtime plugin modules on desktop.
pub(crate) fn wasmtime_cache_dir() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)?;
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"));
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"));
    let dir = base.join("refmd").join("wasmtime-plugins");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

impl PluginManager {
    /// Reads the installed plugins: the official ones this build has, and
    /// those installed from files.
    pub fn new(engine: Arc<Mutex<Engine>>) -> Self {
        let (notices, notice_receiver) = unbounded();
        let workers: Workers = Rc::default();
        let client_calls = crate::shared::plugins::client::ClientCalls::default();
        let store = DesktopStore {
            engine: engine.clone(),
            workers: workers.clone(),
            client_calls: client_calls.clone(),
        };
        let records = Registry::parse_records(
            store
                .engine()
                .device_setting(SETTING)
                .ok()
                .flatten()
                .as_deref(),
        );
        let official = crate::shared::plugins::PREINSTALLED_PLUGINS
            .iter()
            .filter_map(|&(name, _, enabled, _)| {
                let module = super::preview::module(name)?;
                let manifest = Manifest::from_module(&module).ok()?;
                Some(Official {
                    manifest,
                    hash: hash_hex(&module),
                    module: Some(Arc::new(module)),
                    enabled,
                })
            })
            .collect();
        let registry = Registry::load(Box::new(store), official, records, |hash| {
            engine
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .device_setting(&module_setting(hash))
                .ok()
                .flatten()
        });
        for plugin in registry.plugins() {
            client_calls.set_settings(&plugin.manifest.id, plugin.record.settings.clone());
        }
        let manager = Self {
            engine,
            registry,
            runtime: RefCell::new(None),
            workers,
            notices,
            notice_receiver: RefCell::new(Some(notice_receiver)),
            wrote: Arc::new(AtomicBool::new(false)),
            insertions: Arc::default(),
            openings: Arc::default(),
            client_calls,
            forbidden_origin: None,
            logs: Arc::default(),
        };
        super::preview::set_rendered_languages(manager.renderer_modules().keys().cloned());
        manager
    }

    /// Configures the client's own RefMD server origin so plugins cannot issue
    /// network calls to it.
    pub fn with_forbidden_origin(mut self, origin: Option<String>) -> Self {
        self.forbidden_origin = origin;
        self
    }

    /// The notifications plugins show, once.
    pub fn take_notices(&self) -> Option<UnboundedReceiver<Notice>> {
        self.notice_receiver.borrow_mut().take()
    }

    /// Whether plugins changed anything since the last call.
    pub fn take_wrote(&self) -> bool {
        self.wrote.swap(false, Ordering::Relaxed)
    }

    /// Returns captured stdout/stderr diagnostic logs for `plugin`.
    pub fn logs(&self, plugin: &str) -> Vec<refmd_plugins::wasi::LogEntry> {
        self.logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(plugin)
            .map(|entries| entries.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Enabled renderer plugins mapped by fenced code block language:
    /// `language -> (plugin_id, wasm_module_bytes)`.
    pub fn renderer_modules(&self) -> HashMap<String, (String, Arc<Vec<u8>>)> {
        let mut languages = HashMap::new();
        for plugin in self.registry.plugins() {
            if self.registry.is_enabled(&plugin.manifest.id)
                && let Some(module) = plugin.module.as_ref()
            {
                for renderer in &plugin.manifest.contributes.renderers {
                    languages
                        .entry(renderer.language.clone())
                        .or_insert_with(|| (plugin.manifest.id.clone(), module.clone()));
                }
            }
        }
        languages
    }

    /// Returns the shared Wasmtime runtime (lazily initialized once per session).
    pub fn shared_runtime(&self) -> Result<Arc<Runtime>, PluginError> {
        self.runtime()
    }

    /// Clears captured stdout/stderr diagnostic logs for `plugin`.
    pub fn clear_logs(&self, plugin: &str) {
        self.logs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(plugin);
    }

    fn runtime(&self) -> Result<Arc<Runtime>, PluginError> {
        if let Some(runtime) = self.runtime.borrow().as_ref() {
            return Ok(runtime.clone());
        }
        let cache = wasmtime_cache_dir();
        let runtime = Arc::new(Runtime::with_cache(cache.as_deref()).or_else(|_| Runtime::new())?);
        *self.runtime.borrow_mut() = Some(runtime.clone());
        Ok(runtime)
    }

    /// Sends a request to an enabled plugin, starting it if needed, and
    /// gives it `documents`.
    pub fn request(
        &self,
        id: &str,
        method: &str,
        params: Value,
        documents: Vec<String>,
        limit: Duration,
        executor: &gpui_kit::BackgroundExecutor,
    ) -> oneshot::Receiver<Result<Value, PluginError>> {
        let (reply, receiver) = oneshot::channel();
        let job = DesktopJob {
            method: method.to_owned(),
            params,
            documents,
            limit,
            reply,
        };
        let Some(plugin) = self.plugin(id).filter(|_| self.registry.is_enabled(id)) else {
            let _ = job.reply.send(Err(PluginError::new(
                "not_found",
                "the plugin is turned off",
            )));
            return receiver;
        };
        let mut workers = self.workers.borrow_mut();
        if !workers.contains_key(id) {
            match self.runtime() {
                Ok(runtime) => {
                    workers.insert(id.to_owned(), self.spawn(runtime, &plugin, executor));
                }
                Err(error) => {
                    let _ = job.reply.send(Err(error));
                    return receiver;
                }
            }
        }
        if let Err(failed) = workers[id].jobs.unbounded_send(job) {
            workers.remove(id);
            let _ = failed
                .into_inner()
                .reply
                .send(Err(PluginError::failed("the plugin stopped")));
        }
        receiver
    }

    fn spawn(
        &self,
        runtime: Arc<Runtime>,
        plugin: &Installed,
        executor: &gpui_kit::BackgroundExecutor,
    ) -> Worker {
        let (jobs, mut receiver) = unbounded::<DesktopJob>();
        let worker_jobs = jobs.clone();
        let engine = Arc::downgrade(&self.engine);
        let notices = self.notices.clone();
        let wrote = self.wrote.clone();
        let insertions = self.insertions.clone();
        let openings = self.openings.clone();
        let client_calls = self.client_calls.clone();
        let logs = self.logs.clone();
        let id = plugin.manifest.id.clone();
        let types = plugin.document_types();
        let module = plugin.module.clone().unwrap_or_default();
        let record = plugin.record.clone();
        client_calls.set_settings(&id, record.settings.clone());
        let access = self.registry.effective_access(&id);
        let grants = access.grants;
        let personal = access.personal;
        let active_workspace = self
            .registry
            .active_workspace()
            .and_then(|ws| decode_id(&ws));
        let forbidden_origin = self.forbidden_origin.clone();
        let workspaces: BTreeSet<Id> = access
            .workspaces
            .iter()
            .filter_map(|workspace| decode_id(workspace))
            .collect();
        let task = executor
            .dedicated()
            .name(format!("refmd-plugin-{}", plugin.manifest.id))
            .spawn(move |_local| async move {
                let mut instance: Option<Instance<HostServices>> = None;
                while let Some(job) = receiver.next().await {
                    if instance.is_none() {
                        let started = start(
                            &runtime,
                            &module,
                            &grants,
                            &record.settings,
                            HostServices::new(
                                engine.clone(),
                                workspaces.clone(),
                                notices.clone(),
                                wrote.clone(),
                            )
                            .for_plugin(
                                &id,
                                types.clone(),
                                &grants,
                                insertions.clone(),
                                openings.clone(),
                                client_calls.clone(),
                            )
                            .with_scope(personal, active_workspace)
                            .with_forbidden_origin(forbidden_origin.clone())
                            .with_job_sender(worker_jobs.clone()),
                        );
                        match started {
                            Ok(mut started) => {
                                let new_logs = started.drain_logs();
                                if !new_logs.is_empty() {
                                    let mut map = logs
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                    let buf = map.entry(id.clone()).or_default();
                                    for entry in new_logs {
                                        if buf.len() >= refmd_plugins::wasi::MAX_LOG_LINES {
                                            buf.pop_front();
                                        }
                                        buf.push_back(entry);
                                    }
                                }
                                instance = Some(started);
                            }
                            Err(error) => {
                                let _ = job.reply.send(Err(error));
                                continue;
                            }
                        }
                    }
                    let Some(running) = instance.as_mut() else {
                        continue;
                    };
                    running.services().context = job.documents.iter().cloned().collect();
                    let result = running.request(&job.method, job.params, job.documents, job.limit);
                    client_calls.clear_progress(&id);
                    let new_logs = running.drain_logs();
                    if !new_logs.is_empty() {
                        let mut map = logs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        let buf = map.entry(id.clone()).or_default();
                        for entry in new_logs {
                            if buf.len() >= refmd_plugins::wasi::MAX_LOG_LINES {
                                buf.pop_front();
                            }
                            buf.push_back(entry);
                        }
                    }
                    // An instance that trapped or ran out of time is
                    // discarded (docs/plugins.md, section 2.7).
                    if let Err(error) = &result
                        && (error.code == "limit"
                            || error.message.contains("wasm trap")
                            || error.message.contains("wasm backtrace"))
                    {
                        instance = None;
                    }
                    let _ = job.reply.send(result);
                }
            });
        Worker { jobs, _task: task }
    }
}

/// The plugins sheet on the desktop: the manager's registry, the engine's
/// workspaces and recommendations, downloads on a background thread, and
/// module files the user picks.
pub struct DesktopAdmin {
    pub backend: Rc<super::backend::Backend>,
    pub manager: Rc<PluginManager>,
}

impl crate::shared::plugins::panel::PluginAdmin for DesktopAdmin {
    fn registry(&self) -> &Registry {
        &self.manager
    }

    fn workspaces(&self) -> crate::shared::Reply<Vec<(String, String)>> {
        let items: Vec<crate::shared::WorkspaceItem> = self
            .backend
            .engine()
            .workspaces()
            .unwrap_or_default()
            .into_iter()
            .map(|summary| crate::shared::WorkspaceItem {
                workspace: crate::shared::ItemId(summary.workspace.0),
                name: summary.name,
                pending: summary.pending,
                can_edit: summary.can_edit,
                personal: summary.personal,
                permissions: summary.permissions,
                owned_by_other: summary.owned_by_other,
                owner_name: summary.owner_name,
            })
            .collect();
        let workspaces = items
            .iter()
            .map(|workspace| {
                (
                    workspace.workspace.encode(),
                    crate::shared::workbench::workspace_display_name(workspace, &items).to_string(),
                )
            })
            .collect();
        Box::pin(futures::future::ready(Ok(workspaces)))
    }

    fn download(&self, url: url::Url, cx: &mut gpui_kit::App) -> crate::shared::Reply<Vec<u8>> {
        let task = gpui_kit::AppContext::background_spawn(cx, async move { download(&url) });
        Box::pin(task)
    }

    fn pick_module(
        &self,
        _: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> crate::shared::Reply<Option<Vec<u8>>> {
        let paths = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(crate::i18n::tr("plugins.install")),
        });
        Box::pin(async move {
            let Ok(Ok(Some(paths))) = paths.await else {
                return Ok(None);
            };
            let Some(path) = paths.into_iter().next() else {
                return Ok(None);
            };
            std::fs::read(&path).map(Some).map_err(|error| {
                tr_with("attach.read_failed", &[("error", &error.to_string())]).to_string()
            })
        })
    }

    fn enabled_changed(&self, _: &Installed, _: bool, cx: &mut gpui_kit::App) {
        let renderers = super::preview::Renderers::global(cx);
        renderers.bind_manager(&self.manager, cx);
    }

    fn logs(&self, plugin: &str) -> Vec<refmd_plugins::wasi::LogEntry> {
        self.manager.logs(plugin)
    }

    fn clear_logs(&self, plugin: &str) {
        self.manager.clear_logs(plugin);
    }
}

/// The shared interface runs plugins through the manager (docs/plugins.md).
impl crate::shared::plugins::PluginHost for PluginManager {
    fn installed(&self) -> Vec<crate::shared::plugins::PluginInfo> {
        self.registry.infos()
    }

    fn request(
        &self,
        plugin: &str,
        method: &str,
        params: Value,
        documents: Vec<String>,
        cx: &gpui_kit::App,
    ) -> crate::shared::plugins::PluginReply {
        let executor = cx.background_executor().clone();
        let reply = PluginManager::request(
            self, plugin, method, params, documents, TIME_LIMIT, &executor,
        );
        Box::pin(wait(reply, executor))
    }

    fn take_wrote(&self) -> bool {
        PluginManager::take_wrote(self)
    }

    fn take_insertions(&self) -> Vec<crate::shared::plugins::Insertion> {
        std::mem::take(
            &mut *self
                .insertions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn take_openings(&self) -> Vec<crate::shared::plugins::Opened> {
        std::mem::take(
            &mut *self
                .openings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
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
        _allows_personal_plugins: bool,
    ) {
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

    fn is_loaded(&self) -> bool {
        self.registry.is_loaded()
    }
}

/// The reply to a request, once the plugin's thread has given it.
pub async fn wait(
    reply: oneshot::Receiver<Result<Value, PluginError>>,
    executor: gpui_kit::BackgroundExecutor,
) -> Result<Value, PluginError> {
    executor
        .spawn(async move {
            reply
                .await
                .unwrap_or_else(|_| Err(PluginError::failed("the plugin stopped")))
        })
        .await
}

/// The notifications plugins have shown since the last call.
pub fn pending_notices(notices: &mut UnboundedReceiver<Notice>) -> Vec<Notice> {
    let mut pending = Vec::new();
    while let Ok(notice) = notices.try_recv() {
        pending.push(notice);
    }
    pending
}

/// Instantiates a plugin and activates it with its grants and settings.
fn start(
    runtime: &Runtime,
    module: &[u8],
    grants: &refmd_plugins::capability::Grants,
    settings: &Value,
    services: HostServices,
) -> Result<Instance<HostServices>, PluginError> {
    let loaded = runtime.load(module)?;
    let mut instance = Instance::new(runtime, &loaded, grants.clone(), services)?;
    let capabilities: Vec<String> = grants.0.iter().cloned().map(String::from).collect();
    instance.request(
        "plugin.activate",
        json!({
            "capabilities": capabilities,
            "settings": settings,
            "language": crate::i18n::current().tag(),
        }),
        Vec::new(),
        TIME_LIMIT,
    )?;
    Ok(instance)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use refmd_engine::Engine;
    use refmd_engine::store::{DatabaseKey, Store};
    use refmd_plugins::capability::Capability;

    use super::PluginManager;

    fn leb(mut value: usize, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    /// A module that holds only a manifest.
    fn module(manifest: &str) -> Vec<u8> {
        let mut section = Vec::new();
        leb("refmd-plugin".len(), &mut section);
        section.extend_from_slice(b"refmd-plugin");
        section.extend_from_slice(manifest.as_bytes());
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.push(0);
        leb(section.len(), &mut module);
        module.extend_from_slice(&section);
        module
    }

    #[test]
    fn installs_grants_and_uninstalls_plugins_from_files() {
        let engine = Arc::new(Mutex::new(
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap(),
        ));
        let manager = PluginManager::new(engine.clone());
        let manifest = r#"{"id":"org.example.board","name":"Board","version":"1.0.0","publisher":"Example","format":1,"capabilities":["documents:read","network:user"]}"#;
        let candidate = manager.inspect(module(manifest)).unwrap();
        assert_eq!(candidate.manifest.id, "org.example.board");
        assert_eq!(candidate.hash.len(), 96);
        manager.install(candidate).unwrap();
        let installed = manager.plugin("org.example.board").unwrap();
        assert!(installed.record.enabled && installed.record.grants.0.is_empty());

        // Only what the manifest asks for, or a server for network:user.
        manager
            .set_grant("org.example.board", Capability::ReadDocuments, true)
            .unwrap();
        manager
            .set_grant(
                "org.example.board",
                Capability::user_origin("https://git.example.com/x").unwrap(),
                true,
            )
            .unwrap();
        assert!(
            manager
                .set_grant("org.example.board", Capability::Credentials, true)
                .is_err()
        );
        manager.set_workspace("org.example.board", "AAAA", true);

        // Recorded on the device.
        let reloaded = PluginManager::new(engine.clone());
        let record = reloaded.plugin("org.example.board").unwrap().record;
        assert!(
            record
                .grants
                .allows(&Capability::Network("https://git.example.com".into()))
        );
        assert!(record.workspaces.contains("AAAA"));

        // A module from a file claiming the same identifier is another
        // plugin: it isn't installed over the first, and replacing it
        // carries nothing over, secrets included.
        engine
            .lock()
            .unwrap()
            .set_plugin_secret("org.example.board", "token", Some("t"))
            .unwrap();
        let narrower = r#"{"id":"org.example.board","name":"Board","version":"1.1.0","publisher":"Example","format":1,"capabilities":["documents:read"]}"#;
        let impostor = reloaded.inspect(module(narrower)).unwrap();
        assert!(reloaded.collides(&impostor));
        assert!(reloaded.install(impostor.clone()).is_err());
        reloaded.replace(impostor);
        let record = reloaded.plugin("org.example.board").unwrap().record;
        assert!(record.grants.0.is_empty() && record.workspaces.is_empty());
        assert_eq!(
            engine
                .lock()
                .unwrap()
                .plugin_secret("org.example.board", "token")
                .unwrap(),
            None
        );

        // A module downloaded again from the address a plugin came from is
        // an update, and keeps the grants the new version still permits.
        let source = Some("https://example.com/board.wasm".to_owned());
        let mut first = reloaded.inspect(module(manifest)).unwrap();
        first.source = source.clone();
        reloaded.replace(first);
        reloaded
            .set_grant("org.example.board", Capability::ReadDocuments, true)
            .unwrap();
        reloaded
            .set_grant(
                "org.example.board",
                Capability::Network("https://git.example.com".into()),
                true,
            )
            .unwrap();
        let mut update = reloaded.inspect(module(narrower)).unwrap();
        update.source = source.clone();
        assert!(!reloaded.collides(&update));
        reloaded.install(update).unwrap();
        let record = reloaded.plugin("org.example.board").unwrap().record;
        assert!(record.grants.allows(&Capability::ReadDocuments));
        assert!(
            !record
                .grants
                .allows(&Capability::Network("https://git.example.com".into()))
        );
        // From another address, it is another plugin again.
        let mut elsewhere = reloaded.inspect(module(manifest)).unwrap();
        elsewhere.source = Some("https://evil.example/board.wasm".to_owned());
        assert!(reloaded.collides(&elsewhere));

        // Uninstalling deletes its secrets unless the user keeps them.
        engine
            .lock()
            .unwrap()
            .set_plugin_secret("org.example.board", "token", Some("t"))
            .unwrap();
        reloaded.uninstall("org.example.board", true);
        assert!(
            engine
                .lock()
                .unwrap()
                .plugin_secret("org.example.board", "token")
                .unwrap()
                .is_some()
        );
        let mut again = reloaded.inspect(module(manifest)).unwrap();
        again.source = source;
        reloaded.install(again).unwrap();
        reloaded.uninstall("org.example.board", false);
        assert_eq!(
            engine
                .lock()
                .unwrap()
                .plugin_secret("org.example.board", "token")
                .unwrap(),
            None
        );
        assert!(
            PluginManager::new(engine)
                .plugin("org.example.board")
                .is_none()
        );
    }
}
