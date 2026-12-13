//! The plugins sheet: installed plugins, turning them on and off, the
//! capabilities granted to each on this device, allowed workspaces (for
//! personal plugins) or per-workspace capabilities (for workspace plugins),
//! the servers a plugin for self-hosted services may reach, their settings and
//! commands, and installing plugins from files and addresses. Each client
//! gives it a [`PluginAdmin`]: the device's registry, and how it lists
//! workspaces, downloads modules, and lets the user pick a module file.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_plugins::capability::{Capability, Grants};
use serde_json::Value;

use super::manager::{Candidate, Installed, Registry, hash_hex, module_url};
use super::{SharedPluginSource, WorkspacePlugins};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Reply, settle, settle_in};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{
    SafeTone, Themed as _, panel_chain, protected_alert, safe_code, safe_text,
};

/// What the plugins sheet needs of a client.
pub trait PluginAdmin {
    /// The device's installed plugins.
    fn registry(&self) -> &Registry;
    /// The account's workspaces: base64url identifier and name.
    fn workspaces(&self) -> Reply<Vec<(String, String)>>;
    /// Downloads a module from an address [`module_url`] allows.
    fn download(&self, url: url::Url, cx: &mut App) -> Reply<Vec<u8>>;
    /// Lets the user pick a module file and reads it; `None` when the user
    /// cancels.
    fn pick_module(&self, window: &mut Window, cx: &mut App) -> Reply<Option<Vec<u8>>>;
    /// A plugin was turned on or off, which the previews' renderers follow.
    fn enabled_changed(&self, plugin: &Installed, enabled: bool, cx: &mut App);
    /// Recent stdout/stderr diagnostic logs captured from a Micro-WASI plugin.
    fn logs(&self, _plugin: &str) -> Vec<refmd_plugins::wasi::LogEntry> {
        Vec::new()
    }
    /// Clears captured diagnostic logs for `plugin`.
    fn clear_logs(&self, _plugin: &str) {}
}

/// Which scope a [`PluginsPanel`] manages.
#[derive(Clone, Debug)]
pub enum PanelScope {
    /// Personal plugins (Settings → Plugins).
    Personal {
        /// Workspaces where this account holds `Permission::PersonalPlugins`.
        allowed_workspaces: BTreeSet<String>,
    },
    /// Workspace plugins (Workspace settings → Plugins).
    Workspace {
        workspace: ItemId,
        workspace_id: String,
        config: WorkspacePlugins,
        /// Whether this account holds `Permission::ManageWorkspace`.
        can_manage: bool,
    },
}

pub enum PluginsEvent {
    /// Run a plugin's command for the active workspace and document.
    RunCommand { plugin: String, command: String },
    /// Open a plugin's settings view (section 6.16) in personal settings
    /// (`workspace: None`) or in the workspace dialog (`workspace: Some(_)`).
    OpenSettings {
        plugin: String,
        workspace: Option<ItemId>,
    },
    /// Open the active workspace's Plugins page.
    OpenSharedPlugins,
    /// Open the Personal plugins page in Settings.
    OpenPersonalPlugins,
    /// Toggle a plugin ON/OFF in `workspace`'s shared plugins configuration.
    SetWorkspaceEnabled {
        workspace: ItemId,
        plugin: String,
        enabled: bool,
    },
    /// Add a plugin to `workspace`'s shared plugins configuration.
    AddWorkspacePlugin {
        workspace: ItemId,
        plugin: String,
        source: Option<SharedPluginSource>,
    },
    /// Remove a plugin from `workspace`'s shared plugins configuration.
    RemoveWorkspacePlugin { workspace: ItemId, plugin: String },
    /// A plugin was installed or updated on this device.
    Installed {
        plugin: String,
        workspace: Option<ItemId>,
        source: Option<SharedPluginSource>,
    },
    /// A plugin's capability grants changed on this device so open views can
    /// reload immediately.
    GrantsChanged { plugin: String },
}

pub struct PluginsPanel {
    admin: Rc<dyn PluginAdmin>,
    scope: PanelScope,
    plugins: Vec<Installed>,
    workspaces: Vec<(String, String)>,
    settings: HashMap<String, Entity<TextareaState>>,
    origins: HashMap<String, Entity<InputState>>,
    message: Option<(SharedString, bool)>,
    /// The address of a plugin to install, while its field is open, and
    /// what is wrong with the address typed.
    address: Entity<InputState>,
    /// Live filter over the plugins list.
    search: Entity<InputState>,
    address_open: bool,
    address_error: Option<SharedString>,
    downloading: bool,
    /// The plugin whose access, settings, and commands are shown.
    expanded: Option<String>,
    /// The plugin whose uninstallation is being confirmed, and whether its
    /// secrets on this device are kept.
    uninstalling: Option<String>,
    keep_secrets: bool,
    /// Whether an active workspace is open (shows the link to Workspace plugins
    /// when viewing Personal plugins).
    has_workspace: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PluginsEvent> for PluginsPanel {}

/// What a capability lets a plugin do, for the user granting it.
pub fn describe_capability(capability: &Capability) -> String {
    match capability {
        Capability::ReadDocuments => tr("plugins.cap_read").to_string(),
        Capability::WriteDocuments => tr("plugins.cap_write").to_string(),
        Capability::Credentials => tr("plugins.cap_credentials").to_string(),
        Capability::Notifications => tr("plugins.cap_notifications").to_string(),
        Capability::Network(origin) => {
            tr_with("plugins.cap_network", &[("origin", origin)]).to_string()
        }
        Capability::UserNetwork => tr("plugins.cap_user_network").to_string(),
    }
}

impl PluginsPanel {
    /// Creates a personal-scope plugins panel (Settings → Plugins).
    pub fn new(admin: Rc<dyn PluginAdmin>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_scope(
            admin,
            PanelScope::Personal {
                allowed_workspaces: BTreeSet::new(),
            },
            window,
            cx,
        )
    }

    /// Creates a workspace-scope plugins panel (Workspace settings → Plugins).
    pub fn for_workspace(
        admin: Rc<dyn PluginAdmin>,
        workspace: ItemId,
        config: WorkspacePlugins,
        can_manage: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_scope(
            admin,
            PanelScope::Workspace {
                workspace,
                workspace_id: workspace.encode(),
                config,
                can_manage,
            },
            window,
            cx,
        )
    }

    fn with_scope(
        admin: Rc<dyn PluginAdmin>,
        scope: PanelScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/plugin.wasm"));
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("plugins.search_placeholder")));
        let subscriptions = vec![
            cx.subscribe_in(&address, window, |this, _, event, window, cx| {
                if let gpui_kit::component::input::InputEvent::PressEnter { .. } = event {
                    this.install_typed(window, cx);
                }
            }),
            cx.subscribe(&search, |_, _, event, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let mut panel = Self {
            admin,
            scope,
            plugins: Vec::new(),
            workspaces: Vec::new(),
            settings: HashMap::new(),
            origins: HashMap::new(),
            message: None,
            address,
            search,
            address_open: false,
            address_error: None,
            downloading: false,
            expanded: None,
            uninstalling: None,
            keep_secrets: false,
            has_workspace: false,
            _subscriptions: subscriptions,
        };
        panel.refresh(window, cx);
        panel
    }

    #[cfg(test)]
    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    /// Updates personal-scope metadata: which workspaces allow personal
    /// plugins (`Permission::PersonalPlugins`) and whether an active workspace
    /// is open for the link banner.
    pub fn set_personal_scope(
        &mut self,
        allowed_workspaces: BTreeSet<String>,
        has_workspace: bool,
        cx: &mut Context<Self>,
    ) {
        if let PanelScope::Personal {
            allowed_workspaces: current,
        } = &mut self.scope
        {
            *current = allowed_workspaces;
        }
        self.has_workspace = has_workspace;
        cx.notify();
    }

    /// Updates a workspace-scope panel when the workspace's E2EE-synced plugin
    /// configuration or management permission changes.
    pub fn set_workspace_config(
        &mut self,
        config: WorkspacePlugins,
        can_manage: bool,
        cx: &mut Context<Self>,
    ) {
        if let PanelScope::Workspace {
            config: current,
            can_manage: current_manage,
            ..
        } = &mut self.scope
        {
            *current = config;
            *current_manage = can_manage;
            self.reload(cx);
        }
    }

    fn is_personal_scope(&self) -> bool {
        matches!(self.scope, PanelScope::Personal { .. })
    }

    fn workspace_id_str(&self) -> Option<&str> {
        match &self.scope {
            PanelScope::Workspace { workspace_id, .. } => Some(workspace_id.as_str()),
            PanelScope::Personal { .. } => None,
        }
    }

    fn workspace_item_id(&self) -> Option<ItemId> {
        match &self.scope {
            PanelScope::Workspace { workspace, .. } => Some(*workspace),
            PanelScope::Personal { .. } => None,
        }
    }

    fn grants_for(&self, plugin: &Installed) -> Grants {
        match &self.scope {
            PanelScope::Personal { .. } => plugin.record.grants.clone(),
            PanelScope::Workspace { workspace_id, .. } => plugin.workspace_grants(workspace_id),
        }
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.plugins = self.admin.registry().plugins();
        if self.is_personal_scope() {
            let workspaces = self.admin.workspaces();
            settle(self, cx, workspaces, |this, result, cx| {
                this.workspaces = result.unwrap_or_default();
                cx.notify();
            });
        }
        for plugin in &self.plugins {
            let id = plugin.manifest.id.clone();
            if !self.settings.contains_key(&id) {
                let text = if plugin.record.settings.is_null() {
                    String::new()
                } else {
                    serde_json::to_string_pretty(&plugin.record.settings).unwrap_or_default()
                };
                let state = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .placeholder("{ }")
                        .default_value(text)
                });
                self.settings.insert(id.clone(), state);
            }
            if plugin
                .manifest
                .capabilities
                .contains(&Capability::UserNetwork)
                && !self.origins.contains_key(&id)
            {
                let state =
                    cx.new(|cx| InputState::new(window, cx).placeholder("https://git.example.com"));
                self.origins.insert(id, state);
            }
        }
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.plugins = self.admin.registry().plugins();
        cx.notify();
    }

    fn set_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        match &mut self.scope {
            PanelScope::Personal { .. } => {
                self.admin.registry().set_enabled(id, enabled);
                if enabled {
                    self.expanded = Some(id.to_owned());
                }
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    let effective = self.admin.registry().is_enabled(id);
                    self.admin.enabled_changed(&plugin, effective, cx);
                }
                self.message = None;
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
                config.set_enabled(id.to_owned(), enabled);
                if enabled {
                    self.expanded = Some(id.to_owned());
                }
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    self.admin.enabled_changed(&plugin, enabled, cx);
                }
                self.message = None;
                cx.emit(PluginsEvent::SetWorkspaceEnabled {
                    workspace,
                    plugin: id.to_owned(),
                    enabled,
                });
                self.reload(cx);
            }
        }
    }

    /// Grants a capability, first saying so when it would let the plugin
    /// send document text to a server (threat model, N13).
    fn grant(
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

    fn apply_grant(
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

    fn add_origin(&mut self, plugin: &Installed, window: &mut Window, cx: &mut Context<Self>) {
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

    fn save_settings(&mut self, id: &str, cx: &mut Context<Self>) {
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

    /// Opens the field to type a plugin's address in, with the caret in it.
    fn open_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_open = true;
        self.address_error = None;
        let input = self.address.clone();
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx));
        });
        cx.notify();
    }

    fn close_address(&mut self, cx: &mut Context<Self>) {
        self.address_open = false;
        self.address_error = None;
        cx.notify();
    }

    /// Installs from the address typed, or says what is wrong with it.
    fn install_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().to_string();
        if module_url(&address).is_none() {
            self.address_error = Some(tr("plugins.enter_address"));
            cx.notify();
            return;
        }
        self.close_address(cx);
        self.download(&address, window, cx);
    }

    /// Asks for a module file and offers to install it.
    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = self.admin.pick_module(window, cx);
        settle_in(
            self,
            window,
            cx,
            picked,
            |this, result, window, cx| match result {
                Ok(Some(module)) => this.offer_module(module, window, cx),
                Ok(None) => {}
                Err(error) => {
                    this.message = Some((error.into(), true));
                    cx.notify();
                }
            },
        );
    }

    /// Downloads a module from an address and offers to install it, or,
    /// for an installed plugin, to update it.
    pub fn download(&mut self, address: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.download_checked(address, None, window, cx);
    }

    /// Downloads a module, refusing it unless its hash is `expected`, as for
    /// a plugin shared in a workspace.
    pub fn download_checked(
        &mut self,
        address: &str,
        expected: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.download_scoped(address, expected, self.workspace_item_id(), window, cx);
    }

    /// Downloads a workspace-shared module from the missing-plugins banner
    /// (validating `scope.allows_workspace()` and installing with `personal = false`).
    pub fn download_for_workspace(
        &mut self,
        workspace: ItemId,
        address: &str,
        expected: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.download_scoped(address, expected, Some(workspace), window, cx);
    }

    fn download_scoped(
        &mut self,
        address: &str,
        expected: Option<String>,
        target_workspace: Option<ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(url) = module_url(address) else {
            self.message = Some((tr("plugins.enter_address"), true));
            cx.notify();
            return;
        };
        self.downloading = true;
        self.message = None;
        cx.notify();
        let task = self.admin.download(url.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let module = task.await;
            this.update_in(cx, |this, window, cx| {
                this.downloading = false;
                let candidate = module
                    .and_then(|module| {
                        let hash = hash_hex(&module);
                        if expected.as_ref().is_some_and(|expected| *expected != hash) {
                            return Err(tr("plugins.hash_mismatch").to_string());
                        }
                        Ok(module)
                    })
                    .and_then(|module| this.admin.registry().inspect(module));
                match candidate {
                    Ok(mut candidate) => {
                        candidate.source = Some(url.to_string());
                        this.offer_scoped(candidate, target_workspace, window, cx);
                    }
                    Err(error) => {
                        this.message = Some((error.into(), true));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Shows what a module is and asks before installing it.
    pub fn offer_module(&mut self, module: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        match self.admin.registry().inspect(module) {
            Ok(candidate) => self.offer_scoped(candidate, self.workspace_item_id(), window, cx),
            Err(error) => {
                self.message = Some((error.into(), true));
                cx.notify();
            }
        }
    }

    /// Asks before installing or updating a plugin: validates its declared
    /// `manifest.scope`, shows what it may ask for, and for an update, what
    /// it asks for that is new.
    fn offer_scoped(
        &mut self,
        candidate: Candidate,
        target_workspace: Option<ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let personal_install = target_workspace.is_none();
        // Validate manifest scope against the target scope.
        if personal_install && !candidate.manifest.scope.allows_personal() {
            self.message = Some((tr("plugins.scope_workspace_only"), true));
            cx.notify();
            return;
        }
        if !personal_install && !candidate.manifest.scope.allows_workspace() {
            self.message = Some((tr("plugins.scope_personal_only"), true));
            cx.notify();
            return;
        }

        let installed = self.admin.registry().plugin(&candidate.manifest.id);
        if let Some(existing) = &installed
            && existing.hash == candidate.hash
        {
            // Module binary is already on this device: if it is not yet listed
            // in the target scope, attach it cleanly without re-installing.
            match &mut self.scope {
                PanelScope::Personal { .. } if personal_install && !existing.in_personal() => {
                    self.admin
                        .registry()
                        .set_personal(&existing.manifest.id, true, true);
                    self.message = Some((
                        tr_with("plugins.installed", &[("name", &existing.name())]),
                        false,
                    ));
                    self.reload(cx);
                    return;
                }
                PanelScope::Workspace {
                    workspace,
                    config,
                    can_manage,
                    ..
                } if *can_manage && !config.contains(&existing.manifest.id) => {
                    let workspace = *workspace;
                    let source = SharedPluginSource {
                        name: existing.name(),
                        url: candidate
                            .source
                            .clone()
                            .or_else(|| existing.record.source.clone())
                            .unwrap_or_default(),
                        hash: existing.hash.clone(),
                    };
                    config.set_enabled(existing.manifest.id.clone(), true);
                    config.set_source(existing.manifest.id.clone(), source.clone());
                    cx.emit(PluginsEvent::AddWorkspacePlugin {
                        workspace,
                        plugin: existing.manifest.id.clone(),
                        source: Some(source),
                    });
                    self.message = Some((
                        tr_with("plugins.installed", &[("name", &existing.name())]),
                        false,
                    ));
                    self.reload(cx);
                    return;
                }
                _ => {
                    self.message = Some((tr("plugins.already_installed"), false));
                    cx.notify();
                    return;
                }
            }
        }

        let manifest = &candidate.manifest;
        let capabilities: Vec<String> = manifest
            .capabilities
            .iter()
            .map(describe_capability)
            .collect();
        let about = tr_with(
            "plugins.offer_about",
            &[
                ("name", &crate::shared::plugins::localized(&manifest.name)),
                ("version", &manifest.version),
                ("publisher", &manifest.publisher),
                (
                    "description",
                    &crate::shared::plugins::localized(&manifest.description),
                ),
            ],
        )
        .to_string();
        let hash = candidate.hash.clone();
        let mut notes: Vec<String> = Vec::new();
        if let Some(installed) = &installed {
            let new_capabilities: Vec<String> = manifest
                .capabilities
                .iter()
                .filter(|capability| !installed.manifest.capabilities.contains(capability))
                .map(describe_capability)
                .collect();
            let key = if installed.manifest.version == manifest.version {
                "plugins.replaces_build"
            } else {
                "plugins.replaces"
            };
            let mut text = tr_with(key, &[("version", &installed.manifest.version)]).to_string();
            if !new_capabilities.is_empty() {
                text.push(' ');
                text.push_str(&tr_with(
                    "plugins.asks_more",
                    &[("capabilities", &new_capabilities.join("; "))],
                ));
            }
            if self.admin.registry().is_downgrade(&candidate) {
                text.push(' ');
                text.push_str(&tr_with(
                    "plugins.older_version",
                    &[("version", &installed.manifest.version)],
                ));
            }
            notes.push(text);
        }
        let (title, action) = match &installed {
            Some(_) => (
                tr_with(
                    "plugins.update_title",
                    &[
                        ("name", &crate::shared::plugins::localized(&manifest.name)),
                        ("version", &manifest.version),
                    ],
                )
                .to_string(),
                tr("plugins.update"),
            ),
            None => (
                tr_with(
                    "plugins.install_title",
                    &[("name", &crate::shared::plugins::localized(&manifest.name))],
                )
                .to_string(),
                tr("plugins.install"),
            ),
        };
        let replacing = self.admin.registry().collides(&candidate);
        let (title, action) = if replacing {
            notes.insert(
                0,
                tr_with("plugins.replace_hint", &[("id", &manifest.id)]).to_string(),
            );
            (
                tr_with(
                    "plugins.replace_title",
                    &[("name", &crate::shared::plugins::localized(&manifest.name))],
                )
                .to_string(),
                tr("plugins.replace"),
            )
        } else {
            (title, action)
        };
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            protected_alert(replacing, move |alert, _, cx| {
                let this = this.clone();
                let candidate = candidate.clone();
                let description = v_flex()
                    .gap_3()
                    .children(
                        notes
                            .iter()
                            .map(|note| safe_text(note.clone(), SafeTone::Normal, cx)),
                    )
                    .child(safe_text(about.clone(), SafeTone::Muted, cx))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(safe_text(tr("plugins.offer_asks"), SafeTone::Normal, cx))
                            .when(capabilities.is_empty(), |this| {
                                this.child(safe_text(tr("plugins.nothing"), SafeTone::Muted, cx))
                            })
                            .children(capabilities.iter().map(|capability| {
                                h_flex()
                                    .gap_2()
                                    .items_start()
                                    .child(safe_text("•", SafeTone::Muted, cx))
                                    .child(div().flex_1().min_w_0().child(safe_text(
                                        capability.clone(),
                                        SafeTone::Muted,
                                        cx,
                                    )))
                            })),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(safe_text(tr("plugins.offer_hash"), SafeTone::Normal, cx))
                            .child(safe_code(hash.clone(), cx).text_sm()),
                    )
                    .child(safe_text(tr("plugins.offer_granted"), SafeTone::Muted, cx));
                let alert = alert
                    .title(title.clone())
                    .description(description)
                    .confirm()
                    .ok_text(action.clone());
                let alert = if replacing {
                    alert.ok_variant(ButtonVariant::Danger)
                } else {
                    alert
                };
                alert.on_ok(move |_, window, cx| {
                    let candidate: Candidate = candidate.clone();
                    let plugin_id = candidate.manifest.id.clone();
                    let name = crate::shared::plugins::localized(&candidate.manifest.name);
                    let source = SharedPluginSource {
                        name: name.clone(),
                        url: candidate.source.clone().unwrap_or_default(),
                        hash: candidate.hash.clone(),
                    };
                    this.update(cx, |this, cx| {
                        let personal = personal_install;
                        let result = if replacing {
                            this.admin.registry().replace_for(candidate, personal);
                            Ok(())
                        } else {
                            this.admin.registry().install_for(candidate, personal)
                        };
                        let installed = result.is_ok();
                        this.message = Some(match result {
                            Ok(()) => {
                                this.address
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                if let PanelScope::Workspace {
                                    config, can_manage, ..
                                } = &mut this.scope
                                    && *can_manage
                                {
                                    config.plugins.entry(plugin_id.clone()).or_insert(true);
                                    config.set_source(plugin_id.clone(), source.clone());
                                }
                                (tr_with("plugins.installed", &[("name", &name)]), false)
                            }
                            Err(error) => (error.into(), true),
                        });
                        this.refresh(window, cx);
                        if installed {
                            cx.emit(PluginsEvent::Installed {
                                plugin: plugin_id,
                                workspace: target_workspace,
                                source: Some(source),
                            });
                        }
                    })
                    .ok();
                    true
                })
            }),
        );
    }

    /// Removes a third-party plugin from this device after confirmation.
    pub fn uninstall(&mut self, id: &str, cx: &mut Context<Self>) {
        self.admin.registry().uninstall(id, self.keep_secrets);
        self.uninstalling = None;
        self.keep_secrets = false;
        self.reload(cx);
    }

    /// Adds a bundled official plugin to this scope (personal or workspace).
    fn add_bundled(&mut self, id: &str, cx: &mut Context<Self>) {
        match &mut self.scope {
            PanelScope::Personal { .. } => {
                self.admin.registry().set_personal(id, true, true);
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    let effective = self.admin.registry().is_enabled(id);
                    self.admin.enabled_changed(&plugin, effective, cx);
                }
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
                config.set_enabled(id.to_owned(), true);
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    self.admin.enabled_changed(&plugin, true, cx);
                }
                cx.emit(PluginsEvent::AddWorkspacePlugin {
                    workspace,
                    plugin: id.to_owned(),
                    source: None,
                });
                self.reload(cx);
            }
        }
    }

    /// Removes a plugin from this scope (personal list or workspace list).
    fn remove_from_scope(&mut self, id: &str, cx: &mut Context<Self>) {
        match &mut self.scope {
            PanelScope::Personal { .. } => {
                self.admin.registry().set_personal(id, false, false);
                if let Some(plugin) = self.admin.registry().plugin(id) {
                    let effective = self.admin.registry().is_enabled(id);
                    self.admin.enabled_changed(&plugin, effective, cx);
                }
                if self.expanded.as_deref() == Some(id) {
                    self.expanded = None;
                }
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

    fn render_uninstall(
        &self,
        index: usize,
        plugin: &Installed,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = plugin.manifest.id.clone();
        v_flex()
            .gap_2()
            .p_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Label::new(tr_with(
                    "plugins.uninstall_title",
                    &[("name", &plugin.name())],
                ))
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                Label::new(tr("plugins.uninstall_hint"))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                Checkbox::new(SharedString::from(format!("keep-secrets-{index}")))
                    .label(tr("plugins.keep_secrets"))
                    .checked(self.keep_secrets)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.keep_secrets = *checked;
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("cancel-uninstall-{index}")))
                            .ghost()
                            .small()
                            .label(tr("common.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.uninstalling = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("confirm-uninstall-{index}")))
                            .danger()
                            .small()
                            .label(tr("plugins.uninstall"))
                            .on_click(cx.listener(move |this, _, _, cx| this.uninstall(&id, cx))),
                    ),
            )
            .into_any_element()
    }

    /// Renders an installed plugin row (shared across personal and workspace scopes).
    fn render_plugin(
        &self,
        index: usize,
        plugin: &Installed,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let id = plugin.manifest.id.clone();
        let (enabled, can_toggle, can_remove, workspace_update) = match &self.scope {
            PanelScope::Personal { .. } => (plugin.personal_enabled(), true, true, None),
            PanelScope::Workspace {
                config, can_manage, ..
            } => {
                let source = config.source(&id);
                let update = (!plugin.official
                    && source.is_some_and(|s| !s.hash.is_empty() && s.hash != plugin.hash))
                .then(|| {
                    source
                        .filter(|s| !s.url.is_empty())
                        .map(|s| (s.url.clone(), s.hash.clone()))
                })
                .flatten();
                (config.is_enabled(&id), *can_manage, *can_manage, update)
            }
        };
        let grants = self.grants_for(plugin);
        let fixed: Vec<Capability> = plugin
            .manifest
            .capabilities
            .iter()
            .filter(|capability| !matches!(capability, Capability::UserNetwork))
            .cloned()
            .collect();
        let documents = plugin.manifest.capabilities.iter().any(|capability| {
            matches!(
                capability,
                Capability::ReadDocuments | Capability::WriteDocuments
            )
        });
        let user_network = plugin
            .manifest
            .capabilities
            .contains(&Capability::UserNetwork);
        let user_origins: Vec<String> = grants
            .0
            .iter()
            .filter_map(|capability| match capability {
                Capability::Network(origin)
                    if !plugin.manifest.capabilities.contains(capability) =>
                {
                    Some(origin.clone())
                }
                _ => None,
            })
            .collect();
        let exposes = grants.allows(&Capability::ReadDocuments)
            && grants
                .0
                .iter()
                .any(|capability| matches!(capability, Capability::Network(_)));
        let toggle_id = id.clone();
        let expanded = self.expanded.as_deref() == Some(id.as_str());
        let has_details = (enabled
            && (!plugin.manifest.capabilities.is_empty()
                || !plugin.commands().is_empty()
                || !plugin.manifest.contributes.tasks.is_empty()))
            || !plugin.official
            || can_remove;
        let open = enabled && expanded;
        let details_id = id.clone();
        let settings_id = id.clone();
        let settings_workspace = self.workspace_item_id();
        let remove_id = id.clone();
        let has_settings_view = enabled && plugin.manifest.contributes.settings;
        let allowed_personal_workspaces = match &self.scope {
            PanelScope::Personal { allowed_workspaces } => Some(allowed_workspaces.clone()),
            PanelScope::Workspace { .. } => None,
        };

        v_flex()
            .id(("plugin", index))
            .gap_2()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_baseline()
                                    .flex_wrap()
                                    .child(
                                        Label::new(plugin.name())
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(
                                        Label::new(format!(
                                            "{} · {}{}",
                                            plugin.manifest.version,
                                            plugin.manifest.publisher,
                                            if plugin.official {
                                                format!(" · {}", tr("plugins.bundled"))
                                            } else {
                                                String::new()
                                            }
                                        ))
                                        .text_xs()
                                        .text_color(muted),
                                    ),
                            )
                            .child(
                                Label::new(crate::shared::plugins::localized(
                                    &plugin.manifest.description,
                                ))
                                .text_xs()
                                .text_color(muted),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .items_center()
                            .when_some(workspace_update, |this, (url, hash)| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "shared-plugin-update-{index}"
                                    )))
                                    .primary()
                                    .xsmall()
                                    .label(tr("plugins.update"))
                                    .disabled(self.downloading)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.download_checked(
                                            &url,
                                            (!hash.is_empty()).then_some(hash.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                                )
                            })
                            .when(has_settings_view, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "plugin-settings-{index}"
                                    )))
                                    .ghost()
                                    .small()
                                    .icon(gpui_kit::assets::IconName::Settings)
                                    .tooltip(tr("plugins.settings"))
                                    .accessibility_label(tr("plugins.settings"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(PluginsEvent::OpenSettings {
                                            plugin: settings_id.clone(),
                                            workspace: settings_workspace,
                                        });
                                    })),
                                )
                            })
                            .when(has_details, |this| {
                                let label = if expanded {
                                    tr("plugins.hide_settings")
                                } else {
                                    tr("plugins.show_settings")
                                };
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "plugin-details-{index}"
                                    )))
                                    .ghost()
                                    .small()
                                    .icon(if expanded {
                                        gpui_kit::assets::IconName::ChevronUp
                                    } else {
                                        gpui_kit::assets::IconName::ChevronDown
                                    })
                                    .tooltip(label.clone())
                                    .accessibility_label(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.expanded =
                                            if this.expanded.as_deref() == Some(&details_id) {
                                                None
                                            } else {
                                                Some(details_id.clone())
                                            };
                                        cx.notify();
                                    })),
                                )
                            })
                            .child(
                                Switch::new(SharedString::from(format!("plugin-enabled-{index}")))
                                    .accessibility_label(tr_with(
                                        "plugins.turn_on",
                                        &[("name", &plugin.name())],
                                    ))
                                    .checked(enabled)
                                    .disabled(!can_toggle)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        this.set_enabled(&toggle_id, *checked, cx)
                                    })),
                            ),
                    ),
            )
            .when(open && !plugin.commands().is_empty(), |this| {
                this.child(h_flex().gap_2().flex_wrap().children(
                    plugin.commands().into_iter().enumerate().map(
                        |(position, (command, title))| {
                            let id = id.clone();
                            Button::new(SharedString::from(format!(
                                "plugin-command-{index}-{position}"
                            )))
                            .small()
                            .label(title)
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.emit(PluginsEvent::RunCommand {
                                        plugin: id.clone(),
                                        command: command.clone(),
                                    })
                                },
                            ))
                        },
                    ),
                ))
            })
            .when(open && (!fixed.is_empty() || user_network), |this| {
                let grants_check = grants.clone();
                this.child(subheading(tr("plugins.access"))).children(
                    fixed.into_iter().enumerate().map(|(position, capability)| {
                        let plugin = plugin.clone();
                        let granted = grants_check.allows(&capability);
                        Checkbox::new(SharedString::from(format!("grant-{index}-{position}")))
                            .label(describe_capability(&capability))
                            .checked(granted)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                this.grant(&plugin, capability.clone(), *checked, window, cx)
                            }))
                    }),
                )
            })
            // Personal scope only: let the user choose which permitted workspaces
            // a personal plugin with document access may read/write. Workspace-scoped
            // plugins are automatically scoped to their own workspace.
            .when(
                open && documents && allowed_personal_workspaces.is_some(),
                |this| {
                    let allowed_ws = allowed_personal_workspaces.clone().unwrap_or_default();
                    this.child(subheading(tr("plugins.workspaces"))).children(
                        self.workspaces
                            .iter()
                            .enumerate()
                            .map(|(position, (workspace, name))| {
                                let (id, workspace_id) = (id.clone(), workspace.clone());
                                let permitted = allowed_ws.contains(workspace);
                                let label = if permitted {
                                    name.clone()
                                } else {
                                    tr_with("plugins.workspace_restricted", &[("name", name)])
                                        .to_string()
                                };
                                Checkbox::new(SharedString::from(format!(
                                    "plugin-workspace-{index}-{position}"
                                )))
                                .label(label)
                                .checked(permitted && plugin.record.workspaces.contains(workspace))
                                .disabled(!permitted)
                                .on_click(cx.listener(
                                    move |this, checked: &bool, _, cx| {
                                        this.admin.registry().set_workspace(
                                            &id,
                                            &workspace_id,
                                            *checked,
                                        );
                                        this.reload(cx);
                                    },
                                ))
                            }),
                    )
                },
            )
            .when(open && user_network, |this| {
                let input = self.origins.get(&id).cloned();
                let adding = plugin.clone();
                this.child(subheading(tr("plugins.servers")))
                    .children(
                        user_origins
                            .into_iter()
                            .enumerate()
                            .map(|(position, origin)| {
                                let id = id.clone();
                                let capability =
                                    refmd_plugins::capability::Capability::Network(origin.clone());
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().child(Label::new(origin).text_sm()))
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "remove-origin-{index}-{position}"
                                        )))
                                        .ghost()
                                        .small()
                                        .label(tr("common.remove"))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.apply_grant(&id, capability.clone(), false, cx)
                                            }),
                                        ),
                                    )
                            }),
                    )
                    .when_some(input, |this, input| {
                        this.child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div().flex_1().child(
                                        Input::new(&input)
                                            .id(SharedString::from(format!("origin-input-{index}")))
                                            .aria_label(tr("plugins.server_address")),
                                    ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("add-origin-{index}")))
                                        .label(tr("plugins.allow_server"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.add_origin(&adding, window, cx)
                                        })),
                                ),
                        )
                    })
            })
            .when(exposes, |this| {
                this.child(
                    Label::new(tr("plugins.exposes"))
                        .text_sm()
                        .text_color(cx.theme().warning),
                )
            })
            .when_some(
                self.settings.get(&id).cloned().filter(|_| {
                    open && (!plugin.official
                        || !plugin.commands().is_empty()
                        || !plugin.manifest.contributes.tasks.is_empty())
                }),
                |this, input| {
                    let id = id.clone();
                    this.child(subheading(tr("plugins.settings_json")))
                        .child(
                            Textarea::new(&input)
                                .accessibility_id(SharedString::from(format!(
                                    "plugin-settings-{index}"
                                )))
                                .h(px(96.))
                                .aria_label(tr("members.settings")),
                        )
                        .child(
                            h_flex().justify_end().child(
                                Button::new(SharedString::from(format!(
                                    "save-plugin-settings-{index}"
                                )))
                                .small()
                                .label(tr("members.save_settings"))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.save_settings(&id, cx)),
                                ),
                            ),
                        )
                },
            )
            .when(expanded && (!plugin.official || can_remove), |this| {
                let plugin = plugin.clone();
                let source = plugin.record.source.clone();
                this.child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .when(!plugin.official, |this| {
                            this.when_some(source, |this, source| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "update-plugin-{index}"
                                    )))
                                    .ghost()
                                    .small()
                                    .label(tr("plugins.check_update"))
                                    .disabled(self.downloading)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.download(&source, window, cx)
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!(
                                    "uninstall-plugin-{index}"
                                )))
                                .ghost()
                                .small()
                                .label(tr("plugins.uninstall_ellipsis"))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.uninstalling = Some(plugin.manifest.id.clone());
                                        this.keep_secrets = false;
                                        cx.notify();
                                    },
                                )),
                            )
                        })
                        .when(can_remove, |this| {
                            this.child(
                                Button::new(SharedString::from(format!(
                                    "remove-plugin-scope-{index}"
                                )))
                                .ghost()
                                .small()
                                .label(tr("common.remove"))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.remove_from_scope(&remove_id, cx);
                                    },
                                )),
                            )
                        }),
                )
            })
            .when(
                self.uninstalling.as_deref() == Some(plugin.manifest.id.as_str()),
                |this| this.child(self.render_uninstall(index, plugin, cx)),
            )
            .when_some(
                {
                    let entries = self.admin.logs(&plugin.manifest.id);
                    (!entries.is_empty()).then_some(entries)
                },
                |this, entries| {
                    let clear_id = plugin.manifest.id.clone();
                    let text: String = entries
                        .iter()
                        .map(|e| format!("[{}] {}", e.stream.as_str(), e.message))
                        .collect::<Vec<_>>()
                        .join("\n");
                    this.child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .pt_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        Label::new(tr_with(
                                            "plugins.logs_title",
                                            &[("count", &entries.len().to_string())],
                                        ))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "clear-plugin-logs-{index}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .label(tr("plugins.logs_clear"))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.admin.clear_logs(&clear_id);
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .max_h(px(160.))
                                    .overflow_y_scrollbar()
                                    .p_2()
                                    .rounded(cx.theme().radius)
                                    .bg(cx.theme().secondary)
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text),
                            ),
                    )
                },
            )
            .when_some(
                {
                    let report = super::view::plugin_report(&plugin.manifest.id);
                    (!report.is_empty()).then_some(report)
                },
                |this, report| {
                    let clear_id = plugin.manifest.id.clone();
                    let text = report.join("\n");
                    this.child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .pt_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        Label::new(tr_with(
                                            "plugins.report_title",
                                            &[("count", &report.len().to_string())],
                                        ))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "clear-plugin-report-{index}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .label(tr("plugins.report_clear"))
                                        .on_click(
                                            cx.listener(move |_, _, _, cx| {
                                                super::view::clear_plugin_report(&clear_id);
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .max_h(px(160.))
                                    .overflow_y_scrollbar()
                                    .p_2()
                                    .rounded(cx.theme().radius)
                                    .bg(cx.theme().secondary)
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text),
                            ),
                    )
                },
            )
            .into_any_element()
    }

    /// Renders a workspace-shared third-party plugin that is not yet installed
    /// on this device.
    fn render_missing_workspace_plugin(
        &self,
        row_index: usize,
        plugin_id: String,
        enabled: bool,
        source: Option<SharedPluginSource>,
        can_manage: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = source
            .as_ref()
            .filter(|s| !s.name.is_empty())
            .map(|s| s.name.clone())
            .unwrap_or_else(|| plugin_id.clone());
        let desc = if source.as_ref().is_some_and(|s| !s.url.is_empty()) {
            tr("plugins.shared_not_installed").to_string()
        } else {
            tr("plugins.shared_local_file_hint").to_string()
        };
        let installable = source
            .filter(|s| !s.url.is_empty())
            .map(|s| (s.url, s.hash));
        let toggle_id = plugin_id.clone();
        let remove_id = plugin_id;
        h_flex()
            .id(("shared-plugin-missing", row_index))
            .w_full()
            .py_3()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        Label::new(title)
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(desc)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .items_center()
                    .when_some(installable, |this, (url, hash)| {
                        this.child(
                            Button::new(SharedString::from(format!(
                                "shared-plugin-install-{row_index}"
                            )))
                            .primary()
                            .xsmall()
                            .label(tr("plugins.install_ellipsis"))
                            .disabled(self.downloading)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.download_checked(
                                        &url,
                                        (!hash.is_empty()).then_some(hash.clone()),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                    })
                    .when(can_manage, |this| {
                        this.child(
                            Button::new(SharedString::from(format!(
                                "shared-plugin-remove-missing-{row_index}"
                            )))
                            .ghost()
                            .xsmall()
                            .label(tr("common.remove"))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.remove_from_scope(&remove_id, cx);
                                },
                            )),
                        )
                    })
                    .child(
                        Switch::new(SharedString::from(format!(
                            "shared-plugin-toggle-missing-{row_index}"
                        )))
                        .checked(enabled)
                        .disabled(!can_manage)
                        .on_click(cx.listener(
                            move |this, checked: &bool, _, cx| {
                                this.set_enabled(&toggle_id, *checked, cx);
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    /// Dropdown button to add a plugin into this scope: install from file/URL
    /// or add an available bundled plugin whose `manifest.scope` allows this scope.
    fn render_add_button(
        &self,
        available_bundled: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let file = cx.entity().downgrade();
        let address = cx.entity().downgrade();
        let bundled_entity = cx.entity().downgrade();
        let busy = self.downloading;
        Button::new("install-plugin")
            .small()
            .outline()
            .label(tr("install.button"))
            .dropdown_caret(true)
            .loading(busy)
            .disabled(busy)
            .dropdown_menu(move |mut menu, _, _| {
                let (file, address) = (file.clone(), address.clone());
                menu = menu
                    .item(PopupMenuItem::new(tr("install.from_file")).on_click(
                        move |_, window, cx| {
                            file.update(cx, |this, cx| this.choose_file(window, cx))
                                .ok();
                        },
                    ))
                    .item(PopupMenuItem::new(tr("install.from_address")).on_click(
                        move |_, window, cx| {
                            address
                                .update(cx, |this, cx| this.open_address(window, cx))
                                .ok();
                        },
                    ));
                if !available_bundled.is_empty() {
                    menu = menu.separator();
                    for (id, name) in &available_bundled {
                        let id = id.clone();
                        let entity = bundled_entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr_with("plugins.add_bundled", &[("name", name)]))
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |this, cx| this.add_bundled(&id, cx)).ok();
                                }),
                        );
                    }
                }
                menu
            })
    }
}

impl Render for PluginsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let plugins = self.plugins.clone();
        let query = self.search.read(cx).value().trim().to_lowercase();
        let matches = |plugin: &Installed| {
            query.is_empty()
                || plugin.name().to_lowercase().contains(&query)
                || plugin.manifest.id.to_lowercase().contains(&query)
                || plugin.manifest.publisher.to_lowercase().contains(&query)
                || crate::shared::plugins::localized(&plugin.manifest.description)
                    .to_lowercase()
                    .contains(&query)
        };

        let in_scope = |plugin: &Installed| match &self.scope {
            PanelScope::Personal { .. } => plugin.in_personal(),
            PanelScope::Workspace { config, .. } => {
                plugin.manifest.scope.allows_workspace() && config.contains(&plugin.manifest.id)
            }
        };

        let available_bundled: Vec<(String, String)> = plugins
            .iter()
            .filter(|p| {
                p.official
                    && !in_scope(p)
                    && match &self.scope {
                        PanelScope::Personal { .. } => p.manifest.scope.allows_personal(),
                        PanelScope::Workspace { .. } => p.manifest.scope.allows_workspace(),
                    }
            })
            .map(|p| (p.manifest.id.clone(), p.name()))
            .collect();

        let official_total = plugins.iter().filter(|p| p.official && in_scope(p)).count();
        let installed_third_party_total = plugins
            .iter()
            .filter(|p| !p.official && in_scope(p))
            .count();
        let official: Vec<(usize, &Installed)> = plugins
            .iter()
            .enumerate()
            .filter(|(_, p)| p.official && in_scope(p) && matches(p))
            .collect();
        let third_party: Vec<(usize, &Installed)> = plugins
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.official && in_scope(p) && matches(p))
            .collect();

        // In workspace scope, include third-party shared plugins not yet
        // installed on this device.
        let (missing_third_party, can_add) = match &self.scope {
            PanelScope::Personal { .. } => (Vec::new(), true),
            PanelScope::Workspace {
                config, can_manage, ..
            } => {
                let missing: Vec<(String, bool, Option<SharedPluginSource>)> = config
                    .plugins
                    .iter()
                    .filter(|(id, _)| !plugins.iter().any(|p| p.manifest.id == **id))
                    .filter(|(id, _)| {
                        query.is_empty()
                            || id.to_lowercase().contains(&query)
                            || config
                                .source(id)
                                .is_some_and(|s| s.name.to_lowercase().contains(&query))
                    })
                    .map(|(id, enabled)| (id.clone(), *enabled, config.source(id).cloned()))
                    .collect();
                (missing, *can_manage)
            }
        };
        let third_party_total = installed_third_party_total + missing_third_party.len();
        let show_scope_banner = match &self.scope {
            PanelScope::Personal { .. } => self.has_workspace,
            PanelScope::Workspace { .. } => true,
        };
        let (banner_hint, banner_btn_id, banner_btn_label, banner_to_shared) = match &self.scope {
            PanelScope::Personal { .. } => (
                tr("plugins.personal_scope_hint"),
                "open-shared-plugins",
                tr("plugins.open_shared_link"),
                true,
            ),
            PanelScope::Workspace { .. } => (
                tr("plugins.shared_scope_hint"),
                "open-personal-plugins",
                tr("plugins.open_personal_link"),
                false,
            ),
        };
        let can_manage_ws = match &self.scope {
            PanelScope::Workspace { can_manage, .. } => *can_manage,
            PanelScope::Personal { .. } => true,
        };

        v_flex()
            .id("plugins-panel")
            // Holds codes, safety numbers, or permission prompts: a protected
            // part (themes section 8).
            .themed(&panel_chain(true), cx)
            .test_support()
            .w_full()
            .min_w_0()
            .gap_4()
            .when(show_scope_banner, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(banner_hint),
                        )
                        .child(
                            Button::new(banner_btn_id)
                                .ghost()
                                .xsmall()
                                .label(banner_btn_label)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    if banner_to_shared {
                                        cx.emit(PluginsEvent::OpenSharedPlugins);
                                    } else {
                                        cx.emit(PluginsEvent::OpenPersonalPlugins);
                                    }
                                })),
                        ),
                )
            })
            .when(official_total + third_party_total > 0, |this| {
                this.child(
                    Input::new(&self.search)
                        .small()
                        .aria_label(tr("plugins.search_placeholder")),
                )
            })
            // Section 1: Built-in (official) plugins in this scope.
            .when(official_total > 0, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(crate::shared::workbench::section_heading(
                            "heading-plugins-installed",
                            tr_with(
                                "plugins.official_count",
                                &[("count", &official_total.to_string())],
                            ),
                        ))
                        .when(official.is_empty(), |sec| {
                            sec.child(
                                div()
                                    .py_3()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr("plugins.no_matches")),
                            )
                        })
                        .children(
                            official
                                .into_iter()
                                .map(|(index, plugin)| self.render_plugin(index, plugin, cx)),
                        ),
                )
            })
            // Section 2: Third-party plugins (and Add plugin button for bundled/file/URL).
            .child(
                v_flex()
                    .when(official_total > 0, |this| {
                        this.pt_4().border_t_1().border_color(cx.theme().border)
                    })
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_4()
                            .items_center()
                            .justify_between()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(crate::shared::workbench::section_heading(
                                        if official_total == 0 {
                                            "heading-plugins-installed"
                                        } else {
                                            "heading-plugins-third-party"
                                        },
                                        tr_with(
                                            "plugins.third_party_count",
                                            &[("count", &third_party_total.to_string())],
                                        ),
                                    ))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(tr("plugins.hint")),
                                    ),
                            )
                            .when(can_add, |this| {
                                this.child(self.render_add_button(available_bundled, cx))
                            }),
                    )
                    .when(self.address_open, |this| {
                        this.child(crate::shared::install_ui::address_field(
                            "plugin-address",
                            &self.address,
                            tr("plugins.address"),
                            self.address_error.clone(),
                            self.downloading,
                            |this: &mut Self, window, cx| this.install_typed(window, cx),
                            |this: &mut Self, _, cx| this.close_address(cx),
                            cx,
                        ))
                    })
                    .when_some(self.message.clone(), |this, (message, error)| {
                        this.child(crate::shared::install_ui::status_line(
                            "plugins-message",
                            message,
                            error,
                            cx,
                        ))
                    })
                    .when(third_party_total == 0, |this| {
                        this.child(
                            Label::new(tr("plugins.third_party_none"))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .when(
                        third_party_total > 0
                            && third_party.is_empty()
                            && missing_third_party.is_empty(),
                        |this| {
                            this.child(
                                div()
                                    .py_3()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr("plugins.no_matches")),
                            )
                        },
                    )
                    .children(
                        third_party
                            .into_iter()
                            .map(|(index, plugin)| self.render_plugin(index, plugin, cx)),
                    )
                    .children(missing_third_party.into_iter().enumerate().map(
                        |(row_index, (plugin_id, enabled, source))| {
                            self.render_missing_workspace_plugin(
                                row_index,
                                plugin_id,
                                enabled,
                                source,
                                can_manage_ws,
                                cx,
                            )
                        },
                    )),
            )
    }
}

/// The heading of one part of a plugin's settings, such as what it may
/// access or the servers it may connect to: one style for all of them.
fn subheading(text: SharedString) -> impl IntoElement {
    div()
        .pt_1()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}
