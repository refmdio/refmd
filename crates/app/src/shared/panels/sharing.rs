//! Sharing a document or folder by link: creating links with a permission
//! level, copying their URLs, and revoking them; and publishing a document as
//! a plaintext web page (sync, sections 8.4 and 9).

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::backend::settle;
use crate::shared::manage::{LinkItem, Manage, ShareLevel};
use crate::shared::model::ItemId;

const LEVELS: [(ShareLevel, &str); 3] = [
    (ShareLevel::View, "share.can_view"),
    (ShareLevel::Comment, "share.can_comment"),
    (ShareLevel::Edit, "share.can_edit"),
];

pub struct SharingPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    links: Vec<LinkItem>,
    can_share: bool,
    level: usize,
    message: Option<(SharedString, bool)>,
    /// Whether this account may publish the document.
    can_publish: bool,
    /// The address of the publication made from this panel.
    published: Option<String>,
    publishing: bool,
}

impl<B: Manage> SharingPanel<B> {
    pub fn new(
        backend: Rc<B>,
        workspace: ItemId,
        resource: ItemId,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            backend,
            workspace,
            resource,
            links: Vec::new(),
            can_share: false,
            level: 0,
            message: None,
            can_publish: false,
            published: None,
            publishing: false,
        };
        panel.refresh(cx);
        panel
    }

    pub fn resource(&self) -> ItemId {
        self.resource
    }

    pub fn links(&self) -> &[LinkItem] {
        &self.links
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    pub fn published(&self) -> Option<&str> {
        self.published.as_deref()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let resource = self.resource;
        let reply = self.backend.share_links(self.workspace);
        settle(self, cx, reply, move |this, result, cx| {
            if let Ok(links) = result {
                this.links = links
                    .links
                    .into_iter()
                    .filter(|link| link.resource == resource)
                    .collect();
                this.can_share = links.can_share;
            }
            cx.notify();
        });
        let reply = self.backend.can_publish(self.workspace, self.resource);
        settle(self, cx, reply, |this, result, cx| {
            this.can_publish = result.unwrap_or(false);
            cx.notify();
        });
    }

    /// Publishes the document as a plaintext web page, or withdraws it.
    fn publish(&mut self, withdraw: bool, cx: &mut Context<Self>) {
        self.publishing = true;
        cx.notify();
        let (workspace, resource) = (self.workspace, self.resource);
        if withdraw {
            let reply = self.backend.withdraw_publication(workspace, resource);
            settle(self, cx, reply, |this, result, cx| {
                this.publishing = false;
                match result {
                    Ok(()) => {
                        this.message = Some((tr("share.withdrawn"), false));
                        this.published = None;
                    }
                    Err(error) => this.message = Some((error.into(), true)),
                }
                cx.notify();
            });
        } else {
            let reply = self.backend.publish(workspace, resource);
            settle(self, cx, reply, |this, result, cx| {
                this.publishing = false;
                match result {
                    Ok(url) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                        this.message = Some((tr("share.published"), false));
                        this.published = Some(url);
                    }
                    Err(error) => this.message = Some((error.into(), true)),
                }
                cx.notify();
            });
        }
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let level = LEVELS[self.level].0;
        let reply = self
            .backend
            .create_share_link(self.workspace, self.resource, level, None);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok((_, url)) => {
                    if let Some(url) = url {
                        cx.write_to_clipboard(ClipboardItem::new_string(url));
                    }
                    (tr("share.link_created"), false)
                }
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }

    fn copy(&mut self, link: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.share_link_url(self.workspace, link);
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(Some(url)) = result {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
                this.message = Some((tr("share.link_copied"), false));
            }
            cx.notify();
        });
    }

    fn confirm_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title(tr("share.publish_title"))
                .description(tr("share.publish_hint"))
                .confirm()
                .ok_text(tr("share.publish"))
                .on_ok(move |_, _, cx| {
                    this.update(cx, |this, cx| this.publish(false, cx)).ok();
                    true
                })
        });
    }

    fn revoke(&mut self, link: ItemId, cx: &mut Context<Self>) {
        let reply = self.backend.revoke_share_link(self.workspace, link);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok(()) => (tr("share.revoked"), false),
                Err(error) => (error.into(), true),
            });
            this.refresh(cx);
        });
    }
}

impl<B: Manage> Render for SharingPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("share-panel")
            .test_support()
            .children(super::offline_notice(self.backend.connected(), cx))
            .w_full()
            .min_w_0()
            .gap_4()
            .child(
                Label::new(tr("share.links_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .child(
                v_flex()
                    .gap_2()
                    .children(self.links.iter().enumerate().map(|(index, link)| {
                        let id = link.link;
                        let level = LEVELS
                            .iter()
                            .find(|(level, _)| *level == link.level)
                            .map_or_else(|| tr("share.shared"), |(_, label)| tr(label));
                        h_flex()
                            .id(("share-link", index))
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(Label::new(level)))
                            .when(link.has_secret, |this| {
                                this.child(
                                    Button::new(("copy-link", index))
                                        .small()
                                        .label(tr("share.copy_link"))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.copy(id, cx)),
                                        ),
                                )
                            })
                            .when(self.can_share, |this| {
                                this.child(
                                    Button::new(("revoke-link", index))
                                        .small()
                                        .ghost()
                                        .label(tr("share.revoke"))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.revoke(id, cx)),
                                        ),
                                )
                            })
                    }))
                    .when(self.links.is_empty(), |this| {
                        this.child(Label::new(tr("share.no_links")).text_color(muted))
                    }),
            )
            .when(self.can_share, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(crate::shared::workbench::section_heading(
                            "heading-share-new-link",
                            tr("share.new_link"),
                        ))
                        .child(h_flex().id("share-level").gap_1().children(
                            LEVELS.iter().enumerate().map(|(index, (_, label))| {
                                Button::new(("share-level-option", index))
                                    .small()
                                    .label(tr(label))
                                    .selected(self.level == index)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.level = index;
                                        cx.notify();
                                    }))
                            }),
                        ))
                        .child(
                            h_flex().justify_end().child(
                                Button::new("create-link")
                                    .primary()
                                    .label(tr("share.create_link"))
                                    .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                            ),
                        ),
                )
            })
            .when(self.can_publish, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(crate::shared::workbench::section_heading(
                            "heading-share-publish-section",
                            tr("share.publish_section"),
                        ))
                        .child(
                            Label::new(tr("share.publish_section_hint"))
                                .text_sm()
                                .text_color(muted),
                        )
                        .when_some(self.published.clone(), |this, url| {
                            this.child(Label::new(url).text_sm())
                        })
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("withdraw-publication")
                                        .ghost()
                                        .label(tr("share.withdraw"))
                                        .disabled(self.publishing)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.publish(true, cx)),
                                        ),
                                )
                                .child(
                                    Button::new("publish-document")
                                        .label(tr("share.publish_ellipsis"))
                                        .loading(self.publishing)
                                        .disabled(self.publishing)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm_publish(window, cx)
                                        })),
                                ),
                        ),
                )
            })
            .when_some(self.message.clone(), |this, (message, error)| {
                this.child(
                    div()
                        .id("share-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_color(if error { cx.theme().danger } else { muted })
                        .child(message),
                )
            })
    }
}
