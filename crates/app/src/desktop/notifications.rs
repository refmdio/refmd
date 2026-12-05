//! The notifications sheet (F-SHARE-5): mentions, replies, shares, and
//! security events, newest first, with unread ones marked; opening one goes
//! to what it is about.

use crate::shared::theme_parts::{Themed as _, panel_chain};
use crate::shared::theme_parts::{dialog_sheet, focus_sheet, sheet_part};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::{Id, NotificationItem, NotificationKind};

use super::backend::Backend;
use super::workbench::Workbench;
use crate::i18n::{tr, tr_with};
use crate::shared::ItemId;
use crate::shared::text::format_time;

pub enum NotificationsEvent {
    /// Go to what a notification is about.
    Open(NotificationItem),
}

pub struct NotificationsPanel {
    backend: Rc<Backend>,
    items: Vec<NotificationItem>,
}

impl EventEmitter<NotificationsEvent> for NotificationsPanel {}

impl NotificationsPanel {
    pub fn new(backend: Rc<Backend>, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            backend,
            items: Vec::new(),
        };
        panel.refresh(cx);
        panel
    }

    pub fn items(&self) -> &[NotificationItem] {
        &self.items
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.items = self.backend.engine().notifications().unwrap_or_default();
        cx.notify();
    }

    fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .items
            .iter()
            .filter(|item| !item.read)
            .map(|item| item.id.clone())
            .collect();
        let _ = self.backend.engine().mark_notifications_read(&ids);
        self.refresh(cx);
    }

    fn open(&mut self, item: NotificationItem, cx: &mut Context<Self>) {
        let _ = self
            .backend
            .engine()
            .mark_notifications_read(std::slice::from_ref(&item.id));
        self.refresh(cx);
        cx.emit(NotificationsEvent::Open(item));
    }

    /// Who a notification is from, or about.
    fn who(&self, account: Option<Id>) -> String {
        let Some(account) = account else {
            return tr("notifications.a_guest").to_string();
        };
        let engine = self.backend.engine();
        if engine.account().ok().flatten() == Some(account) {
            return tr("common.you").to_string();
        }
        engine.member_email(account).unwrap_or_else(|| {
            let short = crate::shared::text::short_id(&account.0);
            tr_with("common.account_named", &[("short", &short)]).to_string()
        })
    }

    /// The title of the document or name of the workspace a notification is
    /// about.
    fn subject(&self, item: &NotificationItem) -> String {
        let engine = self.backend.engine();
        let (Some(workspace), Some(resource)) = (item.workspace, item.resource) else {
            return String::new();
        };
        if resource == workspace {
            return engine
                .workspace_name(workspace)
                .unwrap_or_else(|| item.excerpt.clone());
        }
        engine
            .documents(workspace)
            .ok()
            .and_then(|documents| {
                documents
                    .into_iter()
                    .find(|document| document.resource == resource)
            })
            .map(|document| crate::shared::text::display_title(&document.title))
            .unwrap_or_else(|| tr("notifications.a_document").to_string())
    }

    fn is_own(&self, account: Option<Id>) -> bool {
        account.is_some() && self.backend.engine().account().ok().flatten() == account
    }

    /// The sentence that says what happened.
    pub fn describe(&self, item: &NotificationItem) -> String {
        let who = self.who(item.account);
        match item.kind {
            NotificationKind::Mention => tr_with(
                "notifications.mention",
                &[("who", &who), ("subject", &self.subject(item))],
            )
            .to_string(),
            NotificationKind::Reply => tr_with(
                "notifications.reply",
                &[("who", &who), ("subject", &self.subject(item))],
            )
            .to_string(),
            NotificationKind::Share => tr_with(
                "notifications.share",
                &[("who", &who), ("subject", &self.subject(item))],
            )
            .to_string(),
            NotificationKind::DeviceAdded => tr("notifications.device_added").to_string(),
            NotificationKind::DeviceRemoved => tr("notifications.device_removed").to_string(),
            NotificationKind::KeysReplaced if self.is_own(item.account) => {
                tr("notifications.own_keys_replaced").to_string()
            }
            NotificationKind::KeysReplaced => {
                tr_with("notifications.keys_replaced", &[("who", &who)]).to_string()
            }
            NotificationKind::RemovedFromWorkspace if item.excerpt.is_empty() => {
                tr("notifications.removed_from_unnamed").to_string()
            }
            NotificationKind::RemovedFromWorkspace => tr_with(
                "notifications.removed_from_workspace",
                &[("name", &item.excerpt)],
            )
            .to_string(),
        }
    }
}

impl Render for NotificationsPanel {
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
                    .when(unread > 0, |this| {
                        this.child(
                            Button::new("mark-all-read")
                                .ghost()
                                .small()
                                .label(tr("notifications.mark_all"))
                                .on_click(cx.listener(|this, _, _, cx| this.mark_all_read(cx))),
                        )
                    }),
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
                let description = self.describe(&item);
                let opened = item.clone();
                let unread = !item.read;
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
                            .when(
                                !item.excerpt.is_empty() && !security && item.comment.is_some(),
                                |this| {
                                    this.child(
                                        Label::new(format!("“{}”", item.excerpt))
                                            .text_sm()
                                            .text_color(muted),
                                    )
                                },
                            )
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

impl Workbench {
    /// The number of unread notifications, read again at most every few
    /// seconds, since opening notifications takes work.
    pub fn unread_notifications(&self) -> usize {
        let (checked, count) = self.extra.unread.get();
        if checked.is_some_and(|checked| checked.elapsed() < std::time::Duration::from_secs(5)) {
            return count;
        }
        let count = self
            .backend
            .engine()
            .notifications()
            .map(|items| items.iter().filter(|item| !item.read).count())
            .unwrap_or(0);
        self.extra
            .unread
            .set((Some(std::time::Instant::now()), count));
        count
    }

    /// Opens the notifications sheet, and returns its panel.
    pub fn open_notifications(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<NotificationsPanel> {
        let backend = self.backend.clone();
        let panel = cx.new(|cx| NotificationsPanel::new(backend, cx));
        let subscription = cx.subscribe_in(&panel, window, |this, _, event, window, cx| {
            let NotificationsEvent::Open(item) = event;
            this.extra.unread.set((None, 0));
            window.close_sheet(cx);
            match (item.workspace, item.resource) {
                (Some(workspace), Some(resource)) => {
                    this.select_workspace(ItemId::from(workspace), cx);
                    if resource != workspace {
                        let resource = ItemId::from(resource);
                        // The documents of the workspace, then the document
                        // with its comments.
                        cx.spawn_in(window, async move |this, cx| {
                            this.update_in(cx, |this, window, cx| {
                                this.open_document(resource, window, cx);
                                if this.comments_panel().is_none() {
                                    this.toggle_comments(window, cx);
                                }
                            })
                            .ok();
                        })
                        .detach();
                    }
                }
                // The workspace is gone; the notice is all there is.
                _ if item.kind == NotificationKind::RemovedFromWorkspace => {}
                _ => this.open_account(window, cx),
            }
        });
        self.subscriptions.push(subscription);
        self.extra.unread.set((None, 0));
        let sheet_panel = panel.clone();
        // The sheet is a dialog named by its title, and takes focus.
        let sheet_focus = cx.focus_handle();
        let content_focus = sheet_focus.clone();
        window.open_sheet(
            cx,
            sheet_part(move |sheet, _, _| {
                dialog_sheet(
                    sheet,
                    tr("notifications.title"),
                    px(420.),
                    &content_focus,
                    sheet_panel.clone(),
                )
            }),
        );
        focus_sheet(&sheet_focus, window, cx);
        panel
    }
}
