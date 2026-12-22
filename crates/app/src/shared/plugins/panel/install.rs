//! Installing, downloading, and offering plugin modules in [`super::PluginsPanel`].

use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{PanelScope, PluginsEvent, PluginsPanel, describe_capability};
use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle_in;
use crate::shared::model::ItemId;
use crate::shared::plugins::SharedPluginSource;
use crate::shared::plugins::manager::{Candidate, hash_hex, module_url};
use crate::shared::theme_parts::{SafeTone, protected_alert, safe_code, safe_text};

impl PluginsPanel {
    /// Opens the field to type a plugin's address in, with the caret in it.
    pub(super) fn open_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_open = true;
        self.address_error = None;
        let input = self.address.clone();
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx));
        });
        cx.notify();
    }

    pub(super) fn close_address(&mut self, cx: &mut Context<Self>) {
        self.address_open = false;
        self.address_error = None;
        cx.notify();
    }

    /// Installs from the address typed, or says what is wrong with it.
    pub(super) fn install_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                PanelScope::Personal { config, .. }
                    if personal_install && !existing.in_personal() =>
                {
                    let source = (!existing.official).then(|| SharedPluginSource {
                        name: existing.name(),
                        url: candidate
                            .source
                            .clone()
                            .or_else(|| existing.record.source.clone())
                            .unwrap_or_default(),
                        hash: existing.hash.clone(),
                    });
                    config.add(existing.manifest.id.clone(), source.clone());
                    self.admin
                        .registry()
                        .set_personal(&existing.manifest.id, true, true);
                    cx.emit(PluginsEvent::AddPersonalPlugin {
                        plugin: existing.manifest.id.clone(),
                        source,
                    });
                    self.message = Some((
                        tr_with("plugins.installed", &[("name", &existing.name())]),
                        false,
                    ));
                    self.reload(cx);
                    return;
                }
                PanelScope::Workspace {
                    workspace,
                    workspace_id,
                    config,
                    can_manage,
                    ..
                } if *can_manage && !config.is_enabled(&existing.manifest.id) => {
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
                    self.admin.registry().set_workspace_enabled(
                        &existing.manifest.id,
                        workspace_id,
                        true,
                    );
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
                                match &mut this.scope {
                                    PanelScope::Workspace {
                                        workspace_id,
                                        config,
                                        can_manage,
                                        ..
                                    } => {
                                        this.admin.registry().set_workspace_enabled(
                                            &plugin_id,
                                            workspace_id,
                                            true,
                                        );
                                        if *can_manage {
                                            config.set_enabled(plugin_id.clone(), true);
                                            config.set_source(plugin_id.clone(), source.clone());
                                        }
                                    }
                                    PanelScope::Personal { config, .. } if personal => {
                                        config.add(plugin_id.clone(), Some(source.clone()));
                                    }
                                    _ => {}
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
}
