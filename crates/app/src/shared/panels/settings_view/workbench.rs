use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, v_flex};
use gpui_kit::*;

use super::feature_pages::{
    DailyNotesSettingsView, TemplatesSettingsView, editor_page, features_page,
};
use super::nvim::nvim_settings_page;
use super::plugin_host::PluginSettingsHostView;
use super::{DynamicText, PagedView, SettingsPage, open_paged_dialog, setting_row};
use crate::i18n::{tr, tr_with};
use crate::shared::ItemId;
use crate::shared::git_sync;
use crate::shared::plugins;
use crate::shared::shortcuts;
use crate::shared::workbench::{
    Hooks, Workbench, WorkbenchEvent, server_host, workspace_display_name,
};

impl<B: Hooks> Workbench<B> {
    /// Opens the settings, at a page when it is given.
    pub fn open_settings(
        &mut self,
        page: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PagedView> {
        let mut pages = B::settings_pages(self, window, cx);
        // The account says where it is signed in, and signs out at its end.
        let host = server_host(&self.backend.label());
        let sign_out = cx.entity().downgrade();
        for page in pages.iter_mut().filter(|page| page.id == "account") {
            let (host, sign_out) = (host.clone(), sign_out.clone());
            page.wrap(move |inner| {
                Rc::new(move |window, cx| {
                    let sign_out = sign_out.clone();
                    v_flex()
                        .gap_6()
                        .child({
                            let text = tr_with("workbench.signed_in_to", &[("server", &host)]);
                            div()
                                .id("signed-in-to")
                                .aria_label(text.clone())
                                .test_support()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(text)
                        })
                        .child(inner(window, cx))
                        .child(
                            v_flex()
                                .w_full()
                                .pt_4()
                                .border_t_1()
                                .border_color(cx.theme().border)
                                .gap_4()
                                .child({
                                    let switch = sign_out.clone();
                                    setting_row(
                                        tr("workbench.switch_account"),
                                        Some(tr("workbench.switch_account_hint")),
                                        Button::new("switch-account")
                                            .label(tr("workbench.switch_account"))
                                            .on_click(move |_, window, cx| {
                                                window.close_dialog(cx);
                                                switch
                                                    .update(cx, |_, cx| {
                                                        cx.emit(WorkbenchEvent::SwitchAccount);
                                                    })
                                                    .ok();
                                            }),
                                        cx,
                                    )
                                })
                                .child(setting_row(
                                    tr("workbench.sign_out"),
                                    None,
                                    Button::new("sign-out")
                                        .danger()
                                        .label(tr("workbench.sign_out_ellipsis"))
                                        .on_click(move |_, window, cx| {
                                            sign_out
                                                .update(cx, |this, cx| {
                                                    this.confirm_sign_out(window, cx)
                                                })
                                                .ok();
                                        }),
                                    cx,
                                )),
                        )
                        .into_any_element()
                })
            });
        }
        let editor = editor_page(cx.entity().downgrade());
        let features = features_page(cx.entity().downgrade());
        if let Some(pos) = pages.iter().position(|p| p.id == "plugins") {
            pages.insert(pos, editor);
            pages.insert(pos + 1, features);
        } else {
            pages.push(editor);
            pages.push(features);
        }
        if page == Some("hotkeys") {
            let this = cx.entity().downgrade();
            let keymap = self.editing.keymap.clone();
            let shortcuts = cx.new(|cx| shortcuts::ShortcutsView::new(this, keymap, cx));
            self.editing.shortcuts = Some(shortcuts.downgrade());
            pages.push(SettingsPage::view(
                "hotkeys",
                Icon::new(gpui_kit::assets::IconName::Keyboard),
                DynamicText::key("command.keyboard_shortcuts"),
                shortcuts,
            ));
        } else {
            let wb_hotkeys = cx.entity().downgrade();
            let fallback_keymap = self.editing.keymap.clone();
            pages.push(SettingsPage::lazy_view(
                "hotkeys",
                Icon::new(gpui_kit::assets::IconName::Keyboard),
                DynamicText::key("command.keyboard_shortcuts"),
                move |_, cx| {
                    let keymap = wb_hotkeys
                        .upgrade()
                        .map(|wb| wb.read(cx).editing.keymap.clone())
                        .unwrap_or(fallback_keymap);
                    let shortcuts =
                        cx.new(|cx| shortcuts::ShortcutsView::new(wb_hotkeys.clone(), keymap, cx));
                    if let Some(wb) = wb_hotkeys.upgrade() {
                        wb.update(cx, |this, _| {
                            this.editing.shortcuts = Some(shortcuts.downgrade());
                        });
                    }
                    shortcuts
                },
            ));
        }
        // Mount dedicated settings pages for configurable built-in features under a
        // "Features" sidebar section.
        let features_section = DynamicText::key("features.title");
        if self.features.daily_notes {
            let wb = cx.entity().downgrade();
            let fallback_date = self.features.daily_notes_config.date_format.clone();
            let daily_page = if page == Some("feature:daily-notes") {
                let daily_view =
                    cx.new(|cx| DailyNotesSettingsView::new(wb, fallback_date, window, cx));
                SettingsPage::view(
                    "feature:daily-notes",
                    Icon::new(gpui_kit::assets::IconName::Calendar),
                    DynamicText::key("features.daily_notes"),
                    daily_view,
                )
            } else {
                SettingsPage::lazy_view(
                    "feature:daily-notes",
                    Icon::new(gpui_kit::assets::IconName::Calendar),
                    DynamicText::key("features.daily_notes"),
                    move |window, cx| {
                        let initial_date = wb
                            .upgrade()
                            .map(|e| e.read(cx).features.daily_notes_config.date_format.clone())
                            .unwrap_or(fallback_date);
                        cx.new(|cx| DailyNotesSettingsView::new(wb, initial_date, window, cx))
                    },
                )
            };
            pages.push(daily_page.in_section(features_section.clone()));
        }
        if self.features.templates {
            let wb = cx.entity().downgrade();
            let fallback_date = self.features.templates_config.date_format.clone();
            let fallback_time = self.features.templates_config.time_format.clone();
            let templates_page = if page == Some("feature:templates") {
                let templates_view = cx.new(|cx| {
                    TemplatesSettingsView::new(wb, fallback_date, fallback_time, window, cx)
                });
                SettingsPage::view(
                    "feature:templates",
                    Icon::new(gpui_kit::assets::IconName::FileText),
                    DynamicText::key("features.templates"),
                    templates_view,
                )
            } else {
                SettingsPage::lazy_view(
                    "feature:templates",
                    Icon::new(gpui_kit::assets::IconName::FileText),
                    DynamicText::key("features.templates"),
                    move |window, cx| {
                        let (initial_date, initial_time) = wb
                            .upgrade()
                            .map(|e| {
                                let cfg = &e.read(cx).features.templates_config;
                                (cfg.date_format.clone(), cfg.time_format.clone())
                            })
                            .unwrap_or((fallback_date, fallback_time));
                        cx.new(|cx| {
                            TemplatesSettingsView::new(wb, initial_date, initial_time, window, cx)
                        })
                    },
                )
            };
            pages.push(templates_page.in_section(features_section.clone()));
        }
        if self.nvim.enabled {
            pages.push(
                nvim_settings_page(cx.entity().downgrade()).in_section(features_section.clone()),
            );
        }
        if self.features.git_sync && !self.is_guest() {
            let wb = cx.entity().downgrade();
            let fallback_ws = self.workspace;
            let fallback_rev = self.sync_revision;
            let git_page = if page == Some("feature:git-sync") {
                let initial_host = fallback_ws.and_then(|id| self.backend.git_sync_host(id));
                let git_view = cx.new(|cx| {
                    git_sync::GitSyncSettingsView::new(
                        wb,
                        fallback_ws,
                        initial_host,
                        fallback_rev,
                        window,
                        cx,
                    )
                });
                SettingsPage::view(
                    "feature:git-sync",
                    Icon::new(gpui_kit::assets::IconName::GitBranch),
                    DynamicText::key("features.git_sync"),
                    git_view,
                )
            } else {
                SettingsPage::lazy_view(
                    "feature:git-sync",
                    Icon::new(gpui_kit::assets::IconName::GitBranch),
                    DynamicText::key("features.git_sync"),
                    move |window, cx| {
                        let (ws, initial_host, initial_sync_revision) = wb
                            .upgrade()
                            .map(|e| {
                                let r = e.read(cx);
                                let ws = r.workspace;
                                let host = ws.and_then(|id| r.backend.git_sync_host(id));
                                (ws, host, r.sync_revision)
                            })
                            .unwrap_or((fallback_ws, None, fallback_rev));
                        cx.new(|cx| {
                            git_sync::GitSyncSettingsView::new(
                                wb,
                                ws,
                                initial_host,
                                initial_sync_revision,
                                window,
                                cx,
                            )
                        })
                    },
                )
            };
            pages.push(git_page.in_section(features_section));
        }
        // Mount settings panels contributed by enabled personal plugins (section 6.16).
        if let Some(host) = self.plugin_host() {
            let section = DynamicText::key("plugins.title");
            for info in host.installed() {
                if info.enabled
                    && !info.workspace_scoped
                    && info.personal_enabled
                    && plugins::has_settings(&info)
                {
                    pages.push(self.plugin_settings_page(&host, &info, section.clone(), None, cx));
                }
            }
        }
        // Start refreshing only the initially selected cached panel right away so
        // hidden panels (`account` or `plugins`) fire zero RPCs until visited.
        let initial_id = page
            .and_then(|target| pages.iter().find(|candidate| candidate.id == target))
            .or_else(|| pages.first())
            .map(|p| p.id.clone());
        match initial_id.as_deref() {
            Some("account") => {
                if let Some(account) = &self.panels.account {
                    account.update(cx, |panel, cx| panel.ensure_refreshed(cx));
                }
            }
            Some("plugins") => {
                if let Some(plugins_panel) = &self.panels.plugins {
                    plugins_panel.update(cx, |panel, cx| panel.ensure_refreshed(window, cx));
                }
            }
            _ => {}
        }
        let view = open_paged_dialog(
            DynamicText::key("shell.settings"),
            Some(DynamicText::key("settings.options")),
            pages,
            page,
            window,
            cx,
        );
        self.settings_view = Some(view.downgrade());
        cx.observe(&view, |this, _, cx| this.sync_route_now(cx))
            .detach();
        cx.observe_release(&view, |this, _, cx| {
            this.settings_view = None;
            this.sync_route_now(cx);
            cx.notify();
        })
        .detach();
        self.sync_route_now(cx);
        if self.shell.share_open {
            cx.notify();
        }
        view
    }

    /// Navigates to a built-in feature's settings page inside the open Settings
    /// dialog, rebuilding the dialog pages if the feature was just toggled on.
    pub(crate) fn open_feature_settings(
        &mut self,
        page_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.settings_view.as_ref().and_then(WeakEntity::upgrade) {
            let selected = view.update(cx, |paged, cx| paged.select(page_id, cx));
            if selected {
                return;
            }
            window.close_dialog(cx);
        }
        self.open_settings(Some(page_id), window, cx);
    }

    /// Builds a [`SettingsPage`] backed by a plugin's `"settings"` view
    ///, framed with client-owned permission
    /// and user-server grant bars when capabilities are still missing.
    fn plugin_settings_page(
        &mut self,
        host: &Rc<dyn plugins::PluginHost>,
        info: &plugins::PluginInfo,
        section: DynamicText,
        workspace: Option<ItemId>,
        cx: &mut Context<Self>,
    ) -> SettingsPage {
        let workspace_id = workspace.map(|ws| ws.encode());
        let element_id = match &workspace_id {
            Some(ws) => format!("plugin-settings-{}-{ws}", info.id),
            None => format!("plugin-settings-{}", info.id),
        };
        let declares_user_network = info
            .manifest
            .capabilities
            .contains(&refmd_plugins::capability::Capability::UserNetwork);
        let workbench = cx.entity().downgrade();
        let plugin_id = info.id.clone();
        let host = host.clone();
        let manifest_name = info.manifest.name.clone();
        let fallback_id = info.id.clone();
        let page_label = DynamicText::dynamic(move || {
            let name = plugins::localized(&manifest_name);
            if name.trim().is_empty() {
                SharedString::from(fallback_id.clone())
            } else {
                SharedString::from(name)
            }
        });
        SettingsPage::lazy_view(
            format!("plugin:{}", info.id),
            Icon::new(gpui_kit::assets::IconName::Puzzle),
            page_label,
            move |window, cx| {
                cx.new(|cx| {
                    PluginSettingsHostView::new(
                        workbench,
                        host,
                        plugin_id,
                        workspace_id,
                        element_id,
                        declares_user_network,
                        window,
                        cx,
                    )
                })
            },
        )
        .in_section(section)
    }

    /// Opens the selected workspace's dialog, at a page when it is given:
    /// its members and settings, audit log, trash, and transfers.
    pub fn open_workspace_dialog(
        &mut self,
        page: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PagedView>> {
        let workspace = self.workspace?;
        let name = self
            .workspaces
            .iter()
            .find(|summary| summary.workspace == workspace)
            .map(|summary| workspace_display_name(summary, &self.workspaces))
            .unwrap_or_default();
        self.requested_workspace_page = page.map(str::to_owned);
        let mut pages = B::workspace_pages(self, workspace, window, cx);
        self.requested_workspace_page = None;
        if let Some(host) = self.plugin_host() {
            let shared_cfg = self.shared_plugins_for(workspace);
            if let Some(admin) = B::plugin_admin(self, cx) {
                let shared = if page == Some("shared-plugins") {
                    let cfg = shared_cfg.clone();
                    let can_manage = self.can_manage_in(workspace);
                    let panel = cx.new(|cx| {
                        let mut p = plugins::panel::PluginsPanel::for_workspace(
                            admin, workspace, cfg, can_manage, window, cx,
                        );
                        p.ensure_refreshed(window, cx);
                        p
                    });
                    let sub = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                        this.handle_plugins_event(event, window, cx);
                    });
                    self.replace_subscription("workspace_plugins", sub);
                    self.workspace_plugins_panel = Some((workspace, panel.downgrade()));
                    SettingsPage::view(
                        "shared-plugins",
                        Icon::new(gpui_kit::assets::IconName::Puzzle),
                        DynamicText::key("plugins.shared_title"),
                        panel,
                    )
                    .protected()
                } else {
                    let wb_shared = cx.entity().downgrade();
                    SettingsPage::lazy(
                        "shared-plugins",
                        Icon::new(gpui_kit::assets::IconName::Puzzle),
                        DynamicText::key("plugins.shared_title"),
                        move |window, cx| {
                            let Some(wb) = wb_shared.upgrade() else {
                                return Rc::new(|_, _| div().into_any_element());
                            };
                            let panel = wb.update(cx, |this, cx| {
                                let cfg = this.shared_plugins_for(workspace);
                                let can_manage = this.can_manage_in(workspace);
                                let panel = cx.new(|cx| {
                                    let mut p = plugins::panel::PluginsPanel::for_workspace(
                                        admin, workspace, cfg, can_manage, window, cx,
                                    );
                                    p.ensure_refreshed(window, cx);
                                    p
                                });
                                let sub = cx.subscribe_in(
                                    &panel,
                                    window,
                                    |this, _, event, window, cx| {
                                        this.handle_plugins_event(event, window, cx);
                                    },
                                );
                                this.replace_subscription("workspace_plugins", sub);
                                this.workspace_plugins_panel = Some((workspace, panel.downgrade()));
                                panel
                            });
                            let view: AnyView = panel.into();
                            Rc::new(move |_, _| view.clone().into_any_element())
                        },
                    )
                    .protected()
                };
                let insert_at = pages
                    .iter()
                    .position(|p| p.id == "trash")
                    .unwrap_or(pages.len());
                pages.insert(insert_at, shared);
            }
            // Mount settings panels contributed by enabled shared plugins (section 6.16).
            let section = DynamicText::key("plugins.shared_title");
            for info in plugins::enabled(host.as_ref()) {
                if plugins::has_settings(&info) && shared_cfg.is_enabled(&info.id) {
                    pages.push(self.plugin_settings_page(
                        &host,
                        &info,
                        section.clone(),
                        Some(workspace),
                        cx,
                    ));
                }
            }
        }
        if pages.is_empty() {
            return None;
        }
        let view = open_paged_dialog(name, None, pages, page, window, cx);
        self.workspace_dialog_view = Some(view.downgrade());
        cx.observe_release(&view, |this, _, cx| {
            this.workspace_dialog_view = None;
            cx.notify();
        })
        .detach();
        Some(view)
    }
}
