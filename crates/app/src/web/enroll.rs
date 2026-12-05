//! Adding this browser to an account created on another device: another
//! device of the account approves it after both show the same code, or the
//! recovery key restores the account here (key hierarchy, sections 2.5 and
//! 2.7).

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
use crate::shared::theme_parts::{PINNED_MONO, SafeTone, protected_surface, safe_text};

pub enum EnrollEvent {
    /// The user gave up; the browser signs out.
    Cancel,
}

pub struct EnrollView {
    bridge: Rc<Bridge>,
    progress: Enrolling,
    status: Status,
    using_recovery_key: bool,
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
            progress: Enrolling::WaitingForOtherDevice,
            status: Status::Connecting,
            using_recovery_key: false,
            restoring: false,
            recovery,
            error: None,
            _task: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_progress(&mut self, progress: Enrolling, cx: &mut Context<Self>) {
        self.progress = progress;
        cx.notify();
    }

    pub fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = status;
        cx.notify();
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.recovery.read(cx).value().trim().to_owned();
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

    fn render_progress(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.progress {
            Enrolling::Compare { code } => v_flex()
                .gap_3()
                .child(safe_text(tr("web.compare_hint"), SafeTone::Normal, cx))
                .child(
                    // A code to compare: a protected part (themes section 8).
                    protected_surface(false, cx)
                        .id("enrollment-code")
                        .role(Role::Status)
                        .aria_label(SharedString::from(code.clone()))
                        .test_support()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .text_2xl()
                        .font_family(PINNED_MONO)
                        .child(code.clone()),
                )
                .into_any_element(),
            Enrolling::WaitingForCode => Label::new(tr("enroll.connecting"))
                .text_color(muted)
                .into_any_element(),
            Enrolling::Enrolled => Label::new(tr("web.added")).into_any_element(),
            Enrolling::WaitingForOtherDevice => {
                let text = match &self.status {
                    Status::Offline { .. } => tr("web.enroll_offline"),
                    _ => tr("enroll.waiting_hint"),
                };
                Label::new(text).text_color(muted).into_any_element()
            }
        }
    }
}

impl Render for EnrollView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(
                        Label::new(tr("web.add_title"))
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(tr("web.enroll_hint")).text_color(cx.theme().muted_foreground),
                    )
                    .map(|this| {
                        if self.using_recovery_key {
                            this.child(recovery)
                        } else {
                            this.child(waiting)
                        }
                    }),
            )
    }
}
