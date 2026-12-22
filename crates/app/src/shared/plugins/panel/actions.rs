//! Enable/disable, capability grant, settings, and scope mutation actions for [`super::PluginsPanel`].

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::*;
use refmd_plugins::capability::Capability;
use serde_json::Value;

use super::{PanelScope, PluginsEvent, PluginsPanel};
use crate::i18n::{tr, tr_with};
use crate::shared::plugins::SharedPluginSource;
use crate::shared::plugins::manager::Installed;
use crate::shared::theme_parts::{SafeTone, protected_alert, safe_text};

impl PluginsPanel {
    pub(super) fn set_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        match &mut self.scope {
            PanelScope::Personal { config, .. } => {
                if enabled && !config.contains(id) {
                    let source = self
                        .admin
                        .registry()
                        .plugin(id)
                        .filter(|p| !p.official)
                        .map(|p| SharedPluginSource {
                            name: p.name(),
                            url: p.record.source.clone().unwrap_or_default(),
                            hash: p.hash.clone(),
                        });
                    config.add(id.to_owned(), source.clone());
                    cx.emit(PluginsEvent::AddPersonalPlugin {
                        plugin: id.to_owned(),
                        source,
                    });
                }
                self.admin.registry().set_enabled(id, enabled);
                if enabled {
                    self.expanded = Some(id.to_owned());
                }
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    let effective = self.admin.registry().is_enabled(id);
                    self.admin.enabled_changed(&plugin, effective, cx);
                }
                self.message = None;
                cx.emit(PluginsEvent::DeviceEnabledChanged {
                    workspace: None,
                    enabled,
                });
                self.reload(cx);
            }
            PanelScope::Workspace {
                workspace,
                workspace_id,
                config,
                can_manage,
                ..
            } => {
                let workspace = *workspace;
                if enabled && !config.is_enabled(id) {
                    if !*can_manage {
                        return;
                    }
                    config.set_enabled(id.to_owned(), true);
                    cx.emit(PluginsEvent::AddWorkspacePlugin {
                        workspace,
                        plugin: id.to_owned(),
                        source: None,
                    });
                }
                self.admin
                    .registry()
                    .set_workspace_enabled(id, workspace_id, enabled);
                if enabled {
                    self.expanded = Some(id.to_owned());
                }
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    let effective = self.admin.registry().is_enabled(id);
                    self.admin.enabled_changed(&plugin, effective, cx);
                }
                self.message = None;
                cx.emit(PluginsEvent::DeviceEnabledChanged {
                    workspace: Some(workspace),
                    enabled,
                });
                self.reload(cx);
            }
        }
    }

    /// Grants a capability, first saying so when it would let the plugin
    /// send document text to a server (threat model, N13).
    pub(super) fn grant(
        &mut self,
        plugin: &Installed,
        capability: Capability,
        granted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.grants_for(plugin);
        if granted && current.exposes_documents_with(&capability) {
            let mut grants = current;
            grants.0.insert(capability.clone());
            let origins: Vec<String> = grants
                .0
                .iter()
                .filter_map(|capability| match capability {
                    Capability::Network(origin) => Some(origin.clone()),
                    _ => None,
                })
                .collect();
            let name = plugin.name();
            let id = plugin.manifest.id.clone();
            let this = cx.entity().downgrade();
            window.open_alert_dialog(
                cx,
                protected_alert(true, move |alert, _, cx| {
                    let this = this.clone();
                    let (id, capability) = (id.clone(), capability.clone());
                    alert
                        .title(tr_with("plugins.exposes_title", &[("name", &name)]))
                        .description(safe_text(
                            tr_with(
                                "plugins.exposes_hint",
                                &[("name", &name), ("origins", &origins.join(", "))],
                            ),
                            SafeTone::Muted,
                            cx,
                        ))
                        .confirm()
                        .ok_text(tr("plugins.grant"))
                        .ok_variant(ButtonVariant::Danger)
                        .on_ok(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.apply_grant(&id, capability.clone(), true, cx)
                            })
                            .ok();
                            true
                        })
                }),
            );
            return;
        }
        self.apply_grant(&plugin.manifest.id, capability, granted, cx);
    }

    pub(super) fn apply_grant(
        &mut self,
        id: &str,
        capability: Capability,
        granted: bool,
        cx: &mut Context<Self>,
    ) {
        let result = match self.workspace_id_str().map(str::to_owned) {
            Some(ws_id) => self
                .admin
                .registry()
                .set_workspace_grant(id, &ws_id, capability, granted),
            None => self.admin.registry().set_grant(id, capability, granted),
        };
        match result {
            Ok(()) => cx.emit(PluginsEvent::GrantsChanged {
                plugin: id.to_owned(),
            }),
            Err(error) => self.message = Some((error.into(), true)),
        }
        self.reload(cx);
    }

    pub(super) fn add_origin(
        &mut self,
        plugin: &Installed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.origins.get(&plugin.manifest.id).cloned() else {
            return;
        };
        let text = input.read(cx).value().to_string();
        match Capability::user_origin(&text) {
            Some(capability) => {
                input.update(cx, |input, cx| input.set_value("", window, cx));
                self.grant(plugin, capability, true, window, cx);
            }
            None => {
                self.message = Some((tr("plugins.enter_server"), true));
                cx.notify();
            }
        }
    }

    pub(super) fn save_settings(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(input) = self.settings.get(id) else {
            return;
        };
        let text = input.read(cx).value().trim().to_owned();
        let settings = if text.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_str::<Value>(&text)
        };
        self.message = Some(match settings {
            Ok(settings) => {
                self.admin.registry().set_settings(id, settings);
                (tr("members.settings_saved"), false)
            }
            Err(error) => (
                tr_with("plugins.invalid_json", &[("error", &error.to_string())]),
                true,
            ),
        });
        self.reload(cx);
    }

    /// Removes a third-party plugin from this device after confirmation.
    pub fn uninstall(&mut self, id: &str, cx: &mut Context<Self>) {
        let removed = self.admin.registry().plugin(id);
        self.admin.registry().uninstall(id, self.keep_secrets);
        if let Some(plugin) = removed {
            self.admin.enabled_changed(&plugin, false, cx);
        }
        self.uninstalling = None;
        self.keep_secrets = false;
        cx.emit(PluginsEvent::DeviceEnabledChanged {
            workspace: self.workspace_item_id(),
            enabled: false,
        });
        self.reload(cx);
    }

    /// Adds an already-installed plugin (official or third-party) to this scope.
    pub(super) fn add_bundled(&mut self, id: &str, cx: &mut Context<Self>) {
        let source = self
            .admin
            .registry()
            .plugin(id)
            .filter(|plugin| !plugin.official)
            .map(|plugin| SharedPluginSource {
                name: plugin.name(),
                url: plugin.record.source.clone().unwrap_or_default(),
                hash: plugin.hash.clone(),
            });
        match &mut self.scope {
            PanelScope::Personal { config, .. } => {
                config.add(id.to_owned(), source.clone());
                self.admin.registry().set_personal(id, true, true);
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    let effective = self.admin.registry().is_enabled(id);
                    self.admin.enabled_changed(&plugin, effective, cx);
                }
                cx.emit(PluginsEvent::AddPersonalPlugin {
                    plugin: id.to_owned(),
                    source,
                });
                self.reload(cx);
            }
            PanelScope::Workspace {
                workspace,
                workspace_id,
                config,
                can_manage,
                ..
            } => {
                if !*can_manage {
                    return;
                }
                let workspace = *workspace;
                config.set_enabled(id.to_owned(), true);
                if let Some(source) = source.clone() {
                    config.set_source(id.to_owned(), source);
                }
                self.admin
                    .registry()
                    .set_workspace_enabled(id, workspace_id, true);
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    self.admin.enabled_changed(&plugin, true, cx);
                }
                cx.emit(PluginsEvent::AddWorkspacePlugin {
                    workspace,
                    plugin: id.to_owned(),
                    source,
                });
                self.reload(cx);
            }
        }
    }

    /// Removes a plugin from this scope (personal catalog or workspace catalog).
    pub(super) fn remove_from_scope(&mut self, id: &str, cx: &mut Context<Self>) {
        match &mut self.scope {
            PanelScope::Personal { config, .. } => {
                config.remove(id);
                self.admin.registry().set_personal(id, false, false);
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    let effective = self.admin.registry().is_enabled(id);
                    self.admin.enabled_changed(&plugin, effective, cx);
                }
                if self.expanded.as_deref() == Some(id) {
                    self.expanded = None;
                }
                cx.emit(PluginsEvent::RemovePersonalPlugin {
                    plugin: id.to_owned(),
                });
                self.reload(cx);
            }
            PanelScope::Workspace {
                workspace,
                config,
                can_manage,
                ..
            } => {
                if !*can_manage {
                    return;
                }
                let workspace = *workspace;
                config.remove(id);
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    self.admin
                        .enabled_changed(&plugin, plugin.personal_enabled(), cx);
                }
                if self.expanded.as_deref() == Some(id) {
                    self.expanded = None;
                }
                cx.emit(PluginsEvent::RemoveWorkspacePlugin {
                    workspace,
                    plugin: id.to_owned(),
                });
                self.reload(cx);
            }
        }
    }
}
