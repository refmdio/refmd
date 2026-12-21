//! Workspace shared plugin configuration, synchronization, and missing-plugin tracking.

use gpui_kit::*;

use crate::shared::model::ItemId;
use crate::shared::plugins::{SharedPluginSource, WorkspacePlugins};
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Synchronizes a personal-scope [`crate::shared::plugins::panel::PluginsPanel`]
    /// with the account's permitted workspaces and refreshes its contents.
    pub fn sync_plugins_panel(
        &self,
        panel: &Entity<crate::shared::plugins::panel::PluginsPanel>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let allowed_workspaces: std::collections::BTreeSet<String> = self
            .workspaces
            .iter()
            .filter(|ws| {
                !self.is_guest() && ws.has_permission(refmd_model::Permission::PersonalPlugins)
            })
            .map(|ws| ws.workspace.encode())
            .collect();
        let has_workspace = self.selected_workspace().is_some() && !self.is_guest();
        panel.update(cx, |panel, cx| {
            panel.set_personal_scope(allowed_workspaces, has_workspace, cx);
            panel.refresh(window, cx);
        });
    }

    /// Synchronizes an open workspace-scope [`crate::shared::plugins::panel::PluginsPanel`]
    /// if it is displaying `workspace`.
    pub(super) fn sync_open_workspace_plugins_panel(
        &self,
        workspace: ItemId,
        cx: &mut Context<Self>,
    ) {
        if let Some((panel_ws, weak)) = &self.workspace_plugins_panel
            && *panel_ws == workspace
            && let Some(panel) = weak.upgrade()
        {
            let config = self.shared_plugins_for(workspace);
            let can_manage = self.can_manage_in(workspace);
            panel.update(cx, |panel, cx| {
                panel.set_workspace_config(config, can_manage, cx);
            });
        }
    }

    /// Returns the shared plugins configuration for `workspace` (falling back
    /// to defaults when not yet stored).
    pub fn shared_plugins_for(&self, workspace: ItemId) -> WorkspacePlugins {
        self.workspace_plugins
            .get(&workspace)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the shared plugins configuration for the active workspace, if any.
    pub fn active_shared_plugins(&self) -> WorkspacePlugins {
        self.workspace
            .map(|ws| self.shared_plugins_for(ws))
            .unwrap_or_default()
    }

    /// Loads `workspace`'s E2EE-synced shared plugins and updates the plugin host
    /// if `workspace` is currently active.
    pub fn load_workspace_plugins(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        let version = {
            let entry = self.workspace_plugins_gen.entry(workspace).or_insert(0);
            *entry = entry.wrapping_add(1);
            *entry
        };
        let reply = self.backend.workspace_plugins(workspace);
        crate::shared::backend::settle(self, cx, reply, move |this, result, cx| {
            if this.workspace_plugins_gen.get(&workspace).copied() != Some(version) {
                return;
            }
            let Ok(raw) = result else {
                return;
            };
            let parsed = WorkspacePlugins::from_json(raw.as_deref());
            this.workspace_plugins.insert(workspace, parsed);
            this.sync_open_workspace_plugins_panel(workspace, cx);
            if this.workspace == Some(workspace) {
                this.apply_active_workspace_plugins(cx);
            }
            cx.notify();
        });
    }

    /// Clears workspace-scoped plugin views, panes, overlays, and caches when
    /// switching to `next` so nothing from the previous workspace lingers.
    pub(crate) fn clear_plugin_workspace_state(&mut self, next: Option<ItemId>) {
        self.plugins.panes.clear();
        self.plugins.tab_views.clear();
        self.plugins.side_view = None;
        self.plugins.left_view = None;
        self.plugins.fullscreen = None;
        self.plugins.dialog = None;
        self.plugins.opened = None;
        self.plugins.decorations = None;
        self.plugins.decorating = None;
        self.plugins.inline_renders = None;
        self.plugins.inline_rendering = None;
        self.plugins.status_items.clear();
        self.plugins.doc_headers.clear();
        self.plugins.tree_decorations.clear();
        self.plugins.tree_decorations_key = 0;
        if self
            .plugins
            .pending_position
            .as_ref()
            .is_some_and(|((ws, _), _)| Some(*ws) != next)
        {
            self.plugins.pending_position = None;
        }
    }

    /// Applies the active workspace's shared plugins and permission scope to
    /// the plugin host (`Workspace > Personal` precedence) so the ribbon,
    /// new-document menu, renderers, previews, and per-workspace grants follow
    /// workspace changes.
    pub fn apply_active_workspace_plugins(&mut self, cx: &mut Context<Self>) {
        let plugins = self.active_shared_plugins().plugins;
        let active_ws = self.workspace.map(|ws| ws.encode());
        let allows_personal = self
            .workspace
            .is_some_and(|ws| self.can_personal_plugins_in(ws));
        if let Some(host) = self.plugin_host() {
            host.set_active_workspace(active_ws, plugins, allows_personal);
        }
        self.sync_plugin_previews(cx);
        for view in self.all_plugin_views() {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Saves a workspace's shared plugins configuration to E2EE-synced storage.
    pub fn save_workspace_plugins(
        &mut self,
        workspace: ItemId,
        config: WorkspacePlugins,
        cx: &mut Context<Self>,
    ) {
        let entry = self.workspace_plugins_gen.entry(workspace).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.workspace_plugins.insert(workspace, config.clone());
        self.sync_open_workspace_plugins_panel(workspace, cx);
        if self.workspace == Some(workspace) {
            self.apply_active_workspace_plugins(cx);
        }
        let reply = self
            .backend
            .set_workspace_plugins(workspace, config.to_json());
        crate::shared::backend::settle(self, cx, reply, |_, _, _| {});
        cx.notify();
    }

    /// Toggles a plugin in `workspace`'s shared plugins scope (requires
    /// `Permission::ManageWorkspace`).
    pub fn set_shared_plugin_enabled(
        &mut self,
        workspace: ItemId,
        plugin_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_in(workspace) {
            return;
        }
        let mut config = self.shared_plugins_for(workspace);
        config.set_enabled(plugin_id.to_owned(), enabled);
        self.save_workspace_plugins(workspace, config, cx);
    }

    /// Adds a plugin to `workspace`'s shared plugins scope (requires
    /// `Permission::ManageWorkspace`).
    pub fn add_workspace_plugin(
        &mut self,
        workspace: ItemId,
        plugin_id: &str,
        source: Option<SharedPluginSource>,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_in(workspace) {
            return;
        }
        let mut config = self.shared_plugins_for(workspace);
        config.set_enabled(plugin_id.to_owned(), true);
        if let Some(source) = source {
            config.set_source(plugin_id.to_owned(), source);
        }
        self.save_workspace_plugins(workspace, config, cx);
    }

    /// Removes a plugin from `workspace`'s shared plugins scope (requires
    /// `Permission::ManageWorkspace`).
    pub fn remove_workspace_plugin(
        &mut self,
        workspace: ItemId,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_in(workspace) {
            return;
        }
        let mut config = self.shared_plugins_for(workspace);
        config.remove(plugin_id);
        self.save_workspace_plugins(workspace, config, cx);
    }

    /// Downloads and offers to install a shared third-party plugin verified
    /// against its expected SHA-384 `hash`.
    pub fn install_shared_plugin(
        &mut self,
        url: String,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        B::install_shared_plugin(self, url, hash, window, cx);
    }

    /// Returns enabled shared plugins in the active workspace that are not yet
    /// installed on this device (excluding workspaces where the banner was
    /// dismissed).
    pub fn missing_shared_plugins(&self) -> Vec<(String, SharedPluginSource)> {
        if self.is_guest() {
            return Vec::new();
        }
        let Some(workspace) = self.workspace else {
            return Vec::new();
        };
        if self.dismissed_missing_plugins.contains(&workspace) {
            return Vec::new();
        }
        let Some(host) = self.plugin_host() else {
            return Vec::new();
        };
        if !host.is_loaded() {
            return Vec::new();
        }
        let installed: std::collections::BTreeSet<String> =
            host.installed().into_iter().map(|info| info.id).collect();
        let config = self.shared_plugins_for(workspace);
        config
            .plugins
            .iter()
            .filter(|(id, enabled)| **enabled && !installed.contains(*id))
            .map(|(id, _)| {
                let source = config
                    .source(id)
                    .cloned()
                    .unwrap_or_else(|| SharedPluginSource {
                        name: id.clone(),
                        url: String::new(),
                        hash: String::new(),
                    });
                (id.clone(), source)
            })
            .collect()
    }

    /// Dismisses the missing shared plugins banner for `workspace` in this session.
    pub fn dismiss_missing_shared_plugins(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        self.dismissed_missing_plugins.insert(workspace);
        cx.notify();
    }

    /// Reopens every currently displayed [`crate::shared::plugins::view::PluginView`]
    /// belonging to `plugin_id` so newly granted or revoked capabilities take
    /// effect without reopening tabs.
    pub fn reopen_plugin_views(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        for view in self.all_plugin_views() {
            if view.read(cx).plugin() == plugin_id {
                view.update(cx, |view, cx| view.reopen(cx));
            }
        }
        cx.notify();
    }

    /// Refreshes workspace plugin state, open plugin views, and permission
    /// prompts once an asynchronous plugin host finishes restoring persisted
    /// device records and grants (such as on web startup).
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn plugin_state_restored(&mut self, cx: &mut Context<Self>) {
        self.apply_active_workspace_plugins(cx);
        for view in self.all_plugin_views() {
            view.update(cx, |view, cx| view.reopen(cx));
        }
        if let Some(ws) = self.workspace {
            self.sync_open_workspace_plugins_panel(ws, cx);
        }
        cx.notify();
    }

    /// Builds recommended shared plugins for a newly created workspace based on
    /// plugins currently enabled in existing workspaces (falling back to defaults).
    pub fn recommended_new_workspace_plugins(&self) -> WorkspacePlugins {
        let mut config = WorkspacePlugins::default();
        if self.workspaces.is_empty() {
            return config;
        }
        let mut used_anywhere = std::collections::BTreeSet::new();
        for ws in &self.workspaces {
            let cfg = self.shared_plugins_for(ws.workspace);
            for (id, enabled) in cfg.plugins {
                if enabled {
                    used_anywhere.insert(id.clone());
                }
                config.plugins.entry(id).or_insert(false);
            }
            for (id, source) in cfg.sources {
                config.sources.entry(id).or_insert(source);
            }
        }
        for (id, enabled) in &mut config.plugins {
            *enabled = used_anywhere.contains(id);
        }
        config
    }
}
