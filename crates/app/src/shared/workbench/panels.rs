//! Shared panels, folder view, and document/workspace chrome actions used by
//! both Desktop and Web clients.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Hooks, Place, Workbench, WorkbenchEvent};
use crate::i18n::{tr, tr_with};
use crate::shared::audit::Audit;
use crate::shared::backend::settle_in;
use crate::shared::history::{History, HistoryEvent, HistoryPanel};
use crate::shared::model::{BackendEvent, ItemId};
use crate::shared::panels::devices::{AccountEvent, AccountPanel};
use crate::shared::panels::general::{WorkspaceGeneralEvent, WorkspaceGeneralPanel};
use crate::shared::panels::members::{MembersEvent, MembersPanel};
use crate::shared::panels::sharing::SharingPanel;
use crate::shared::panels::trash::{TrashEvent, TrashView};
use crate::shared::plugins::panel::PluginsPanel;
use crate::shared::settings_view::SettingsPage;
use crate::shared::tags::References;
use crate::shared::transfer::Transfer;

/// Panel entities shared between Desktop and Web workbenches.
pub struct SharedPanels<B: Hooks> {
    pub general: Option<Entity<WorkspaceGeneralPanel<B>>>,
    pub members: Option<Entity<MembersPanel<B>>>,
    pub share: Option<Entity<SharingPanel<B>>>,
    pub account: Option<Entity<AccountPanel<B>>>,
    pub trash: Option<Entity<TrashView<B>>>,
    pub history: Option<AnyEntity>,
    pub plugins: Option<Entity<PluginsPanel>>,
    pub folder_name: Entity<InputState>,
}

impl<B: Hooks> SharedPanels<B> {
    pub fn new(window: &mut Window, cx: &mut Context<Workbench<B>>) -> Self {
        let folder_name = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&folder_name, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.rename_folder(window, cx);
            }
        });
        // Kept for the workbench's lifetime.
        subscription.detach();
        Self {
            general: None,
            members: None,
            share: None,
            account: None,
            trash: None,
            history: None,
            plugins: None,
            folder_name,
        }
    }
}

impl<B: Hooks> Workbench<B> {
    /// Whether the signed-in user holds `permission` in `workspace`.
    pub(crate) fn workspace_has_permission(
        &self,
        workspace: ItemId,
        permission: refmd_model::Permission,
    ) -> bool {
        self.workspaces
            .iter()
            .find(|ws| ws.workspace == workspace)
            .is_some_and(|ws| ws.has_permission(permission))
    }

    /// The workspace general settings panel, reused while targeting the same
    /// workspace.
    pub fn general_entity(
        &mut self,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<WorkspaceGeneralPanel<B>> {
        let reuse = self
            .panels
            .general
            .as_ref()
            .filter(|panel| panel.read(cx).workspace() == workspace)
            .cloned();
        match reuse {
            Some(panel) => {
                panel.update(cx, |panel, cx| panel.refresh(window, cx));
                panel
            }
            None => {
                let backend = self.backend.clone();
                let panel = cx.new(|cx| WorkspaceGeneralPanel::new(backend, workspace, window, cx));
                let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                    let WorkspaceGeneralEvent::Deleted = event;
                    window.close_dialog(cx);
                    this.panels.general = None;
                    this.panels.members = None;
                    this.refresh_lists(cx);
                });
                self.replace_subscription("general", subscription);
                self.panels.general = Some(panel.clone());
                panel
            }
        }
    }

    #[cfg(test)]
    pub fn general_panel(&self) -> Option<&Entity<WorkspaceGeneralPanel<B>>> {
        self.panels.general.as_ref()
    }

    /// The members panel of a workspace, reused while targeting the same
    /// workspace.
    pub fn members_entity(
        &mut self,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MembersPanel<B>> {
        let reuse = self
            .panels
            .members
            .as_ref()
            .filter(|panel| panel.read(cx).workspace() == workspace)
            .cloned();
        match reuse {
            Some(panel) => {
                panel.update(cx, |panel, cx| panel.refresh(cx));
                panel
            }
            None => {
                let backend = self.backend.clone();
                let panel = cx.new(|cx| MembersPanel::new(backend, workspace, window, cx));
                let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                    let MembersEvent::Left = event;
                    window.close_dialog(cx);
                    this.panels.members = None;
                    this.refresh_lists(cx);
                });
                self.replace_subscription("members", subscription);
                self.panels.members = Some(panel.clone());
                panel
            }
        }
    }

    #[cfg(test)]
    pub fn members_panel(&self) -> Option<&Entity<MembersPanel<B>>> {
        self.panels.members.as_ref()
    }

    /// Opens the selected workspace's dialog at its members.
    pub fn open_members(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_workspace_dialog(Some("members"), window, cx);
    }

    /// The sharing panel of a document or folder.
    pub fn sharing_entity(
        &mut self,
        (workspace, target): (ItemId, ItemId),
        cx: &mut Context<Self>,
    ) -> Entity<SharingPanel<B>> {
        let backend = self.backend.clone();
        // Publications carry the diagrams the plugins draw, as images.
        let renderer = B::block_renderer(&backend, cx);
        let panel =
            cx.new(|cx| SharingPanel::new(backend, workspace, target, cx).with_renderer(renderer));
        self.panels.share = Some(panel.clone());
        panel
    }

    #[cfg(test)]
    pub fn share_panel(&self) -> Option<&Entity<SharingPanel<B>>> {
        self.panels.share.as_ref()
    }

    /// Opens sharing for the active document or selected folder: in a tracked
    /// panel dialog on narrow viewports, or in its header popover on desktop.
    pub fn share_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Some(target)) =
            (self.workspace, crate::shared::moving::target(self, cx))
        else {
            return;
        };
        if self.shell.narrow {
            self.open_share_dialog((workspace, target), window, cx);
        } else {
            self.open_share((workspace, target), cx);
        }
    }

    /// The account panel, created once and refreshed on open.
    pub fn account_entity(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<AccountPanel<B>> {
        if let Some(existing) = self.panels.account.clone() {
            existing.update(cx, |panel, _| panel.mark_needs_refresh());
            return existing;
        }
        let backend = self.backend.clone();
        let panel = cx.new(|cx| AccountPanel::new(backend, window, cx));
        let subscription =
            cx.subscribe_in(&panel, window, |this, _, event, window, cx| match event {
                AccountEvent::InvitationsChanged => {
                    this.refresh_invitations(cx);
                    this.refresh_lists(cx);
                }
                AccountEvent::SignedOutEverywhere => {
                    window.close_all_dialogs(cx);
                    cx.emit(WorkbenchEvent::SignedOut);
                }
                AccountEvent::ResetAccount(name) => {
                    window.close_all_dialogs(cx);
                    cx.emit(WorkbenchEvent::ResetAccount(name.clone()));
                }
            });
        self.replace_subscription("account", subscription);
        self.panels.account = Some(panel.clone());
        panel
    }

    #[cfg(test)]
    pub fn account_panel(&self) -> Option<&Entity<AccountPanel<B>>> {
        self.panels.account.as_ref()
    }

    /// Opens the account page in settings.
    pub fn open_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some("account"), window, cx);
    }

    /// The trash view of a workspace, reused while targeting the same workspace.
    pub fn trash_entity(
        &mut self,
        workspace: ItemId,
        cx: &mut Context<Self>,
    ) -> Entity<TrashView<B>> {
        let reuse = self
            .panels
            .trash
            .as_ref()
            .filter(|view| view.read(cx).workspace() == workspace)
            .cloned();
        match reuse {
            Some(view) => {
                view.update(cx, |view, cx| view.refresh(cx));
                view
            }
            None => {
                let backend = self.backend.clone();
                let view = cx.new(|cx| TrashView::new(backend, workspace, cx));
                let subscription = cx.subscribe(&view, |this, _, event, cx| {
                    let TrashEvent::Changed = event;
                    this.refresh_lists(cx);
                });
                self.replace_subscription("trash", subscription);
                self.panels.trash = Some(view.clone());
                view
            }
        }
    }

    /// Opens the selected workspace's dialog at its trash.
    pub fn show_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_workspace_dialog(Some("trash"), window, cx);
    }

    /// The plugins panel, created once when the client provides [`PluginAdmin`].
    pub fn plugins_entity(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PluginsPanel>> {
        if self.panels.plugins.is_none() {
            let admin = B::plugin_admin(self, cx)?;
            let panel = cx.new(|cx| PluginsPanel::new(admin, window, cx));
            let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
                this.handle_plugins_event(event, window, cx);
            });
            self.replace_subscription("plugins", subscription);
            self.panels.plugins = Some(panel);
        }
        let panel = self.panels.plugins.clone()?;
        self.sync_plugins_panel(&panel, window, cx);
        Some(panel)
    }

    #[cfg(test)]
    pub fn plugins_panel(&self) -> Option<&Entity<PluginsPanel>> {
        self.panels.plugins.as_ref()
    }

    /// Opens the plugins page in settings.
    pub fn open_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some("plugins"), window, cx);
    }

    /// Downloads and offers to install a shared third-party plugin verified
    /// against its expected SHA-384 `hash`.
    pub fn shared_install_shared_plugin(
        &mut self,
        url: String,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.selected_workspace() else {
            return;
        };
        if let Some(panel) = self.plugins_entity(window, cx) {
            let expected = (!hash.is_empty()).then_some(hash);
            panel.update(cx, |panel, cx| {
                panel.download_for_workspace(workspace, &url, expected, window, cx);
            });
        }
    }

    /// The history panel of a document.
    pub fn history_entity(
        &mut self,
        (workspace, resource): (ItemId, ItemId),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<HistoryPanel<B>>
    where
        B: History,
    {
        self.save_editor(cx);
        let backend = self.backend.clone();
        let panel = cx.new(|cx| HistoryPanel::new(backend, workspace, resource, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let HistoryEvent::Restored = event;
            if let Some(editor) = &this.editor {
                editor.update(cx, |editor, cx| editor.refresh(window, cx));
            }
            window.close_dialog(cx);
        });
        self.replace_subscription("history", subscription);
        self.panels.history = Some(panel.clone().into_any());
        panel
    }

    #[cfg(test)]
    pub fn history_panel(&self) -> Option<Entity<HistoryPanel<B>>>
    where
        B: History,
    {
        self.panels
            .history
            .as_ref()
            .and_then(|entity| entity.clone().downcast::<HistoryPanel<B>>().ok())
    }

    /// Opens the open document's history in a dialog of its own.
    pub fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>)
    where
        B: History,
    {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let document = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let title = self
            .documents
            .iter()
            .find(|item| item.resource == document.1)
            .map(|item| crate::shared::text::display_title(&item.title))
            .unwrap_or_default();
        let panel = self.history_entity(document, window, cx);
        crate::shared::theme_parts::open_wide_panel_dialog(
            tr_with("history.of", &[("title", &title)]),
            panel.into(),
            window,
            cx,
        );
    }

    /// Shows a folder overview: its name, actions, and inline rename field.
    pub fn show_folder(&mut self, folder: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        self.editor = None;
        self.folder = Some(folder);
        self.place = Place::Folder(folder);
        let title = self
            .documents
            .iter()
            .find(|document| document.resource == folder)
            .map(|document| document.title.clone())
            .unwrap_or_default();
        self.panels
            .folder_name
            .update(cx, |input, cx| input.set_value(title, window, cx));
        self.sync_share_target(cx);
        cx.notify();
    }

    /// Renames the currently displayed folder to the value in its rename field.
    pub(crate) fn rename_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Place::Folder(folder)) = (self.workspace, self.place) else {
            return;
        };
        let name = self.panels.folder_name.read(cx).value().trim().to_owned();
        let current = self
            .documents
            .iter()
            .find(|document| document.resource == folder)
            .map(|document| document.title.clone());
        if name.is_empty() || current.as_deref() == Some(name.as_str()) {
            return;
        }
        let reply = self.backend.rename(workspace, folder, name);
        settle_in(
            self,
            window,
            cx,
            reply,
            |this, result, window, cx| match result {
                Ok(()) => this.refresh_lists(cx),
                Err(error) => super::notify(window, error, cx),
            },
        );
    }

    /// Opens the interactive Workspace / Local Graph View in the main area.
    pub fn open_graph_view(
        &mut self,
        scope: crate::shared::graph::GraphScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace else {
            return;
        };
        let active_doc = self.editor.as_ref().map(|e| e.read(cx).resource());
        let initial = crate::shared::graph::WorkspaceGraphData::default();
        let view = match &self.graph_view {
            Some(existing) => {
                existing.update(cx, |v, cx| v.set_scope(scope, cx));
                existing.clone()
            }
            None => {
                let created = cx.new(|cx| {
                    crate::shared::graph::GraphView::new(initial, active_doc, scope, window, cx)
                });
                let sub =
                    cx.subscribe_in(&created, window, |this, _, event, window, cx| match event {
                        crate::shared::graph::GraphEvent::OpenDocument(resource) => {
                            this.place = Place::Nothing;
                            this.open_document(*resource, window, cx);
                        }
                        crate::shared::graph::GraphEvent::Close => {
                            this.place = Place::Nothing;
                            cx.notify();
                        }
                    });
                self.graph_view = Some(created.clone());
                self.graph_sub = Some(sub);
                created
            }
        };
        self.place = Place::Graph;
        self.sync_share_target(cx);
        cx.notify();
        let reply = B::workspace_graph(self, workspace);
        settle_in(self, window, cx, reply, move |this, result, _, cx| {
            if this.workspace != Some(workspace) {
                return;
            }
            if let Ok(data) = result {
                let active_doc = this.editor.as_ref().map(|e| e.read(cx).resource());
                view.update(cx, |v, cx| v.set_data(data, active_doc, cx));
                cx.notify();
            }
        });
    }

    /// Renders the currently selected folder overview or Graph View, if any.
    pub fn shared_place_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.place {
            Place::Folder(folder) if self.documents.iter().any(|d| d.resource == folder) => {
                Some(self.render_folder(folder, cx))
            }
            Place::Graph => self
                .graph_view
                .as_ref()
                .map(|view| view.clone().into_any_element()),
            _ => None,
        }
    }

    /// Renders a folder overview with creation, share, move, trash, and rename
    /// controls.
    pub fn render_folder(&self, folder: ItemId, cx: &mut Context<Self>) -> AnyElement {
        let count = self
            .documents
            .iter()
            .filter(|document| document.parent == Some(folder))
            .count();
        let title: SharedString = self
            .documents
            .iter()
            .find(|document| document.resource == folder)
            .map(|document| crate::shared::text::display_title(&document.title))
            .unwrap_or_default()
            .into();
        v_flex()
            .size_full()
            .p_6()
            .gap_5()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(gpui_kit::assets::IconName::Folder)
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(super::section_heading("heading-folder", title).text_xl()),
                    )
                    .child(
                        Label::new(match count {
                            0 => tr("tree.folder_empty").to_string(),
                            n => crate::i18n::count("count.items", n),
                        })
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("folder-new-document")
                            .label(tr("tree.new_document_here"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_document(window, cx)),
                            ),
                    )
                    .when_some(
                        self.workspace.filter(|workspace| {
                            self.workspace_has_permission(
                                *workspace,
                                refmd_model::Permission::Share,
                            )
                        }),
                        |this, workspace| {
                            this.child(self.share_popover(
                                (workspace, folder),
                                Button::new("share-document").label(tr("tree.share")),
                                Anchor::TopLeft,
                                cx,
                            ))
                        },
                    )
                    .child(
                        Button::new("move-document")
                            .label(tr("tree.move"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                crate::shared::moving::choose_move_target(this, window, cx)
                            })),
                    )
                    .child(
                        Button::new("trash-document")
                            .ghost()
                            .label(tr("tree.move_to_trash"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                crate::shared::moving::trash_target(this, window, cx)
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .max_w(px(420.))
                    .child(Label::new(tr("tree.folder_name")).text_sm())
                    .child(
                        Input::new(&self.panels.folder_name)
                            .id("folder-name")
                            .aria_label(tr("tree.folder_name")),
                    ),
            )
            .into_any_element()
    }

    /// Standard workspace settings pages shared by Desktop and Web.
    pub fn shared_workspace_pages(
        &mut self,
        workspace: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<SettingsPage>
    where
        B: Audit + Transfer,
    {
        use gpui_kit::assets::IconName as Lucide;
        use std::rc::Rc;

        // Construct only the initially selected page eagerly on `&mut self`
        // (defaulting to `"general"` when `None` or unrecognized); all other
        // workspace dialog pages stay lazy until selected in `PagedView`.
        let requested = self.requested_workspace_page.clone();
        let initial = match requested.as_deref() {
            Some(
                id @ ("general" | "members" | "roles" | "sharing" | "audit" | "trash" | "transfer"
                | "shared-plugins"),
            ) => id,
            Some(id) if id.starts_with("plugin:") => id,
            _ => "general",
        };

        use crate::shared::settings_view::DynamicText;
        let this = cx.entity().downgrade();
        let general_page = if initial == "general" {
            let general = self.general_entity(workspace, window, cx);
            SettingsPage::view(
                "general",
                Icon::new(Lucide::Settings),
                DynamicText::key("workspace_general.page"),
                general,
            )
            .protected()
        } else {
            let wb_general = this.clone();
            SettingsPage::lazy(
                "general",
                Icon::new(Lucide::Settings),
                DynamicText::key("workspace_general.page"),
                move |window, cx| {
                    if let Some(wb) = wb_general.upgrade() {
                        let view: AnyView = wb
                            .update(cx, |wb, cx| wb.general_entity(workspace, window, cx))
                            .into();
                        Rc::new(move |_, _| view.clone().into_any_element())
                    } else {
                        Rc::new(|_, _| div().into_any_element())
                    }
                },
            )
            .protected()
        };

        // The members' safety numbers make the page a protected part
        // (themes section 8).
        let members_page = if initial == "members" {
            let members = self.members_entity(workspace, window, cx);
            SettingsPage::view(
                "members",
                Icon::new(Lucide::Users),
                DynamicText::key("members.page"),
                members,
            )
            .protected()
        } else {
            let wb_members = this.clone();
            SettingsPage::lazy(
                "members",
                Icon::new(Lucide::Users),
                DynamicText::key("members.page"),
                move |window, cx| {
                    if let Some(wb) = wb_members.upgrade() {
                        let view: AnyView = wb
                            .update(cx, |wb, cx| wb.members_entity(workspace, window, cx))
                            .into();
                        Rc::new(move |_, _| view.clone().into_any_element())
                    } else {
                        Rc::new(|_, _| div().into_any_element())
                    }
                },
            )
            .protected()
        };

        let roles_backend = self.backend.clone();
        let roles_page = if initial == "roles" {
            let roles = cx.new(|cx| {
                crate::shared::panels::roles::RolesPanel::new(roles_backend, workspace, window, cx)
            });
            SettingsPage::view(
                "roles",
                Icon::new(Lucide::Shield),
                DynamicText::key("roles.page"),
                roles,
            )
            .protected()
        } else {
            SettingsPage::lazy_view(
                "roles",
                Icon::new(Lucide::Shield),
                DynamicText::key("roles.page"),
                move |window, cx| {
                    cx.new(|cx| {
                        crate::shared::panels::roles::RolesPanel::new(
                            roles_backend,
                            workspace,
                            window,
                            cx,
                        )
                    })
                },
            )
            .protected()
        };

        let sharing_backend = self.backend.clone();
        let sharing_page = if initial == "sharing" {
            let sharing = cx.new(|cx| {
                crate::shared::panels::workspace_sharing::WorkspaceSharingPanel::new(
                    sharing_backend,
                    workspace,
                    cx,
                )
            });
            SettingsPage::view(
                "sharing",
                Icon::new(Lucide::Globe),
                DynamicText::key("workspace_sharing.page"),
                sharing,
            )
            .protected()
        } else {
            SettingsPage::lazy_view(
                "sharing",
                Icon::new(Lucide::Globe),
                DynamicText::key("workspace_sharing.page"),
                move |_, cx| {
                    cx.new(|cx| {
                        crate::shared::panels::workspace_sharing::WorkspaceSharingPanel::new(
                            sharing_backend,
                            workspace,
                            cx,
                        )
                    })
                },
            )
            .protected()
        };

        let audit_backend = self.backend.clone();
        let audit_page = if initial == "audit" {
            crate::shared::audit::audit_page(audit_backend, workspace, window, cx)
        } else {
            SettingsPage::lazy(
                "audit",
                Icon::new(Lucide::ScrollText),
                DynamicText::key("audit.title"),
                move |window, cx| {
                    crate::shared::audit::audit_page(audit_backend, workspace, window, cx)
                        .materialize(window, cx)
                },
            )
        };

        let trash_page = if initial == "trash" {
            let trash = self.trash_entity(workspace, cx);
            SettingsPage::view(
                "trash",
                Icon::new(Lucide::Trash),
                DynamicText::key("tree.trash"),
                trash,
            )
        } else {
            let wb_trash = this.clone();
            SettingsPage::lazy(
                "trash",
                Icon::new(Lucide::Trash),
                DynamicText::key("tree.trash"),
                move |_, cx| {
                    if let Some(wb) = wb_trash.upgrade() {
                        let view: AnyView = wb
                            .update(cx, |wb, cx| wb.trash_entity(workspace, cx))
                            .into();
                        Rc::new(move |_, _| view.clone().into_any_element())
                    } else {
                        Rc::new(|_, _| div().into_any_element())
                    }
                },
            )
        };

        vec![
            general_page,
            members_page,
            roles_page,
            sharing_page,
            audit_page,
            trash_page,
            crate::shared::transfer::transfer_page(&this),
        ]
    }

    /// Standard ribbon buttons (members + trash) shared by Desktop and Web.
    pub fn shared_ribbon_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![
            crate::shared::shell::ribbon_button(
                "ribbon-members",
                gpui_kit::assets::IconName::Users,
                tr("members.menu"),
                cx.listener(|this, _, window, cx| this.open_members(window, cx)),
            ),
            crate::shared::shell::ribbon_button(
                "ribbon-trash",
                gpui_kit::assets::IconName::Trash,
                tr("tree.trash"),
                cx.listener(|this, _, window, cx| this.show_trash(window, cx)),
            ),
        ]
    }

    /// Comments toggle button shared by member and guest document headers.
    pub fn comments_toggle_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let comments = self.comments_shown();
        Button::new("toggle-comments")
            .ghost()
            .small()
            .icon(Icon::new(gpui_kit::assets::IconName::MessageSquare))
            .tooltip(tr("comments.title"))
            .accessibility_label(tr("comments.title"))
            .selected(comments)
            .toggled(comments)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_comments(window, cx)))
            .into_any_element()
    }

    /// Share and Comments header buttons for the active document.
    pub fn shared_document_commands(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let document = self
            .editing
            .layout
            .active_tab()
            .and_then(crate::shared::layout::Tab::document)
            .or_else(|| {
                self.editor.as_ref().map(|editor| {
                    let editor = editor.read(cx);
                    (editor.workspace(), editor.resource())
                })
            });
        let Some(document) = document else {
            return Vec::new();
        };
        let can_share_or_publish = self
            .workspace_has_permission(document.0, refmd_model::Permission::Share)
            || self.workspace_has_permission(document.0, refmd_model::Permission::Publish);
        let mut commands = Vec::new();
        if can_share_or_publish {
            commands.push(
                self.share_popover(
                    document,
                    Button::new("share-document")
                        .ghost()
                        .small()
                        .icon(Icon::new(gpui_kit::assets::IconName::Share2))
                        .tooltip(tr("tree.share"))
                        .accessibility_label(tr("tree.share")),
                    Anchor::TopRight,
                    cx,
                ),
            );
        }
        commands.push(self.comments_toggle_button(cx));
        commands
    }

    /// Standard document menu entries shared by Desktop and Web.
    pub fn shared_document_menu(
        this: &WeakEntity<Self>,
        menu: PopupMenu,
        cx: &App,
        attach_file: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> PopupMenu
    where
        B: History + Transfer + References,
    {
        let (editable, exportable) = this
            .upgrade()
            .map(|workbench| {
                let wb = workbench.read(cx);
                let editable = wb.can_edit_open(cx);
                let exportable = wb
                    .selected_workspace()
                    .is_some_and(|ws| wb.can_export_in(ws));
                (editable, exportable)
            })
            .unwrap_or((true, true));
        let item = |label: SharedString, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                this.update(cx, |this, cx| run(this, window, cx)).ok();
            })
        };
        let history = item(tr("history.menu"), Self::open_history);
        let export = item(
            tr("transfer.export_doc_menu"),
            crate::shared::transfer::confirm_export_document,
        );
        if !editable {
            let menu = menu.item(history);
            return if exportable { menu.item(export) } else { menu };
        }
        let menu = menu
            .item(item(tr("tags.menu"), crate::shared::tags::open_details))
            .item(item(tr("tree.attach_menu"), attach_file))
            .item(history);
        let menu = if exportable { menu.item(export) } else { menu };
        menu.separator()
            .item(item(
                tr("tree.move_menu"),
                crate::shared::moving::choose_move_target,
            ))
            .item(item(
                tr("tree.move_to_trash"),
                crate::shared::moving::trash_target,
            ))
    }

    /// Refreshes open shared panels in response to a backend `Changed` event.
    pub fn refresh_panels_on_change(
        &mut self,
        event: &BackendEvent,
        debounce_document_comments: bool,
        cx: &mut Context<Self>,
    ) {
        let BackendEvent::Changed {
            workspaces,
            documents,
            account,
        } = event
        else {
            return;
        };
        let settings_open = self
            .settings_view
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some();
        let workspace_dialog_open = self
            .workspace_dialog_view
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some();
        let share_open =
            self.shell.share_open || self.shell.share_aside || self.share_dialog_open();
        if *account && let Some(panel) = &self.panels.account {
            panel.update(cx, |panel, cx| {
                if settings_open && panel.has_loaded() {
                    panel.refresh(cx);
                } else {
                    panel.mark_needs_refresh();
                }
            });
        }
        if workspace_dialog_open
            && let Some(members) = &self.panels.members
            && workspaces.contains(&members.read(cx).workspace())
        {
            members.update(cx, |panel, cx| panel.refresh(cx));
        }
        if workspace_dialog_open
            && let Some(trash) = &self.panels.trash
            && workspaces.contains(&trash.read(cx).workspace())
        {
            trash.update(cx, |view, cx| view.refresh(cx));
        }
        if share_open
            && let Some(share) = &self.panels.share
            && (!workspaces.is_empty() || !documents.is_empty() || *account)
        {
            share.update(cx, |panel, cx| panel.refresh(cx));
        }
        if debounce_document_comments {
            if (!workspaces.is_empty() || !documents.is_empty())
                && let Some(view) = self.comments_view().cloned()
            {
                if workspaces.is_empty() && !*account {
                    view.update(cx, |view, cx| view.refresh_later(cx));
                } else {
                    view.update(cx, |view, cx| view.refresh(cx));
                }
            }
        } else {
            self.comments_changed(documents, cx);
        }
    }
}
