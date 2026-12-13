//! A new device of an existing account: asks to join it, shows the emoji to
//! compare with the account's other device while the user approves there,
//! or restores the account with the recovery key.

use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use refmd_engine::Enrolling;
use refmd_engine::session::{SessionEvent, SyncStatus};

use super::backend::Backend;
use crate::i18n::tr;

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
            InputState::new(window, cx)
                .placeholder("XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-…")
                .masked(true)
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
}

impl Render for EnrollView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::shared::enrollment::{
            EnrollHandlers, EnrollProgress, EnrollScreenProps, render_enroll_screen,
        };
        if std::mem::take(&mut self.refocus) && !self.using_recovery_key {
            window.focus(&self.main_focus, cx);
        }
        let progress = match &self.progress {
            Enrolling::Compare { emoji } => EnrollProgress::Compare(*emoji),
            Enrolling::Enrolled => EnrollProgress::Enrolled,
            Enrolling::Declined => EnrollProgress::Declined,
            Enrolling::Expired => EnrollProgress::Expired,
            Enrolling::NotRequested | Enrolling::Waiting => EnrollProgress::Waiting {
                offline: matches!(self.status, SyncStatus::Offline(_)),
                online: self.online,
            },
        };
        render_enroll_screen(
            EnrollScreenProps {
                title: tr("enroll.title"),
                hint: tr("enroll.hint"),
                added_label: tr("enroll.added"),
                offline_label: tr("enroll.offline"),
                progress,
                main_focus: &self.main_focus,
                recovery_input: &self.recovery,
                using_recovery_key: self.using_recovery_key,
                restoring: false,
                error: self.error.clone(),
                reset: self.reset.clone(),
            },
            EnrollHandlers {
                on_ask_again: Box::new(cx.listener(|this, _, _, cx| this.ask_again(cx))),
                on_back: Box::new(cx.listener(|this, _, _, cx| {
                    this.using_recovery_key = false;
                    this.error = None;
                    cx.notify();
                })),
                on_restore: Box::new(cx.listener(|this, _, _, cx| this.restore(cx))),
                on_offer_reset: Box::new(
                    cx.listener(|this, _, window, cx| this.offer_reset(window, cx)),
                ),
                on_cancel: Box::new(cx.listener(|_, _, _, cx| cx.emit(EnrollEvent::Cancel))),
                on_use_recovery_key: Box::new(cx.listener(|this, _, window, cx| {
                    this.using_recovery_key = true;
                    this.recovery
                        .update(cx, |input, cx| input.focus(window, cx));
                    cx.notify();
                })),
            },
            cx,
        )
    }
}
