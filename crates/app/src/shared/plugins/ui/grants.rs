//! Plugin capability grant prompts, inline permission bars, and user server origin approval.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::CommandTarget;
use crate::i18n::{tr, tr_with};
use crate::shared::model::ItemId;
use crate::shared::plugins::PluginInfo;
use crate::shared::theme_parts::{SafeTone, protected_alert, safe_text};
use crate::shared::workbench::{Hooks, Workbench};

impl<B: Hooks> Workbench<B> {
    /// Returns enabled plugins (workspace shared plugins and permitted personal
    /// plugins) in the active workspace that still have missing declared
    /// capabilities on this device (excluding workspaces where the banner was
    /// dismissed).
    pub fn pending_workspace_plugin_grants(&self) -> Vec<PluginInfo> {
        if self.is_guest() {
            return Vec::new();
        }
        let Some(workspace) = self.workspace else {
            return Vec::new();
        };
        if self.dismissed_pending_grants.contains(&workspace) {
            return Vec::new();
        }
        let Some(host) = self.plugin_host() else {
            return Vec::new();
        };
        if !host.is_loaded() {
            return Vec::new();
        }
        let config = self.shared_plugins_for(workspace);
        let allow_personal = self.can_personal_plugins_in(workspace);
        host.installed()
            .into_iter()
            .filter(|info| {
                let active = info.enabled
                    && ((info.workspace_scoped && config.is_enabled(&info.id))
                        || (!info.workspace_scoped && info.personal_enabled && allow_personal));
                active && !info.missing_capabilities().is_empty()
            })
            .collect()
    }

    /// Dismisses the pending plugin permissions banner for `workspace` in this session.
    pub fn dismiss_pending_plugin_grants(&mut self, workspace: ItemId, cx: &mut Context<Self>) {
        self.dismissed_pending_grants.insert(workspace);
        cx.notify();
    }

    /// Returns `(info, missing_capabilities)` if `plugin_id` is enabled in the
    /// active context and still lacks declared capabilities on this device.
    pub fn pending_grants_for(
        &self,
        plugin_id: &str,
    ) -> Option<(PluginInfo, Vec<refmd_plugins::capability::Capability>)> {
        if self.is_guest() {
            return None;
        }
        let host = self.plugin_host()?;
        if !host.is_loaded() {
            return None;
        }
        let info = host
            .installed()
            .into_iter()
            .find(|info| info.id == plugin_id)?;
        if !info.enabled {
            return None;
        }
        let workspace_enabled = info.workspace_scoped
            && self
                .workspace
                .is_some_and(|ws| self.shared_plugins_for(ws).is_enabled(&info.id));
        let personal_enabled = !info.workspace_scoped
            && info.personal_enabled
            && self
                .workspace
                .is_none_or(|ws| self.can_personal_plugins_in(ws));
        if !workspace_enabled && !personal_enabled {
            return None;
        }
        let missing = info.missing_capabilities();
        (!missing.is_empty()).then_some((info, missing))
    }

    /// Returns `Some(info)` when `plugin_id` is active and declares
    /// `network:user` without any allowed server origin yet.
    pub fn pending_server_origin_for(&self, plugin_id: &str) -> Option<PluginInfo> {
        if self.is_guest() {
            return None;
        }
        let host = self.plugin_host()?;
        if !host.is_loaded() {
            return None;
        }
        let info = host
            .installed()
            .into_iter()
            .find(|info| info.id == plugin_id)?;
        if !info.enabled {
            return None;
        }
        let workspace_enabled = info.workspace_scoped
            && self
                .workspace
                .is_some_and(|ws| self.shared_plugins_for(ws).is_enabled(&info.id));
        let personal_enabled = !info.workspace_scoped
            && info.personal_enabled
            && self
                .workspace
                .is_none_or(|ws| self.can_personal_plugins_in(ws));
        if !workspace_enabled && !personal_enabled {
            return None;
        }
        info.needs_user_network().then_some(info)
    }

    /// Validates and grants a user-entered `network:{origin}` capability for
    /// `plugin_id`, prompting with a protected confirmation dialog first when
    /// it would expose document plaintext (threat model, N13).
    pub fn grant_plugin_server_origin(
        &mut self,
        plugin_id: &str,
        raw_origin: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        let Some(capability) = refmd_plugins::capability::Capability::user_origin(raw_origin)
        else {
            return Err(tr("plugins.enter_server"));
        };
        let Some(host) = self.plugin_host() else {
            return Err(tr("plugins.not_installed"));
        };
        let Some(info) = host
            .installed()
            .into_iter()
            .find(|item| item.id == plugin_id)
        else {
            return Err(tr("plugins.not_installed"));
        };
        let ws_id = self.workspace.map(|ws| ws.encode());
        let exposed = info.exposed_origins_after(std::slice::from_ref(&capability));
        if !exposed.is_empty() {
            let name = info.name();
            let plugin_id = info.id.clone();
            let this = cx.entity().downgrade();
            window.open_alert_dialog(
                cx,
                protected_alert(true, move |alert, _, cx| {
                    let this = this.clone();
                    let plugin_id = plugin_id.clone();
                    let capability = capability.clone();
                    let ws_id = ws_id.clone();
                    alert
                        .title(tr("plugins.grant"))
                        .description(safe_text(
                            tr_with(
                                "plugins.exposes_hint",
                                &[("name", &name), ("origins", &exposed.join(", "))],
                            ),
                            SafeTone::Danger,
                            cx,
                        ))
                        .confirm()
                        .ok_text(tr("plugins.grant"))
                        .ok_variant(ButtonVariant::Danger)
                        .on_ok(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.apply_plugin_grants(
                                    &[(plugin_id.clone(), vec![capability.clone()])],
                                    ws_id.as_deref(),
                                    cx,
                                );
                            })
                            .ok();
                            true
                        })
                }),
            );
            return Ok(());
        }
        self.apply_plugin_grants(&[(info.id, vec![capability])], ws_id.as_deref(), cx);
        Ok(())
    }

    /// Grants `grants` on this device for `workspace` (encoded workspace ID),
    /// restarts affected plugins, and immediately reloads all open views of
    /// those plugins.
    pub fn apply_plugin_grants(
        &mut self,
        grants: &[(String, Vec<refmd_plugins::capability::Capability>)],
        workspace: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let mut updated = Vec::new();
        for (plugin_id, capabilities) in grants {
            if capabilities.is_empty() {
                continue;
            }
            if host
                .grant_capabilities(plugin_id, workspace, capabilities)
                .is_ok()
            {
                updated.push(plugin_id.clone());
            }
        }
        self.plugins
            .settings_views
            .retain(|weak| weak.upgrade().is_some());
        for plugin_id in &updated {
            self.reopen_plugin_views(plugin_id, cx);
        }
        if let Some(ws) = self.workspace {
            self.sync_open_workspace_plugins_panel(ws, cx);
        }
        if let Some(panel) = &self.panels.plugins {
            panel.update(cx, |panel, cx| panel.reload_from_registry(cx));
        }
        if let Some(settings) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
            settings.update(cx, |_, cx| cx.notify());
        }
        self.sync_plugin_previews(cx);
        for view in self.all_plugin_views() {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Opens a client-protected alert dialog confirming capability grants for
    /// `plugins` in the active workspace. When `then_run` is provided, executes
    /// that plugin command immediately after approval.
    pub fn open_plugin_grants_dialog(
        &mut self,
        plugins: Vec<PluginInfo>,
        then_run: Option<(String, String, CommandTarget)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items: Vec<(PluginInfo, Vec<refmd_plugins::capability::Capability>)> = plugins
            .into_iter()
            .filter_map(|info| {
                let missing = info.missing_capabilities();
                (!missing.is_empty()).then_some((info, missing))
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let any_workspace_scoped = items.iter().any(|(info, _)| info.workspace_scoped);
        let ws_id = self.workspace.map(|ws| ws.encode());
        if any_workspace_scoped && ws_id.is_none() {
            return;
        }
        let ws_name = self
            .workspace
            .and_then(|workspace| {
                self.workspaces
                    .iter()
                    .find(|item| item.workspace == workspace)
                    .and_then(|item| item.name.clone())
                    .filter(|name| !name.is_empty())
            })
            .or_else(|| ws_id.clone());
        let mut exposed: Vec<(String, Vec<String>)> = Vec::new();
        let mut any_user_network = false;
        let mut any_workspace_user_network = false;
        for (info, missing) in &items {
            let origins = info.exposed_origins_after(missing);
            if !origins.is_empty() {
                exposed.push((info.name(), origins));
            }
            if info.needs_user_network() {
                any_user_network = true;
                if info.workspace_scoped {
                    any_workspace_user_network = true;
                }
            }
        }
        let exposes_any = !exposed.is_empty();
        let title: SharedString = if items.len() == 1 {
            tr_with(
                "plugins.grant_dialog_title_single",
                &[("name", &items[0].0.name())],
            )
        } else {
            tr("plugins.grant_dialog_title")
        };
        let intro: SharedString = match &ws_name {
            Some(name) if any_workspace_scoped => {
                tr_with("plugins.grant_dialog_intro", &[("workspace", name)])
            }
            _ => tr("plugins.grant_dialog_intro_personal"),
        };
        let ok_label: SharedString = if any_workspace_scoped {
            tr("plugins.grant_for_workspace")
        } else {
            tr("plugins.grant")
        };
        let servers_hint: SharedString = if any_workspace_user_network {
            tr("plugins.grant_dialog_servers_hint")
        } else {
            tr("plugins.grant_dialog_servers_hint_personal")
        };
        let entries: Vec<(String, Vec<String>)> = items
            .iter()
            .map(|(info, missing)| {
                let header = format!(
                    "{} ({} · v{})",
                    info.name(),
                    info.manifest.publisher,
                    info.manifest.version
                );
                let caps = missing
                    .iter()
                    .map(crate::shared::plugins::panel::describe_capability)
                    .collect();
                (header, caps)
            })
            .collect();
        let grants_to_apply: Vec<(String, Vec<refmd_plugins::capability::Capability>)> = items
            .into_iter()
            .map(|(info, missing)| (info.id, missing))
            .collect();
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            protected_alert(exposes_any, move |alert, _, cx| {
                let this = this.clone();
                let grants_to_apply = grants_to_apply.clone();
                let ws_id = ws_id.clone();
                let then_run = then_run.clone();
                let description = v_flex()
                    .gap_3()
                    .child(safe_text(intro.clone(), SafeTone::Muted, cx))
                    .children(entries.iter().map(|(header, caps)| {
                        v_flex()
                            .gap_1()
                            .child(safe_text(header.clone(), SafeTone::Normal, cx))
                            .children(caps.iter().map(|cap| {
                                h_flex()
                                    .gap_2()
                                    .items_start()
                                    .child(safe_text("•", SafeTone::Muted, cx))
                                    .child(div().flex_1().min_w_0().child(safe_text(
                                        cap.clone(),
                                        SafeTone::Muted,
                                        cx,
                                    )))
                            }))
                    }))
                    .children(exposed.iter().map(|(name, origins)| {
                        safe_text(
                            tr_with(
                                "plugins.exposes_hint",
                                &[("name", name), ("origins", &origins.join(", "))],
                            ),
                            SafeTone::Danger,
                            cx,
                        )
                    }))
                    .when(any_user_network, |this| {
                        this.child(safe_text(servers_hint.clone(), SafeTone::Muted, cx))
                    });
                let alert = alert
                    .title(title.clone())
                    .description(description)
                    .confirm()
                    .ok_text(ok_label.clone());
                let alert = if exposes_any {
                    alert.ok_variant(ButtonVariant::Danger)
                } else {
                    alert
                };
                alert.on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.apply_plugin_grants(&grants_to_apply, ws_id.as_deref(), cx);
                        if let Some((plugin, command, target)) = then_run.clone() {
                            this.run_plugin_command_now(
                                &plugin, &command, target, false, window, cx,
                            );
                        }
                    })
                    .ok();
                    true
                })
            }),
        );
    }

    /// Renders a client-owned permission bar directly above an open plugin
    /// document, view, or settings page when that plugin needs capability
    /// grants in the active context.
    pub(crate) fn render_plugin_permission_bar(
        &self,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ws_id = self.workspace.map(|ws| ws.encode());
        let (info, missing) = self.pending_grants_for(plugin_id)?;
        let exposes = !info.exposed_origins_after(&missing).is_empty();
        let capabilities = missing
            .iter()
            .map(crate::shared::plugins::panel::describe_capability)
            .collect::<Vec<_>>()
            .join(", ");
        let name = info.name();
        let workspace_scoped = info.workspace_scoped;
        let plugin_key = info.id.clone();
        let dialog_info = info.clone();
        let inline_grants = vec![(info.id.clone(), missing)];
        let theme = cx.theme().clone();
        Some(
            h_flex()
                .id(SharedString::from(format!(
                    "plugin-permission-bar-{plugin_key}"
                )))
                .test_support()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(theme.muted)
                .border_b_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(Icon::new(Lucide::Shield).size_4().text_color(if exposes {
                            theme.danger
                        } else {
                            theme.muted_foreground
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(tr_with(
                                    "plugins.inline_grant_prompt",
                                    &[("name", &name), ("capabilities", &capabilities)],
                                )),
                        ),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new(SharedString::from(format!(
                                "grant-plugin-inline-{plugin_key}"
                            )))
                            .primary()
                            .small()
                            .label(if exposes {
                                tr("plugins.review_permissions_ellipsis")
                            } else if workspace_scoped {
                                tr("plugins.grant_for_workspace")
                            } else {
                                tr("plugins.grant")
                            })
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if exposes {
                                        this.open_plugin_grants_dialog(
                                            vec![dialog_info.clone()],
                                            None,
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.apply_plugin_grants(
                                            &inline_grants,
                                            ws_id.as_deref(),
                                            cx,
                                        );
                                    }
                                },
                            )),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "open-plugin-settings-inline-{plugin_key}"
                            )))
                            .ghost()
                            .small()
                            .label(tr("plugins.show_settings"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if workspace_scoped {
                                        this.open_workspace_dialog(
                                            Some("shared-plugins"),
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.open_feature_settings("plugins", window, cx);
                                    }
                                },
                            )),
                        ),
                )
                .into_any_element(),
        )
    }
}
