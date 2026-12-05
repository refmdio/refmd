//! Sharing a document or folder by link: creating links with a permission
//! level, an expiry, and a guest limit, or as an invitation for one named
//! guest; copying their URLs and revoking them; and publishing a document as
//! a plaintext web page, with its diagrams drawn as images, listed by search
//! engines only if the person publishing allows it (F-SHARE-2, F-SHARE-4;
//! sync, sections 8.4 and 9).

use crate::shared::theme_parts::{
    SafeTone, Themed as _, alert_part, panel_chain, protected_alert, safe_text,
};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::settle;
use crate::shared::manage::{LinkItem, LinkSettings, Manage, Publish, ShareLevel};
use crate::shared::model::ItemId;

const LEVELS: [(ShareLevel, &str); 3] = [
    (ShareLevel::View, "share.can_view"),
    (ShareLevel::Comment, "share.can_comment"),
    (ShareLevel::Edit, "share.can_edit"),
];

/// How long a new link opens: never ending, or a number of days.
const EXPIRIES: [(Option<u64>, &str); 4] = [
    (None, "share.expires_never"),
    (Some(1), "share.expires_day"),
    (Some(7), "share.expires_week"),
    (Some(30), "share.expires_month"),
];

/// The most guests a link may admit.
const MAX_GUESTS: u32 = 10_000;

pub struct SharingPanel<B: Manage> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    links: Vec<LinkItem>,
    can_share: bool,
    level: usize,
    expiry: usize,
    /// The guest limit and the invited guest's name of a new link, made
    /// when the panel is first drawn.
    guest_limit: Option<Entity<InputState>>,
    invitee: Option<Entity<InputState>>,
    message: Option<(SharedString, bool)>,
    /// Whether this account may publish the document.
    can_publish: bool,
    /// The address of the document's publication, if it is published.
    published: Option<String>,
    /// Whether search engines may list the publication: as the server
    /// reports it, or as chosen for the next publication.
    listed: bool,
    publishing: bool,
    /// The renderer of the client's plugins, which draws diagrams and
    /// formulas as images for the publication.
    renderer: Option<Arc<dyn crate::shared::preview::BlockRenderer>>,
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
            expiry: 0,
            guest_limit: None,
            invitee: None,
            message: None,
            can_publish: false,
            published: None,
            listed: false,
            publishing: false,
            renderer: None,
        };
        panel.refresh(cx);
        panel
    }

    /// Draws diagrams and formulas with `renderer` when publishing.
    pub fn with_renderer(
        mut self,
        renderer: Option<Arc<dyn crate::shared::preview::BlockRenderer>>,
    ) -> Self {
        self.renderer = renderer;
        self
    }

    /// Whether the next publication allows search engines to list it.
    pub fn listed(&self) -> bool {
        self.listed
    }

    /// Allows or forbids search engines to list the next publication.
    pub fn set_listed(&mut self, listed: bool, cx: &mut Context<Self>) {
        self.listed = listed;
        cx.notify();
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
        let reply = self.backend.publication(self.workspace, self.resource);
        settle(self, cx, reply, |this, result, cx| {
            if let Ok(state) = result
                && !this.publishing
            {
                this.listed = state.as_ref().is_some_and(|state| state.listed);
                this.published = state.map(|state| state.url);
            }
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
            // The draft is finished first, with diagrams drawn as images,
            // and the finished text is what the request signs.
            let draft = self.backend.publication_draft(workspace, resource);
            let backend = self.backend.clone();
            let renderer = self.renderer.clone();
            let listed = self.listed;
            let language = crate::i18n::current().tag().to_owned();
            cx.spawn(async move |this, cx| {
                let draft = match draft.await {
                    Ok(draft) => draft,
                    Err(error) => {
                        this.update(cx, |this, cx| this.published_with(Err(error), &[], cx))
                            .ok();
                        return;
                    }
                };
                let finished = crate::shared::publish::prepare(draft.markdown, renderer, cx).await;
                let result = backend
                    .publish(
                        workspace,
                        resource,
                        Publish {
                            title: draft.title,
                            markdown: finished.markdown,
                            listed,
                            language,
                        },
                    )
                    .await;
                this.update(cx, |this, cx| {
                    this.published_with(result, &finished.kept, cx)
                })
                .ok();
            })
            .detach();
        }
    }

    /// Shows the outcome of a publication, naming the blocks that stayed as
    /// code.
    fn published_with(
        &mut self,
        result: Result<String, String>,
        kept: &[crate::shared::publish::KeptBlock],
        cx: &mut Context<Self>,
    ) {
        self.publishing = false;
        match result {
            Ok(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                let mut message = tr("share.published").to_string();
                if !kept.is_empty() {
                    let blocks = kept
                        .iter()
                        .map(|block| {
                            tr_with(
                                "share.block_on_line",
                                &[
                                    ("language", &block.language),
                                    ("line", &block.line.to_string()),
                                ],
                            )
                            .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join(&tr("share.list_separator"));
                    message.push(' ');
                    message.push_str(&tr_with("share.kept_as_code", &[("blocks", &blocks)]));
                }
                self.message = Some((message.into(), false));
                self.published = Some(url);
            }
            Err(error) => self.message = Some((error.into(), true)),
        }
        cx.notify();
    }

    /// Chooses how long a new link opens, by its index in the choices.
    pub fn set_expiry(&mut self, index: usize, cx: &mut Context<Self>) {
        self.expiry = index.min(EXPIRIES.len() - 1);
        cx.notify();
    }

    /// The settings of a new link from the fields, or the message saying
    /// what to correct.
    fn settings(&self, cx: &App) -> Result<LinkSettings, SharedString> {
        let text = |input: &Option<Entity<InputState>>| {
            input
                .as_ref()
                .map(|input| input.read(cx).value().trim().to_owned())
                .unwrap_or_default()
        };
        let invitee_name = Some(text(&self.invitee)).filter(|name| !name.is_empty());
        let limit = text(&self.guest_limit);
        let guest_limit = if invitee_name.is_some() || limit.is_empty() {
            None
        } else {
            match limit.parse::<u32>() {
                Ok(limit) if (1..=MAX_GUESTS).contains(&limit) => Some(limit),
                _ => {
                    return Err(tr_with(
                        "share.guest_limit_invalid",
                        &[("max", &MAX_GUESTS.to_string())],
                    ));
                }
            }
        };
        let expires = EXPIRIES[self.expiry]
            .0
            .map(|days| super::super::text::now_millis() + days * 86_400_000);
        Ok(LinkSettings {
            expires,
            guest_limit,
            invitee_name,
        })
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let level = LEVELS[self.level].0;
        let settings = match self.settings(cx) {
            Ok(settings) => settings,
            Err(message) => {
                self.message = Some((message, true));
                cx.notify();
                return;
            }
        };
        for input in [&self.guest_limit, &self.invitee].into_iter().flatten() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let reply =
            self.backend
                .create_share_link_with(self.workspace, self.resource, level, settings);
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
        window.open_alert_dialog(
            cx,
            protected_alert(false, move |alert, _, cx| {
                let this = this.clone();
                alert
                    .title(safe_text(tr("share.publish_title"), SafeTone::Normal, cx))
                    .description(safe_text(tr("share.publish_hint"), SafeTone::Muted, cx))
                    .confirm()
                    .ok_text(tr("share.publish"))
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.publish(false, cx)).ok();
                        true
                    })
            }),
        );
    }

    /// Asks before revoking a link: whoever has it loses access, and the
    /// link cannot be restored.
    fn confirm_revoke(&mut self, link: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("share.revoke_title"))
                    .description(tr("share.revoke_hint"))
                    .confirm()
                    .ok_text(tr("share.revoke_link"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| this.revoke(link, cx)).ok();
                        true
                    })
            }),
        );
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let guest_limit = self
            .guest_limit
            .get_or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder(tr("share.guest_limit_none")))
            })
            .clone();
        let invitee = self
            .invitee
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx).placeholder(tr("share.invitee_placeholder"))
                })
            })
            .clone();
        let inviting = !invitee.read(cx).value().trim().is_empty();
        v_flex()
            .id("share-panel")
            .themed(&panel_chain(false), cx)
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
                    .child(crate::shared::workbench::section_heading(
                        "heading-share-links",
                        tr("share.links"),
                    ))
                    .children(self.links.iter().enumerate().map(|(index, link)| {
                        let id = link.link;
                        let level = LEVELS
                            .iter()
                            .find(|(level, _)| *level == link.level)
                            .map_or_else(|| tr("share.shared"), |(_, label)| tr(label));
                        let level = describe_link(link, level);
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
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.confirm_revoke(id, window, cx)
                                        })),
                                )
                            })
                    }))
                    .when(self.links.is_empty(), |this| {
                        this.child(Label::new(tr("share.no_links")).text_color(muted))
                    }),
            )
            // The result of creating, copying, or revoking a link, next to
            // the links.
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
            .when(self.can_share, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(crate::shared::workbench::section_heading(
                            "heading-share-new-link",
                            tr("share.new_link"),
                        ))
                        .child(
                            h_flex().child(
                                crate::shared::workbench::segmented(
                                    "share-level",
                                    tr("share.new_link"),
                                    cx,
                                )
                                .children(
                                    LEVELS.iter().enumerate().map(|(index, (_, label))| {
                                        crate::shared::workbench::segment(
                                            ("share-level-option", index),
                                            tr(label),
                                            self.level == index,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.level = index;
                                                cx.notify();
                                            }),
                                        )
                                    }),
                                ),
                            ),
                        )
                        .child(Label::new(tr("share.expires")).text_sm())
                        .child(
                            h_flex().child(
                                crate::shared::workbench::segmented(
                                    "share-expiry",
                                    tr("share.expires"),
                                    cx,
                                )
                                .children(
                                    EXPIRIES.iter().enumerate().map(|(index, (_, label))| {
                                        crate::shared::workbench::segment(
                                            ("share-expiry-option", index),
                                            tr(label),
                                            self.expiry == index,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.set_expiry(index, cx)
                                            }),
                                        )
                                    }),
                                ),
                            ),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(Label::new(tr("share.invitee")).text_sm())
                                .child(
                                    Input::new(&invitee)
                                        .id("share-invitee")
                                        .aria_label(tr("share.invitee")),
                                )
                                .child(
                                    Label::new(tr("share.invitee_hint"))
                                        .text_xs()
                                        .text_color(muted),
                                ),
                        )
                        .when(!inviting, |this| {
                            this.child(
                                v_flex()
                                    .gap_1()
                                    .child(Label::new(tr("share.guest_limit")).text_sm())
                                    .child(
                                        Input::new(&guest_limit)
                                            .id("share-guest-limit")
                                            .aria_label(tr("share.guest_limit")),
                                    ),
                            )
                        })
                        .child(
                            h_flex().justify_end().child(
                                Button::new("create-link")
                                    .primary()
                                    .label(if inviting {
                                        tr("share.create_invitation")
                                    } else {
                                        tr("share.create_link")
                                    })
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.create(window, cx)),
                                    ),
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
                            Checkbox::new("publish-listed")
                                .label(tr("share.allow_search_engines"))
                                .checked(self.listed)
                                .disabled(self.publishing)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.set_listed(*checked, cx)
                                })),
                        )
                        .child(
                            Label::new(tr("share.search_engines_hint"))
                                .text_sm()
                                .text_color(muted),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .when(self.published.is_some(), |this| {
                                    this.child(
                                        Button::new("withdraw-publication")
                                            .ghost()
                                            .label(tr("share.withdraw"))
                                            .disabled(self.publishing)
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.publish(true, cx)
                                                }),
                                            ),
                                    )
                                })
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
    }
}

/// A link as the list shows it: an invitation names its guest; others give
/// their level, expiry, and guest limit.
fn describe_link(link: &LinkItem, level: SharedString) -> SharedString {
    let mut parts: Vec<String> = Vec::new();
    match &link.invitee_name {
        Some(name) => parts.push(tr_with("share.invitation_for", &[("name", name)]).to_string()),
        None => {
            if let Some(limit) = link.guest_limit {
                parts.push(crate::i18n::count("share.up_to_guests", limit as usize));
            }
        }
    }
    parts.insert(0, level.to_string());
    if let Some(expires) = link.expires {
        parts.push(
            tr_with(
                "share.expires_at",
                &[("time", &super::super::text::format_time(expires))],
            )
            .to_string(),
        );
    }
    parts.join(" · ").into()
}
