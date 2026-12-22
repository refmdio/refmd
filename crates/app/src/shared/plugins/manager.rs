//! The plugins of a device (docs/plugins.md, section 3): the installed
//! modules, the capabilities granted to each on this device, the workspaces
//! whose documents it may use, and its settings, as both clients keep them.
//! Each client gives the registry a [`PluginStore`], where the records and
//! modules are kept and the running instances are stopped when what they
//! were started with changes; each runs plugins its own way.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use refmd_plugins::capability::Capability;
use refmd_plugins::capability::Grants;
use refmd_plugins::manifest::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    crate::shared::text::sha384_hex(module)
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
    /// Whether this plugin is registered in the user's personal plugins list.
    /// `None` in legacy JSON triggers one-time migration on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal: Option<bool>,
    /// Whether this plugin is enabled in personal scope.
    pub enabled: bool,
    /// Personal-scope capabilities granted on this device.
    pub grants: Grants,
    /// The workspaces whose documents the plugin may read and change when
    /// running in personal scope, by their base64url identifiers.
    pub workspaces: BTreeSet<String>,
    /// Per-workspace capabilities granted on this device (`workspace_id -> Grants`),
    /// isolating each workspace's permissions and allowed network origins.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub workspace_grants: HashMap<String, Grants>,
    /// Per-workspace enablement override on this device (`workspace_id -> enabled`).
    /// When absent for a workspace where the plugin is registered, defaults to `true`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub workspace_enabled: HashMap<String, bool>,
    pub settings: Value,
    /// For a plugin installed from a file, the hash of its module, which is
    /// kept in the device settings.
    pub module: Option<String>,
    /// The address a plugin was installed from, where updates are looked
    /// for.
    pub source: Option<String>,
}

/// Effective runtime access for a plugin in the currently active workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectiveAccess {
    /// Capabilities active for this plugin right now.
    pub grants: Grants,
    /// Workspaces whose documents this plugin may access right now.
    pub workspaces: BTreeSet<String>,
    /// Whether the plugin is running via personal scope (so workspace document
    /// access and network calls require `Permission::PersonalPlugins`).
    pub personal: bool,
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

    /// Whether this plugin is registered in the user's personal plugins list.
    pub fn in_personal(&self) -> bool {
        self.record.personal.unwrap_or(false) && self.manifest.scope.allows_personal()
    }

    /// Whether this plugin is currently enabled in personal scope.
    pub fn personal_enabled(&self) -> bool {
        self.in_personal() && self.record.enabled
    }

    /// Capabilities granted to this plugin in `workspace`.
    pub fn workspace_grants(&self, workspace: &str) -> Grants {
        self.record
            .workspace_grants
            .get(workspace)
            .cloned()
            .unwrap_or_default()
    }

    /// Whether this plugin is enabled on this device in `workspace`.
    /// Defaults to `true` when the device has not explicitly toggled it off.
    pub fn workspace_enabled_on_device(&self, workspace: &str) -> bool {
        self.record
            .workspace_enabled
            .get(workspace)
            .copied()
            .unwrap_or(true)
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
        let personal_enabled = self.personal_enabled();
        super::PluginInfo {
            id: self.manifest.id.clone(),
            manifest: self.manifest.clone(),
            enabled: personal_enabled,
            personal_enabled,
            workspace_scoped: false,
            grants: self.record.grants.clone(),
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
    /// The currently active workspace's base64url identifier, if any.
    active_workspace: RefCell<Option<String>>,
    /// Plugin enablement map from the active workspace's configuration
    /// (`plugin_id -> enabled`). Listed entries override personal scope
    /// (`Workspace > Personal`).
    workspace_plugins: RefCell<BTreeMap<String, bool>>,
    /// Whether persisted device plugin records have finished loading into this
    /// registry. Asynchronous clients (such as the web client) start with
    /// `false` until [`Self::restore`] runs so startup UI does not flash false
    /// missing-permission prompts and early writes cannot clobber saved grants.
    loaded: Cell<bool>,
}

impl Registry {
    fn from_official(store: Box<dyn PluginStore>, official: Vec<Official>) -> Self {
        let plugins = official
            .into_iter()
            .map(|official| {
                let personal = official.enabled && official.manifest.scope.allows_personal();
                Installed {
                    record: Record {
                        personal: Some(personal),
                        enabled: personal,
                        ..Record::default()
                    },
                    manifest: official.manifest,
                    official: true,
                    hash: official.hash,
                    module: official.module,
                }
            })
            .collect();
        Self {
            store,
            plugins: RefCell::new(plugins),
            active_workspace: RefCell::new(None),
            workspace_plugins: RefCell::new(super::WorkspacePlugins::default().plugins),
            loaded: Cell::new(false),
        }
    }

    /// The plugins of a device: the client's official ones, and those its
    /// records name whose modules `module` reads.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub fn load(
        store: Box<dyn PluginStore>,
        official: Vec<Official>,
        records: HashMap<String, Record>,
        module: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Self {
        let registry = Self::from_official(store, official);
        registry.restore(records, module);
        registry
    }

    /// Creates a registry with only the client's official plugins while
    /// persisted device records are still loading asynchronously (as on Web).
    /// Until [`Self::restore`] completes, [`Self::is_loaded`] is `false` and
    /// writes are suppressed so unloaded defaults cannot overwrite saved state.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn load_deferred(store: Box<dyn PluginStore>, official: Vec<Official>) -> Self {
        Self::from_official(store, official)
    }

    /// Whether persisted device plugin records have been loaded.
    pub fn is_loaded(&self) -> bool {
        self.loaded.get()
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
                let default_personal = super::is_personal_default_official(&plugin.manifest.id);
                plugin.record = migrate_record(record.clone(), &plugin.manifest, default_personal);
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
            let record = migrate_record(record.clone(), &manifest, record.enabled);
            plugins.push(Installed {
                hash: hash.clone(),
                manifest,
                record,
                official: false,
                module: Some(Arc::new(bytes)),
            });
        }
        self.loaded.set(true);
    }

    /// The records of a device, as its setting holds them.
    pub fn parse_records(bytes: Option<&[u8]>) -> HashMap<String, Record> {
        bytes
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        if !self.loaded.get() {
            return;
        }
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
        self.update(id, |record| {
            record.enabled = enabled;
            if enabled {
                record.personal = Some(true);
            }
        });
    }

    /// Turns a workspace-registered plugin ON or OFF strictly on this device.
    pub fn set_workspace_enabled(&self, id: &str, workspace: &str, enabled: bool) {
        self.update(id, |record| {
            record
                .workspace_enabled
                .insert(workspace.to_owned(), enabled);
        });
    }

    /// Reconciles local personal membership flags against the account-synced
    /// [`super::PersonalPlugins`] catalog without overriding per-device ON/OFF
    /// toggles for plugins already registered in personal scope.
    pub fn sync_personal_membership(&self, catalog: &super::PersonalPlugins) {
        let mut changed = false;
        let mut to_stop = Vec::new();
        {
            let mut plugins = self.plugins.borrow_mut();
            for plugin in plugins.iter_mut() {
                if !plugin.manifest.scope.allows_personal() {
                    continue;
                }
                let in_catalog = catalog.contains(&plugin.manifest.id);
                if in_catalog && !plugin.in_personal() {
                    plugin.record.personal = Some(true);
                    changed = true;
                } else if !in_catalog && plugin.in_personal() {
                    plugin.record.personal = Some(false);
                    plugin.record.enabled = false;
                    to_stop.push(plugin.manifest.id.clone());
                    changed = true;
                }
            }
        }
        for id in to_stop {
            self.store.stop(&id);
        }
        if changed {
            self.save();
        }
    }

    /// Adds or removes a plugin in the user's personal plugins list.
    pub fn set_personal(&self, id: &str, personal: bool, enabled: bool) {
        if personal
            && self
                .plugin(id)
                .is_some_and(|plugin| !plugin.manifest.scope.allows_personal())
        {
            return;
        }
        self.update(id, |record| {
            record.personal = Some(personal);
            record.enabled = personal && enabled;
        });
    }

    /// Grants or withdraws a personal-scope capability the plugin's manifest permits.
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

    /// Grants or withdraws a capability for `id` strictly within `workspace`.
    pub fn set_workspace_grant(
        &self,
        id: &str,
        workspace: &str,
        capability: Capability,
        granted: bool,
    ) -> Result<(), String> {
        let plugin = self
            .plugin(id)
            .ok_or_else(|| tr("plugins.not_installed").to_string())?;
        if !plugin.manifest.permits(&capability) {
            return Err(tr("plugins.not_requested").to_string());
        }
        self.update(id, |record| {
            let entry = record
                .workspace_grants
                .entry(workspace.to_owned())
                .or_default();
            if granted {
                entry.0.insert(capability);
            } else {
                entry.0.remove(&capability);
            }
            if entry.0.is_empty() {
                record.workspace_grants.remove(workspace);
            }
        });
        Ok(())
    }

    /// Grants multiple manifest-permitted capabilities to `id` in one save and
    /// plugin restart. When `id` is enabled in the active workspace's shared
    /// scope and `workspace` is `Some`, grants are stored in `workspace_grants`;
    /// otherwise they are stored in personal `grants` (and `workspace` is added
    /// to `record.workspaces` when document capabilities are granted).
    pub fn grant_capabilities(
        &self,
        id: &str,
        workspace: Option<&str>,
        capabilities: &[Capability],
    ) -> Result<(), String> {
        if capabilities.is_empty() {
            return Ok(());
        }
        let plugin = self
            .plugin(id)
            .ok_or_else(|| tr("plugins.not_installed").to_string())?;
        for capability in capabilities {
            if !plugin.manifest.permits(capability) {
                return Err(tr("plugins.not_requested").to_string());
            }
        }
        let workspace_scoped = self.workspace_plugins.borrow().get(id).copied() == Some(true);
        self.update(id, |record| {
            if workspace_scoped && let Some(ws_id) = workspace {
                let entry = record.workspace_grants.entry(ws_id.to_owned()).or_default();
                for capability in capabilities {
                    entry.0.insert(capability.clone());
                }
            } else {
                let mut touches_docs = false;
                for capability in capabilities {
                    if matches!(
                        capability,
                        Capability::ReadDocuments | Capability::WriteDocuments
                    ) {
                        touches_docs = true;
                    }
                    record.grants.0.insert(capability.clone());
                }
                if touches_docs && let Some(ws_id) = workspace {
                    record.workspaces.insert(ws_id.to_owned());
                }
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

    /// Installs a confirmed module in personal scope (enabled and granted nothing),
    /// or updates an existing plugin keeping the grants the new version permits.
    #[cfg(test)]
    pub fn install(&self, candidate: Candidate) -> Result<(), String> {
        self.install_for(candidate, true)
    }

    /// Installs or updates a confirmed module for either personal scope (`personal = true`)
    /// or workspace scope (`personal = false`).
    pub fn install_for(&self, candidate: Candidate, personal: bool) -> Result<(), String> {
        if self.collides(&candidate) {
            return Err(tr("plugins.collision").to_string());
        }
        let previous = self
            .plugin(&candidate.manifest.id)
            .map(|installed| installed.record);
        self.keep(candidate, previous, personal);
        Ok(())
    }

    /// Replaces a plugin that claims the same identifier with another module
    /// in personal scope.
    #[cfg(test)]
    pub fn replace(&self, candidate: Candidate) {
        self.replace_for(candidate, true);
    }

    /// Replaces a plugin that claims the same identifier with another
    /// module, after the user confirmed it: nothing of the old plugin's on
    /// this device carries over, not its grants, workspaces, settings, or
    /// secrets.
    pub fn replace_for(&self, candidate: Candidate, personal: bool) {
        let id = candidate.manifest.id.clone();
        if self.plugin(&id).is_some_and(|installed| installed.official) {
            return;
        }
        self.store.delete_secrets(&id);
        self.keep(candidate, None, personal);
    }

    fn keep(&self, candidate: Candidate, previous: Option<Record>, personal: bool) {
        let id = candidate.manifest.id.clone();
        self.store
            .write(&module_setting(&candidate.hash), Some(&candidate.module));
        let mut record = match previous {
            Some(mut prev) => {
                if personal && candidate.manifest.scope.allows_personal() {
                    prev.personal = Some(true);
                }
                prev
            }
            None => {
                let in_personal = personal && candidate.manifest.scope.allows_personal();
                Record {
                    personal: Some(in_personal),
                    enabled: in_personal,
                    ..Record::default()
                }
            }
        };
        record
            .grants
            .0
            .retain(|capability| candidate.manifest.permits(capability));
        for grants in record.workspace_grants.values_mut() {
            grants
                .0
                .retain(|capability| candidate.manifest.permits(capability));
        }
        record
            .workspace_grants
            .retain(|_, grants| !grants.0.is_empty());
        record = migrate_record(record, &candidate.manifest, false);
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

    /// Sets the active workspace and its plugin configuration map
    /// (`Workspace > Personal`), restarting any running plugin whose active
    /// workspace or effective enablement changed.
    pub fn set_active_workspace(&self, workspace: Option<String>, plugins: BTreeMap<String, bool>) {
        let ws_changed = {
            let mut active = self.active_workspace.borrow_mut();
            if *active == workspace {
                false
            } else {
                *active = workspace;
                true
            }
        };
        let to_stop: Vec<String> = {
            let mut current = self.workspace_plugins.borrow_mut();
            if ws_changed {
                let mut all: BTreeSet<String> =
                    current.keys().chain(plugins.keys()).cloned().collect();
                for plugin in self.plugins.borrow().iter() {
                    if !plugin.record.workspace_grants.is_empty()
                        || !plugin.manifest.capabilities.is_empty()
                    {
                        all.insert(plugin.manifest.id.clone());
                    }
                }
                *current = plugins;
                all.into_iter().collect()
            } else if *current == plugins {
                return;
            } else {
                let mut changed = Vec::new();
                for key in current
                    .keys()
                    .chain(plugins.keys())
                    .collect::<BTreeSet<_>>()
                {
                    if current.get(key) != plugins.get(key) {
                        changed.push(key.clone());
                    }
                }
                *current = plugins;
                changed
            }
        };
        for id in to_stop {
            self.store.stop(&id);
        }
    }

    /// The currently active workspace's base64url identifier, if any.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn active_workspace(&self) -> Option<String> {
        self.active_workspace.borrow().clone()
    }

    /// Computes the effective grants, allowed workspaces, and personal-scope
    /// flag for `id` in the currently active workspace (`Workspace > Personal`).
    pub fn effective_access(&self, id: &str) -> EffectiveAccess {
        let Some(plugin) = self.plugin(id) else {
            return EffectiveAccess::default();
        };
        let ws_state = self.workspace_plugins.borrow().get(id).copied();
        let active_ws = self.active_workspace.borrow().clone();
        match ws_state {
            Some(true) => {
                if let Some(ws_id) = active_ws {
                    // Workspace-scoped execution: strictly isolated to `ws_id`
                    // with this workspace's own grants. Never borrow personal
                    // grants from another workspace or unscoped personal grants,
                    // and never overwrite `workspaces` with another workspace's ID.
                    let mut grants = plugin.workspace_grants(&ws_id);
                    let workspaces = BTreeSet::from([ws_id.clone()]);
                    if grants.0.is_empty()
                        && !plugin.record.grants.0.is_empty()
                        && plugin.record.workspaces.contains(&ws_id)
                    {
                        grants = plugin.record.grants.clone();
                    }
                    EffectiveAccess {
                        grants,
                        workspaces,
                        personal: false,
                    }
                } else {
                    EffectiveAccess {
                        grants: plugin.record.grants,
                        workspaces: plugin.record.workspaces,
                        personal: false,
                    }
                }
            }
            Some(false) => {
                // Explicitly turned off by the active workspace: overrides personal.
                EffectiveAccess::default()
            }
            None => EffectiveAccess {
                grants: plugin.record.grants,
                workspaces: plugin.record.workspaces,
                personal: true,
            },
        }
    }

    /// Whether `id` is effectively enabled in the active workspace
    /// (`Workspace > Personal`, with per-device enablement overrides).
    pub fn is_enabled(&self, id: &str) -> bool {
        let ws = self.workspace_plugins.borrow();
        let active_ws = self.active_workspace.borrow();
        self.plugins
            .borrow()
            .iter()
            .find(|plugin| plugin.manifest.id == id)
            .is_some_and(|plugin| effective_enabled(plugin, &ws, active_ws.as_deref()))
    }

    /// The background tasks of the enabled plugins: plugin, task, and
    /// interval.
    pub fn tasks(&self) -> Vec<(String, String, Duration)> {
        let ws = self.workspace_plugins.borrow();
        let active_ws = self.active_workspace.borrow();
        self.plugins
            .borrow()
            .iter()
            .filter(|plugin| effective_enabled(plugin, &ws, active_ws.as_deref()))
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
        let ws = self.workspace_plugins.borrow().clone();
        let active_ws = self.active_workspace.borrow().clone();
        self.plugins
            .borrow()
            .iter()
            .map(|plugin| {
                let mut info = plugin.info();
                let ws_state = ws.get(&plugin.manifest.id).copied();
                info.enabled = effective_enabled(plugin, &ws, active_ws.as_deref());
                info.workspace_scoped = ws_state == Some(true);
                let mut access = self.effective_access(&plugin.manifest.id);
                if access.personal
                    && let Some(ws_id) = active_ws.as_deref()
                    && !access.workspaces.contains(ws_id)
                {
                    access.grants.0.remove(&Capability::ReadDocuments);
                    access.grants.0.remove(&Capability::WriteDocuments);
                }
                info.grants = access.grants;
                info
            })
            .collect()
    }
}

/// Evaluates effective enablement with `Workspace > Personal` precedence and
/// per-device workspace enablement overrides.
fn effective_enabled(
    plugin: &Installed,
    workspace_plugins: &BTreeMap<String, bool>,
    active_workspace: Option<&str>,
) -> bool {
    match workspace_plugins.get(&plugin.manifest.id) {
        Some(&ws_registered) => {
            if !ws_registered {
                false
            } else if let Some(ws_id) = active_workspace {
                plugin.workspace_enabled_on_device(ws_id)
            } else {
                true
            }
        }
        None => plugin.personal_enabled(),
    }
}

/// Migrates a persisted [`Record`] from earlier versions to explicit personal
/// membership and per-workspace grants while enforcing `manifest.scope`.
fn migrate_record(mut record: Record, manifest: &Manifest, default_personal: bool) -> Record {
    if !manifest.scope.allows_personal() {
        if !record.grants.0.is_empty() || !record.workspaces.is_empty() {
            if !record.grants.0.is_empty() {
                for ws in &record.workspaces {
                    record
                        .workspace_grants
                        .entry(ws.clone())
                        .or_insert_with(|| record.grants.clone());
                }
            }
            record.grants.0.clear();
            record.workspaces.clear();
        }
        record.personal = Some(false);
        record.enabled = false;
        return record;
    }
    if record.personal.is_none() {
        record.personal = Some(default_personal || record.enabled);
    }
    if !record.personal.unwrap_or(false) {
        record.enabled = false;
    }
    record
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

    #[test]
    fn personal_and_workspace_scopes_and_grants_are_isolated() {
        use refmd_plugins::manifest::Scope;

        let ws_only_manifest = Manifest::from_json(
            br#"{"id":"org.refmd.git","name":"Git","version":"0.1.0","publisher":"RefMD","format":1,"scope":"workspace","capabilities":["documents:read","network:user"]}"#,
        )
        .unwrap();
        let both_manifest = Manifest::from_json(
            br#"{"id":"org.refmd.mermaid","name":"Mermaid","version":"0.1.0","publisher":"RefMD","format":1,"scope":"both"}"#,
        )
        .unwrap();
        let legacy_records = HashMap::from([(
            "org.refmd.git".to_owned(),
            Record {
                enabled: true,
                grants: super::Grants([Capability::ReadDocuments].into_iter().collect()),
                workspaces: ["WS_A".to_owned()].into_iter().collect(),
                ..Record::default()
            },
        )]);
        let registry = Registry::load(
            Box::new(Memory::default()),
            vec![
                Official {
                    manifest: ws_only_manifest,
                    hash: "aa".into(),
                    module: None,
                    enabled: false,
                },
                Official {
                    manifest: both_manifest,
                    hash: "bb".into(),
                    module: None,
                    enabled: true,
                },
            ],
            legacy_records,
            |_| None,
        );

        // Workspace-only plugin never enters personal scope, and its legacy
        // grants migrate into per-workspace grants.
        let git = registry.plugin("org.refmd.git").unwrap();
        assert!(!git.in_personal());
        assert!(!git.personal_enabled());
        assert!(
            git.workspace_grants("WS_A")
                .allows(&Capability::ReadDocuments)
        );
        assert!(git.workspace_grants("WS_B").0.is_empty());

        // Official personal default starts in personal scope.
        let mermaid = registry.plugin("org.refmd.mermaid").unwrap();
        assert!(mermaid.in_personal());
        assert!(mermaid.personal_enabled());

        // Per-workspace grants isolate WS_A from WS_B in effective_access.
        registry
            .set_workspace_grant(
                "org.refmd.git",
                "WS_A",
                Capability::Network("https://git.a.example".into()),
                true,
            )
            .unwrap();
        registry.set_active_workspace(
            Some("WS_A".into()),
            [("org.refmd.git".to_owned(), true)].into_iter().collect(),
        );
        let access_a = registry.effective_access("org.refmd.git");
        assert!(!access_a.personal);
        assert!(access_a.workspaces.contains("WS_A"));
        assert!(!access_a.workspaces.contains("WS_B"));
        assert!(
            access_a
                .grants
                .allows(&Capability::Network("https://git.a.example".into()))
        );

        registry.set_active_workspace(
            Some("WS_B".into()),
            [("org.refmd.git".to_owned(), true)].into_iter().collect(),
        );
        let access_b = registry.effective_access("org.refmd.git");
        assert!(!access_b.personal);
        assert!(access_b.grants.0.is_empty());

        // Workspace > Personal precedence:
        // 1) Workspace unlisted + Personal ON => ON (personal scope)
        assert!(registry.is_enabled("org.refmd.mermaid"));
        assert!(registry.effective_access("org.refmd.mermaid").personal);
        // 2) Workspace OFF + Personal ON => OFF (workspace overrides personal)
        registry.set_active_workspace(
            Some("WS_B".into()),
            [("org.refmd.mermaid".to_owned(), false)]
                .into_iter()
                .collect(),
        );
        assert!(!registry.is_enabled("org.refmd.mermaid"));
        // 3) Workspace ON + Personal OFF => ON (workspace overrides personal)
        registry.set_enabled("org.refmd.mermaid", false);
        registry.set_active_workspace(
            Some("WS_B".into()),
            [("org.refmd.mermaid".to_owned(), true)]
                .into_iter()
                .collect(),
        );
        assert!(registry.is_enabled("org.refmd.mermaid"));
        assert!(!registry.effective_access("org.refmd.mermaid").personal);
        // 4) Workspace unlisted + Personal OFF => OFF
        registry.set_active_workspace(Some("WS_B".into()), std::collections::BTreeMap::new());
        assert!(!registry.is_enabled("org.refmd.mermaid"));

        // Installing a third-party module for workspace scope does not pollute personal.
        let candidate = registry.inspect(module("org.example.ws-only")).unwrap();
        assert_eq!(candidate.manifest.scope, Scope::Both);
        registry.install_for(candidate, false).unwrap();
        let installed = registry.plugin("org.example.ws-only").unwrap();
        assert!(!installed.in_personal());
        assert!(!installed.personal_enabled());
    }

    #[test]
    fn grant_capabilities_reports_missing_and_isolates_workspaces() {
        let bases_manifest = Manifest::from_json(
            br#"{"id":"org.refmd.bases","name":"Bases","version":"0.1.0","publisher":"RefMD","format":1,"scope":"both","capabilities":["documents:read","documents:write"]}"#,
        )
        .unwrap();
        let git_manifest = Manifest::from_json(
            br#"{"id":"org.refmd.git","name":"Git","version":"0.1.0","publisher":"RefMD","format":1,"scope":"workspace","capabilities":["documents:read","network:user"]}"#,
        )
        .unwrap();
        let net_manifest = Manifest::from_json(
            br#"{"id":"org.example.sync","name":"Sync","version":"0.1.0","publisher":"Example","format":1,"scope":"both","capabilities":["documents:read","network:https://sync.example.com"]}"#,
        )
        .unwrap();
        let registry = Registry::load(
            Box::new(Memory::default()),
            vec![
                Official {
                    manifest: bases_manifest,
                    hash: "aa".into(),
                    module: None,
                    enabled: false,
                },
                Official {
                    manifest: git_manifest,
                    hash: "bb".into(),
                    module: None,
                    enabled: false,
                },
                Official {
                    manifest: net_manifest,
                    hash: "cc".into(),
                    module: None,
                    enabled: false,
                },
            ],
            HashMap::new(),
            |_| None,
        );
        let active = [
            ("org.refmd.bases".to_owned(), true),
            ("org.refmd.git".to_owned(), true),
            ("org.example.sync".to_owned(), true),
        ]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
        registry.set_active_workspace(Some("WS_A".into()), active.clone());

        let infos = registry.infos();
        let bases = infos.iter().find(|i| i.id == "org.refmd.bases").unwrap();
        assert!(bases.workspace_scoped);
        assert_eq!(
            bases.missing_capabilities(),
            vec![Capability::ReadDocuments, Capability::WriteDocuments]
        );
        assert!(
            bases
                .exposed_origins_after(&bases.missing_capabilities())
                .is_empty()
        );

        let git = infos.iter().find(|i| i.id == "org.refmd.git").unwrap();
        assert_eq!(git.missing_capabilities(), vec![Capability::ReadDocuments]);
        assert!(git.needs_user_network());

        let sync = infos.iter().find(|i| i.id == "org.example.sync").unwrap();
        assert_eq!(
            sync.exposed_origins_after(&sync.missing_capabilities()),
            vec!["https://sync.example.com".to_owned()]
        );

        // Granting Bases in WS_A satisfies WS_A without affecting WS_B.
        registry
            .grant_capabilities(
                "org.refmd.bases",
                Some("WS_A"),
                &[Capability::ReadDocuments, Capability::WriteDocuments],
            )
            .unwrap();
        let infos_a = registry.infos();
        let bases_a = infos_a.iter().find(|i| i.id == "org.refmd.bases").unwrap();
        assert!(bases_a.missing_capabilities().is_empty());

        registry.set_active_workspace(Some("WS_B".into()), active);
        let infos_b = registry.infos();
        let bases_b = infos_b.iter().find(|i| i.id == "org.refmd.bases").unwrap();
        assert_eq!(
            bases_b.missing_capabilities(),
            vec![Capability::ReadDocuments, Capability::WriteDocuments]
        );
    }

    #[test]
    fn deferred_registry_suppresses_saves_until_restored() {
        let memory = Memory::default();
        let bases_manifest = Manifest::from_json(
            br#"{
                "id": "org.refmd.bases",
                "name": "Bases",
                "version": "1.0.0",
                "publisher": "RefMD",
                "format": 1,
                "scope": "both",
                "capabilities": ["documents:read", "documents:write"]
            }"#,
        )
        .unwrap();
        let registry = Registry::load_deferred(
            Box::new(memory.clone()),
            vec![Official {
                manifest: bases_manifest,
                hash: "aa".into(),
                module: None,
                enabled: false,
            }],
        );
        assert!(!registry.is_loaded());

        let active = [("org.refmd.bases".to_owned(), true)]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>();
        registry.set_active_workspace(Some("WS_A".into()), active.clone());

        // Early writes before `restore` must not persist empty defaults over
        // saved device records.
        registry.keep_settings("org.refmd.bases", serde_json::json!({"view": "list"}));
        assert!(memory.0.borrow().0.is_empty());

        // Restoring persisted device records marks the registry loaded and
        // preserves workspace grants.
        let mut persisted = Record::default();
        persisted.workspace_grants.insert(
            "WS_A".into(),
            refmd_plugins::capability::Grants(
                [Capability::ReadDocuments, Capability::WriteDocuments].into(),
            ),
        );
        registry.restore(
            HashMap::from([("org.refmd.bases".to_owned(), persisted)]),
            |_| None,
        );
        assert!(registry.is_loaded());
        assert!(
            registry
                .effective_access("org.refmd.bases")
                .grants
                .allows(&Capability::ReadDocuments)
        );
        assert!(
            registry
                .effective_access("org.refmd.bases")
                .grants
                .allows(&Capability::WriteDocuments)
        );

        // Once loaded, subsequent grants persist cleanly alongside restored ones.
        registry.set_active_workspace(Some("WS_B".into()), active);
        registry
            .grant_capabilities(
                "org.refmd.bases",
                Some("WS_B"),
                &[Capability::ReadDocuments],
            )
            .unwrap();
        let saved = Registry::parse_records(memory.0.borrow().0.get(SETTING).map(Vec::as_slice));
        assert!(
            saved["org.refmd.bases"]
                .workspace_grants
                .get("WS_A")
                .is_some_and(|grants| grants.allows(&Capability::WriteDocuments))
        );
        assert!(
            saved["org.refmd.bases"]
                .workspace_grants
                .get("WS_B")
                .is_some_and(|grants| grants.allows(&Capability::ReadDocuments))
        );
    }

    fn module_from_json(json: &[u8]) -> Vec<u8> {
        let mut section = vec![b"refmd-plugin".len() as u8];
        section.extend_from_slice(b"refmd-plugin");
        section.extend_from_slice(json);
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
    fn upgrading_to_workspace_scope_never_leaks_personal_grants_or_other_workspaces() {
        let registry = Registry::load(
            Box::new(Memory::default()),
            Vec::new(),
            HashMap::new(),
            |_| None,
        );

        // 1. Install v1 (`scope: "both"`) in personal scope and grant permissions in WS_PERSONAL.
        let v1_module = module_from_json(
            br#"{"id":"org.example.outline","name":"Outline","version":"0.1.1","publisher":"Example","format":1,"scope":"both","capabilities":["documents:read","documents:write","credentials","network:user"]}"#,
        );
        let mut cand_v1 = registry.inspect(v1_module).unwrap();
        cand_v1.source = Some("https://plugins.example.com/outline.wasm".into());
        registry.install_for(cand_v1, true).unwrap();
        registry
            .grant_capabilities(
                "org.example.outline",
                Some("WS_PERSONAL"),
                &[
                    Capability::ReadDocuments,
                    Capability::WriteDocuments,
                    Capability::Credentials,
                    Capability::user_origin("https://memo.example.com").unwrap(),
                ],
            )
            .unwrap();

        // Even before upgrading, enabling the same plugin in WS_OTHER must NOT
        // borrow WS_PERSONAL's grants or workspaces.
        registry.set_active_workspace(
            Some("WS_OTHER".into()),
            [("org.example.outline".to_owned(), true)]
                .into_iter()
                .collect(),
        );
        let pre_upgrade_other = registry.effective_access("org.example.outline");
        assert!(!pre_upgrade_other.personal);
        assert!(pre_upgrade_other.grants.0.is_empty());
        assert_eq!(
            pre_upgrade_other.workspaces,
            ["WS_OTHER".to_owned()].into_iter().collect()
        );

        // 2. Upgrade to v2 (`scope: "workspace"`) in WS_OTHER.
        let v2_module = module_from_json(
            br#"{"id":"org.example.outline","name":"Outline","version":"0.1.2","publisher":"Example","format":1,"scope":"workspace","capabilities":["documents:read","documents:write","credentials","network:user"]}"#,
        );
        let mut cand_v2 = registry.inspect(v2_module).unwrap();
        cand_v2.source = Some("https://plugins.example.com/outline.wasm".into());
        registry.install_for(cand_v2, false).unwrap();

        let installed = registry.plugin("org.example.outline").unwrap();
        assert!(!installed.in_personal());
        assert!(installed.record.grants.0.is_empty());
        assert!(installed.record.workspaces.is_empty());
        assert!(
            installed
                .workspace_grants("WS_PERSONAL")
                .allows(&Capability::ReadDocuments)
        );
        assert!(installed.workspace_grants("WS_OTHER").0.is_empty());

        let access_other = registry.effective_access("org.example.outline");
        assert!(!access_other.personal);
        assert!(access_other.grants.0.is_empty());
        assert_eq!(
            access_other.workspaces,
            ["WS_OTHER".to_owned()].into_iter().collect()
        );
    }

    #[test]
    fn workspace_enabled_override_is_per_device_and_per_workspace() {
        let manifest = Manifest::from_json(
            br#"{"id":"org.refmd.bases","name":"Bases","version":"1.0.0","publisher":"RefMD","format":1,"scope":"workspace"}"#,
        )
        .unwrap();
        let registry = Registry::load(
            Box::new(Memory::default()),
            vec![Official {
                manifest,
                hash: "aa".into(),
                module: None,
                enabled: false,
            }],
            HashMap::new(),
            |_| None,
        );
        let ws_plugins = std::collections::BTreeMap::from([("org.refmd.bases".to_owned(), true)]);
        registry.set_active_workspace(Some("WS_A".to_owned()), ws_plugins.clone());
        assert!(registry.is_enabled("org.refmd.bases"));

        // Turning OFF in WS_A disables only WS_A on this device.
        registry.set_workspace_enabled("org.refmd.bases", "WS_A", false);
        assert!(!registry.is_enabled("org.refmd.bases"));

        // WS_B remains enabled by default.
        registry.set_active_workspace(Some("WS_B".to_owned()), ws_plugins.clone());
        assert!(registry.is_enabled("org.refmd.bases"));

        // Switching back to WS_A preserves the local OFF override until turned back ON.
        registry.set_active_workspace(Some("WS_A".to_owned()), ws_plugins);
        assert!(!registry.is_enabled("org.refmd.bases"));
        registry.set_workspace_enabled("org.refmd.bases", "WS_A", true);
        assert!(registry.is_enabled("org.refmd.bases"));
    }

    #[test]
    fn sync_personal_membership_updates_catalog_without_forcing_device_enable() {
        let mermaid = Manifest::from_json(
            br#"{"id":"org.refmd.mermaid","name":"Mermaid","version":"1.0.0","publisher":"RefMD","format":1,"scope":"both"}"#,
        )
        .unwrap();
        let math = Manifest::from_json(
            br#"{"id":"org.refmd.math","name":"Math","version":"1.0.0","publisher":"RefMD","format":1,"scope":"both"}"#,
        )
        .unwrap();
        let registry = Registry::load(
            Box::new(Memory::default()),
            vec![
                Official {
                    manifest: mermaid,
                    hash: "aa".into(),
                    module: None,
                    enabled: true,
                },
                Official {
                    manifest: math,
                    hash: "bb".into(),
                    module: None,
                    enabled: false,
                },
            ],
            HashMap::new(),
            |_| None,
        );
        registry.set_personal("org.refmd.math", false, false);
        assert!(
            registry
                .plugin("org.refmd.mermaid")
                .unwrap()
                .personal_enabled()
        );
        assert!(!registry.plugin("org.refmd.math").unwrap().in_personal());

        // Remote catalog adds `math` and removes `mermaid`.
        let mut catalog = crate::shared::plugins::PersonalPlugins {
            plugins: std::collections::BTreeMap::new(),
            sources: std::collections::BTreeMap::new(),
        };
        catalog.add("org.refmd.math", None);
        registry.sync_personal_membership(&catalog);

        let math_after = registry.plugin("org.refmd.math").unwrap();
        assert!(math_after.in_personal());
        assert!(
            !math_after.personal_enabled(),
            "remote catalog addition must not forcibly turn ON a plugin on another device"
        );
        let mermaid_after = registry.plugin("org.refmd.mermaid").unwrap();
        assert!(!mermaid_after.in_personal());
        assert!(!mermaid_after.personal_enabled());
    }
}
