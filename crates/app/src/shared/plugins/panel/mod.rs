//! The plugins sheet: installed plugins, turning them on and off, the
//! capabilities granted to each on this device, allowed workspaces (for
//! personal plugins) or per-workspace capabilities (for workspace plugins),
//! the servers a plugin for self-hosted services may reach, their settings and
//! commands, and installing plugins from files and addresses. Each client
//! gives it a [`PluginAdmin`]: the device's registry, and how it lists
//! workspaces, downloads modules, and lets the user pick a module file.

mod actions;
mod install;
mod render_plugin;

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_plugins::capability::{Capability, Grants};

use super::manager::{Installed, Registry};
use super::{PersonalPlugins, SharedPluginSource, WorkspacePlugins};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Reply, settle};
use crate::shared::model::ItemId;
use crate::shared::theme_parts::{Themed as _, panel_chain};

/// What the plugins sheet needs of a client.
pub trait PluginAdmin {
    /// The device's installed plugins.
    fn registry(&self) -> &Registry;
    /// The account's workspaces: base64url identifier and name.
    fn workspaces(&self) -> Reply<Vec<(String, String)>>;
    /// Downloads a module from an address [`super::manager::module_url`] allows.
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
        /// Account-synced personal plugin catalog (`plugin_id` + distribution sources).
        config: PersonalPlugins,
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
    /// A plugin was turned ON or OFF strictly on this device (personal or workspace).
    DeviceEnabledChanged {
        workspace: Option<ItemId>,
        enabled: bool,
    },
    /// Add a plugin to the account's synced personal plugin catalog.
    AddPersonalPlugin {
        plugin: String,
        source: Option<SharedPluginSource>,
    },
    /// Remove a plugin from the account's synced personal plugin catalog.
    RemovePersonalPlugin { plugin: String },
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
    needs_refresh: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PluginsEvent> for PluginsPanel {}

/// What a capability lets a plugin do, for the user granting it.
pub fn describe_capability(capability: &Capability) -> String {
    match capability {
        Capability::ReadDocuments => tr("plugins.cap_read").to_string(),
        Capability::WriteDocuments => tr("plugins.cap_write").to_string(),
        Capability::WriteComments => tr("plugins.cap_write_comments").to_string(),
        Capability::Credentials => tr("plugins.cap_credentials").to_string(),
        Capability::Notifications => tr("plugins.cap_notifications").to_string(),
        Capability::Network(origin) => {
            if capability.is_unencrypted_loopback() {
                tr_with("plugins.cap_network_loopback", &[("origin", origin)]).to_string()
            } else {
                tr_with("plugins.cap_network", &[("origin", origin)]).to_string()
            }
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
                config: PersonalPlugins::default(),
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
        let plugins = admin.registry().plugins();
        Self {
            admin,
            scope,
            plugins,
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
            needs_refresh: true,
            _subscriptions: subscriptions,
        }
    }

    pub fn mark_needs_refresh(&mut self) {
        self.needs_refresh = true;
    }

    pub fn ensure_refreshed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.needs_refresh {
            self.refresh(window, cx);
        }
    }

    #[cfg(test)]
    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    /// Updates personal-scope metadata: which workspaces allow personal
    /// plugins (`Permission::PersonalPlugins`), the synced personal plugin
    /// catalog, and whether an active workspace is open for the link banner.
    pub fn set_personal_scope(
        &mut self,
        allowed_workspaces: BTreeSet<String>,
        config: PersonalPlugins,
        has_workspace: bool,
        cx: &mut Context<Self>,
    ) {
        if let PanelScope::Personal {
            allowed_workspaces: current,
            config: current_config,
        } = &mut self.scope
        {
            *current = allowed_workspaces;
            *current_config = config;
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

    fn refresh_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.needs_refresh = false;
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
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_contents(window, cx);
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.plugins = self.admin.registry().plugins();
        cx.notify();
    }

    pub(crate) fn reload_from_registry(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
    }
}

impl Render for PluginsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_refresh {
            self.refresh_contents(window, cx);
        }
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
            PanelScope::Personal { config, .. } => {
                plugin.manifest.scope.allows_personal()
                    && if plugin.official {
                        crate::shared::plugins::is_personal_default_official(&plugin.manifest.id)
                    } else {
                        plugin.in_personal() || config.contains(&plugin.manifest.id)
                    }
            }
            PanelScope::Workspace { config, .. } => {
                plugin.manifest.scope.allows_workspace()
                    && if plugin.official {
                        crate::shared::plugins::is_workspace_default_official(&plugin.manifest.id)
                            || config.is_enabled(&plugin.manifest.id)
                    } else {
                        config.contains(&plugin.manifest.id)
                    }
            }
        };

        // Only already-installed third-party plugins not yet in this scope
        // appear in the Install dropdown; official plugins are always shown
        // in the Official section above.
        let available_third_party: Vec<(String, String)> = plugins
            .iter()
            .filter(|p| {
                !p.official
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

        // Include registered third-party plugins (personal or workspace) that
        // are not yet installed on this device so the user can install them
        // with SHA-384 verification or remove them from the catalog.
        let (missing_third_party, can_add) = match &self.scope {
            PanelScope::Personal { config, .. } => {
                let missing: Vec<(String, Option<SharedPluginSource>)> = config
                    .plugins
                    .iter()
                    .filter(|(id, registered)| {
                        **registered && !plugins.iter().any(|p| p.manifest.id == **id)
                    })
                    .filter(|(id, _)| {
                        query.is_empty()
                            || id.to_lowercase().contains(&query)
                            || config
                                .source(id)
                                .is_some_and(|s| s.name.to_lowercase().contains(&query))
                    })
                    .map(|(id, _)| (id.clone(), config.source(id).cloned()))
                    .collect();
                (missing, true)
            }
            PanelScope::Workspace {
                config, can_manage, ..
            } => {
                let missing: Vec<(String, Option<SharedPluginSource>)> = config
                    .plugins
                    .iter()
                    .filter(|(id, enabled)| {
                        **enabled && !plugins.iter().any(|p| p.manifest.id == **id)
                    })
                    .filter(|(id, _)| {
                        query.is_empty()
                            || id.to_lowercase().contains(&query)
                            || config
                                .source(id)
                                .is_some_and(|s| s.name.to_lowercase().contains(&query))
                    })
                    .map(|(id, _)| (id.clone(), config.source(id).cloned()))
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
                                this.child(self.render_add_button(available_third_party, cx))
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
                        |(row_index, (plugin_id, source))| {
                            self.render_missing_plugin(
                                row_index,
                                plugin_id,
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
