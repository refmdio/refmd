//! The plugins of a device (docs/plugins.md, section 3): the installed
//! modules, the capabilities granted to each on this device, the workspaces
//! whose documents it may use, and its settings, as both clients keep them.
//! Each client gives the registry a [`PluginStore`], where the records and
//! modules are kept and the running instances are stopped when what they
//! were started with changes; each runs plugins its own way.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use refmd_plugins::capability::Capability;
use refmd_plugins::capability::Grants;
use refmd_plugins::manifest::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha384};

use crate::i18n::tr;

/// The device setting that records the installed plugins.
pub const SETTING: &str = "plugins";

/// The device setting that keeps a module installed from a file or an
/// address, by its hash.
pub fn module_setting(hash: &str) -> String {
    format!("plugin-module.{hash}")
}

/// A module's SHA-384 hash in hexadecimal.
pub fn hash_hex(module: &[u8]) -> String {
    Sha384::digest(module)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The address a plugin may be downloaded from: HTTPS, or plain HTTP on the
/// loopback interface for development.
pub fn module_url(text: &str) -> Option<url::Url> {
    let url: url::Url = text.trim().parse().ok()?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let allowed = url.scheme() == "https" || url.scheme() == "http" && loopback;
    (allowed && url.username().is_empty() && url.password().is_none()).then_some(url)
}

/// What this device records about an installed plugin.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub enabled: bool,
    pub grants: Grants,
    /// The workspaces whose documents the plugin may read and change, by
    /// their base64url identifiers.
    pub workspaces: BTreeSet<String>,
    pub settings: Value,
    /// For a plugin installed from a file, the hash of its module, which is
    /// kept in the device settings.
    pub module: Option<String>,
    /// The address a plugin was installed from, where updates are looked
    /// for.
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
    /// The module, unless the client fetches it when the plugin first runs,
    /// as the web client does with the official plugins.
    pub module: Option<Arc<Vec<u8>>>,
}

impl Installed {
    pub fn name(&self) -> String {
        super::localized(&self.manifest.name)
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
                    super::localized(&command["title"]),
                ))
            })
            .collect()
    }

    /// What the shared interface knows of the plugin.
    pub fn info(&self) -> super::PluginInfo {
        super::PluginInfo {
            id: self.manifest.id.clone(),
            manifest: self.manifest.clone(),
            enabled: self.record.enabled,
            grants: self.record.grants.clone(),
            official: self.official,
            hash: self.hash.clone(),
            source: self.record.source.clone(),
        }
    }

    /// The identifiers of the plugin's document types.
    pub fn document_types(&self) -> Vec<String> {
        super::document_types(&[super::PluginInfo {
            enabled: true,
            ..self.info()
        }])
        .into_iter()
        .map(|kind| kind.id)
        .collect()
    }
}

/// A module chosen for installation, before the user confirms it.
#[derive(Clone)]
pub struct Candidate {
    pub manifest: Manifest,
    pub hash: String,
    pub module: Arc<Vec<u8>>,
    /// The address it was downloaded from.
    pub source: Option<String>,
}

/// An official plugin of the client, and whether it starts enabled.
pub struct Official {
    pub manifest: Manifest,
    pub hash: String,
    pub module: Option<Arc<Vec<u8>>>,
    pub enabled: bool,
}

/// Where a client keeps its plugins and runs them.
pub trait PluginStore {
    /// Records a device setting, or removes it with `None`.
    fn write(&self, name: &str, value: Option<&[u8]>);
    /// Deletes a plugin's secrets on this device.
    fn delete_secrets(&self, plugin: &str);
    /// Stops a plugin's running instance, so that the next request starts
    /// it with what changed.
    fn stop(&self, plugin: &str);
}

/// How often clients look for background tasks that are due (section 6.9).
pub const TASK_CHECK: Duration = Duration::from_secs(60);
/// The CPU time of a background task (section 7).
pub const TASK_LIMIT: Duration = Duration::from_secs(10);

/// When each background task of the enabled plugins last ran, which both
/// clients use to run them at their intervals: a task first seen runs once
/// its interval has passed, and a task runs again only an interval after its
/// last run started. Clients run the due tasks one after another, so that
/// runs of one task never overlap.
#[derive(Default)]
pub struct TaskSchedule {
    last: HashMap<(String, String), Duration>,
}

impl TaskSchedule {
    /// The tasks due at `now`, a time since any fixed moment, among `tasks`
    /// as [`Registry::tasks`] lists them; each is recorded as started now.
    /// Tasks of plugins no longer listed are forgotten.
    pub fn due(
        &mut self,
        now: Duration,
        tasks: &[(String, String, Duration)],
    ) -> Vec<(String, String)> {
        self.last.retain(|(plugin, task), _| {
            tasks
                .iter()
                .any(|(listed, id, _)| listed == plugin && id == task)
        });
        let mut due = Vec::new();
        for (plugin, task, interval) in tasks {
            let key = (plugin.clone(), task.clone());
            let started = *self.last.entry(key.clone()).or_insert(now);
            if now.saturating_sub(started) >= *interval {
                self.last.insert(key, now);
                due.push((plugin.clone(), task.clone()));
            }
        }
        due
    }
}

/// The installed plugins of a device.
pub struct Registry {
    store: Box<dyn PluginStore>,
    plugins: RefCell<Vec<Installed>>,
    /// Plugin IDs enabled by the active workspace's shared-plugins config.
    workspace_enabled: RefCell<BTreeSet<String>>,
}

impl Registry {
    /// The plugins of a device: the client's official ones, and those its
    /// records name whose modules `module` reads.
    pub fn load(
        store: Box<dyn PluginStore>,
        official: Vec<Official>,
        records: HashMap<String, Record>,
        module: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Self {
        let plugins = official
            .into_iter()
            .map(|official| Installed {
                record: Record {
                    enabled: official.enabled,
                    ..Record::default()
                },
                manifest: official.manifest,
                official: true,
                hash: official.hash,
                module: official.module,
            })
            .collect();
        let registry = Self {
            store,
            plugins: RefCell::new(plugins),
            workspace_enabled: RefCell::new(super::WorkspacePlugins::default().enabled_ids()),
        };
        registry.restore(records, module);
        registry
    }

    /// Applies the records of a device read after the registry was made,
    /// as the web client reads them from its engine worker: the official
    /// plugins take what was recorded about them, and the others are added
    /// with the modules `module` reads.
    pub fn restore(
        &self,
        records: HashMap<String, Record>,
        module: impl Fn(&str) -> Option<Vec<u8>>,
    ) {
        let mut plugins = self.plugins.borrow_mut();
        plugins.retain(|plugin| plugin.official);
        for plugin in plugins.iter_mut() {
            if let Some(record) = records.get(&plugin.manifest.id) {
                plugin.record = record.clone();
            }
        }
        for (id, record) in &records {
            let Some(hash) = &record.module else {
                continue;
            };
            if plugins.iter().any(|plugin| &plugin.manifest.id == id) {
                continue;
            }
            let Some(bytes) = module(hash) else {
                continue;
            };
            // A record names its module by hash and its plugin by identifier;
            // a module that is not the one recorded, or that is another
            // plugin, would run with the grants of the record.
            if hash_hex(&bytes) != *hash {
                continue;
            }
            let Ok(manifest) = Manifest::from_module(&bytes) else {
                continue;
            };
            if manifest.id != *id {
                continue;
            }
            plugins.push(Installed {
                hash: hash.clone(),
                manifest,
                record: record.clone(),
                official: false,
                module: Some(Arc::new(bytes)),
            });
        }
    }

    /// The records of a device, as its setting holds them.
    pub fn parse_records(bytes: Option<&[u8]>) -> HashMap<String, Record> {
        bytes
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let records: HashMap<String, Record> = self
            .plugins
            .borrow()
            .iter()
            .map(|plugin| (plugin.manifest.id.clone(), plugin.record.clone()))
            .collect();
        let bytes = serde_json::to_vec(&records).expect("JSON");
        self.store.write(SETTING, Some(&bytes));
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
        self.store.stop(id);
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

    /// Keeps the settings a running plugin set itself (`settings.set`),
    /// without restarting it.
    pub fn keep_settings(&self, id: &str, settings: Value) {
        if let Some(plugin) = self
            .plugins
            .borrow_mut()
            .iter_mut()
            .find(|plugin| plugin.manifest.id == id)
        {
            plugin.record.settings = settings;
        }
        self.save();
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
                super::localized(&manifest.name)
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

    /// Whether a module that continues an installed plugin is an older
    /// version of it, which the user is told before updating: an address
    /// may serve an older module with a known flaw.
    pub fn is_downgrade(&self, candidate: &Candidate) -> bool {
        fn version(text: &str) -> Option<Vec<u64>> {
            let release = text.split(['-', '+']).next()?;
            release.split('.').map(|part| part.parse().ok()).collect()
        }
        if self.collides(candidate) {
            return false;
        }
        self.plugin(&candidate.manifest.id)
            .is_some_and(|installed| {
                match (
                    version(&candidate.manifest.version),
                    version(&installed.manifest.version),
                ) {
                    (Some(new), Some(old)) => new < old,
                    _ => false,
                }
            })
    }

    /// Installs a confirmed module, enabled and granted nothing; or updates
    /// the plugin it continues, keeping the grants the new version still
    /// permits. Refuses a module that would take over another plugin's
    /// identifier, which needs [`Registry::replace`].
    pub fn install(&self, candidate: Candidate) -> Result<(), String> {
        if self.collides(&candidate) {
            return Err(tr("plugins.collision").to_string());
        }
        let previous = self
            .plugin(&candidate.manifest.id)
            .map(|installed| installed.record);
        self.keep(candidate, previous);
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
        self.store.delete_secrets(&id);
        self.keep(candidate, None);
    }

    fn keep(&self, candidate: Candidate, previous: Option<Record>) {
        let id = candidate.manifest.id.clone();
        self.store
            .write(&module_setting(&candidate.hash), Some(&candidate.module));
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
            self.store.write(&module_setting(&old), None);
        }
        let installed = Installed {
            manifest: candidate.manifest,
            record,
            official: false,
            hash: candidate.hash,
            module: Some(candidate.module),
        };
        let mut plugins = self.plugins.borrow_mut();
        match plugins.iter().position(|plugin| plugin.manifest.id == id) {
            Some(index) => plugins[index] = installed,
            None => plugins.push(installed),
        }
        drop(plugins);
        self.store.stop(&id);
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
            self.store.write(&module_setting(&plugin.hash), None);
            if !keep_secrets {
                self.store.delete_secrets(id);
            }
        }
        self.store.stop(id);
        self.save();
    }

    /// Sets the plugin IDs currently enabled by the active workspace's shared
    /// plugin configuration.
    pub fn set_workspace_enabled(&self, ids: BTreeSet<String>) {
        let changed: Vec<String> = {
            let mut current = self.workspace_enabled.borrow_mut();
            if *current == ids {
                return;
            }
            let diff = current
                .symmetric_difference(&ids)
                .cloned()
                .collect();
            *current = ids;
            diff
        };
        for id in changed {
            self.store.stop(&id);
        }
    }

    /// Whether `id` is enabled in either personal scope or the active workspace.
    pub fn is_enabled(&self, id: &str) -> bool {
        let personal = self
            .plugins
            .borrow()
            .iter()
            .find(|plugin| plugin.manifest.id == id)
            .is_some_and(|plugin| plugin.record.enabled);
        personal || self.workspace_enabled.borrow().contains(id)
    }

    /// The commands of the enabled plugins: plugin, command, and title.
    pub fn commands(&self) -> Vec<(String, String, String)> {
        let ws = self.workspace_enabled.borrow();
        self.plugins
            .borrow()
            .iter()
            .filter(|plugin| plugin.record.enabled || ws.contains(&plugin.manifest.id))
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
        let ws = self.workspace_enabled.borrow();
        self.plugins
            .borrow()
            .iter()
            .filter(|plugin| plugin.record.enabled || ws.contains(&plugin.manifest.id))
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

    /// What the shared interface knows of the installed plugins.
    pub fn infos(&self) -> Vec<super::PluginInfo> {
        let ws = self.workspace_enabled.borrow();
        self.plugins
            .borrow()
            .iter()
            .map(|plugin| {
                let mut info = plugin.info();
                info.enabled = plugin.record.enabled || ws.contains(&plugin.manifest.id);
                info
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use refmd_plugins::capability::Capability;
    use refmd_plugins::manifest::Manifest;

    use super::{Official, PluginStore, Record, Registry, SETTING, hash_hex, module_setting};

    /// What a test store was told: its settings, and the plugins stopped.
    type Told = (HashMap<String, Vec<u8>>, Vec<String>);

    /// A store that remembers what it was told.
    #[derive(Clone, Default)]
    struct Memory(Rc<RefCell<Told>>);

    impl PluginStore for Memory {
        fn write(&self, name: &str, value: Option<&[u8]>) {
            let settings = &mut self.0.borrow_mut().0;
            match value {
                Some(value) => settings.insert(name.to_owned(), value.to_vec()),
                None => settings.remove(name),
            };
        }

        fn delete_secrets(&self, _: &str) {}

        fn stop(&self, plugin: &str) {
            self.0.borrow_mut().1.push(plugin.to_owned());
        }
    }

    fn manifest(id: &str) -> Manifest {
        Manifest::from_json(
            format!(
                r#"{{"id":"{id}","name":"Plugin","version":"1.0.0","publisher":"Example","format":1,"capabilities":["documents:read"]}}"#
            )
            .as_bytes(),
        )
        .unwrap()
    }

    /// A module that holds only a manifest.
    fn module(id: &str) -> Vec<u8> {
        let json = serde_json::to_string(&serde_json::json!({
            "id": id, "name": "Plugin", "version": "1.0.0", "publisher": "Example", "format": 1,
            "capabilities": ["documents:read"],
        }))
        .unwrap();
        let mut section = vec![b"refmd-plugin".len() as u8];
        section.extend_from_slice(b"refmd-plugin");
        section.extend_from_slice(json.as_bytes());
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.push(0);
        let mut length = section.len();
        loop {
            let byte = (length & 0x7f) as u8;
            length >>= 7;
            if length == 0 {
                module.push(byte);
                break;
            }
            module.push(byte | 0x80);
        }
        module.extend_from_slice(&section);
        module
    }

    #[test]
    fn tasks_run_at_their_intervals() {
        use std::time::Duration;

        use super::TaskSchedule;

        let minute = Duration::from_secs(60);
        let tasks = vec![
            ("org.example.a".to_owned(), "sync".to_owned(), minute),
            ("org.example.b".to_owned(), "tick".to_owned(), minute * 5),
        ];
        let mut schedule = TaskSchedule::default();
        // First seen: each waits its interval.
        assert!(schedule.due(Duration::ZERO, &tasks).is_empty());
        assert_eq!(
            schedule.due(minute, &tasks),
            vec![("org.example.a".to_owned(), "sync".to_owned())]
        );
        assert!(
            schedule
                .due(minute + Duration::from_secs(30), &tasks)
                .is_empty()
        );
        let due = schedule.due(minute * 5, &tasks);
        assert_eq!(due.len(), 2, "{due:?}");
        // A plugin turned off is forgotten, and waits again when back.
        assert!(schedule.due(minute * 6, &tasks[..1]).len() == 1);
        assert!(
            schedule
                .due(minute * 7, &tasks)
                .iter()
                .all(|(plugin, _)| plugin != "org.example.b")
        );
        assert!(
            schedule
                .due(minute * 12, &tasks)
                .iter()
                .any(|(plugin, _)| plugin == "org.example.b")
        );
    }

    #[test]
    fn records_read_later_apply_to_official_and_installed_plugins() {
        let memory = Memory::default();
        let official = vec![Official {
            manifest: manifest("org.refmd.mermaid"),
            hash: "00".into(),
            module: None,
            enabled: true,
        }];
        let registry = Registry::load(Box::new(memory.clone()), official, HashMap::new(), |_| None);
        assert!(registry.plugin("org.refmd.mermaid").unwrap().record.enabled);

        // What another session of this browser recorded.
        let installed = module("org.example.board");
        let hash = hash_hex(&installed);
        let records = HashMap::from([
            ("org.refmd.mermaid".to_owned(), Record::default()),
            (
                "org.example.board".to_owned(),
                Record {
                    enabled: true,
                    module: Some(hash.clone()),
                    ..Record::default()
                },
            ),
        ]);
        registry.restore(records, |wanted| {
            (wanted == hash).then(|| installed.clone())
        });
        assert!(!registry.plugin("org.refmd.mermaid").unwrap().record.enabled);
        assert!(
            registry
                .plugin("org.example.board")
                .unwrap()
                .module
                .is_some()
        );

        // Changes are written to the store and stop the running instance.
        registry
            .set_grant("org.example.board", Capability::ReadDocuments, true)
            .unwrap();
        let (settings, stopped) = memory.0.borrow().clone();
        let saved = Registry::parse_records(settings.get(SETTING).map(Vec::as_slice));
        assert!(
            saved["org.example.board"]
                .grants
                .allows(&Capability::ReadDocuments)
        );
        assert_eq!(stopped, vec!["org.example.board".to_owned()]);
        registry.uninstall("org.example.board", false);
        assert!(!memory.0.borrow().0.contains_key(&module_setting(&hash)));
    }

    /// Records whose module is not the one they name, or names another
    /// plugin, are not loaded, so that no module runs with another plugin's
    /// grants.
    #[test]
    fn records_load_only_the_module_they_name() {
        let registry = Registry::load(
            Box::new(Memory::default()),
            Vec::new(),
            HashMap::new(),
            |_| None,
        );
        let board = module("org.example.board");
        let other = module("org.example.other");
        let granted = |hash: &str| Record {
            enabled: true,
            grants: super::Grants([Capability::ReadDocuments].into_iter().collect()),
            module: Some(hash.to_owned()),
            ..Record::default()
        };
        let records = HashMap::from([
            // Its stored module was swapped for another plugin's.
            ("org.example.board".to_owned(), granted(&hash_hex(&board))),
            // It names another plugin's module.
            ("org.example.renamed".to_owned(), granted(&hash_hex(&other))),
        ]);
        let (board_hash, other_hash) = (hash_hex(&board), hash_hex(&other));
        // Both hashes find the other plugin's module.
        registry.restore(records, |wanted| {
            (wanted == board_hash || wanted == other_hash).then(|| other.clone())
        });
        assert!(registry.plugins().is_empty());
    }

    #[test]
    fn older_versions_from_the_same_address_are_downgrades() {
        let registry = Registry::load(
            Box::new(Memory::default()),
            Vec::new(),
            HashMap::new(),
            |_| None,
        );
        let versioned = |version: &str| {
            let mut candidate = registry.inspect(module("org.example.board")).unwrap();
            candidate.manifest.version = version.to_owned();
            candidate.source = Some("https://plugins.example/board.wasm".into());
            candidate
        };
        registry.install(versioned("1.4.0")).unwrap();
        assert!(registry.is_downgrade(&versioned("1.3.9")));
        assert!(registry.is_downgrade(&versioned("0.9.0")));
        assert!(!registry.is_downgrade(&versioned("1.4.0")));
        assert!(!registry.is_downgrade(&versioned("1.10.0")));
        assert!(!registry.is_downgrade(&versioned("not a version")));
        // From another address it is another plugin, not a downgrade.
        let mut elsewhere = versioned("1.0.0");
        elsewhere.source = Some("https://elsewhere.example/board.wasm".into());
        assert!(!registry.is_downgrade(&elsewhere));
    }
}
