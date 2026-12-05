//! The comments of the open document, beside its editor: threads anchored
//! to positions in the text, replies, resolving, and deleting one's own
//! comments.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::{Comment, CommentThread, Id};

use super::backend::Backend as DesktopBackend;
use super::backend::{Backend, describe, now};
use crate::i18n::{tr, tr_with};

type DocumentEditor = crate::shared::editor::DocumentEditor<DesktopBackend>;

pub struct CommentsPanel {
    backend: Rc<Backend>,
    workspace: Id,
    resource: Id,
    editor: WeakEntity<DocumentEditor>,
    threads: Vec<CommentThread>,
    new_comment: Entity<InputState>,
    reply: Entity<InputState>,
    replying_to: Option<Id>,
    show_resolved: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl CommentsPanel {
    pub fn new(
        backend: Rc<Backend>,
        editor: &Entity<DocumentEditor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (workspace, resource) = {
            let editor = editor.read(cx);
            (editor.workspace().into(), editor.resource().into())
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

    pub fn workspace(&self) -> Id {
        self.workspace
    }

    pub fn resource(&self) -> Id {
        self.resource
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.threads = self
            .backend
            .engine()
            .comments(self.workspace, self.resource)
            .unwrap_or_default();
        cx.notify();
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
        let result = self.backend.engine().post_comment(
            self.workspace,
            self.resource,
            None,
            anchor,
            &text,
            now(),
        );
        self.finish(result.map(|_| ()), cx);
        if self.error.is_none() {
            self.new_comment
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn send_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.replying_to else {
            return;
        };
        let text = self.reply.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let result = self.backend.engine().post_comment(
            self.workspace,
            self.resource,
            Some(thread),
            None,
            &text,
            now(),
        );
        self.finish(result.map(|_| ()), cx);
        if self.error.is_none() {
            self.replying_to = None;
            self.reply
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn finish(&mut self, result: Result<(), refmd_engine::Error>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                self.error = None;
                self.backend.changed();
            }
            Err(error) => self.error = Some(describe(&error).into()),
        }
        self.refresh(cx);
    }

    fn author(&self, comment: &Comment) -> String {
        if comment.mine {
            return tr("common.you").to_string();
        }
        match comment.author {
            Some(account) => self
                .backend
                .engine()
                .member_email(account)
                .unwrap_or_else(|| {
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

impl Render for CommentsPanel {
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
                                    .when(deletable, |this| {
                                        this.child(
                                            h_flex().justify_end().child(
                                                Button::new((
                                                    "delete-comment",
                                                    index * 1000 + position,
                                                ))
                                                .ghost()
                                                .small()
                                                .label(tr("common.delete"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let result =
                                                        this.backend.engine().delete_comment(
                                                            this.workspace,
                                                            this.resource,
                                                            id,
                                                            now(),
                                                        );
                                                    this.finish(result, cx);
                                                })),
                                            ),
                                        )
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
                                        let result = this.backend.engine().resolve_thread(
                                            this.workspace,
                                            this.resource,
                                            thread_id,
                                            !thread.resolved,
                                            now(),
                                        );
                                        this.finish(result, cx);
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
