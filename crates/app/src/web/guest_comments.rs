//! The comments of a shared document in the guest view: reading the threads,
//! and, at the comment and edit levels, starting a thread at the reader's
//! caret or replying.

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_web_api::{Call, GuestThread, Reply};

use super::bridge::Bridge;
use crate::i18n::tr;

pub struct GuestComments {
    bridge: Rc<Bridge>,
    resource: String,
    threads: Vec<GuestThread>,
    can_comment: bool,
    /// The caret in the document, where a new thread starts.
    anchor: Option<u64>,
    new: Entity<InputState>,
    replies: Vec<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

impl GuestComments {
    pub fn new(
        bridge: Rc<Bridge>,
        resource: String,
        can_comment: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let new = cx.new(|cx| InputState::new(window, cx).placeholder(tr("comments.placeholder")));
        let subscriptions = vec![cx.subscribe_in(&new, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.post(None, window, cx);
            }
        })];
        let mut panel = Self {
            bridge,
            resource,
            threads: Vec::new(),
            can_comment,
            anchor: None,
            new,
            replies: Vec::new(),
            _subscriptions: subscriptions,
        };
        panel.refresh(window, cx);
        panel
    }

    /// The caret in the document, as a character offset.
    pub fn set_anchor(&mut self, anchor: Option<u64>) {
        self.anchor = anchor;
    }

    pub fn set_can_comment(&mut self, can_comment: bool, cx: &mut Context<Self>) {
        self.can_comment = can_comment;
        cx.notify();
    }

    /// Reads the threads again.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.bridge.call(Call::GuestComments {
            resource: self.resource.clone(),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Reply::Comments { threads }) = request.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                while this.replies.len() < threads.len() {
                    this.replies.push(
                        cx.new(|cx| InputState::new(window, cx).placeholder(tr("comments.reply"))),
                    );
                }
                this.threads = threads;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn post(&mut self, thread: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let input = match thread {
            Some(index) => self.replies[index].clone(),
            None => self.new.clone(),
        };
        let text = input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let request = self.bridge.call(Call::GuestComment {
            resource: self.resource.clone(),
            thread: thread.map(|index| self.threads[index].id.clone()),
            anchor: if thread.is_none() {
                self.anchor.or(Some(0))
            } else {
                None
            },
            text,
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(_) => {
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    this.refresh(window, cx);
                }
                Err(error) => window.push_notification(error, cx),
            })
            .ok();
        })
        .detach();
    }
}

impl Render for GuestComments {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Beside the document in a wide window, in its place in a narrow one.
        let narrow = window.bounds().size.width < window.rem_size() * 40.;
        let muted = cx.theme().muted_foreground;
        let threads: Vec<AnyElement> = self
            .threads
            .iter()
            .enumerate()
            .filter(|(_, thread)| !thread.resolved)
            .map(|(index, thread)| {
                v_flex()
                    .id(("guest-thread", index))
                    .gap_1()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .children(thread.comments.iter().map(|comment| {
                        let author = if comment.mine {
                            tr("common.you").to_string()
                        } else if comment.member {
                            tr("common.someone").to_string()
                        } else {
                            comment
                                .guest_name
                                .clone()
                                .unwrap_or_else(|| tr("common.guest").to_string())
                        };
                        let text = if comment.deleted {
                            tr("comments.deleted").to_string()
                        } else {
                            comment.text.clone()
                        };
                        v_flex()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Label::new(author)
                                            .text_xs()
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
                            .child(Label::new(text).text_sm())
                    }))
                    .when(self.can_comment, |this| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .child(
                                    div().flex_1().child(
                                        Input::new(&self.replies[index])
                                            .small()
                                            .id(("guest-reply", index))
                                            .aria_label(tr("comments.reply")),
                                    ),
                                )
                                .child(
                                    Button::new(("send-reply", index))
                                        .small()
                                        .label(tr("comments.reply"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.post(Some(index), window, cx)
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        v_flex()
            .id("guest-comments")
            .test_support()
            .map(|this| {
                if narrow {
                    this.w_full()
                } else {
                    this.w(px(300.)).border_l_1()
                }
            })
            .h_full()
            .p_3()
            .gap_2()
            .border_color(cx.theme().border)
            .overflow_y_scroll()
            .child(Label::new(tr("comments.title")).font_weight(FontWeight::SEMIBOLD))
            .when(threads.is_empty(), |this| {
                this.child(Label::new(tr("comments.none")).text_sm().text_color(muted))
            })
            .children(threads)
            .when(self.can_comment, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(Label::new(tr("comments.new")).text_sm())
                        .child(
                            Input::new(&self.new)
                                .id("guest-new-comment")
                                .aria_label(tr("comments.new")),
                        )
                        .child(
                            h_flex().justify_end().child(
                                Button::new("post-comment")
                                    .primary()
                                    .small()
                                    .label(tr("comments.comment"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.post(None, window, cx)
                                    })),
                            ),
                        ),
                )
            })
    }
}
