//! The comments of the open document, beside its editor: threads anchored
//! to positions in the text, replies, resolving, and deleting one's own
//! comments (key hierarchy, section 6.4). Each client answers [`Comments`]:
//! the desktop from its engine, the web client from its engine worker.

use crate::shared::theme_parts::{PartName, Themed as _, alert_part, panel_chain, within};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::backend::{Backend, Reply, settle};
use crate::shared::editor::DocumentEditor;
use crate::shared::model::ItemId;

/// A comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub comment: ItemId,
    /// The account that wrote it, or `None` for a guest.
    pub author: Option<ItemId>,
    /// The address the author was added with, if this device knows it.
    pub author_email: Option<String>,
    pub text: String,
    pub edited: bool,
    pub deleted: bool,
    /// Whether this account wrote it.
    pub mine: bool,
    /// Not yet stored by the server.
    pub pending: bool,
}

/// A thread of comments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentThread {
    pub thread: ItemId,
    pub comments: Vec<Comment>,
    pub resolved: bool,
    /// The character offset the thread is anchored to now, if it exists.
    pub anchor: Option<usize>,
}

fn unsupported<T: 'static>() -> Reply<T> {
    Box::pin(futures::future::ready(Err(
        tr("manage.unavailable").to_string()
    )))
}

/// The comments of documents, which every method answers as unavailable
/// until a client implements it.
pub trait Comments: Backend {
    /// A document's threads, in the order they were started.
    fn comments(&self, _workspace: ItemId, _resource: ItemId) -> Reply<Vec<CommentThread>> {
        unsupported()
    }
    /// Posts a comment: a new thread anchored at a character offset, or a
    /// reply to `thread`.
    fn post_comment(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _thread: Option<ItemId>,
        _anchor: Option<usize>,
        _text: String,
    ) -> Reply<()> {
        unsupported()
    }
    fn delete_comment(&self, _workspace: ItemId, _resource: ItemId, _comment: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Resolves a thread, or reopens it.
    fn resolve_thread(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _thread: ItemId,
        _resolved: bool,
    ) -> Reply<()> {
        unsupported()
    }
}

pub struct CommentsPanel<B: Comments> {
    backend: Rc<B>,
    workspace: ItemId,
    resource: ItemId,
    editor: WeakEntity<DocumentEditor<B>>,
    threads: Vec<CommentThread>,
    new_comment: Entity<InputState>,
    reply: Entity<InputState>,
    replying_to: Option<ItemId>,
    show_resolved: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl<B: Comments> CommentsPanel<B> {
    pub fn new(
        backend: Rc<B>,
        editor: &Entity<DocumentEditor<B>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (workspace, resource) = {
            let editor = editor.read(cx);
            (editor.workspace(), editor.resource())
        };
        let new_comment =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("comments.placeholder")));
        let reply = cx.new(|cx| InputState::new(window, cx).placeholder(tr("comments.reply")));
        let subscriptions = vec![
            cx.subscribe_in(&new_comment, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.post(window, cx);
                }
            }),
            cx.subscribe_in(&reply, window, |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.send_reply(window, cx);
                }
            }),
        ];
        let mut panel = Self {
            backend,
            workspace,
            resource,
            editor: editor.downgrade(),
            threads: Vec::new(),
            new_comment,
            reply,
            replying_to: None,
            show_resolved: false,
            error: None,
            _subscriptions: subscriptions,
        };
        panel.refresh(cx);
        panel
    }

    pub fn threads(&self) -> &[CommentThread] {
        &self.threads
    }

    pub fn workspace(&self) -> ItemId {
        self.workspace
    }

    pub fn resource(&self) -> ItemId {
        self.resource
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let reply = self.backend.comments(self.workspace, self.resource);
        settle(self, cx, reply, |this, result, cx| {
            this.threads = result.unwrap_or_default();
            cx.notify();
        });
    }

    /// The character offset of the editor's caret.
    fn caret(&self, cx: &App) -> Option<usize> {
        let editor = self.editor.upgrade()?;
        let body = editor.read(cx).body().read(cx);
        let text = body.value();
        let cursor = body.cursor().min(text.len());
        Some(text[..cursor].chars().count())
    }

    fn post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.new_comment.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let anchor = self.caret(cx);
        let reply = self
            .backend
            .post_comment(self.workspace, self.resource, None, anchor, text);
        // Cleared at once; a comment that is refused says so.
        self.new_comment
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.finish(reply, cx);
    }

    fn send_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.replying_to else {
            return;
        };
        let text = self.reply.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let reply =
            self.backend
                .post_comment(self.workspace, self.resource, Some(thread), None, text);
        self.replying_to = None;
        self.reply
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.finish(reply, cx);
    }

    /// Shows a change's failure, if any, and reads the threads again.
    /// Asks before deleting one's own comment, which others see deleted.
    fn confirm_delete(&mut self, comment: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_alert_dialog(
            cx,
            alert_part(move |alert, _, _| {
                let this = this.clone();
                alert
                    .title(tr("comments.delete_title"))
                    .description(tr("comments.delete_hint"))
                    .confirm()
                    .ok_text(tr("comments.delete"))
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .on_ok(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            let reply =
                                this.backend
                                    .delete_comment(this.workspace, this.resource, comment);
                            this.finish(reply, cx);
                        })
                        .ok();
                        true
                    })
            }),
        );
    }

    fn finish(&mut self, reply: Reply<()>, cx: &mut Context<Self>) {
        settle(self, cx, reply, |this, result, cx| {
            this.error = result.err().map(Into::into);
            this.refresh(cx);
        });
    }

    fn author(&self, comment: &Comment) -> String {
        if comment.mine {
            return tr("common.you").to_string();
        }
        match comment.author {
            Some(account) => comment.author_email.clone().unwrap_or_else(|| {
                let short: String = account.0[..3]
                    .iter()
                    .map(|byte| format!("{byte:02X}"))
                    .collect();
                tr_with("common.account_named", &[("short", &short)]).to_string()
            }),
            None => tr("common.guest").to_string(),
        }
    }

    /// The line of the document a thread is anchored to.
    fn excerpt(&self, thread: &CommentThread, cx: &App) -> Option<String> {
        let editor = self.editor.upgrade()?;
        let text = editor.read(cx).body().read(cx).value().to_string();
        let offset = thread.anchor?;
        let byte = text
            .char_indices()
            .nth(offset)
            .map_or(text.len(), |(index, _)| index);
        let start = text[..byte].rfind('\n').map_or(0, |index| index + 1);
        let end = text[byte..]
            .find('\n')
            .map_or(text.len(), |index| byte + index);
        let line: String = text[start..end].chars().take(80).collect();
        (!line.trim().is_empty()).then_some(line)
    }
}

impl<B: Comments> Render for CommentsPanel<B> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let resolved = self.threads.iter().filter(|thread| thread.resolved).count();
        let visible: Vec<(usize, CommentThread)> = self
            .threads
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, thread)| self.show_resolved || !thread.resolved)
            .collect();
        v_flex()
            .id("comments")
            .themed(&panel_chain(false), cx)
            .test_support()
            .w(px(320.))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(cx.theme().border)
            .p_3()
            .gap_3()
            .overflow_y_scroll()
            .child(crate::shared::workbench::section_heading(
                "heading-comments-title",
                tr("comments.title"),
            ))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        Input::new(&self.new_comment)
                            .id("new-comment")
                            .aria_label(tr("comments.new")),
                    )
                    .child(
                        h_flex().justify_end().child(
                            Button::new("post-comment")
                                .small()
                                .label(tr("comments.comment"))
                                .on_click(cx.listener(|this, _, window, cx| this.post(window, cx))),
                        ),
                    ),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).text_sm().text_color(cx.theme().danger))
            })
            .when(visible.is_empty(), |this| {
                this.child(Label::new(tr("comments.none")).text_sm().text_color(muted))
            })
            .children(visible.into_iter().map(|(index, thread)| {
                let thread_id = thread.thread;
                let replying = self.replying_to == Some(thread_id);
                let excerpt = self.excerpt(&thread, cx);
                v_flex()
                    .id(("thread", index))
                    .gap_2()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .when_some(excerpt, |this, line| {
                        this.child(Label::new(format!("“{line}”")).text_xs().text_color(muted))
                    })
                    .children(
                        thread
                            .comments
                            .iter()
                            .enumerate()
                            .map(|(position, comment)| {
                                let id = comment.comment;
                                let deletable = comment.mine && !comment.deleted;
                                v_flex()
                                    .id(("comment", index * 1000 + position))
                                    .themed(
                                        &within(&panel_chain(false), PartName::new("comment")),
                                        cx,
                                    )
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                Label::new(self.author(comment))
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD),
                                            )
                                            .when(comment.edited, |this| {
                                                this.child(
                                                    Label::new(tr("comments.edited"))
                                                        .text_xs()
                                                        .text_color(muted),
                                                )
                                            })
                                            .when(comment.pending, |this| {
                                                this.child(
                                                    Label::new(tr("comments.not_sent"))
                                                        .text_xs()
                                                        .text_color(muted),
                                                )
                                            })
                                            // One's own comment's command, in
                                            // its header.
                                            .when(deletable, |this| {
                                                this.child(div().flex_1()).child(
                                                    Button::new((
                                                        "delete-comment",
                                                        index * 1000 + position,
                                                    ))
                                                    .ghost()
                                                    .small()
                                                    .label(tr("common.delete"))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.confirm_delete(id, window, cx)
                                                        },
                                                    )),
                                                )
                                            }),
                                    )
                                    .child(if comment.deleted {
                                        Label::new(tr("comments.deleted"))
                                            .text_sm()
                                            .text_color(muted)
                                            .into_any_element()
                                    } else {
                                        Label::new(comment.text.clone())
                                            .text_sm()
                                            .into_any_element()
                                    })
                            }),
                    )
                    .when(replying, |this| {
                        this.child(
                            Input::new(&self.reply)
                                .id("reply")
                                .aria_label(tr("comments.reply")),
                        )
                        .child(
                            h_flex().justify_end().child(
                                Button::new("send-reply")
                                    .small()
                                    .label(tr("comments.reply"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send_reply(window, cx)
                                    })),
                            ),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_1()
                            .justify_end()
                            .when(!replying, |this| {
                                this.child(
                                    Button::new(("reply-to", index))
                                        .ghost()
                                        .small()
                                        .label(tr("comments.reply"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.replying_to = Some(thread_id);
                                            this.reply
                                                .update(cx, |input, cx| input.focus(window, cx));
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new(("resolve", index))
                                    .ghost()
                                    .small()
                                    .label(if thread.resolved {
                                        tr("comments.reopen")
                                    } else {
                                        tr("comments.resolve")
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let reply = this.backend.resolve_thread(
                                            this.workspace,
                                            this.resource,
                                            thread_id,
                                            !thread.resolved,
                                        );
                                        this.finish(reply, cx);
                                    })),
                            ),
                    )
            }))
            .when(resolved > 0, |this| {
                this.child(
                    Button::new("toggle-resolved")
                        .ghost()
                        .small()
                        .label(if self.show_resolved {
                            tr("comments.hide_resolved").to_string()
                        } else {
                            tr_with(
                                "comments.show_resolved",
                                &[("count", &resolved.to_string())],
                            )
                            .to_string()
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_resolved = !this.show_resolved;
                            cx.notify();
                        })),
                )
            })
    }
}
