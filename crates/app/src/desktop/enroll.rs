//! A new device of an existing account: asks to join it, shows the emoji to
//! compare with the account's other device while the user approves there,
//! or restores the account with the recovery key.

use crate::shared::theme_parts::{SafeTone, safe_text};
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::Enrolling;
use refmd_engine::session::{SessionEvent, SyncStatus};

use super::backend::Backend;
use crate::i18n::{tr, tr_with};

pub enum EnrollEvent {
    /// This device is a full device of the account.
    Enrolled,
    /// The user gave up; the device's data is deleted.
    Cancel,
    /// The user lost every device and the recovery key, and starts over
    /// with a new account and display name.
    Reset(String),
}

pub struct EnrollView {
    backend: Rc<Backend>,
    progress: Enrolling,
    /// The screen's main control, which takes focus when the request's
    /// progress changes (WCAG 2.4.3): the emoji to compare, asking again,
    /// or restoring with the recovery key.
    main_focus: FocusHandle,
    refocus: bool,
    status: SyncStatus,
    /// How many full devices of the account are connected, once known.
    online: Option<u32>,
    recovery: Entity<InputState>,
    using_recovery_key: bool,
    /// The confirmation of starting over with a new account, while shown.
    reset: Option<Entity<crate::shared::account_reset::ResetForm>>,
    error: Option<SharedString>,
    _events: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EnrollEvent> for EnrollView {}

impl EnrollView {
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recovery = cx.new(|cx| {
            InputState::new(window, cx).placeholder("XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-…")
        });
        let subscription = cx.subscribe_in(&recovery, window, |this, _, event, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.restore(cx);
            }
        });
        let events = backend.take_session_events().map(|mut events| {
            cx.spawn(async move |this, cx| {
                while let Some(event) = events.recv().await {
                    let enrolled = event == SessionEvent::Enrollment(Enrolling::Enrolled);
                    if this
                        .update(cx, |this, cx| this.on_session_event(event, cx))
                        .is_err()
                    {
                        return;
                    }
                    if enrolled {
                        this.update(cx, move |this, cx| {
                            this.backend.restore_events(events);
                            cx.emit(EnrollEvent::Enrolled);
                        })
                        .ok();
                        return;
                    }
                }
            })
        });
        Self {
            backend,
            progress: Enrolling::NotRequested,
            main_focus: cx.focus_handle().tab_stop(true),
            refocus: true,
            status: SyncStatus::Connecting,
            online: None,
            recovery,
            using_recovery_key: false,
            reset: None,
            error: None,
            _events: events,
            _subscriptions: vec![subscription],
        }
    }

    pub fn progress(&self) -> &Enrolling {
        &self.progress
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Shows what the session reports.
    pub fn on_session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Enrollment(progress) => {
                if progress != self.progress {
                    self.refocus = true;
                }
                self.progress = progress;
            }
            SessionEvent::Status(SyncStatus::SignedOut | SyncStatus::Revoked) => {
                self.status = SyncStatus::SignedOut;
                cx.emit(EnrollEvent::Cancel);
            }
            SessionEvent::Status(status) => self.status = status,
            SessionEvent::DevicesOnline(full) => self.online = Some(full),
            _ => {}
        }
        cx.notify();
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        // Recovery keys are read without regard to case, spaces, or dashes;
        // the key is sent in the form it is shown in.
        let key = self.recovery.read(cx).value().trim().to_ascii_uppercase();
        if key.is_empty() {
            self.error = Some(tr("enroll.enter_recovery_key"));
        } else {
            match self.backend.restore_with_recovery_key(&key) {
                Ok(()) => self.error = None,
                Err(message) => self.error = Some(message.into()),
            }
        }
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

    fn ask_again(&mut self, cx: &mut Context<Self>) {
        self.error = self.backend.request_enrollment().err().map(Into::into);
        cx.notify();
    }

    fn render_progress(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let focus = self.main_focus.clone();
        let ask_again = |cx: &mut Context<Self>| {
            Button::new("ask-again")
                .track_focus(&focus)
                .label(tr("enrollment.ask_again"))
                .on_click(cx.listener(|this, _, _, cx| this.ask_again(cx)))
        };
        match &self.progress {
            Enrolling::Compare { emoji } => v_flex()
                .gap_3()
                .child(safe_text(
                    tr("enrollment.compare_here"),
                    SafeTone::Normal,
                    cx,
                ))
                .child(crate::shared::enrollment::emoji_row(
                    "enrollment-emoji",
                    emoji,
                    false,
                    tr("enrollment.compare_here"),
                    &self.main_focus,
                    cx,
                ))
                .into_any_element(),
            Enrolling::Enrolled => Label::new(tr("enroll.added")).into_any_element(),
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
                    (SyncStatus::Offline(_), _) => tr("enroll.offline"),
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
                            .on_click(cx.listener(|this, _, _, cx| this.restore(cx))),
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
                        tr("enroll.title"),
                    ))
                    .child(Label::new(tr("enroll.hint")).text_color(cx.theme().muted_foreground))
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
