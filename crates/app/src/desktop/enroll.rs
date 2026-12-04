//! A new device of an existing account: waits for another device to add
//! it, showing the code to compare, or restores the account with the
//! recovery key.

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

pub enum EnrollEvent {
    /// This device is a full device of the account.
    Enrolled,
    /// The user gave up; the device's data is deleted.
    Cancel,
}

pub struct EnrollView {
    backend: Rc<Backend>,
    progress: Enrolling,
    status: SyncStatus,
    recovery: Entity<InputState>,
    using_recovery_key: bool,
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
            progress: Enrolling::WaitingForOtherDevice,
            status: SyncStatus::Connecting,
            recovery,
            using_recovery_key: false,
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
            SessionEvent::Enrollment(progress) => self.progress = progress,
            SessionEvent::Status(status) => self.status = status,
            _ => {}
        }
        cx.notify();
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        let key = self.recovery.read(cx).value().trim().to_owned();
        if key.is_empty() {
            self.error = Some("Enter your recovery key.".into());
        } else {
            match self.backend.restore_with_recovery_key(&key) {
                Ok(()) => self.error = None,
                Err(message) => self.error = Some(message.into()),
            }
        }
        cx.notify();
    }

    fn render_progress(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.progress {
            Enrolling::Compare { code } => v_flex()
                .gap_3()
                .child(Label::new(
                    "Check that your other device shows this code, then approve this device there.",
                ))
                .child(
                    div()
                        .id("enrollment-code")
                        .role(Role::Status)
                        .aria_label(SharedString::from(code.clone()))
                        .test_support()
                        .p_3()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_2xl()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(code.clone()),
                )
                .into_any_element(),
            Enrolling::WaitingForCode => Label::new("Connecting to your other device…")
                .text_color(muted)
                .into_any_element(),
            Enrolling::Enrolled => {
                Label::new("This device is added. Opening your notes…").into_any_element()
            }
            Enrolling::WaitingForOtherDevice => {
                let text = match &self.status {
                    SyncStatus::Offline(_) => {
                        "This device is offline. It continues when the connection returns."
                    }
                    _ => {
                        "On a device where you already use RefMD, open Account and choose Add a Device."
                    }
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
            .child(Label::new("Recovery key"))
            .child(
                Input::new(&self.recovery)
                    .id("recovery-key-input")
                    .aria_label("Recovery key"),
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
                            .label("Back")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.using_recovery_key = false;
                                this.error = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("restore-account")
                            .primary()
                            .label("Restore Account")
                            .on_click(cx.listener(|this, _, _, cx| this.restore(cx))),
                    ),
            );
        let waiting = v_flex().gap_4().child(self.render_progress(cx)).child(
            h_flex()
                .justify_between()
                .child(
                    Button::new("cancel-enrollment")
                        .ghost()
                        .label("Cancel")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(EnrollEvent::Cancel))),
                )
                .child(
                    Button::new("use-recovery-key")
                        .label("Use Recovery Key Instead")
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
                        Label::new("Add this device to your account")
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(
                            "Your account's keys are on your other devices. One of them adds this device, or your recovery key restores the account here.",
                        )
                        .text_color(cx.theme().muted_foreground),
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
