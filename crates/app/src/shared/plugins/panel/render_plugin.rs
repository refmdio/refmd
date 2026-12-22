//! Plugin row rendering, missing workspace plugin rows, and the add-plugin menu for [`super::PluginsPanel`].

use std::collections::BTreeSet;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_plugins::capability::{Capability, Grants};

use super::{PanelScope, PluginsEvent, PluginsPanel, describe_capability, subheading};
use crate::i18n::{tr, tr_with};
use crate::shared::plugins::SharedPluginSource;
use crate::shared::plugins::manager::Installed;

struct PluginRowMeta {
    enabled: bool,
    can_toggle: bool,
    expanded: bool,
    has_details: bool,
    workspace_update: Option<(String, String)>,
}

impl PluginsPanel {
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

    fn render_plugin_header(
        &self,
        index: usize,
        plugin: &Installed,
        meta: &PluginRowMeta,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let id = plugin.manifest.id.clone();
        let toggle_id = id.clone();
        let details_id = id.clone();
        let settings_id = id;
        let settings_workspace = self.workspace_item_id();
        let has_settings_view = meta.enabled && plugin.manifest.contributes.settings;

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
                    .when_some(meta.workspace_update.clone(), |this, (url, hash)| {
                        this.child(
                            Button::new(SharedString::from(format!(
                                "shared-plugin-update-{index}"
                            )))
                            .primary()
                            .xsmall()
                            .label(tr("plugins.update"))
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
                    .when(has_settings_view, |this| {
                        this.child(
                            Button::new(SharedString::from(format!("plugin-settings-{index}")))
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
                    .when(meta.has_details, |this| {
                        let label = if meta.expanded {
                            tr("plugins.hide_settings")
                        } else {
                            tr("plugins.show_settings")
                        };
                        this.child(
                            Button::new(SharedString::from(format!("plugin-details-{index}")))
                                .ghost()
                                .small()
                                .icon(if meta.expanded {
                                    gpui_kit::assets::IconName::ChevronUp
                                } else {
                                    gpui_kit::assets::IconName::ChevronDown
                                })
                                .tooltip(label.clone())
                                .accessibility_label(label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.expanded = if this.expanded.as_deref() == Some(&details_id)
                                    {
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
                            .checked(meta.enabled)
                            .disabled(!meta.can_toggle)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                this.set_enabled(&toggle_id, *checked, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_plugin_commands(
        &self,
        index: usize,
        plugin: &Installed,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let commands = plugin.commands();
        if commands.is_empty() {
            return None;
        }
        let id = plugin.manifest.id.clone();
        Some(
            h_flex()
                .gap_2()
                .flex_wrap()
                .children(
                    commands
                        .into_iter()
                        .enumerate()
                        .map(|(position, (command, title))| {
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
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_plugin_workspaces(
        &self,
        index: usize,
        plugin: &Installed,
        allowed_ws: &BTreeSet<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = plugin.manifest.id.clone();
        v_flex()
            .gap_2()
            .child(subheading(tr("plugins.workspaces")))
            .children(
                self.workspaces
                    .iter()
                    .enumerate()
                    .map(|(position, (workspace, name))| {
                        let (id, workspace_id) = (id.clone(), workspace.clone());
                        let permitted = allowed_ws.contains(workspace);
                        let label = if permitted {
                            name.clone()
                        } else {
                            tr_with("plugins.workspace_restricted", &[("name", name)]).to_string()
                        };
                        Checkbox::new(SharedString::from(format!(
                            "plugin-workspace-{index}-{position}"
                        )))
                        .label(label)
                        .checked(permitted && plugin.record.workspaces.contains(workspace))
                        .disabled(!permitted)
                        .on_click(cx.listener(
                            move |this, checked: &bool, _, cx| {
                                this.admin
                                    .registry()
                                    .set_workspace(&id, &workspace_id, *checked);
                                this.reload(cx);
                            },
                        ))
                    }),
            )
            .into_any_element()
    }

    fn render_plugin_servers(
        &self,
        index: usize,
        plugin: &Installed,
        user_origins: Vec<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = plugin.manifest.id.clone();
        let input = self.origins.get(&id).cloned();
        let adding = plugin.clone();
        v_flex()
            .gap_2()
            .child(subheading(tr("plugins.servers")))
            .children(
                user_origins
                    .into_iter()
                    .enumerate()
                    .map(|(position, origin)| {
                        let id = id.clone();
                        let capability = Capability::Network(origin.clone());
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
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.apply_grant(&id, capability.clone(), false, cx)
                                    },
                                )),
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
            .into_any_element()
    }

    fn render_plugin_settings(
        &self,
        index: usize,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let input = self.settings.get(id).cloned()?;
        let id = id.to_owned();
        Some(
            v_flex()
                .gap_2()
                .child(subheading(tr("plugins.settings_json")))
                .child(
                    Textarea::new(&input)
                        .accessibility_id(SharedString::from(format!("plugin-settings-{index}")))
                        .h(px(96.))
                        .aria_label(tr("members.settings")),
                )
                .child(
                    h_flex().justify_end().child(
                        Button::new(SharedString::from(format!("save-plugin-settings-{index}")))
                            .small()
                            .label(tr("members.save_settings"))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.save_settings(&id, cx)),
                            ),
                    ),
                )
                .into_any_element(),
        )
    }

    fn render_plugin_footer_actions(
        &self,
        index: usize,
        plugin: &Installed,
        can_remove: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let plugin = plugin.clone();
        let source = plugin.record.source.clone();
        let remove_id = plugin.manifest.id.clone();
        h_flex()
            .justify_end()
            .gap_2()
            .when(!plugin.official, |this| {
                this.when_some(source, |this, source| {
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
                )
            })
            .when(can_remove, |this| {
                this.child(
                    Button::new(SharedString::from(format!("remove-plugin-scope-{index}")))
                        .ghost()
                        .small()
                        .label(tr("common.remove"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_from_scope(&remove_id, cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn render_plugin_logs(
        &self,
        index: usize,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let entries = self.admin.logs(plugin_id);
        if entries.is_empty() {
            return None;
        }
        let clear_id = plugin_id.to_owned();
        let text: String = entries
            .iter()
            .map(|e| format!("[{}] {}", e.stream.as_str(), e.message))
            .collect::<Vec<_>>()
            .join("\n");
        Some(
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
                            Button::new(SharedString::from(format!("clear-plugin-logs-{index}")))
                                .ghost()
                                .xsmall()
                                .label(tr("plugins.logs_clear"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.admin.clear_logs(&clear_id);
                                    cx.notify();
                                })),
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
                )
                .into_any_element(),
        )
    }

    fn render_plugin_report(
        &self,
        index: usize,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let report = crate::shared::plugins::view::plugin_report(plugin_id);
        if report.is_empty() {
            return None;
        }
        let clear_id = plugin_id.to_owned();
        let text = report.join("\n");
        Some(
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
                            Button::new(SharedString::from(format!("clear-plugin-report-{index}")))
                                .ghost()
                                .xsmall()
                                .label(tr("plugins.report_clear"))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    crate::shared::plugins::view::clear_plugin_report(&clear_id);
                                    cx.notify();
                                })),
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
                )
                .into_any_element(),
        )
    }

    fn render_plugin_access(
        &self,
        index: usize,
        plugin: &Installed,
        fixed: Vec<Capability>,
        grants: &Grants,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .gap_2()
            .child(subheading(tr("plugins.access")))
            .children(fixed.into_iter().enumerate().map(|(position, capability)| {
                let plugin = plugin.clone();
                let granted = grants.allows(&capability);
                Checkbox::new(SharedString::from(format!("grant-{index}-{position}")))
                    .label(describe_capability(&capability))
                    .checked(granted)
                    .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                        this.grant(&plugin, capability.clone(), *checked, window, cx)
                    }))
            }))
            .into_any_element()
    }

    /// Renders an installed plugin row (shared across personal and workspace scopes).
    pub(super) fn render_plugin(
        &self,
        index: usize,
        plugin: &Installed,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = plugin.manifest.id.clone();
        let (enabled, can_toggle, can_remove, workspace_update) = match &self.scope {
            PanelScope::Personal { config, .. } => {
                let source = config.source(&id);
                let update = (!plugin.official
                    && source.is_some_and(|s| !s.hash.is_empty() && s.hash != plugin.hash))
                .then(|| {
                    source
                        .filter(|s| !s.url.is_empty())
                        .map(|s| (s.url.clone(), s.hash.clone()))
                })
                .flatten();
                (plugin.personal_enabled(), true, !plugin.official, update)
            }
            PanelScope::Workspace {
                workspace_id,
                config,
                can_manage,
                ..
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
                let ws_registered = config.is_enabled(&id);
                let device_enabled =
                    ws_registered && plugin.workspace_enabled_on_device(workspace_id);
                let can_toggle = ws_registered || (plugin.official && *can_manage);
                let can_remove = !plugin.official && *can_manage;
                (device_enabled, can_toggle, can_remove, update)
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
        let expanded = self.expanded.as_deref() == Some(id.as_str());
        let has_details = (enabled
            && (!plugin.manifest.capabilities.is_empty()
                || !plugin.commands().is_empty()
                || !plugin.manifest.contributes.tasks.is_empty()))
            || !plugin.official
            || can_remove;
        let open = enabled && expanded;
        let allowed_personal_workspaces = match &self.scope {
            PanelScope::Personal {
                allowed_workspaces, ..
            } => Some(allowed_workspaces.clone()),
            PanelScope::Workspace { .. } => None,
        };
        let meta = PluginRowMeta {
            enabled,
            can_toggle,
            expanded,
            has_details,
            workspace_update,
        };

        v_flex()
            .id(("plugin", index))
            .gap_2()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_plugin_header(index, plugin, &meta, cx))
            .when(open, |this| {
                this.children(self.render_plugin_commands(index, plugin, cx))
            })
            .when(open && (!fixed.is_empty() || user_network), |this| {
                this.child(self.render_plugin_access(index, plugin, fixed, &grants, cx))
            })
            .when_some(
                allowed_personal_workspaces.filter(|_| open && documents),
                |this, allowed_ws| {
                    this.child(self.render_plugin_workspaces(index, plugin, &allowed_ws, cx))
                },
            )
            .when(open && user_network, |this| {
                this.child(self.render_plugin_servers(index, plugin, user_origins, cx))
            })
            .when(exposes, |this| {
                this.child(
                    Label::new(tr("plugins.exposes"))
                        .text_sm()
                        .text_color(cx.theme().warning),
                )
            })
            .when(open, |this| {
                this.children(self.render_plugin_settings(index, &id, cx))
            })
            .when(expanded && (!plugin.official || can_remove), |this| {
                this.child(self.render_plugin_footer_actions(index, plugin, can_remove, cx))
            })
            .when(self.uninstalling.as_deref() == Some(id.as_str()), |this| {
                this.child(self.render_uninstall(index, plugin, cx))
            })
            .children(self.render_plugin_logs(index, &id, cx))
            .children(self.render_plugin_report(index, &id, cx))
            .into_any_element()
    }

    /// Renders a registered third-party plugin (personal or workspace) that is
    /// not yet installed on this device.
    pub(super) fn render_missing_plugin(
        &self,
        row_index: usize,
        plugin_id: String,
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
                    }),
            )
            .into_any_element()
    }

    /// Dropdown button to add a plugin into this scope: install from file/URL
    /// or add an available bundled plugin whose `manifest.scope` allows this scope.
    pub(super) fn render_add_button(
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
