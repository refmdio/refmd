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

/// The installed plugins of a device.
pub struct Registry {
    store: Box<dyn PluginStore>,
    plugins: RefCell<Vec<Installed>>,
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
        let mut plugins: Vec<Installed> = official
            .into_iter()
            .map(|official| Installed {
                record: records
                    .get(&official.manifest.id)
                    .cloned()
                    .unwrap_or(Record {
                        enabled: official.enabled,
                        ..Record::default()
                    }),
                manifest: official.manifest,
                official: true,
                hash: official.hash,
                module: official.module,
            })
            .collect();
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
            let Ok(manifest) = Manifest::from_module(&bytes) else {
                continue;
            };
            plugins.push(Installed {
                hash: hash.clone(),
                manifest,
                record: record.clone(),
                official: false,
                module: Some(Arc::new(bytes)),
            });
        }
        Self {
            store,
            plugins: RefCell::new(plugins),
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

    /// What the shared interface knows of the installed plugins.
    pub fn infos(&self) -> Vec<super::PluginInfo> {
        self.plugins.borrow().iter().map(Installed::info).collect()
    }
}
