//! Plugins on the desktop (docs/plugins.md): the installed modules, the
//! capabilities granted to each on this device and the workspaces whose
//! documents it may use, its settings, and one instance of each enabled
//! plugin running on its own thread. The official plugins are installed with
//! the client: the Mermaid and mathematics renderers enabled, and Git
//! disabled until the user turns it on and grants it what it needs.

pub mod host;
pub mod panel;
pub mod recommend;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::channel::oneshot;
use refmd_engine::session::auth::decode_id;
use refmd_engine::{Engine, Id};
use refmd_plugins::PluginError;
use refmd_plugins::capability::{Capability, Grants};
use refmd_plugins::manifest::Manifest;
use refmd_plugins::native::{Instance, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::i18n::{tr, tr_with};
use host::{HostServices, Notice};

/// The CPU time of a request (docs/plugins.md, section 6).
pub const TIME_LIMIT: Duration = Duration::from_secs(2);
/// The CPU time of a background task.
pub const TASK_LIMIT: Duration = Duration::from_secs(10);

/// The device setting that records the installed plugins.
const SETTING: &str = "plugins";

/// The official plugins: module name, and whether they start enabled.
const OFFICIAL: [(&str, bool); 3] = [
    ("refmd_plugin_mermaid", true),
    ("refmd_plugin_math", true),
    ("refmd_plugin_git", false),
];

/// What this device records about an installed plugin.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub enabled: bool,
    #[serde(default)]
    pub grants: Grants,
    /// The workspaces whose documents the plugin may read and change, by
    /// their base64url identifiers.
    #[serde(default)]
    pub workspaces: BTreeSet<String>,
    #[serde(default)]
    pub settings: Value,
    /// For a plugin installed from a file, the hash of its module, which is
    /// kept in the device settings.
    #[serde(default)]
    pub module: Option<String>,
    /// The address a plugin was installed from, where updates are looked
    /// for.
    #[serde(default)]
    pub source: Option<String>,
}

/// An installed plugin.
#[derive(Clone)]
pub struct Installed {
    pub manifest: Manifest,
    pub record: Record,
    /// Bundled with the client.
    pub official: bool,
    /// The module's SHA-384 hash in hexadecimal.
    pub hash: String,
    module: Arc<Vec<u8>>,
}

impl Installed {
    pub fn name(&self) -> String {
        crate::shared::plugins::localized(&self.manifest.name)
    }

    /// The commands the plugin contributes: identifier and title.
    pub fn commands(&self) -> Vec<(String, String)> {
        self.manifest
            .contributes
            .commands
            .iter()
            .filter_map(|command| {
                Some((
                    command["id"].as_str()?.to_owned(),
                    crate::shared::plugins::localized(&command["title"]),
                ))
            })
            .collect()
    }
}

/// A module chosen for installation, before the user confirms it.
#[derive(Clone)]
pub struct Candidate {
    pub manifest: Manifest,
    pub hash: String,
    module: Arc<Vec<u8>>,
    /// The address it was downloaded from.
    pub source: Option<String>,
}

/// The address a plugin may be downloaded from: HTTPS, or plain HTTP on the
/// loopback interface for development.
pub fn module_url(text: &str) -> Option<url::Url> {
    let url: url::Url = text.trim().parse().ok()?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let allowed = url.scheme() == "https" || url.scheme() == "http" && loopback;
    (allowed && url.username().is_empty() && url.password().is_none()).then_some(url)
}

/// Downloads a module; blocks, so it runs on a background thread.
pub fn download(url: &url::Url) -> Result<Vec<u8>, String> {
    let response = refmd_engine::session::run_blocking(refmd_engine::session::fetch::fetch(
        refmd_engine::session::fetch::FetchRequest {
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

struct Job {
    method: String,
    params: Value,
    documents: Vec<String>,
    limit: Duration,
    reply: oneshot::Sender<Result<Value, PluginError>>,
}

/// The thread of a running plugin.
struct Worker {
    jobs: Sender<Job>,
}

pub fn hash_hex(module: &[u8]) -> String {
    refmd_protocol::suite::hash::sha384(&[module])
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn module_setting(hash: &str) -> String {
    format!("plugin-module.{hash}")
}

/// The plugins of this device.
pub struct PluginManager {
    engine: Arc<Mutex<Engine>>,
    runtime: RefCell<Option<Arc<Runtime>>>,
    plugins: RefCell<Vec<Installed>>,
    workers: RefCell<HashMap<String, Worker>>,
    notices: UnboundedSender<Notice>,
    notice_receiver: RefCell<Option<UnboundedReceiver<Notice>>>,
    /// Set when a plugin changed documents or data, which must be sent.
    wrote: Arc<AtomicBool>,
    /// Text plugins inserted in documents given to them.
    insertions: Arc<Mutex<Vec<crate::shared::plugins::Insertion>>>,
}

impl PluginManager {
    pub fn new(engine: Arc<Mutex<Engine>>) -> Self {
        let (notices, notice_receiver) = unbounded();
        let manager = Self {
            engine,
            runtime: RefCell::new(None),
            plugins: RefCell::new(Vec::new()),
            workers: RefCell::new(HashMap::new()),
            notices,
            notice_receiver: RefCell::new(Some(notice_receiver)),
            wrote: Arc::new(AtomicBool::new(false)),
            insertions: Arc::default(),
        };
        manager.load();
        manager
    }

    fn engine(&self) -> std::sync::MutexGuard<'_, Engine> {
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn records(&self) -> HashMap<String, Record> {
        self.engine()
            .device_setting(SETTING)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Reads the installed plugins: the official ones this build has, and
    /// those installed from files.
    fn load(&self) {
        let records = self.records();
        let mut plugins = Vec::new();
        for (name, enabled) in OFFICIAL {
            let Some(module) = super::preview::module(name) else {
                continue;
            };
            let Ok(manifest) = Manifest::from_module(&module) else {
                continue;
            };
            let record = records.get(&manifest.id).cloned().unwrap_or(Record {
                enabled,
                ..Record::default()
            });
            plugins.push(Installed {
                hash: hash_hex(&module),
                manifest,
                record,
                official: true,
                module: Arc::new(module),
            });
        }
        for (id, record) in &records {
            let Some(hash) = &record.module else {
                continue;
            };
            if plugins.iter().any(|plugin| &plugin.manifest.id == id) {
                continue;
            }
            let module = self
                .engine()
                .device_setting(&module_setting(hash))
                .ok()
                .flatten();
            let Some(module) = module else {
                continue;
            };
            let Ok(manifest) = Manifest::from_module(&module) else {
                continue;
            };
            plugins.push(Installed {
                hash: hash.clone(),
                manifest,
                record: record.clone(),
                official: false,
                module: Arc::new(module),
            });
        }
        *self.plugins.borrow_mut() = plugins;
    }

    fn save(&self) {
        let records: HashMap<String, Record> = self
            .plugins
            .borrow()
            .iter()
            .map(|plugin| (plugin.manifest.id.clone(), plugin.record.clone()))
            .collect();
        let bytes = serde_json::to_vec(&records).expect("JSON");
        let _ = self.engine().set_device_setting(SETTING, Some(&bytes));
    }

    pub fn plugins(&self) -> Vec<Installed> {
        self.plugins.borrow().clone()
    }

    pub fn plugin(&self, id: &str) -> Option<Installed> {
        self.plugins
            .borrow()
            .iter()
            .find(|plugin| plugin.manifest.id == id)
            .cloned()
    }

    /// Changes what this device records about a plugin, and restarts it so
    /// that the change applies.
    pub fn update(&self, id: &str, change: impl FnOnce(&mut Record)) {
        if let Some(plugin) = self
            .plugins
            .borrow_mut()
            .iter_mut()
            .find(|plugin| plugin.manifest.id == id)
        {
            change(&mut plugin.record);
        }
        self.workers.borrow_mut().remove(id);
        self.save();
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) {
        self.update(id, |record| record.enabled = enabled);
    }

    /// Grants or withdraws a capability the plugin's manifest permits.
    pub fn set_grant(&self, id: &str, capability: Capability, granted: bool) -> Result<(), String> {
        let plugin = self
            .plugin(id)
            .ok_or_else(|| tr("plugins.not_installed").to_string())?;
        if !plugin.manifest.permits(&capability) {
            return Err(tr("plugins.not_requested").to_string());
        }
        self.update(id, |record| {
            if granted {
                record.grants.0.insert(capability);
            } else {
                record.grants.0.remove(&capability);
            }
        });
        Ok(())
    }

    pub fn set_workspace(&self, id: &str, workspace: &str, chosen: bool) {
        self.update(id, |record| {
            if chosen {
                record.workspaces.insert(workspace.to_owned());
            } else {
                record.workspaces.remove(workspace);
            }
        });
    }

    pub fn set_settings(&self, id: &str, settings: Value) {
        self.update(id, |record| record.settings = settings);
    }

    /// Reads a module the user chose to install, for confirmation.
    pub fn inspect(&self, module: Vec<u8>) -> Result<Candidate, String> {
        let manifest = Manifest::from_module(&module).map_err(|error| error.message)?;
        if self
            .plugins
            .borrow()
            .iter()
            .any(|plugin| plugin.official && plugin.manifest.id == manifest.id)
        {
            return Err(format!(
                "{} is bundled with RefMD.",
                crate::shared::plugins::localized(&manifest.name)
            ));
        }
        Ok(Candidate {
            hash: hash_hex(&module),
            manifest,
            module: Arc::new(module),
            source: None,
        })
    }

    /// Whether a module would replace a different plugin that claims the
    /// same identifier: one installed from a file, or from another address.
    /// Only a module downloaded again from the address an installed plugin
    /// came from continues it (an update).
    pub fn collides(&self, candidate: &Candidate) -> bool {
        self.plugin(&candidate.manifest.id)
            .is_some_and(|installed| {
                installed.official
                    || installed.record.source.is_none()
                    || installed.record.source != candidate.source
            })
    }

    /// Installs a confirmed module, enabled and granted nothing; or updates
    /// the plugin it continues, keeping the grants the new version still
    /// permits. Refuses a module that would take over another plugin's
    /// identifier, which needs [`PluginManager::replace`].
    pub fn install(&self, candidate: Candidate) -> Result<(), String> {
        if self.collides(&candidate) {
            return Err(crate::i18n::tr("plugins.collision").to_string());
        }
        let previous = self
            .plugin(&candidate.manifest.id)
            .map(|installed| installed.record);
        self.store(candidate, previous);
        Ok(())
    }

    /// Replaces a plugin that claims the same identifier with another
    /// module, after the user confirmed it: nothing of the old plugin's on
    /// this device carries over, not its grants, workspaces, settings, or
    /// secrets.
    pub fn replace(&self, candidate: Candidate) {
        let id = candidate.manifest.id.clone();
        if self.plugin(&id).is_some_and(|installed| installed.official) {
            return;
        }
        let _ = self.engine().delete_plugin_secrets(&id);
        self.store(candidate, None);
    }

    fn store(&self, candidate: Candidate, previous: Option<Record>) {
        let id = candidate.manifest.id.clone();
        let _ = self
            .engine()
            .set_device_setting(&module_setting(&candidate.hash), Some(&candidate.module));
        let mut record = previous.unwrap_or(Record {
            enabled: true,
            ..Record::default()
        });
        record
            .grants
            .0
            .retain(|capability| candidate.manifest.permits(capability));
        record.source = candidate.source.clone();
        if let Some(old) = record.module.replace(candidate.hash.clone())
            && old != candidate.hash
        {
            let _ = self
                .engine()
                .set_device_setting(&module_setting(&old), None);
        }
        let installed = Installed {
            manifest: candidate.manifest,
            record,
            official: false,
            hash: candidate.hash,
            module: candidate.module,
        };
        let mut plugins = self.plugins.borrow_mut();
        match plugins.iter().position(|plugin| plugin.manifest.id == id) {
            Some(index) => plugins[index] = installed,
            None => plugins.push(installed),
        }
        drop(plugins);
        self.workers.borrow_mut().remove(&id);
        self.save();
    }

    /// Removes a plugin installed from a file or an address, and its
    /// secrets on this device unless the user keeps them for a
    /// reinstallation. Its data in the workspaces stays.
    pub fn uninstall(&self, id: &str, keep_secrets: bool) {
        let removed = {
            let mut plugins = self.plugins.borrow_mut();
            let index = plugins
                .iter()
                .position(|plugin| plugin.manifest.id == id && !plugin.official);
            index.map(|index| plugins.remove(index))
        };
        if let Some(plugin) = removed {
            let _ = self
                .engine()
                .set_device_setting(&module_setting(&plugin.hash), None);
            if !keep_secrets {
                let _ = self.engine().delete_plugin_secrets(id);
            }
        }
        self.workers.borrow_mut().remove(id);
        self.save();
    }

    /// The commands of the enabled plugins: plugin, command, and title.
    pub fn commands(&self) -> Vec<(String, String, String)> {
        self.plugins
            .borrow()
            .iter()
            .filter(|plugin| plugin.record.enabled)
            .flat_map(|plugin| {
                plugin
                    .commands()
                    .into_iter()
                    .map(|(command, title)| (plugin.manifest.id.clone(), command, title))
            })
            .collect()
    }

    /// The background tasks of the enabled plugins: plugin, task, and
    /// interval.
    pub fn tasks(&self) -> Vec<(String, String, Duration)> {
        self.plugins
            .borrow()
            .iter()
            .filter(|plugin| plugin.record.enabled)
            .flat_map(|plugin| {
                plugin.manifest.contributes.tasks.iter().map(|task| {
                    (
                        plugin.manifest.id.clone(),
                        task.id.clone(),
                        Duration::from_secs(u64::from(task.interval_minutes.max(1)) * 60),
                    )
                })
            })
            .collect()
    }

    /// The notifications plugins show, once.
    pub fn take_notices(&self) -> Option<UnboundedReceiver<Notice>> {
        self.notice_receiver.borrow_mut().take()
    }

    /// Whether plugins changed anything since the last call.
    pub fn take_wrote(&self) -> bool {
        self.wrote.swap(false, Ordering::Relaxed)
    }

    fn runtime(&self) -> Result<Arc<Runtime>, PluginError> {
        if let Some(runtime) = self.runtime.borrow().as_ref() {
            return Ok(runtime.clone());
        }
        let runtime = Arc::new(Runtime::new()?);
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
    ) -> oneshot::Receiver<Result<Value, PluginError>> {
        let (reply, receiver) = oneshot::channel();
        let job = Job {
            method: method.to_owned(),
            params,
            documents,
            limit,
            reply,
        };
        let Some(plugin) = self.plugin(id).filter(|plugin| plugin.record.enabled) else {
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
                    workers.insert(id.to_owned(), self.spawn(runtime, &plugin));
                }
                Err(error) => {
                    let _ = job.reply.send(Err(error));
                    return receiver;
                }
            }
        }
        if let Err(failed) = workers[id].jobs.send(job) {
            workers.remove(id);
            let _ = failed
                .0
                .reply
                .send(Err(PluginError::failed("the plugin stopped")));
        }
        receiver
    }

    fn spawn(&self, runtime: Arc<Runtime>, plugin: &Installed) -> Worker {
        let (jobs, receiver) = channel::<Job>();
        let engine = Arc::downgrade(&self.engine);
        let notices = self.notices.clone();
        let wrote = self.wrote.clone();
        let insertions = self.insertions.clone();
        let id = plugin.manifest.id.clone();
        let types: Vec<String> =
            crate::shared::plugins::document_types(&[crate::shared::plugins::PluginInfo {
                id: id.clone(),
                manifest: plugin.manifest.clone(),
                enabled: true,
                grants: Grants::default(),
            }])
            .into_iter()
            .map(|kind| kind.id)
            .collect();
        let module = plugin.module.clone();
        let record = plugin.record.clone();
        let workspaces: BTreeSet<Id> = record
            .workspaces
            .iter()
            .filter_map(|workspace| decode_id(workspace))
            .collect();
        let _ = std::thread::Builder::new()
            .name(format!("refmd-plugin-{}", plugin.manifest.id))
            .spawn(move || {
                let mut instance: Option<Instance<HostServices>> = None;
                while let Ok(job) = receiver.recv() {
                    if instance.is_none() {
                        let started = start(
                            &runtime,
                            &module,
                            &record,
                            HostServices::new(
                                engine.clone(),
                                workspaces.clone(),
                                notices.clone(),
                                wrote.clone(),
                            )
                            .for_plugin(
                                &id,
                                types.clone(),
                                insertions.clone(),
                            ),
                        );
                        match started {
                            Ok(started) => instance = Some(started),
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
                    // An instance that trapped or ran out of time is
                    // discarded (docs/plugins.md, section 2.6).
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
        Worker { jobs }
    }
}

/// The shared interface runs plugins through the manager (docs/plugins.md).
impl crate::shared::plugins::PluginHost for PluginManager {
    fn installed(&self) -> Vec<crate::shared::plugins::PluginInfo> {
        self.plugins
            .borrow()
            .iter()
            .map(|plugin| crate::shared::plugins::PluginInfo {
                id: plugin.manifest.id.clone(),
                manifest: plugin.manifest.clone(),
                enabled: plugin.record.enabled,
                grants: plugin.record.grants.clone(),
            })
            .collect()
    }

    fn request(
        &self,
        plugin: &str,
        method: &str,
        params: Value,
        documents: Vec<String>,
        cx: &gpui_kit::App,
    ) -> crate::shared::plugins::PluginReply {
        let reply = PluginManager::request(self, plugin, method, params, documents, TIME_LIMIT);
        Box::pin(wait(reply, cx.background_executor().clone()))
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
}

/// How often a pending reply or notification is looked for. Plugins run on
/// their own threads, which do not wake the interface's tasks.
const POLL: Duration = Duration::from_millis(15);

/// The reply to a request, once the plugin's thread has given it.
pub async fn wait(
    mut reply: oneshot::Receiver<Result<Value, PluginError>>,
    executor: gpui_kit::BackgroundExecutor,
) -> Result<Value, PluginError> {
    loop {
        match reply.try_recv() {
            Ok(Some(result)) => return result,
            Ok(None) => executor.timer(POLL).await,
            Err(_) => return Err(PluginError::failed("the plugin stopped")),
        }
    }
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
    record: &Record,
    services: HostServices,
) -> Result<Instance<HostServices>, PluginError> {
    let loaded = runtime.load(module)?;
    let mut instance = Instance::new(runtime, &loaded, record.grants.clone(), services)?;
    let capabilities: Vec<String> = record.grants.0.iter().cloned().map(String::from).collect();
    instance.request(
        "plugin.activate",
        json!({
            "capabilities": capabilities,
            "settings": record.settings,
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
        let manifest = r#"{"id":"org.example.board","name":"Board","version":"1.0.0","publisher":"Example","capabilities":["documents:read","network:user"]}"#;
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
        let narrower = r#"{"id":"org.example.board","name":"Board","version":"1.1.0","publisher":"Example","capabilities":["documents:read"]}"#;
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
