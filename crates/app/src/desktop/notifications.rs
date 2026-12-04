//! The notifications sheet (F-SHARE-5): mentions, replies, shares, and
//! security events, newest first, with unread ones marked; opening one goes
//! to what it is about.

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
            return "A guest".into();
        };
        let engine = self.backend.engine();
        if engine.account().ok().flatten() == Some(account) {
            return "You".into();
        }
        engine.member_email(account).unwrap_or_else(|| {
            let short: String = account.0[..3]
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect();
            format!("Account {short}")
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
            .unwrap_or_else(|| "a document".into())
    }

    /// The sentence that says what happened.
    pub fn describe(&self, item: &NotificationItem) -> String {
        let who = self.who(item.account);
        match item.kind {
            NotificationKind::Mention => format!("{who} mentioned you in {}", self.subject(item)),
            NotificationKind::Reply => format!("{who} replied in {}", self.subject(item)),
            NotificationKind::Share => format!("{who} added you to {}", self.subject(item)),
            NotificationKind::DeviceAdded => "A device was added to your account".into(),
            NotificationKind::DeviceRemoved => "A device was removed from your account".into(),
            NotificationKind::KeysReplaced if who == "You" => {
                "Your account's keys were replaced".into()
            }
            NotificationKind::KeysReplaced => format!("{who} replaced their account keys"),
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
            .test_support()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Label::new(match unread {
                            0 => "No unread notifications.".to_owned(),
                            1 => "1 unread notification".to_owned(),
                            count => format!("{count} unread notifications"),
                        })
                        .text_sm()
                        .text_color(muted),
                    )
                    .when(unread > 0, |this| {
                        this.child(
                            Button::new("mark-all-read")
                                .ghost()
                                .small()
                                .label("Mark All as Read")
                                .on_click(cx.listener(|this, _, _, cx| this.mark_all_read(cx))),
                        )
                    }),
            )
            .when(items.is_empty(), |this| {
                this.child(Label::new("Mentions, replies, shares, and changes to your account's devices appear here.").text_sm().text_color(muted))
            })
            .children(items.into_iter().enumerate().map(|(index, item)| {
                let security = item.workspace.is_none();
                let description = self.describe(&item);
                let opened = item.clone();
                v_flex()
                    .id(("notification", index))
                    .gap_1()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .when(!item.read, |this| this.bg(cx.theme().secondary))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(description)
                                        .text_sm()
                                        .when(!item.read, |label| {
                                            label.font_weight(FontWeight::SEMIBOLD)
                                        }),
                                ),
                            )
                            .child(
                                Label::new(format_time(item.at))
                                    .text_xs()
                                    .text_color(muted),
                            ),
                    )
                    .when(!item.excerpt.is_empty() && !security && item.comment.is_some(), |this| {
                        this.child(
                            Label::new(format!("“{}”", item.excerpt))
                                .text_sm()
                                .text_color(muted),
                        )
                    })
                    .when(security, |this| {
                        this.child(
                            Label::new("If you didn't expect this, check the devices in the account sheet.")
                                .text_xs()
                                .text_color(muted),
                        )
                    })
                    .child(
                        h_flex().justify_end().child(
                            Button::new(("open-notification", index))
                                .ghost()
                                .xsmall()
                                .label(if security { "Show Devices" } else { "Open" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open(opened.clone(), cx)
                                })),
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
                _ => this.open_account(window, cx),
            }
        });
        self.subscriptions.push(subscription);
        self.extra.unread.set((None, 0));
        let sheet_panel = panel.clone();
        window.open_sheet(cx, move |sheet, _, _| {
            sheet
                .title("Notifications")
                .size(px(420.))
                .child(sheet_panel.clone())
        });
        panel
    }
}
