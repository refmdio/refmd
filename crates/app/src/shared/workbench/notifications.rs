//! The shared notifications sheet (F-SHARE-5) used by both Desktop and Web:
//! incoming workspace invitations, mentions, replies, shares, and security
//! events, newest first, with unread indicators and keyboard/screen-reader
//! accessibility.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_model::{FederatedInviteItem, NotificationItem, ReceivedInvitationItem};

use crate::i18n::{tr, tr_with};
use crate::shared::ItemId;
use crate::shared::backend::settle;
use crate::shared::manage::Manage;
use crate::shared::model::WorkspaceItem;
use crate::shared::text::format_time;
use crate::shared::theme_parts::{Themed as _, panel_chain};
use crate::shared::workbench::{Hooks, Workbench, notify, workspace_display_name};

pub enum NotificationsEvent {
    /// Go to what a notification is about.
    Open(NotificationItem),
    /// Read state or pending invitations changed inside the panel.
    Changed,
    /// A federated Stage-1 workspace invitation was accepted.
    AcceptedWorkspace(ItemId),
}

pub struct NotificationsPanel<B: Manage> {
    backend: Rc<B>,
    workspaces: Vec<WorkspaceItem>,
    items: Vec<NotificationItem>,
    federated_invites: Vec<FederatedInviteItem>,
    received_invitations: Vec<ReceivedInvitationItem>,
    waiting_invitations: u32,
    busy_invitation: Option<String>,
    invitation_error: Option<SharedString>,
}

impl<B: Manage> EventEmitter<NotificationsEvent> for NotificationsPanel<B> {}

impl<B: Manage> NotificationsPanel<B> {
    pub fn new(backend: Rc<B>, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            backend,
            workspaces: Vec::new(),
            items: Vec::new(),
            federated_invites: Vec::new(),
            received_invitations: Vec::new(),
            waiting_invitations: 0,
            busy_invitation: None,
            invitation_error: None,
        };
        panel.refresh(cx);
        panel
    }

    #[cfg(test)]
    pub fn items(&self) -> &[NotificationItem] {
        &self.items
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.notifications();
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(items) = result {
                this.items = items;
                cx.notify();
            }
        });
        let ws_reply = self.backend.workspaces();
        settle(self, cx, ws_reply, |this, result, cx| {
            if let Ok(workspaces) = result {
                this.workspaces = workspaces;
                cx.notify();
            }
        });
        let waiting = self.backend.waiting_invitations();
        let federated = self.backend.federated_invites();
        let received = self.backend.received_invitations();
        let combined = Box::pin(async move {
            let (w, f, r) = futures::future::join3(waiting, federated, received).await;
            Ok((w.unwrap_or(0), f.unwrap_or_default(), r.unwrap_or_default()))
        });
        settle(self, cx, combined, |this, result, cx| {
            if let Ok((waiting_invitations, federated_invites, received_invitations)) = result {
                this.waiting_invitations = waiting_invitations;
                this.federated_invites = federated_invites;
                this.received_invitations = received_invitations;
                cx.notify();
            }
        });
    }

    fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .items
            .iter()
            .filter(|item| !item.read)
            .map(|item| item.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let reply = self.backend.mark_notifications_read(ids);
        settle(self, cx, reply, |this, _, cx| {
            this.refresh(cx);
            cx.emit(NotificationsEvent::Changed);
        });
    }

    fn open(&mut self, item: NotificationItem, cx: &mut Context<Self>) {
        let reply = self.backend.mark_notifications_read(vec![item.id.clone()]);
        settle(self, cx, reply, |this, _, cx| {
            this.refresh(cx);
            cx.emit(NotificationsEvent::Changed);
        });
        cx.emit(NotificationsEvent::Open(item));
    }

    fn accept_federated(&mut self, id: String, invite: String, cx: &mut Context<Self>) {
        if self.busy_invitation.is_some() || !self.backend.connected() {
            return;
        }
        self.busy_invitation = Some(id.clone());
        self.invitation_error = None;
        cx.notify();
        let reply = self.backend.accept_federated_invite(id.clone(), invite);
        settle(self, cx, reply, move |this, result, cx| {
            this.busy_invitation = None;
            match result {
                Ok(workspace) => {
                    this.federated_invites.retain(|inv| inv.id != id);
                    this.refresh(cx);
                    cx.emit(NotificationsEvent::AcceptedWorkspace(workspace));
                }
                Err(error) => {
                    this.invitation_error = Some(error.into());
                    cx.notify();
                }
            }
        });
    }

    fn decline_federated(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy_invitation.is_some() || !self.backend.connected() {
            return;
        }
        self.busy_invitation = Some(id.clone());
        self.invitation_error = None;
        cx.notify();
        let reply = self.backend.decline_federated_invite(id.clone());
        settle(self, cx, reply, move |this, result, cx| {
            this.busy_invitation = None;
            match result {
                Ok(()) => {
                    this.federated_invites.retain(|inv| inv.id != id);
                    this.refresh(cx);
                    cx.emit(NotificationsEvent::Changed);
                }
                Err(error) => {
                    this.invitation_error = Some(error.into());
                    cx.notify();
                }
            }
        });
    }

    fn decline_received(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy_invitation.is_some() || !self.backend.connected() {
            return;
        }
        self.busy_invitation = Some(id.clone());
        self.invitation_error = None;
        cx.notify();
        let reply = self.backend.decline_invitation(id.clone());
        settle(self, cx, reply, move |this, result, cx| {
            this.busy_invitation = None;
            match result {
                Ok(()) => {
                    this.received_invitations.retain(|inv| inv.id != id);
                    this.waiting_invitations = this.waiting_invitations.saturating_sub(1);
                    this.refresh(cx);
                    cx.emit(NotificationsEvent::Changed);
                }
                Err(error) => {
                    this.invitation_error = Some(error.into());
                    cx.notify();
                }
            }
        });
    }

    /// The sentence that says what happened.
    #[cfg(test)]
    pub fn describe(&self, item: &NotificationItem) -> String {
        describe_notification(item)
    }
}

/// Resolves a human-readable workspace label for an incoming invitation.
pub fn invitation_workspace_label(
    workspace_b64: &str,
    preview_name: Option<&str>,
    workspaces: &[WorkspaceItem],
) -> String {
    if let Some(name) = preview_name.map(str::trim).filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    if let Some(id) = ItemId::decode(workspace_b64) {
        if let Some(found) = workspaces.iter().find(|ws| ws.workspace == id) {
            return workspace_display_name(found, workspaces).to_string();
        }
        let short = crate::shared::text::short_id(&id.0);
        return tr_with("invitations.unnamed_workspace", &[("short", &short)]).to_string();
    }
    let short: String = workspace_b64.chars().take(8).collect();
    tr_with("invitations.unnamed_workspace", &[("short", &short)]).to_string()
}

/// Formats a pending federated Stage-1 invitation into a localized sentence.
pub fn describe_federated_invite(
    inv: &FederatedInviteItem,
    workspaces: &[WorkspaceItem],
) -> String {
    let workspace =
        invitation_workspace_label(&inv.workspace, inv.preview_name.as_deref(), workspaces);
    tr_with(
        "notifications.federated_invite",
        &[("workspace", &workspace), ("server", &inv.inviter_server)],
    )
    .to_string()
}

/// Formats a pending received email invitation into a localized sentence.
pub fn describe_received_invitation(
    inv: &ReceivedInvitationItem,
    workspaces: &[WorkspaceItem],
) -> String {
    let workspace = invitation_workspace_label(&inv.workspace, None, workspaces);
    tr_with(
        "notifications.workspace_invite",
        &[("workspace", &workspace)],
    )
    .to_string()
}

/// Formats a notification item into a localized human-readable sentence.
pub fn describe_notification(item: &NotificationItem) -> String {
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

impl<B: Manage> Render for NotificationsPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let border = cx.theme().border;
        let danger = cx.theme().danger;
        let connected = self.backend.connected();
        let busy = self.busy_invitation.is_some();

        let unread_items = self.items.iter().filter(|item| !item.read).count();
        let pending_invites = self.federated_invites.len()
            + self
                .received_invitations
                .len()
                .max(self.waiting_invitations as usize);
        let total_unread = unread_items + pending_invites;

        let federated = self.federated_invites.clone();
        let received = self.received_invitations.clone();
        let show_waiting_fallback = received.is_empty() && self.waiting_invitations > 0;
        let items = self.items.clone();

        v_flex()
            .id("notifications-panel")
            .themed(&panel_chain(false), cx)
            .test_support()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        Label::new(match total_unread {
                            0 => tr("notifications.none_unread").to_string(),
                            count => crate::i18n::count("notifications.unread", count),
                        })
                        .text_sm()
                        .text_color(muted),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .when(self.backend.supports_web_push(), |this| {
                                this.child(
                                    Button::new("enable-web-push")
                                        .ghost()
                                        .small()
                                        .label(tr("notifications.enable_push"))
                                        .on_click(cx.listener(|this, _, _, _| {
                                            this.backend.enable_web_push();
                                        })),
                                )
                            })
                            .when(unread_items > 0, |this| {
                                this.child(
                                    Button::new("mark-all-read")
                                        .ghost()
                                        .small()
                                        .label(tr("notifications.mark_all"))
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.mark_all_read(cx)),
                                        ),
                                )
                            }),
                    ),
            )
            .when_some(self.invitation_error.clone(), |this, error| {
                this.child(Label::new(error).text_xs().text_color(danger))
            })
            .when(items.is_empty() && pending_invites == 0, |this| {
                this.child(
                    Label::new(tr("notifications.empty"))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .children(federated.into_iter().map(|inv| {
                let description = describe_federated_invite(&inv, &self.workspaces);
                let date = inv.received_at.get(..10).unwrap_or(&inv.received_at);
                let subtitle = format!(
                    "{} · {date}",
                    tr_with(
                        "invitations.from_server",
                        &[("server", &inv.inviter_server)]
                    )
                );
                let id_accept = inv.id.clone();
                let id_decline = inv.id.clone();
                let raw_invite = inv.invite.clone();
                let row_id =
                    ElementId::Name(format!("notification-federated-invite-{}", inv.id).into());
                let accept_id =
                    ElementId::Name(format!("notification-accept-invite-{}", inv.id).into());
                let decline_id =
                    ElementId::Name(format!("notification-decline-invite-{}", inv.id).into());
                h_flex()
                    .id(row_id)
                    .role(Role::Group)
                    .aria_label(tr_with(
                        "notifications.unread_named",
                        &[("text", &description)],
                    ))
                    .gap_2()
                    .py_2()
                    .items_start()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .w_2()
                            .pt(px(7.))
                            .flex_none()
                            .child(div().size_2().rounded_full().bg(primary)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                Label::new(description)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(Label::new(subtitle).text_xs().text_color(muted)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new(accept_id)
                                    .primary()
                                    .small()
                                    .label(tr("invitations.accept"))
                                    .disabled(!connected || busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.accept_federated(
                                            id_accept.clone(),
                                            raw_invite.clone(),
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new(decline_id)
                                    .ghost()
                                    .small()
                                    .label(tr("invitations.decline"))
                                    .disabled(!connected || busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decline_federated(id_decline.clone(), cx)
                                    })),
                            ),
                    )
            }))
            .children(received.into_iter().map(|inv| {
                let description = describe_received_invitation(&inv, &self.workspaces);
                let date = inv.inserted_at.get(..10).unwrap_or(&inv.inserted_at);
                let status = if inv.accepted {
                    tr("invitations.waiting_for_member")
                } else {
                    tr("invitations.pending")
                };
                let subtitle = format!("{status} · {date}");
                let id_decline = inv.id.clone();
                let row_id =
                    ElementId::Name(format!("notification-received-invite-{}", inv.id).into());
                let decline_id =
                    ElementId::Name(format!("notification-decline-email-invite-{}", inv.id).into());
                h_flex()
                    .id(row_id)
                    .role(Role::Group)
                    .aria_label(tr_with(
                        "notifications.unread_named",
                        &[("text", &description)],
                    ))
                    .gap_2()
                    .py_2()
                    .items_start()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .w_2()
                            .pt(px(7.))
                            .flex_none()
                            .child(div().size_2().rounded_full().bg(primary)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                Label::new(description)
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(Label::new(subtitle).text_xs().text_color(muted)),
                    )
                    .child(
                        Button::new(decline_id)
                            .ghost()
                            .small()
                            .label(tr("invitations.decline"))
                            .disabled(!connected || busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.decline_received(id_decline.clone(), cx)
                            })),
                    )
            }))
            .when(show_waiting_fallback, |this| {
                let summary = crate::i18n::count(
                    "notifications.invitations_waiting",
                    self.waiting_invitations as usize,
                );
                this.child(
                    h_flex()
                        .id("notification-waiting-invitations")
                        .role(Role::Group)
                        .aria_label(tr_with("notifications.unread_named", &[("text", &summary)]))
                        .gap_2()
                        .py_2()
                        .items_start()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .w_2()
                                .pt(px(7.))
                                .flex_none()
                                .child(div().size_2().rounded_full().bg(primary)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    Label::new(summary)
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD),
                                )
                                .child(
                                    Label::new(tr("workbench.invited_hint"))
                                        .text_xs()
                                        .text_color(muted),
                                ),
                        ),
                )
            })
            .children(items.into_iter().enumerate().map(|(index, item)| {
                let security = item.workspace.is_none();
                let description = describe_notification(&item);
                let opened = item.clone();
                let unread = !item.read;
                let has_excerpt = !item.excerpt.is_empty() && !security && item.has_comment;
                h_flex()
                    .id(("notification", index))
                    .role(Role::Group)
                    .aria_label(if unread {
                        tr_with("notifications.unread_named", &[("text", &description)])
                    } else {
                        SharedString::from(description.clone())
                    })
                    .gap_2()
                    .py_2()
                    .items_start()
                    .border_b_1()
                    .border_color(border)
                    .child(div().w_2().pt(px(7.)).flex_none().when(unread, |this| {
                        this.child(div().size_2().rounded_full().bg(primary))
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                Label::new(description)
                                    .text_sm()
                                    .when(unread, |label| label.font_weight(FontWeight::SEMIBOLD)),
                            )
                            .when(has_excerpt, |this| {
                                this.child(
                                    Label::new(format!("“{}”", item.excerpt))
                                        .text_sm()
                                        .text_color(muted),
                                )
                            })
                            .when(security, |this| {
                                this.child(
                                    Label::new(tr("notifications.security_hint"))
                                        .text_xs()
                                        .text_color(muted),
                                )
                            })
                            .child(Label::new(format_time(item.at)).text_xs().text_color(muted)),
                    )
                    .child(
                        Button::new(("open-notification", index))
                            .ghost()
                            .small()
                            .label(if security {
                                tr("notifications.show_devices")
                            } else {
                                tr("common.open")
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open(opened.clone(), cx)),
                            ),
                    )
            }))
    }
}

/// Opens the notifications dialog on either Desktop or Web, wiring navigation
/// (workspace/document + comments, account settings for security alerts, and
/// live invitation accept/decline sync).
pub fn open_notifications_dialog<B: Manage + Hooks>(
    this: &mut Workbench<B>,
    on_open: impl Fn(&mut Workbench<B>) + 'static,
    on_account: impl Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>) + 'static,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) -> Entity<NotificationsPanel<B>> {
    let backend = this.backend.clone();
    let panel = cx.new(|cx| NotificationsPanel::new(backend, cx));
    this.notifications_panel = Some(panel.downgrade());
    this.refresh_notifications(cx);
    this.refresh_invitations(cx);
    let subscription = cx.subscribe_in(
        &panel,
        window,
        move |this, _, event, window, cx| match event {
            NotificationsEvent::Changed => {
                if let Some(account) = &this.panels.account {
                    account.update(cx, |p, _| p.mark_needs_refresh());
                }
                this.refresh_notifications(cx);
                this.refresh_invitations(cx);
            }
            NotificationsEvent::AcceptedWorkspace(workspace) => {
                let workspace = *workspace;
                window.close_dialog(cx);
                notify(window, tr("invitations.accepted"), cx);
                if let Some(account) = &this.panels.account {
                    account.update(cx, |p, _| p.mark_needs_refresh());
                }
                this.pending_accepted_workspace = Some(workspace);
                if this.workspaces.iter().any(|w| w.workspace == workspace) {
                    this.pending_accepted_workspace = None;
                    this.select_workspace_in(workspace, window, cx);
                }
                this.refresh_invitations(cx);
                this.refresh_lists(cx);
            }
            NotificationsEvent::Open(item) => {
                on_open(this);
                window.close_dialog(cx);
                let ws = item
                    .workspace
                    .as_deref()
                    .and_then(refmd_model::decode_id)
                    .map(ItemId);
                let res = item
                    .resource
                    .as_deref()
                    .and_then(refmd_model::decode_id)
                    .map(ItemId);
                match (ws, res) {
                    (Some(workspace), Some(resource)) => {
                        this.select_workspace_in(workspace, window, cx);
                        if resource != workspace {
                            let reply = this.backend.documents(workspace);
                            crate::shared::backend::settle_in(
                                this,
                                window,
                                cx,
                                reply,
                                move |this, result, window, cx| {
                                    if this.workspace != Some(workspace) {
                                        return;
                                    }
                                    if let Ok(documents) = result {
                                        this.documents = documents;
                                    }
                                    if this.documents.iter().any(|d| d.resource == resource) {
                                        this.open_document(resource, window, cx);
                                        this.show_comments(window, cx);
                                    }
                                },
                            );
                        }
                    }
                    _ if matches!(
                        item.kind.as_str(),
                        "removed_from_workspace" | "workspace_deleted"
                    ) => {}
                    _ => on_account(this, window, cx),
                }
            }
        },
    );
    this.replace_subscription("notifications", subscription);
    crate::shared::theme_parts::open_panel_dialog(
        tr("notifications.title"),
        panel.clone().into(),
        window,
        cx,
    );
    panel
}
