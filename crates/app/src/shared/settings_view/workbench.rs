use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, WindowExt as _, v_flex};
use gpui_kit::*;

use super::super::ItemId;
use super::super::git_sync;
use super::super::plugins;
use super::super::shortcuts;
use super::super::workbench::{
    Hooks, Workbench, WorkbenchEvent, server_host, workspace_display_name,
};
use super::feature_pages::{
    DailyNotesSettingsView, TemplatesSettingsView, editor_page, features_page,
};
use super::nvim::nvim_settings_page;
use super::plugin_host::PluginSettingsHostView;
use super::{PagedView, SettingsPage, open_paged_dialog, setting_row};
use crate::i18n::{tr, tr_with};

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
            let inner = page.content.clone();
            let (host, sign_out) = (host.clone(), sign_out.clone());
            page.content = Rc::new(move |window, cx| {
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
        let this = cx.entity().downgrade();
        let keymap = self.editing.keymap.clone();
        let shortcuts = cx.new(|cx| shortcuts::ShortcutsView::new(this, keymap, cx));
        self.editing.shortcuts = Some(shortcuts.downgrade());
        pages.push(SettingsPage::view(
            "hotkeys",
            Icon::new(gpui_kit::assets::IconName::Keyboard),
            tr("command.keyboard_shortcuts"),
            shortcuts,
        ));
        // Mount dedicated settings pages for configurable built-in features under a
        // "Features" sidebar section.
        let features_section = tr("features.title");
        if self.features.daily_notes {
            let wb = cx.entity().downgrade();
            let initial_date = self.features.daily_notes_config.date_format.clone();
            let daily_view = cx.new(|cx| DailyNotesSettingsView::new(wb, initial_date, window, cx));
            pages.push(
                SettingsPage::view(
                    "feature:daily-notes",
                    Icon::new(gpui_kit::assets::IconName::Calendar),
                    tr("features.daily_notes"),
                    daily_view,
                )
                .in_section(features_section.clone()),
            );
        }
        if self.features.templates {
            let wb = cx.entity().downgrade();
            let initial_date = self.features.templates_config.date_format.clone();
            let initial_time = self.features.templates_config.time_format.clone();
            let templates_view =
                cx.new(|cx| TemplatesSettingsView::new(wb, initial_date, initial_time, window, cx));
            pages.push(
                SettingsPage::view(
                    "feature:templates",
                    Icon::new(gpui_kit::assets::IconName::FileText),
                    tr("features.templates"),
                    templates_view,
                )
                .in_section(features_section.clone()),
            );
        }
        if self.nvim.enabled {
            pages.push(
                nvim_settings_page(cx.entity().downgrade()).in_section(features_section.clone()),
            );
        }
        if self.features.git_sync && !self.is_guest() {
            let wb = cx.entity().downgrade();
            let ws = self.workspace;
            let initial_host = ws.and_then(|id| self.backend.git_sync_host(id));
            let initial_sync_revision = self.sync_revision;
            let git_view = cx.new(|cx| {
                git_sync::GitSyncSettingsView::new(
                    wb,
                    ws,
                    initial_host,
                    initial_sync_revision,
                    window,
                    cx,
                )
            });
            pages.push(
                SettingsPage::view(
                    "feature:git-sync",
                    Icon::new(gpui_kit::assets::IconName::GitBranch),
                    tr("features.git_sync"),
                    git_view,
                )
                .in_section(features_section),
            );
        }
        // Mount settings panels contributed by enabled personal plugins (section 6.16).
        if let Some(host) = self.plugin_host() {
            let section = tr("plugins.title");
            for info in host.installed() {
                if info.enabled
                    && !info.workspace_scoped
                    && info.personal_enabled
                    && plugins::has_settings(&info)
                {
                    pages.push(self.plugin_settings_page(
                        &host,
                        &info,
                        section.clone(),
                        None,
                        window,
                        cx,
                    ));
                }
            }
        }
        let view = open_paged_dialog(
            tr("shell.settings"),
            Some(tr("settings.options")),
            pages,
            page,
            window,
            cx,
        );
        self.settings_view = Some(view.downgrade());
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        cx.observe_release(&view, |this, _, cx| {
            this.settings_view = None;
            cx.notify();
        })
        .detach();
        cx.notify();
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
    /// (docs/plugins.md, section 6.16), framed with client-owned permission
    /// and user-server grant bars when capabilities are still missing.
    fn plugin_settings_page(
        &mut self,
        host: &Rc<dyn plugins::PluginHost>,
        info: &plugins::PluginInfo,
        section: SharedString,
        workspace: Option<ItemId>,
        window: &mut Window,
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
        let host_view = cx.new(|cx| {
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
        });
        SettingsPage::view(
            format!("plugin:{}", info.id),
            Icon::new(gpui_kit::assets::IconName::Puzzle),
            info.name(),
            host_view,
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
        let mut pages = B::workspace_pages(self, workspace, window, cx);
        if let Some(host) = self.plugin_host() {
            let shared_cfg = self.shared_plugins_for(workspace);
            let can_manage = self.can_manage_in(workspace);
            if let Some(admin) = B::plugin_admin(self, cx) {
                let panel = cx.new(|cx| {
                    plugins::panel::PluginsPanel::for_workspace(
                        admin,
                        workspace,
                        shared_cfg.clone(),
                        can_manage,
                        window,
                        cx,
                    )
                });
                let sub = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                    this.handle_plugins_event(event, window, cx);
                });
                self.replace_subscription("workspace_plugins", sub);
                self.workspace_plugins_panel = Some((workspace, panel.downgrade()));
                let shared = SettingsPage::view(
                    "shared-plugins",
                    Icon::new(gpui_kit::assets::IconName::Puzzle),
                    tr("plugins.shared_title"),
                    panel,
                )
                .protected();
                let insert_at = pages
                    .iter()
                    .position(|p| p.id == "trash")
                    .unwrap_or(pages.len());
                pages.insert(insert_at, shared);
            }
            // Mount settings panels contributed by enabled shared plugins (section 6.16).
            let section = tr("plugins.shared_title");
            for info in plugins::enabled(host.as_ref()) {
                if plugins::has_settings(&info) && shared_cfg.is_enabled(&info.id) {
                    pages.push(self.plugin_settings_page(
                        &host,
                        &info,
                        section.clone(),
                        Some(workspace),
                        window,
                        cx,
                    ));
                }
            }
        }
        if pages.is_empty() {
            return None;
        }
        let view = open_paged_dialog(name, None, pages, page, window, cx);
        #[cfg(feature = "perf-harness")]
        {
            self.workspace_dialog_view = Some(view.downgrade());
            cx.observe_release(&view, |this, _, cx| {
                this.workspace_dialog_view = None;
                cx.notify();
            })
            .detach();
        }
        Some(view)
    }
}
