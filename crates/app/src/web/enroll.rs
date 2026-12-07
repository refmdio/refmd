//! Adding this browser to an account created on another device: the
//! browser asks to join, and another device of the account approves it after
//! both show the same emoji, or the recovery key restores the account here
//! (key hierarchy, sections 2.5 and 2.7).

use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_web_api::{Call, Enrolling, Status};

use super::bridge::Bridge;
use crate::i18n::{tr, tr_with};
use crate::shared::theme_parts::{SafeTone, safe_text};

pub enum EnrollEvent {
    /// The user gave up; the browser signs out.
    Cancel,
    /// The user lost every device and the recovery key, and starts over
    /// with a new account and display name.
    Reset(String),
}

pub struct EnrollView {
    bridge: Rc<Bridge>,
    progress: Enrolling,
    /// The screen's main control, which takes focus when the request's
    /// progress changes (WCAG 2.4.3): the emoji to compare, asking again,
    /// or restoring with the recovery key.
    main_focus: FocusHandle,
    refocus: bool,
    status: Status,
    /// How many full devices of the account are connected, once known.
    online: Option<u32>,
    using_recovery_key: bool,
    /// The confirmation of starting over with a new account, while shown.
    reset: Option<Entity<crate::shared::account_reset::ResetForm>>,
    restoring: bool,
    recovery: Entity<InputState>,
    error: Option<SharedString>,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EnrollEvent> for EnrollView {}

impl EnrollView {
    pub fn new(bridge: Rc<Bridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recovery = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("XXXX-XXXX-…")
        });
        let subscriptions =
            vec![
                cx.subscribe_in(&recovery, window, |this, _, event, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.restore(window, cx);
                    }
                }),
            ];
        Self {
            bridge,
            progress: Enrolling::NotRequested,
            main_focus: cx.focus_handle().tab_stop(true),
            refocus: true,
            status: Status::Connecting,
            online: None,
            using_recovery_key: false,
            reset: None,
            restoring: false,
            recovery,
            error: None,
            _task: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_progress(&mut self, progress: Enrolling, cx: &mut Context<Self>) {
        if progress != self.progress {
            self.refocus = true;
        }
        self.progress = progress;
        cx.notify();
    }

    pub fn set_online(&mut self, full: u32, cx: &mut Context<Self>) {
        self.online = Some(full);
        cx.notify();
    }

    fn ask_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.bridge.call(Call::RequestEnrollment);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.error = result.err().map(Into::into);
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = status;
        cx.notify();
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Recovery keys are read without regard to case, spaces, or dashes;
        // the key is sent in the form it is shown in.
        let key = self.recovery.read(cx).value().trim().to_ascii_uppercase();
        if key.is_empty() {
            self.error = Some(tr("enroll.enter_recovery_key"));
            cx.notify();
            return;
        }
        self.restoring = true;
        self.error = None;
        let request = self.bridge.call(Call::RestoreWithRecoveryKey { key });
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.restoring = false;
                match result {
                    Err(error) if error == refmd_web_api::WRONG_RECOVERY_KEY => {
                        this.error = Some(tr("account.wrong_recovery_key"));
                    }
                    Err(error) => {
                        this.error = Some(tr_with("web.recovery_failed", &[("error", &error)]));
                    }
                    Ok(_) => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Shows what starting over means, and asks the user to confirm it.
    fn offer_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shared::account_reset::{ResetEvent, ResetForm};
        let form = cx.new(|cx| ResetForm::new(window, cx));
        self._subscriptions
            .push(cx.subscribe(&form, |this, _, event, cx| match event {
                ResetEvent::Confirm(name) => cx.emit(EnrollEvent::Reset(name.clone())),
                ResetEvent::Cancel => {
                    this.reset = None;
                    cx.notify();
                }
            }));
        self.reset = Some(form);
        cx.notify();
    }

    fn render_progress(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let focus = self.main_focus.clone();
        let ask_again = |cx: &mut Context<Self>| {
            Button::new("ask-again")
                .track_focus(&focus)
                .label(tr("enrollment.ask_again"))
                .on_click(cx.listener(|this, _, window, cx| this.ask_again(window, cx)))
        };
        match &self.progress {
            Enrolling::Compare { emoji } => {
                let emoji: [u8; 7] = emoji.as_slice().try_into().unwrap_or_default();
                v_flex()
                    .gap_3()
                    .child(safe_text(
                        tr("enrollment.compare_here"),
                        SafeTone::Normal,
                        cx,
                    ))
                    .child(crate::shared::enrollment::emoji_row(
                        "enrollment-emoji",
                        &emoji,
                        false,
                        tr("enrollment.compare_here"),
                        &self.main_focus,
                        cx,
                    ))
                    .into_any_element()
            }
            Enrolling::Enrolled => Label::new(tr("web.added")).into_any_element(),
            Enrolling::Declined => v_flex()
                .gap_2()
                .child(Label::new(tr("enrollment.declined")).text_color(muted))
                .child(h_flex().child(ask_again(cx)))
                .into_any_element(),
            Enrolling::Expired => v_flex()
                .gap_2()
                .child(Label::new(tr("enrollment.expired")).text_color(muted))
                .child(h_flex().child(ask_again(cx)))
                .into_any_element(),
            Enrolling::NotRequested | Enrolling::Waiting => {
                let text = match (&self.status, self.online) {
                    (Status::Offline { .. }, _) => tr("web.enroll_offline"),
                    (_, Some(0)) => tr("enrollment.none_online"),
                    (_, Some(count)) => {
                        tr_with("enrollment.online", &[("count", &count.to_string())])
                    }
                    (_, None) => tr("enrollment.waiting"),
                };
                crate::shared::enrollment::progress_announcement("enroll-progress", text)
                    .text_color(muted)
                    .into_any_element()
            }
        }
    }
}

impl Render for EnrollView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.refocus) && !self.using_recovery_key {
            window.focus(&self.main_focus, cx);
        }
        let recovery = v_flex()
            .gap_2()
            .child(Label::new(tr("common.recovery_key")))
            .child(
                Input::new(&self.recovery)
                    .id("recovery-key-input")
                    .aria_label(tr("common.recovery_key")),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .id("enroll-error")
                        .role(Role::Status)
                        .aria_label(error.clone())
                        .test_support()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("back-to-device")
                            .ghost()
                            .label(tr("common.back"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.using_recovery_key = false;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("restore-account")
                            .primary()
                            .label(tr("enroll.restore"))
                            .loading(self.restoring)
                            .on_click(cx.listener(|this, _, window, cx| this.restore(window, cx))),
                    ),
            )
            .child(
                h_flex().child(
                    Button::new("lost-everything")
                        .ghost()
                        .label(tr("reset.lost_everything"))
                        .on_click(cx.listener(|this, _, window, cx| this.offer_reset(window, cx))),
                ),
            );
        let waiting = v_flex().gap_4().child(self.render_progress(cx)).child(
            h_flex()
                .justify_between()
                .child(
                    Button::new("cancel-enrollment")
                        .ghost()
                        .label(tr("common.cancel"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(EnrollEvent::Cancel))),
                )
                .child(
                    Button::new("use-recovery-key")
                        .when(
                            matches!(self.progress, Enrolling::NotRequested | Enrolling::Waiting),
                            |button| button.track_focus(&self.main_focus),
                        )
                        .label(tr("enroll.use_recovery_key"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.using_recovery_key = true;
                            this.recovery
                                .update(cx, |input, cx| input.focus(window, cx));
                            cx.notify();
                        })),
                ),
        );
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .w(px(460.))
                    .max_w_full()
                    .p_6()
                    .gap_4()
                    .child(crate::shared::enrollment::screen_heading(
                        "enroll-heading",
                        tr("web.add_title"),
                    ))
                    .child(
                        Label::new(tr("web.enroll_hint")).text_color(cx.theme().muted_foreground),
                    )
                    .map(|this| {
                        if let Some(reset) = self.reset.clone() {
                            this.child(reset)
                        } else if self.using_recovery_key {
                            this.child(recovery)
                        } else {
                            this.child(waiting)
                        }
                    }),
            )
    }
}
