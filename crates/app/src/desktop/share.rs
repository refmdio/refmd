//! Sharing a document or folder by link: creating links with a permission
//! level, copying their URLs, and revoking them.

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
use refmd_engine::{Id, LinkSummary, ShareLevel};

use super::backend::{Backend, describe, now};

const LEVELS: [(ShareLevel, &str); 3] = [
    (ShareLevel::View, "Can view"),
    (ShareLevel::Comment, "Can comment"),
    (ShareLevel::Edit, "Can edit"),
];

pub struct SharePanel {
    backend: Rc<Backend>,
    workspace: Id,
    resource: Id,
    links: Vec<LinkSummary>,
    level: usize,
    message: Option<(SharedString, bool)>,
    /// Whether this account may publish, and the item is a document.
    can_publish: bool,
    /// The address of the publication made from this dialog.
    published: Option<String>,
    publishing: bool,
    _task: Option<Task<()>>,
}

impl SharePanel {
    pub fn new(backend: Rc<Backend>, workspace: Id, resource: Id, cx: &mut Context<Self>) -> Self {
        let mut panel = Self {
            backend,
            workspace,
            resource,
            links: Vec::new(),
            level: 0,
            message: None,
            can_publish: false,
            published: None,
            publishing: false,
            _task: None,
        };
        panel.refresh(cx);
        panel
    }

    pub fn links(&self) -> &[LinkSummary] {
        &self.links
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_ref().map(|(message, _)| message.as_ref())
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let engine = self.backend.engine();
        self.links = engine
            .share_links(self.workspace)
            .unwrap_or_default()
            .into_iter()
            .filter(|link| link.resource == self.resource)
            .collect();
        let document = engine
            .documents(self.workspace)
            .unwrap_or_default()
            .into_iter()
            .any(|item| {
                item.resource == self.resource && item.kind != refmd_engine::document::KIND_FOLDER
            });
        self.can_publish = document
            && self.backend.api().is_some()
            && engine
                .permissions(self.workspace)
                .is_some_and(|permissions| permissions.contains(refmd_engine::Permission::Publish));
        drop(engine);
        cx.notify();
    }

    pub fn published(&self) -> Option<&str> {
        self.published.as_deref()
    }

    /// Publishes the document as a plaintext web page, or withdraws it.
    fn publish(&mut self, withdraw: bool, cx: &mut Context<Self>) {
        let Some(api) = self.backend.api() else {
            return;
        };
        let (workspace, resource) = (self.workspace, self.resource);
        self.publishing = true;
        cx.notify();
        let task = cx.background_spawn(async move {
            let result = if withdraw {
                refmd_engine::session::run_blocking(api.withdraw(workspace, resource))
                    .and_then(|result| result)
                    .map(|()| None)
            } else {
                refmd_engine::session::run_blocking(api.publish(workspace, resource))
                    .and_then(|result| result)
                    .map(Some)
            };
            result.map_err(|error| error.to_string())
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.publishing = false;
                match result {
                    Ok(Some(url)) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                        this.message = Some((
                            "Published as a plaintext web page. The address is copied.".into(),
                            false,
                        ));
                        this.published = Some(url);
                    }
                    Ok(None) => {
                        this.message = Some(("Publication withdrawn.".into(), false));
                        this.published = None;
                    }
                    Err(error) => this.message = Some((error.into(), true)),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The server's host, as share link URLs name it.
    fn host(&self) -> String {
        let origin = self.backend.label();
        origin
            .split_once("://")
            .map_or(origin, |(_, host)| host)
            .trim_end_matches('/')
            .to_owned()
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let level = LEVELS[self.level].0;
        let created = self.backend.engine().create_share_link(
            self.workspace,
            self.resource,
            level,
            None,
            now(),
        );
        self.message = Some(match created {
            Ok(link) => {
                self.backend.changed();
                self.copy(link, cx);
                ("Link created and copied.".into(), false)
            }
            Err(error) => (describe(&error).into(), true),
        });
        self.refresh(cx);
    }

    fn copy(&mut self, link: Id, cx: &mut Context<Self>) {
        let url = self
            .backend
            .engine()
            .share_link_url(self.workspace, link, &self.host())
            .ok()
            .flatten();
        if let Some(url) = url {
            cx.write_to_clipboard(ClipboardItem::new_string(url.to_string()));
            self.message = Some(("Link copied.".into(), false));
        }
        cx.notify();
    }

    fn confirm_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Publish this document?")
                .description(
                    "Its current text is uploaded without encryption and served at a public address. Later edits aren't published until you publish again.",
                )
                .confirm()
                .ok_text("Publish")
                .on_ok(move |_, _, cx| {
                    this.update(cx, |this, cx| this.publish(false, cx)).ok();
                    true
                })
        });
    }

    fn revoke(&mut self, link: Id, cx: &mut Context<Self>) {
        let result = self
            .backend
            .engine()
            .revoke_share_link(self.workspace, link, now());
        self.message = Some(match result {
            Ok(()) => {
                self.backend.changed();
                (
                    "Link revoked. Its keys are replaced, so it can't open new changes.".into(),
                    false,
                )
            }
            Err(error) => (describe(&error).into(), true),
        });
        self.refresh(cx);
    }
}

impl Render for SharePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("share-panel")
            .test_support()
            .w_full()
            .min_w_0()
            .gap_4()
            .child(
                Label::new(
                    "Anyone with a link can open what it shares. The part after # stays in the link and never reaches the server.",
                )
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
                            .map_or("Shared", |(_, label)| label);
                        h_flex()
                            .id(("share-link", index))
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(Label::new(level)))
                            .when(link.has_secret, |this| {
                                this.child(
                                    Button::new(("copy-link", index))
                                        .small()
                                        .label("Copy Link")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy(id, cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new(("revoke-link", index))
                                    .small()
                                    .ghost()
                                    .label("Revoke")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.revoke(id, cx)
                                    })),
                            )
                    }))
                    .when(self.links.is_empty(), |this| {
                        this.child(Label::new("No links yet.").text_color(muted))
                    }),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(Label::new("New link").font_weight(FontWeight::SEMIBOLD))
                    .child(h_flex().id("share-level").gap_1().children(
                        LEVELS.iter().enumerate().map(|(index, (_, label))| {
                            Button::new(("share-level-option", index))
                                .small()
                                .label(*label)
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
                                .label("Create Link")
                                .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                        ),
                    ),
            )
            .when(self.can_publish, |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(Label::new("Publish to the web").font_weight(FontWeight::SEMIBOLD))
                        .child(
                            Label::new(
                                "Publishing uploads this document's text without encryption, so anyone with the address can read it.",
                            )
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
                                        .label("Withdraw")
                                        .disabled(self.publishing)
                                        .on_click(cx.listener(|this, _, _, cx| this.publish(true, cx))),
                                )
                                .child(
                                    Button::new("publish-document")
                                        .label("Publish…")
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
