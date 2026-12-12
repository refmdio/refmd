//! The web client's additions to the shared workbench: the members, sharing,
//! and devices sheets, the trash, and the open document's comments, history,
//! and attachments.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Transport, WebBackend};
use crate::i18n::{tr, tr_with};
use crate::shared::history::{HistoryEvent, HistoryPanel};
use crate::shared::panels::devices::{AccountEvent, AccountPanel};
use crate::shared::panels::general::{WorkspaceGeneralEvent, WorkspaceGeneralPanel};
use crate::shared::panels::members::{MembersEvent, MembersPanel};
use crate::shared::panels::sharing::SharingPanel;
use crate::shared::panels::trash::{TrashEvent, TrashView};
use crate::shared::workbench::Workbench;

/// The panels the web client keeps open.
pub struct WebPanels<T: Transport> {
    pub general: Option<Entity<WorkspaceGeneralPanel<WebBackend<T>>>>,
    pub members: Option<Entity<MembersPanel<WebBackend<T>>>>,
    pub sharing: Option<Entity<SharingPanel<WebBackend<T>>>>,
    pub devices: Option<Entity<AccountPanel<WebBackend<T>>>>,
    pub trash: Option<Entity<TrashView<WebBackend<T>>>>,
    pub history: Option<Entity<HistoryPanel<WebBackend<T>>>>,
    pub plugins: Option<Entity<crate::shared::plugins::panel::PluginsPanel>>,
    pub guest_name: Option<Entity<InputState>>,
    _guest_name_sub: Option<Subscription>,
}

impl<T: Transport> Default for WebPanels<T> {
    fn default() -> Self {
        Self {
            general: None,
            members: None,
            sharing: None,
            devices: None,
            trash: None,
            history: None,
            plugins: None,
            guest_name: None,
            _guest_name_sub: None,
        }
    }
}

pub fn extra<T: Transport>(_window: &mut Window, _cx: &mut Context<Bench<T>>) -> WebPanels<T> {
    WebPanels::default()
}

impl<T: Transport> WebPanels<T> {
    /// Prepares the guest's display-name field, saving on Enter or blur.
    pub fn init_guest_name(
        &mut self,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Bench<T>>,
    ) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("guest.your_name"))
                .default_value(initial)
        });
        let sub = cx.subscribe_in(&input, window, |this, input, event, window, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            let name = input.read(cx).value().trim().to_owned();
            let current = this
                .backend
                .guest()
                .and_then(|guest| guest.display_name)
                .unwrap_or_default();
            if current == name {
                return;
            }
            let reply = this.backend.set_guest_display_name(name.clone());
            cx.spawn_in(window, async move |this, cx| {
                let result = reply.await;
                this.update_in(cx, |_, window, cx| match result {
                    Ok(()) => {
                        if !name.is_empty() {
                            window
                                .push_notification(tr_with("guest.named", &[("name", &name)]), cx);
                        }
                        cx.notify();
                    }
                    Err(error) => window.push_notification(error, cx),
                })
                .ok();
            })
            .detach();
        });
        self.guest_name = Some(input);
        self._guest_name_sub = Some(sub);
    }
}

use crate::shared::settings_view::SettingsPage;

type Bench<T> = Workbench<WebBackend<T>>;

/// The general settings panel of a workspace.
fn general_entity<T: Transport>(
    this: &mut Bench<T>,
    workspace: crate::shared::ItemId,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Entity<WorkspaceGeneralPanel<WebBackend<T>>> {
    let backend = this.backend.clone();
    let panel = cx.new(|cx| WorkspaceGeneralPanel::new(backend, workspace, window, cx));
    let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
        let WorkspaceGeneralEvent::Deleted = event;
        window.close_dialog(cx);
        this.extra.general = None;
        this.extra.members = None;
        this.refresh_lists(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.general = Some(panel.clone());
    panel
}

/// The members panel of a workspace.
fn members_entity<T: Transport>(
    this: &mut Bench<T>,
    workspace: crate::shared::ItemId,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Entity<MembersPanel<WebBackend<T>>> {
    let backend = this.backend.clone();
    let panel = cx.new(|cx| MembersPanel::new(backend, workspace, window, cx));
    let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
        let MembersEvent::Left = event;
        window.close_dialog(cx);
        this.extra.members = None;
        this.refresh_lists(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.members = Some(panel.clone());
    panel
}

/// Opens the selected folder's view on the web client (for sharing, moving, or trashing).
pub fn show_folder<T: Transport>(
    this: &mut Bench<T>,
    folder: crate::shared::ItemId,
    _window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.save_editor(cx);
    this.editor = None;
    this.folder = Some(folder);
    this.place = crate::shared::workbench::Place::Folder(folder);
    cx.notify();
}

/// Renders the selected folder's overview, including folder-level sharing.
pub fn render_folder<T: Transport>(
    this: &Bench<T>,
    folder: crate::shared::ItemId,
    cx: &mut Context<Bench<T>>,
) -> AnyElement {
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::component::button::{Button, ButtonVariants as _};
    use gpui_kit::component::label::Label;
    use gpui_kit::component::{h_flex, v_flex};
    use gpui_kit::prelude::FluentBuilder as _;

    let count = this
        .documents
        .iter()
        .filter(|document| document.parent == Some(folder))
        .count();
    let title = this
        .documents
        .iter()
        .find(|document| document.resource == folder)
        .map(|document| crate::shared::text::display_title(&document.title))
        .unwrap_or_default();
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
                            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Folder)
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            crate::shared::workbench::section_heading(
                                "heading-folder",
                                title.into(),
                            )
                            .text_xl(),
                        ),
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
                        .on_click(cx.listener(|this, _, window, cx| this.new_document(window, cx))),
                )
                .when_some(this.workspace, |el, workspace| {
                    el.child(this.share_popover(
                        (workspace, folder),
                        Button::new("share-document").label(tr("tree.share")),
                        gpui_kit::Anchor::TopLeft,
                        cx,
                    ))
                })
                .child(
                    Button::new("move-document")
                        .label(tr("tree.move"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            crate::shared::moving::choose_move_target(this, window, cx)
                        })),
                )
                .child(
                    Button::new("trash-document")
                        .danger()
                        .label(tr("tree.move_to_trash"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            crate::shared::moving::trash_target(this, window, cx)
                        })),
                ),
        )
        .into_any_element()
}

/// Opens the selected workspace's dialog at its members.
pub fn open_members<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_workspace_dialog(Some("members"), window, cx);
}

/// Notifications panel for the web client (matching Desktop's `NotificationsPanel`).
pub struct WebNotificationsPanel<T: Transport> {
    backend: Rc<WebBackend<T>>,
    items: Vec<refmd_web_api::NotificationItem>,
}

pub enum WebNotificationsEvent {
    Open(refmd_web_api::NotificationItem),
}

impl<T: Transport> EventEmitter<WebNotificationsEvent> for WebNotificationsPanel<T> {}

impl<T: Transport> WebNotificationsPanel<T> {
    pub fn new(backend: Rc<WebBackend<T>>, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            backend,
            items: Vec::new(),
        };
        panel.refresh(cx);
        panel
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.notifications();
        crate::shared::backend::settle(self, cx, reply, |this, result, cx| {
            if let Ok(items) = result {
                this.items = items;
                cx.notify();
            }
        });
    }

    fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .items
            .iter()
            .filter(|i| !i.read)
            .map(|i| i.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let reply = self.backend.mark_notifications_read(ids);
        crate::shared::backend::settle(self, cx, reply, |this, _, cx| {
            this.refresh(cx);
        });
    }

    fn open(&mut self, item: refmd_web_api::NotificationItem, cx: &mut Context<Self>) {
        let reply = self.backend.mark_notifications_read(vec![item.id.clone()]);
        crate::shared::backend::settle(self, cx, reply, |this, _, cx| {
            this.refresh(cx);
        });
        cx.emit(WebNotificationsEvent::Open(item));
    }

    fn describe(item: &refmd_web_api::NotificationItem) -> String {
        let who = if item.is_own {
            tr("common.you").to_string()
        } else {
            item.who
                .clone()
                .unwrap_or_else(|| tr("notifications.a_guest").to_string())
        };
        let subject = if item.subject.trim().is_empty() {
            tr("notifications.a_document").to_string()
        } else {
            item.subject.clone()
        };
        match item.kind.as_str() {
            "mention" => tr_with(
                "notifications.mention",
                &[("who", &who), ("subject", &subject)],
            )
            .to_string(),
            "reply" => tr_with(
                "notifications.reply",
                &[("who", &who), ("subject", &subject)],
            )
            .to_string(),
            "share" => tr_with(
                "notifications.share",
                &[("who", &who), ("subject", &subject)],
            )
            .to_string(),
            "device_added" => tr("notifications.device_added").to_string(),
            "device_removed" => tr("notifications.device_removed").to_string(),
            "keys_replaced" if item.is_own => tr("notifications.own_keys_replaced").to_string(),
            "keys_replaced" => tr_with("notifications.keys_replaced", &[("who", &who)]).to_string(),
            "removed_from_workspace" if item.excerpt.is_empty() => {
                tr("notifications.removed_from_unnamed").to_string()
            }
            "removed_from_workspace" => tr_with(
                "notifications.removed_from_workspace",
                &[("name", &item.excerpt)],
            )
            .to_string(),
            "workspace_deleted" if item.excerpt.is_empty() => {
                tr("notifications.workspace_deleted_unnamed").to_string()
            }
            "workspace_deleted" => tr_with(
                "notifications.workspace_deleted",
                &[("name", &item.excerpt)],
            )
            .to_string(),
            _ => item.excerpt.clone(),
        }
    }
}

impl<T: Transport> Render for WebNotificationsPanel<T> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::shared::theme_parts::{Themed as _, panel_chain};
        use gpui_kit::base::TestSupportExt as _;
        use gpui_kit::component::ActiveTheme as _;
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        use gpui_kit::component::label::Label;
        use gpui_kit::component::{Sizable as _, h_flex, v_flex};
        use gpui_kit::prelude::FluentBuilder as _;

        let muted = cx.theme().muted_foreground;
        let unread = self.items.iter().filter(|i| !i.read).count();
        let items = self.items.clone();
        v_flex()
            .id("notifications-panel")
            .themed(&panel_chain(false), cx)
            .test_support()
            .w_full()
            .min_w_0()
            .gap_3()
            .when(unread > 0, |this| {
                this.child(
                    h_flex().justify_end().child(
                        Button::new("mark-all-notifications-read")
                            .ghost()
                            .small()
                            .label(tr("notifications.mark_all"))
                            .on_click(cx.listener(|this, _, _, cx| this.mark_all_read(cx))),
                    ),
                )
            })
            .when(items.is_empty(), |this| {
                this.child(
                    Label::new(tr("notifications.empty"))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .children(items.into_iter().enumerate().map(|(index, item)| {
                let sentence = Self::describe(&item);
                let when = crate::shared::text::format_time(item.at);
                let unread_item = !item.read;
                let clicked = item.clone();
                Button::new(("notification", index))
                    .ghost()
                    .w_full()
                    .h_auto()
                    .py_2()
                    .px_3()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .items_start()
                            .child(
                                Label::new(sentence)
                                    .text_sm()
                                    .when(unread_item, |l| l.font_weight(FontWeight::SEMIBOLD)),
                            )
                            .child(Label::new(when).text_xs().text_color(muted)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open(clicked.clone(), cx);
                    }))
            }))
    }
}

/// Opens the notifications dialog on the web client.
pub fn open_notifications<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    use gpui_kit::component::WindowExt as _;

    let panel = cx.new(|cx| WebNotificationsPanel::new(this.backend.clone(), cx));
    let sub = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
        let WebNotificationsEvent::Open(item) = event;
        window.close_dialog(cx);
        let ws = item
            .workspace
            .as_deref()
            .and_then(refmd_web_api::decode_id)
            .map(crate::shared::ItemId);
        let res = item
            .resource
            .as_deref()
            .and_then(refmd_web_api::decode_id)
            .map(crate::shared::ItemId);
        match item.kind.as_str() {
            "mention" | "reply" | "share" => {
                if let Some(workspace) = ws {
                    this.select_workspace(workspace, cx);
                    if let Some(resource) = res
                        && resource != workspace
                    {
                        this.open_document(resource, window, cx);
                    }
                }
            }
            "removed_from_workspace" | "workspace_deleted" => {}
            _ => open_devices(this, window, cx),
        }
    });
    this.subscriptions.push(sub);
    crate::shared::theme_parts::open_panel_dialog(
        tr("notifications.title"),
        panel.into(),
        window,
        cx,
    );
}

/// Bell button in the web client's status bar.
pub fn status_actions<T: Transport>(
    _workbench: &Bench<T>,
    cx: &mut Context<Bench<T>>,
) -> Vec<AnyElement> {
    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::button::{Button, ButtonVariants as _};

    vec![
        Button::new("open-notifications")
            .ghost()
            .small()
            .icon(gpui_kit::component::IconName::Bell)
            .label(tr("notifications.title"))
            .on_click(cx.listener(|this, _, window, cx| open_notifications(this, window, cx)))
            .into_any_element(),
    ]
}

/// The web client's pages of a workspace's dialog.
pub fn workspace_pages<T: Transport>(
    this: &mut Bench<T>,
    workspace: crate::shared::ItemId,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Vec<SettingsPage> {
    use gpui_kit::assets::IconName as Lucide;
    use gpui_kit::component::Icon;
    let general = general_entity(this, workspace, window, cx);
    let members = members_entity(this, workspace, window, cx);
    let roles = cx.new(|cx| {
        crate::shared::panels::roles::RolesPanel::new(this.backend.clone(), workspace, window, cx)
    });
    let sharing = cx.new(|cx| {
        crate::shared::panels::workspace_sharing::WorkspaceSharingPanel::new(
            this.backend.clone(),
            workspace,
            cx,
        )
    });
    let trash = trash_entity(this, workspace, cx);
    let weak = cx.entity().downgrade();
    vec![
        SettingsPage::view(
            "general",
            Icon::new(Lucide::Settings),
            tr("workspace_general.page"),
            general,
        )
        .protected(),
        // The members' safety numbers make the page a protected part
        // (themes section 8).
        SettingsPage::view(
            "members",
            Icon::new(Lucide::Users),
            tr("members.page"),
            members,
        )
        .protected(),
        SettingsPage::view("roles", Icon::new(Lucide::Shield), tr("roles.page"), roles).protected(),
        SettingsPage::view(
            "sharing",
            Icon::new(Lucide::Globe),
            tr("workspace_sharing.page"),
            sharing,
        )
        .protected(),
        crate::shared::audit::audit_page(this.backend.clone(), workspace, window, cx),
        SettingsPage::view("trash", Icon::new(Lucide::Trash), tr("tree.trash"), trash),
        crate::shared::transfer::transfer_page(&weak),
    ]
}

/// The sharing panel of a document.
pub fn sharing_entity<T: Transport>(
    this: &mut Bench<T>,
    (workspace, resource): (crate::shared::ItemId, crate::shared::ItemId),
    cx: &mut Context<Bench<T>>,
) -> Entity<SharingPanel<WebBackend<T>>> {
    let backend = this.backend.clone();
    // Publications carry the diagrams the plugins draw, as images.
    let renderer = backend.renderer.borrow().clone();
    let panel =
        cx.new(|cx| SharingPanel::new(backend, workspace, resource, cx).with_renderer(renderer));
    this.extra.sharing = Some(panel.clone());
    panel
}

/// Opens sharing the open document, in the popover under its share button.
pub fn open_sharing<T: Transport>(this: &mut Bench<T>, _: &mut Window, cx: &mut Context<Bench<T>>) {
    let Some(document) = open_document(this, cx) else {
        return;
    };
    this.open_share(document, cx);
}

/// The workspace and resource of the open document.
fn open_document<T: Transport>(
    this: &Bench<T>,
    cx: &App,
) -> Option<(crate::shared::ItemId, crate::shared::ItemId)> {
    let editor = this.editor.as_ref()?.read(cx);
    Some((editor.workspace(), editor.resource()))
}

/// The account panel, made once: devices and adding a device.
fn devices_entity<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Entity<AccountPanel<WebBackend<T>>> {
    if this.extra.devices.is_none() {
        let backend = this.backend.clone();
        let panel = cx.new(|cx| AccountPanel::new(backend, window, cx));
        let subscription = cx.subscribe_in(&panel, window, |_, _, event, window, cx| {
            window.close_dialog(cx);
            match event {
                AccountEvent::SignedOutEverywhere => {
                    cx.emit(crate::shared::workbench::WorkbenchEvent::SignedOut)
                }
                AccountEvent::ResetAccount(name) => cx.emit(
                    crate::shared::workbench::WorkbenchEvent::ResetAccount(name.clone()),
                ),
            }
        });
        this.subscriptions.push(subscription);
        this.extra.devices = Some(panel);
    }
    let panel = this.extra.devices.clone().expect("made above");
    panel.update(cx, |panel, cx| panel.refresh(cx));
    panel
}

/// Opens the account in the settings.
pub fn open_devices<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_settings(Some("account"), window, cx);
}

/// The trash of a workspace.
fn trash_entity<T: Transport>(
    this: &mut Bench<T>,
    workspace: crate::shared::ItemId,
    cx: &mut Context<Bench<T>>,
) -> Entity<TrashView<WebBackend<T>>> {
    let backend = this.backend.clone();
    let view = cx.new(|cx| TrashView::new(backend, workspace, cx));
    let subscription = cx.subscribe(&view, |this, _, event, cx| {
        let TrashEvent::Changed = event;
        this.refresh_lists(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.trash = Some(view.clone());
    view
}

/// Opens the selected workspace's dialog at its trash.
pub fn show_trash<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_workspace_dialog(Some("trash"), window, cx);
}

/// The guest display-name popover and Comments command for a share link.
pub fn guest_document_commands<T: Transport>(
    this: &Bench<T>,
    cx: &mut Context<Bench<T>>,
) -> Vec<AnyElement> {
    let mut commands = Vec::new();
    if let (Some(guest), Some(name_input)) = (this.backend.guest(), this.extra.guest_name.clone()) {
        let level_text = if guest.revoked {
            tr("guest.turned_off")
        } else {
            match guest.level {
                refmd_web_api::ShareLevel::View => tr("guest.view_only"),
                refmd_web_api::ShareLevel::Comment => tr("guest.can_comment"),
                refmd_web_api::ShareLevel::Edit => tr("guest.can_edit"),
            }
        };
        let display_name = guest.display_name.clone().unwrap_or_default();
        let trigger = Button::new("guest-name-trigger")
            .ghost()
            .small()
            .icon(gpui_kit::component::Icon::new(
                gpui_kit::assets::IconName::User,
            ))
            .when(!display_name.is_empty(), |btn| btn.label(display_name))
            .tooltip(tr("guest.your_name"))
            .accessibility_label(tr("guest.your_name"));
        commands.push(
            Popover::new("guest-name-popover")
                .anchor(Anchor::TopRight)
                .trigger(trigger)
                .content(move |_, _, cx| {
                    v_flex()
                        .w(rems(15.))
                        .gap_2()
                        .child(
                            Label::new(level_text.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(Input::new(&name_input).small())
                })
                .into_any_element(),
        );
    }
    if this.editor.is_some() {
        commands.push(comments_toggle_button(this, cx));
    }
    commands
}

fn comments_toggle_button<T: Transport>(this: &Bench<T>, cx: &mut Context<Bench<T>>) -> AnyElement {
    let comments = this.comments_shown();
    Button::new("toggle-comments")
        .small()
        .ghost()
        .icon(gpui_kit::component::Icon::new(
            gpui_kit::assets::IconName::MessageSquare,
        ))
        .tooltip(tr("comments.title"))
        .accessibility_label(tr("comments.title"))
        .selected(comments)
        .toggled(comments)
        .on_click(cx.listener(|this, _, window, cx| this.toggle_comments(window, cx)))
        .into_any_element()
}

/// The Share and Comments commands for the open document, in its pane's
/// header.
pub fn document_commands<T: Transport>(
    this: &Bench<T>,
    cx: &mut Context<Bench<T>>,
) -> Vec<AnyElement> {
    if this.editor.is_none() {
        return Vec::new();
    }
    let Some(document) = open_document(this, cx) else {
        return Vec::new();
    };
    vec![
        this.share_popover(
            document,
            Button::new("share-document")
                .small()
                .ghost()
                .icon(gpui_kit::component::Icon::new(
                    gpui_kit::assets::IconName::Share2,
                ))
                .tooltip(tr("tree.share"))
                .accessibility_label(tr("tree.share")),
            Anchor::TopRight,
            cx,
        ),
        comments_toggle_button(this, cx),
    ]
}

/// The document menu's commands on the web, as on the desktop: the
/// document's tags and links, attaching a file, its history, moving it, and
/// moving it to the trash; only its history where it may not be changed.
pub fn document_menu<T: Transport>(
    this: &WeakEntity<Bench<T>>,
    menu: PopupMenu,
    editable: bool,
) -> PopupMenu {
    let item = |label: SharedString,
                action: fn(&mut Bench<T>, &mut Window, &mut Context<Bench<T>>)| {
        let this = this.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            this.update(cx, |this, cx| action(this, window, cx)).ok();
        })
    };
    let history = item(tr("history.menu"), open_history);
    let export = item(
        tr("transfer.export_doc_menu"),
        crate::shared::transfer::confirm_export_document,
    );
    if !editable {
        return menu.item(history).item(export);
    }
    menu.item(item(tr("tags.menu"), crate::shared::tags::open_details))
        .item(item(tr("tree.attach_menu"), attach_file))
        .item(history)
        .item(export)
        .separator()
        .item(item(
            tr("tree.move_menu"),
            crate::shared::moving::choose_move_target,
        ))
        .item(item(
            tr("tree.move_to_trash"),
            crate::shared::moving::trash_target,
        ))
}

/// Lets the user pick a file and attaches it to the open document at the
/// cursor.
pub fn attach_file<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(editor) = this.editor.clone() else {
        return;
    };
    let (workspace, resource) = {
        let editor = editor.read(cx);
        (editor.workspace(), editor.resource())
    };
    let reply = this.backend.attach_file(workspace, resource);
    cx.spawn_in(window, async move |_, cx| {
        let result = reply.await;
        cx.update(|window, cx| match result {
            Ok(Some(link)) => {
                editor.update(cx, |editor, cx| {
                    editor.insert_attachment_link(&link, window, cx)
                });
            }
            Ok(None) => {}
            Err(error) => crate::shared::workbench::notify(window, error, cx),
        })
        .ok();
    })
    .detach();
}

/// The history panel of a document.
fn history_entity<T: Transport>(
    this: &mut Bench<T>,
    (workspace, resource): (crate::shared::ItemId, crate::shared::ItemId),
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Entity<HistoryPanel<WebBackend<T>>> {
    this.save_editor(cx);
    let backend = this.backend.clone();
    let panel = cx.new(|cx| HistoryPanel::new(backend, workspace, resource, cx));
    let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
        let HistoryEvent::Restored = event;
        if let Some(editor) = &this.editor {
            editor.update(cx, |editor, cx| editor.refresh(window, cx));
        }
        window.close_dialog(cx);
    });
    this.subscriptions.push(subscription);
    this.extra.history = Some(panel.clone());
    panel
}

/// Opens the open document's history in a dialog of its own.
pub fn open_history<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    let Some(document) = open_document(this, cx) else {
        return;
    };
    let title = this
        .documents
        .iter()
        .find(|item| item.resource == document.1)
        .map(|item| crate::shared::text::display_title(&item.title))
        .unwrap_or_default();
    let panel = history_entity(this, document, window, cx);
    crate::shared::theme_parts::open_panel_dialog(
        crate::i18n::tr_with("history.of", &[("title", &title)]),
        panel.into(),
        window,
        cx,
    );
}

/// The choice of the interface's language: the browser's, or one of the
/// interface's.
pub fn language_choice(store: super::LanguageStore) -> AnyElement {
    LanguageChoice { store }.into_any_element()
}

#[derive(IntoElement)]
struct LanguageChoice {
    store: super::LanguageStore,
}

impl RenderOnce for LanguageChoice {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let store = self.store;
        crate::shared::workbench::language_menu((store.chosen)(), move |choice, _, cx| {
            (store.choose)(choice, cx);
            cx.refresh_windows();
        })
    }
}

/// The web client's pages of the settings: the account, the language and
/// appearance, and the plugins, where the browser runs them.
pub fn settings_pages<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Vec<SettingsPage> {
    use gpui_kit::assets::IconName as Lucide;
    use gpui_kit::component::Icon;
    let account = devices_entity(this, window, cx);
    let mut pages = vec![
        SettingsPage::view(
            "account",
            Icon::new(Lucide::CircleUser),
            tr("account.title"),
            account,
        )
        .protected(),
    ];
    let appearance = cx.new(crate::shared::appearance_view::AppearancePanel::new);
    let store = this.backend.language.get();
    pages.push(SettingsPage::new(
        "appearance",
        Icon::new(Lucide::Palette),
        tr("settings.appearance"),
        move |_, cx| {
            v_flex()
                .gap_4()
                .when_some(store, |this, store| {
                    this.child(crate::shared::settings_view::setting_row(
                        tr("language.label"),
                        Some(tr("settings.language_hint")),
                        language_choice(store),
                        cx,
                    ))
                })
                .child(appearance.clone())
                .into_any_element()
        },
    ));
    if let Some(plugins) = plugins_entity(this, window, cx) {
        pages.push(
            SettingsPage::view(
                "plugins",
                Icon::new(Lucide::Puzzle),
                tr("plugins.personal_title"),
                plugins,
            )
            .protected(),
        );
    }
    pages
}

/// Opens the language and appearance in the settings.
pub fn open_language<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_settings(Some("appearance"), window, cx);
}

/// The plugins panel, made once, where the browser runs plugins.
fn plugins_entity<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) -> Option<Entity<crate::shared::plugins::panel::PluginsPanel>> {
    use crate::shared::plugins::panel::PluginsPanel;
    if this.extra.plugins.is_none() {
        let admin = this.backend.plugin_admin()?;
        let panel = cx.new(|cx| PluginsPanel::new(admin, window, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            this.handle_plugins_event(event, window, cx);
        });
        this.subscriptions.push(subscription);
        this.extra.plugins = Some(panel);
    }
    let panel = this.extra.plugins.clone()?;
    this.sync_plugins_panel(&panel, window, cx);
    Some(panel)
}

/// Opens the plugins in the settings: the installed plugins, what each may
/// do, and installing plugins from files and addresses.
pub fn open_plugins<T: Transport>(
    this: &mut Bench<T>,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    this.open_settings(Some("plugins"), window, cx);
}

/// Downloads and offers to install a shared third-party plugin verified against
/// its expected SHA-384 `hash`.
pub fn install_shared_plugin<T: Transport>(
    this: &mut Bench<T>,
    url: String,
    hash: String,
    window: &mut Window,
    cx: &mut Context<Bench<T>>,
) {
    if let Some(panel) = plugins_entity(this, window, cx) {
        let expected = (!hash.is_empty()).then_some(hash);
        panel.update(cx, |panel, cx| {
            panel.download_checked(&url, expected, window, cx);
        });
    }
}

/// Refreshes the open panels after a change.
pub fn changed<T: Transport>(
    this: &mut Bench<T>,
    event: &crate::shared::model::BackendEvent,
    cx: &mut Context<Bench<T>>,
) {
    let crate::shared::model::BackendEvent::Changed {
        workspaces,
        documents,
        account,
    } = event
    else {
        return;
    };
    if !workspaces.is_empty() {
        if let Some(panel) = &this.extra.members {
            panel.update(cx, |panel, cx| panel.refresh(cx));
        }
        if let Some(panel) = &this.extra.sharing {
            panel.update(cx, |panel, cx| panel.refresh(cx));
        }
        if let Some(view) = &this.extra.trash {
            view.update(cx, |view, cx| view.refresh(cx));
        }
    }
    if *account && let Some(panel) = &this.extra.devices {
        panel.update(cx, |panel, cx| panel.refresh(cx));
    }
    if (!workspaces.is_empty() || !documents.is_empty())
        && let Some(view) = this.comments_view().cloned()
    {
        // Debounce comment reloads on live document edits so they don't contend
        // with incoming CRDT text updates on the single-threaded engine worker.
        if workspaces.is_empty() && !*account {
            view.update(cx, |view, cx| view.refresh_later(cx));
        } else {
            view.update(cx, |view, cx| view.refresh(cx));
        }
    }
}
