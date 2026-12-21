//! The shared notifications sheet (F-SHARE-5) used by both Desktop and Web:
//! mentions, replies, shares, and security events, newest first, with unread
//! indicators and keyboard/screen-reader accessibility.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_model::NotificationItem;

use crate::i18n::{tr, tr_with};
use crate::shared::ItemId;
use crate::shared::backend::settle;
use crate::shared::manage::Manage;
use crate::shared::text::format_time;
use crate::shared::theme_parts::{Themed as _, panel_chain};
use crate::shared::workbench::{Hooks, Workbench};

pub enum NotificationsEvent {
    /// Go to what a notification is about.
    Open(NotificationItem),
}

pub struct NotificationsPanel<B: Manage> {
    backend: Rc<B>,
    items: Vec<NotificationItem>,
    seen_ids: std::collections::BTreeSet<String>,
    initialized: bool,
}

impl<B: Manage> EventEmitter<NotificationsEvent> for NotificationsPanel<B> {}

impl<B: Manage> NotificationsPanel<B> {
    pub fn new(backend: Rc<B>, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            backend,
            items: Vec::new(),
            seen_ids: std::collections::BTreeSet::new(),
            initialized: false,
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
                if this.initialized {
                    for item in &items {
                        if !item.read && this.seen_ids.insert(item.id.clone()) {
                            let body = describe_notification(item);
                            #[cfg(not(target_arch = "wasm32"))]
                            crate::desktop::notifications::send_os_notification("RefMD", &body);
                            #[cfg(target_arch = "wasm32")]
                            crate::web::notifications::send_browser_notification("RefMD", &body);
                        }
                    }
                } else {
                    for item in &items {
                        this.seen_ids.insert(item.id.clone());
                    }
                    this.initialized = true;
                }
                this.items = items;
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
        });
    }

    fn open(&mut self, item: NotificationItem, cx: &mut Context<Self>) {
        let reply = self.backend.mark_notifications_read(vec![item.id.clone()]);
        settle(self, cx, reply, |this, _, cx| {
            this.refresh(cx);
        });
        cx.emit(NotificationsEvent::Open(item));
    }

    /// The sentence that says what happened.
    #[cfg(test)]
    pub fn describe(&self, item: &NotificationItem) -> String {
        describe_notification(item)
    }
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
        let unread = self.items.iter().filter(|item| !item.read).count();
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
                        Label::new(match unread {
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
                            .when(cfg!(target_arch = "wasm32"), |this| {
                                this.child(
                                    Button::new("enable-web-push")
                                        .ghost()
                                        .small()
                                        .label(tr("notifications.enable_push"))
                                        .on_click(|_, _, _| {
                                            #[cfg(target_arch = "wasm32")]
                                            crate::web::notifications::enable_web_push();
                                        }),
                                )
                            })
                            .when(unread > 0, |this| {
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
            .when(items.is_empty(), |this| {
                this.child(
                    Label::new(tr("notifications.empty"))
                        .text_sm()
                        .text_color(muted),
                )
            })
            .children(items.into_iter().enumerate().map(|(index, item)| {
                let security = item.workspace.is_none();
                let description = describe_notification(&item);
                let opened = item.clone();
                let unread = !item.read;
                let has_excerpt = !item.excerpt.is_empty() && !security && item.has_comment;
                // A list of rows rather than boxes: a dot marks the unread,
                // which also read in the semibold weight, and each row's
                // command sits beside what it opens.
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
                    .border_color(cx.theme().border)
                    .child(div().w_2().pt(px(7.)).flex_none().when(unread, |this| {
                        this.child(div().size_2().rounded_full().bg(cx.theme().primary))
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
/// (workspace/document + comments, or account settings for security alerts).
pub fn open_notifications_dialog<B: Manage + Hooks>(
    this: &mut Workbench<B>,
    on_open: impl Fn(&mut Workbench<B>) + 'static,
    on_account: impl Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>) + 'static,
    window: &mut Window,
    cx: &mut Context<Workbench<B>>,
) -> Entity<NotificationsPanel<B>> {
    let backend = this.backend.clone();
    let panel = cx.new(|cx| NotificationsPanel::new(backend, cx));
    let subscription = cx.subscribe_in(&panel, window, move |this, _, event, window, cx| {
        let NotificationsEvent::Open(item) = event;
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
            // The workspace is gone; the notice is all there is.
            _ if matches!(
                item.kind.as_str(),
                "removed_from_workspace" | "workspace_deleted"
            ) => {}
            _ => on_account(this, window, cx),
        }
    });
    this.replace_subscription("notifications", subscription);
    crate::shared::theme_parts::open_panel_dialog(
        tr("notifications.title"),
        panel.clone().into(),
        window,
        cx,
    );
    panel
}
