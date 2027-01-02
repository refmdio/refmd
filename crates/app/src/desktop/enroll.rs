//! A new device of an existing account: asks to join it, shows the emoji to
//! compare with the account's other device while the user approves there,
//! or restores the account with the recovery key.

use std::rc::Rc;

use gpui_kit::*;
use refmd_engine::Enrolling;
use refmd_engine::session::{SessionEvent, SyncStatus};

use super::backend::Backend;
use crate::i18n::tr;
use crate::shared::enroll_view::{EnrollCopy, EnrollState};
use crate::shared::enrollment::EnrollProgress;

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
    status: SyncStatus,
    state: EnrollState,
    _events: Option<Task<()>>,
}

impl EventEmitter<EnrollEvent> for EnrollView {}

impl EnrollView {
    pub fn new(backend: Rc<Backend>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = EnrollState::new(
            "XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-…",
            |this: &mut Self, _, cx| this.restore(cx),
            window,
            cx,
        );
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
            status: SyncStatus::Connecting,
            state,
            _events: events,
        }
    }

    /// Shows what the session reports.
    pub fn on_session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Enrollment(progress) => {
                if progress != self.progress {
                    self.state.refocus = true;
                }
                self.progress = progress;
            }
            SessionEvent::Status(SyncStatus::SignedOut | SyncStatus::Revoked) => {
                self.status = SyncStatus::SignedOut;
                cx.emit(EnrollEvent::Cancel);
            }
            SessionEvent::Status(status) => self.status = status,
            SessionEvent::DevicesOnline(full) => self.state.online = Some(full),
            _ => {}
        }
        cx.notify();
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        match self.state.recovery_key(cx) {
            Err(message) => self.state.error = Some(message),
            Ok(key) => match self.backend.restore_with_recovery_key(&key) {
                Ok(()) => self.state.error = None,
                Err(message) => self.state.error = Some(message.into()),
            },
        }
        cx.notify();
    }

    pub fn set_reset_busy(&self, busy: bool, cx: &mut App) {
        self.state.set_reset_busy(busy, cx);
    }

    fn offer_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.offer_reset(
            |this: &mut Self| &mut this.state,
            |_, name, cx| cx.emit(EnrollEvent::Reset(name)),
            window,
            cx,
        );
    }

    fn ask_again(&mut self, cx: &mut Context<Self>) {
        self.state.error = self.backend.request_enrollment().err().map(Into::into);
        cx.notify();
    }
}

impl Render for EnrollView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = match &self.progress {
            Enrolling::Compare { emoji } => EnrollProgress::Compare(*emoji),
            Enrolling::Enrolled => EnrollProgress::Enrolled,
            Enrolling::Declined => EnrollProgress::Declined,
            Enrolling::Expired => EnrollProgress::Expired,
            Enrolling::NotRequested | Enrolling::Waiting => EnrollProgress::Waiting {
                offline: matches!(self.status, SyncStatus::Offline(_)),
                online: self.state.online,
            },
        };
        self.state.render(
            |this: &mut Self| &mut this.state,
            EnrollCopy {
                title: tr("enroll.title"),
                hint: tr("enroll.hint"),
                added_label: tr("enroll.added"),
                offline_label: tr("enroll.offline"),
            },
            progress,
            |this, _, cx| this.ask_again(cx),
            |this, _, cx| this.restore(cx),
            |this, window, cx| this.offer_reset(window, cx),
            |_, _, cx| cx.emit(EnrollEvent::Cancel),
            window,
            cx,
        )
    }
}
