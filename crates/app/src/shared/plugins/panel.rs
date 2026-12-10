//! The plugins sheet: the installed plugins, turning them on and off, the
//! capabilities granted to each on this device, the workspaces whose
//! documents they may use, the servers a plugin for self-hosted services may
//! reach, their settings and commands, and installing plugins from files and
//! addresses. Each client gives it a [`PluginAdmin`]: the device's registry,
//! and how it lists workspaces and recommendations, downloads modules, and
//! lets the user pick a module file.

use crate::shared::theme_parts::{
    SafeTone, Themed as _, panel_chain, protected_alert, safe_code, safe_text,
};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::label::Label;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_plugins::capability::Capability;
use serde_json::Value;

use super::manager::{Candidate, Installed, Registry, hash_hex, module_url};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Reply, settle, settle_in};

/// A plugin a workspace recommends: the workspace's name, the plugin's
/// identifier, the address of its module, and the module's hash in
/// hexadecimal.
pub type Offer = (String, String, String, String);

/// What the plugins sheet needs of a client.
pub trait PluginAdmin {
    /// The device's installed plugins.
    fn registry(&self) -> &Registry;
    /// The account's workspaces: base64url identifier and name.
    fn workspaces(&self) -> Reply<Vec<(String, String)>>;
    /// The plugins the account's workspaces recommend.
    fn recommendations(&self) -> Reply<Vec<Offer>>;
    /// Downloads a module from an address [`module_url`] allows.
    fn download(&self, url: url::Url, cx: &mut App) -> Reply<Vec<u8>>;
    /// Lets the user pick a module file and reads it; `None` when the user
    /// cancels.
    fn pick_module(&self, window: &mut Window, cx: &mut App) -> Reply<Option<Vec<u8>>>;
    /// A plugin was turned on or off, which the previews' renderers follow.
    fn enabled_changed(&self, plugin: &Installed, enabled: bool, cx: &mut App);
}

pub enum PluginsEvent {
    /// Run a plugin's command for the active workspace and document.
    RunCommand { plugin: String, command: String },
    /// Open a plugin's settings view (section 6.16).
    OpenSettings { plugin: String },
    /// Open the active workspace's Shared plugins page.
    OpenSharedPlugins,
    /// Move a plugin from personal scope to the active workspace's shared scope.
    ShareToWorkspace { plugin: String },
    /// A plugin was installed or updated on this device.
    Installed { plugin: String },
}

pub struct PluginsPanel {
    admin: Rc<dyn PluginAdmin>,
    plugins: Vec<Installed>,
    workspaces: Vec<(String, String)>,
    settings: HashMap<String, Entity<TextareaState>>,
    origins: HashMap<String, Entity<InputState>>,
    message: Option<(SharedString, bool)>,
    /// The address of a plugin to install, while its field is open, and
    /// what is wrong with the address typed.
    address: Entity<InputState>,
    /// Live filter over the installed plugins list.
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
    /// Plugins the account's workspaces recommend that are not installed:
    /// the workspace's name, the identifier, address, and module hash.
    recommended: Vec<Offer>,
    /// Plugin IDs assigned to the active workspace's shared scope (excluded
    /// from the personal plugins list to avoid duplication).
    shared_ids: std::collections::BTreeSet<String>,
    /// Whether the active workspace can be edited (enables "Share to workspace").
    can_share: bool,
    /// Whether an active workspace is open (shows the link to Shared plugins).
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
    pub fn new(admin: Rc<dyn PluginAdmin>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/plugin.wasm"));
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("plugins.search_placeholder")));
        // Enter installs from the address typed; typing in search filters live.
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
            recommended: Vec::new(),
            uninstalling: None,
            keep_secrets: false,
            shared_ids: std::collections::BTreeSet::new(),
            can_share: false,
            has_workspace: false,
            _subscriptions: subscriptions,
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn plugins(&self) -> &[Installed] {
        &self.plugins
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    /// Updates which plugins currently belong to the active workspace's shared
    /// scope so this panel displays only personal plugins and enables moving
    /// them into the workspace.
    pub fn set_workspace_scope(
        &mut self,
        shared_ids: std::collections::BTreeSet<String>,
        can_share: bool,
        has_workspace: bool,
        cx: &mut Context<Self>,
    ) {
        self.shared_ids = shared_ids;
        self.can_share = can_share;
        self.has_workspace = has_workspace;
        cx.notify();
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.plugins = self.admin.registry().plugins();
        self.load_recommendations(cx);
        let workspaces = self.admin.workspaces();
        settle(self, cx, workspaces, |this, result, cx| {
            this.workspaces = result.unwrap_or_default();
            cx.notify();
        });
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
        self.load_recommendations(cx);
        cx.notify();
    }

    /// The recommended plugins this device has not installed.
    fn load_recommendations(&mut self, cx: &mut Context<Self>) {
        let offers = self.admin.recommendations();
        settle(self, cx, offers, |this, result, cx| {
            let mut offers: Vec<Offer> = Vec::new();
            for offer in result.unwrap_or_default() {
                if this.admin.registry().plugin(&offer.1).is_some()
                    || offers.iter().any(|(_, known, _, _)| *known == offer.1)
                {
                    continue;
                }
                offers.push(offer);
            }
            this.recommended = offers;
            cx.notify();
        });
    }

    pub fn recommended(&self) -> &[Offer] {
        &self.recommended
    }

    fn set_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        self.admin.registry().set_enabled(id, enabled);
        // A plugin just turned on is shown with what it can be granted.
        if enabled {
            self.expanded = Some(id.to_owned());
        }
        // The renderers in the preview follow their plugin.
        if let Some(plugin) = self.admin.registry().plugin(id) {
            self.admin.enabled_changed(&plugin, enabled, cx);
        }
        self.message = None;
        self.reload(cx);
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
        if granted && plugin.record.grants.exposes_documents_with(&capability) {
            let mut grants = plugin.record.grants.clone();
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
        if let Err(error) = self.admin.registry().set_grant(id, capability, granted) {
            self.message = Some((error.into(), true));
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
        // After the menu that asked for it gives focus back to its button.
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
    /// a plugin a workspace recommends.
    pub fn download_checked(
        &mut self,
        address: &str,
        expected: Option<String>,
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
                        this.offer(candidate, window, cx);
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

    /// Shows what a module file is and asks before installing it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn offer_install(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match std::fs::read(path) {
            Ok(module) => self.offer_module(module, window, cx),
            Err(error) => {
                self.message = Some((
                    tr_with("attach.read_failed", &[("error", &error.to_string())]),
                    true,
                ));
                cx.notify();
            }
        }
    }

    /// Shows what a module is and asks before installing it.
    pub fn offer_module(&mut self, module: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        match self.admin.registry().inspect(module) {
            Ok(candidate) => self.offer(candidate, window, cx),
            Err(error) => {
                self.message = Some((error.into(), true));
                cx.notify();
            }
        }
    }

    /// Asks before installing or updating a plugin: what it is, what it may
    /// ask for, and for an update, what it asks for that is new.
    fn offer(&mut self, candidate: Candidate, window: &mut Window, cx: &mut Context<Self>) {
        let installed = self.admin.registry().plugin(&candidate.manifest.id);
        if installed
            .as_ref()
            .is_some_and(|installed| installed.hash == candidate.hash)
        {
            self.message = Some((tr("plugins.already_installed"), false));
            cx.notify();
            return;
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
        // What differs from the installed version, for an update.
        let mut notes: Vec<String> = Vec::new();
        if let Some(installed) = &installed {
            let new_capabilities: Vec<String> = manifest
                .capabilities
                .iter()
                .filter(|capability| !installed.manifest.capabilities.contains(capability))
                .map(describe_capability)
                .collect();
            // The same version with another module is another build of it.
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
        // A module that claims an installed plugin's identifier without
        // coming from where that plugin came from is another plugin: it
        // replaces it only if the user says so, and inherits nothing on this
        // device (M7).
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
                // What the plugin is, what it may ask for, one capability a
                // line, and its module's hash in the pinned monospace face.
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
                    this.update(cx, |this, cx| {
                        let result = if replacing {
                            this.admin.registry().replace(candidate);
                            Ok(())
                        } else {
                            this.admin.registry().install(candidate)
                        };
                        let installed = result.is_ok();
                        this.message = Some(match result {
                            Ok(()) => {
                                // The address is done with.
                                this.address
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                (tr_with("plugins.installed", &[("name", &name)]), false)
                            }
                            Err(error) => (error.into(), true),
                        });
                        this.refresh(window, cx);
                        if installed {
                            cx.emit(PluginsEvent::Installed { plugin: plugin_id });
                        }
                    })
                    .ok();
                    true
                })
            }),
        );
    }

    /// Removes a plugin after the user confirmed it in its card.
    pub fn uninstall(&mut self, id: &str, cx: &mut Context<Self>) {
        self.admin.registry().uninstall(id, self.keep_secrets);
        self.uninstalling = None;
        self.keep_secrets = false;
        self.reload(cx);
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

    fn render_plugin(
        &self,
        index: usize,
        plugin: &Installed,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let id = plugin.manifest.id.clone();
        let enabled = plugin.record.enabled;
        let grants = &plugin.record.grants;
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
        let has_details = enabled
            && (!plugin.manifest.capabilities.is_empty()
                || !plugin.commands().is_empty()
                || !plugin.manifest.contributes.tasks.is_empty()
                || !plugin.official);
        let open = enabled && expanded;
        let details_id = id.clone();
        let settings_id = id.clone();
        let share_id = id.clone();
        let can_share = self.can_share;
        let has_settings_view = enabled && plugin.manifest.contributes.settings;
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
                            .when(can_share, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "plugin-share-{index}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label(tr("plugins.move_to_shared"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.shared_ids.insert(share_id.clone());
                                        cx.emit(PluginsEvent::ShareToWorkspace {
                                            plugin: share_id.clone(),
                                        });
                                        cx.notify();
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
                                        });
                                    })),
                                )
                            })
                            .when(has_details || !plugin.official, |this| {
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
                                Switch::new(SharedString::from(format!(
                                    "plugin-enabled-{index}"
                                )))
                                .accessibility_label(tr_with(
                                    "plugins.turn_on",
                                    &[("name", &plugin.name())],
                                ))
                                .checked(enabled)
                                .on_click(cx.listener(
                                    move |this, checked: &bool, _, cx| {
                                        this.set_enabled(&toggle_id, *checked, cx)
                                    },
                                )),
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
                this.child(subheading(tr("plugins.access"))).children(
                    fixed.into_iter().enumerate().map(|(position, capability)| {
                        let plugin = plugin.clone();
                        let granted = plugin.record.grants.allows(&capability);
                        Checkbox::new(SharedString::from(format!("grant-{index}-{position}")))
                            .label(describe_capability(&capability))
                            .checked(granted)
                            .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                this.grant(&plugin, capability.clone(), *checked, window, cx)
                            }))
                    }),
                )
            })
            .when(open && documents, |this| {
                this.child(subheading(tr("plugins.workspaces"))).children(
                    self.workspaces
                        .iter()
                        .enumerate()
                        .map(|(position, (workspace, name))| {
                            let (id, workspace) = (id.clone(), workspace.clone());
                            Checkbox::new(SharedString::from(format!(
                                "plugin-workspace-{index}-{position}"
                            )))
                            .label(name.clone())
                            .checked(plugin.record.workspaces.contains(&workspace))
                            .on_click(cx.listener(
                                move |this, checked: &bool, _, cx| {
                                    this.admin
                                        .registry()
                                        .set_workspace(&id, &workspace, *checked);
                                    this.reload(cx);
                                },
                            ))
                        }),
                )
            })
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
                    // Renderers have no settings; plugins with commands or tasks
                    // may.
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
            .when(!plugin.official && expanded, |this| {
                let plugin = plugin.clone();
                let source = plugin.record.source.clone();
                this.child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .when_some(source, |this, source| {
                            this.child(
                                Button::new(SharedString::from(format!("update-plugin-{index}")))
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
                            Button::new(SharedString::from(format!("uninstall-plugin-{index}")))
                                .ghost()
                                .small()
                                .label(tr("plugins.uninstall_ellipsis"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.uninstalling = Some(plugin.manifest.id.clone());
                                    this.keep_secrets = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(
                self.uninstalling.as_deref() == Some(plugin.manifest.id.as_str()),
                |this| this.child(self.render_uninstall(index, plugin, cx)),
            )
            .into_any_element()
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
        let is_personal = |plugin: &Installed| !self.shared_ids.contains(&plugin.manifest.id);
        let official_total = plugins
            .iter()
            .filter(|p| p.official && is_personal(p))
            .count();
        let third_party_total = plugins
            .iter()
            .filter(|p| !p.official && is_personal(p))
            .count();
        let official: Vec<(usize, &Installed)> = plugins
            .iter()
            .enumerate()
            .filter(|(_, p)| p.official && is_personal(p) && matches(p))
            .collect();
        let third_party: Vec<(usize, &Installed)> = plugins
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.official && is_personal(p) && matches(p))
            .collect();

        v_flex()
            .id("plugins-panel")
            // Holds codes, safety numbers, or permission prompts: a protected
            // part (themes section 8).
            .themed(&panel_chain(true), cx)
            .test_support()
            .w_full()
            .min_w_0()
            .gap_4()
            .when(self.has_workspace, |this| {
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
                                .child(tr("plugins.personal_scope_hint")),
                        )
                        .child(
                            Button::new("open-shared-plugins")
                                .ghost()
                                .xsmall()
                                .label(tr("plugins.open_shared_link"))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(PluginsEvent::OpenSharedPlugins);
                                })),
                        ),
                )
            })
            .when(!plugins.is_empty(), |this| {
                this.child(
                    Input::new(&self.search)
                        .small()
                        .aria_label(tr("plugins.search_placeholder")),
                )
            })
            // Section 1: Built-in (official) plugins.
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
            // Section 2: Third-party plugins (install + recommendations + installed).
            .child(
                v_flex()
                    .when(official_total > 0, |this| {
                        this.pt_4()
                            .border_t_1()
                            .border_color(cx.theme().border)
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
                            .child({
                                let (file, address) =
                                    (cx.entity().downgrade(), cx.entity().downgrade());
                                crate::shared::install_ui::install_button(
                                    "install-plugin",
                                    self.downloading,
                                    move |window, cx| {
                                        file.update(cx, |this, cx| this.choose_file(window, cx))
                                            .ok();
                                    },
                                    move |window, cx| {
                                        address
                                            .update(cx, |this, cx| this.open_address(window, cx))
                                            .ok();
                                    },
                                )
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
                    .when(!self.recommended.is_empty(), |this| {
                        this.child(crate::shared::workbench::section_heading(
                            "heading-plugins-recommended",
                            tr("plugins.recommended"),
                        ))
                        .children(self.recommended.clone().into_iter().enumerate().map(
                            |(index, (workspace, id, url, hash))| {
                                h_flex()
                                    .gap_2()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Label::new(id).text_sm())
                                            .child(
                                                Label::new(tr_with(
                                                    "plugins.recommended_by",
                                                    &[("workspace", &workspace)],
                                                ))
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground),
                                            ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "install-recommended-{index}"
                                        )))
                                        .small()
                                        .label(tr("plugins.install_ellipsis"))
                                        .disabled(self.downloading)
                                        .on_click(cx.listener(
                                            move |this, _, window, cx| {
                                                this.download_checked(
                                                    &url,
                                                    Some(hash.clone()),
                                                    window,
                                                    cx,
                                                )
                                            },
                                        )),
                                    )
                            },
                        ))
                    })
                    .when(third_party_total == 0, |this| {
                        this.child(
                            Label::new(tr("plugins.third_party_none"))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .when(third_party_total > 0 && third_party.is_empty(), |this| {
                        this.child(
                            div()
                                .py_3()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("plugins.no_matches")),
                        )
                    })
                    .children(
                        third_party
                            .into_iter()
                            .map(|(index, plugin)| self.render_plugin(index, plugin, cx)),
                    ),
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
