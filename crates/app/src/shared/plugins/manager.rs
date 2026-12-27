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

    /// Reconciles local personal membership flags for third-party plugins
    /// against the account-synced [`super::PersonalPlugins`] catalog without
    /// overriding per-device ON/OFF toggles or bundled official plugin defaults.
    pub fn sync_personal_membership(&self, catalog: &super::PersonalPlugins) {
        let mut changed = false;
        let mut to_stop = Vec::new();
        {
            let mut plugins = self.plugins.borrow_mut();
            for plugin in plugins.iter_mut() {
                if plugin.official || !plugin.manifest.scope.allows_personal() {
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
            } else if plugin.manifest.scope.allows_personal() {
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
