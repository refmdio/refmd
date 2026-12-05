//! The share links of a document or folder: creating one at a level and
//! copying it, copying the links this device holds the secret of, and
//! revoking (sync, section 9).

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::backend::settle;
use crate::shared::manage::{LinkItem, Manage, ShareLevel};
use crate::shared::model::ItemId;

/// The levels a new link may have, with their labels' keys.
const LEVELS: [(ShareLevel, &str); 3] = [
    (ShareLevel::View, "share.can_view"),
    (ShareLevel::Comment, "share.can_comment"),
    (ShareLevel::Edit, "share.can_edit"),
];

fn level_label(level: ShareLevel) -> SharedString {
    LEVELS
        .iter()
        .find(|(candidate, _)| *candidate == level)
        .map(|(_, key)| tr(key))
        .unwrap_or_default()
}

pub struct SharingPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    links: Vec<LinkItem>,
    can_share: bool,
    level: ShareLevel,
    message: Option<(SharedString, bool)>,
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
            level: ShareLevel::View,
            message: None,
        };
        panel.refresh(cx);
        panel
    }

    pub fn links(&self) -> &[LinkItem] {
        &self.links
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.share_links(self.workspace);
        let resource = self.resource;
        settle(self, cx, reply, move |this, result, cx| {
            match result {
                Ok(links) => {
                    this.links = links
                        .links
                        .into_iter()
                        .filter(|link| link.resource == resource)
                        .collect();
                    this.can_share = links.can_share;
                }
                Err(error) => this.message = Some((error.into(), true)),
            }
            cx.notify();
        });
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let reply = self
            .backend
            .create_share_link(self.workspace, self.resource, self.level, None);
        settle(self, cx, reply, |this, result, cx| {
            this.message = Some(match result {
                Ok((_, Some(url))) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(url));
                    (tr("share.link_created"), false)
                }
                Ok((_, None)) => (tr("share.link_created"), false),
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
                cx.notify();
            }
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
            .id("sharing-panel")
            .test_support()
            .w_full()
            .gap_4()
            .child(
                Label::new(tr("share.links_hint"))
                    .text_sm()
                    .text_color(muted),
            )
            .when(self.can_share, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(Label::new(tr("share.new_link")).font_weight(FontWeight::SEMIBOLD))
                        .child(h_flex().id("link-level").gap_1().children(
                            LEVELS.iter().enumerate().map(|(index, (level, key))| {
                                let level = *level;
                                let button = Button::new(("link-level-option", index))
                                    .small()
                                    .label(tr(key))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.level = level;
                                        cx.notify();
                                    }));
                                if self.level == level {
                                    button.primary()
                                } else {
                                    button
                                }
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
            .when_some(self.message.clone(), |this, (message, error)| {
                this.child(
                    div()
                        .id("sharing-message")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .test_support()
                        .text_color(if error { cx.theme().danger } else { muted })
                        .child(message),
                )
            })
            .child(
                v_flex()
                    .gap_2()
                    .when(self.links.is_empty(), |this| {
                        this.child(Label::new(tr("share.no_links")).text_color(muted))
                    })
                    .children(self.links.iter().enumerate().map(|(index, link)| {
                        let (copy, revoke) = (link.link, link.link);
                        h_flex()
                            .id(("link", index))
                            .gap_2()
                            .child(div().flex_1().child(level_label(link.level)))
                            .when(link.has_secret, |row| {
                                row.child(
                                    Button::new(("copy-link", index))
                                        .small()
                                        .label(tr("share.copy_link"))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.copy(copy, cx)),
                                        ),
                                )
                            })
                            .when(self.can_share, |row| {
                                row.child(
                                    Button::new(("revoke-link", index))
                                        .small()
                                        .danger()
                                        .label(tr("share.revoke"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.revoke(revoke, cx)
                                        })),
                                )
                            })
                    })),
            )
    }
}
