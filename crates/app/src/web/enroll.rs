//! Adding this browser to an account created on another device: the
//! browser asks to join, and another device of the account approves it after
//! both show the same emoji, or the recovery key restores the account here
//! (key hierarchy, sections 2.5 and 2.7).

use std::rc::Rc;

use gpui_kit::*;
use refmd_web_api::{Call, Enrolling, Status};

use super::bridge::Bridge;
use crate::i18n::{tr, tr_with};
use crate::shared::enroll_view::{EnrollCopy, EnrollState};
use crate::shared::enrollment::EnrollProgress;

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
    status: Status,
    state: EnrollState,
    _task: Option<Task<()>>,
}

impl EventEmitter<EnrollEvent> for EnrollView {}

impl EnrollView {
    pub fn new(bridge: Rc<Bridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = EnrollState::new(
            "XXXX-XXXX-…",
            |this: &mut Self, window, cx| this.restore(window, cx),
            window,
            cx,
        );
        Self {
            bridge,
            progress: Enrolling::NotRequested,
            status: Status::Connecting,
            state,
            _task: None,
        }
    }

    pub fn set_progress(&mut self, progress: Enrolling, cx: &mut Context<Self>) {
        if progress != self.progress {
            self.state.refocus = true;
        }
        self.progress = progress;
        cx.notify();
    }

    pub fn set_online(&mut self, full: u32, cx: &mut Context<Self>) {
        self.state.online = Some(full);
        cx.notify();
    }

    pub fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = status;
        cx.notify();
    }

    pub fn set_reset_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.state.set_reset_busy(busy, cx);
    }

    fn ask_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self.bridge.call(Call::RequestEnrollment);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.state.error = result.err().map(Into::into);
                cx.notify();
            })
            .ok();
        }));
    }

    fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = match self.state.recovery_key(cx) {
            Ok(key) => key,
            Err(message) => {
                self.state.error = Some(message);
                cx.notify();
                return;
            }
        };
        self.state.restoring = true;
        self.state.error = None;
        let request = self.bridge.call(Call::RestoreWithRecoveryKey { key });
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                this.state.restoring = false;
                match result {
                    Err(error) if error == refmd_web_api::WRONG_RECOVERY_KEY => {
                        this.state.error = Some(tr("account.wrong_recovery_key"));
                    }
                    Err(error) => {
                        this.state.error =
                            Some(tr_with("web.recovery_failed", &[("error", &error)]));
                    }
                    Ok(_) => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn offer_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.offer_reset(
            |this: &mut Self| &mut this.state,
            |_, name, cx| cx.emit(EnrollEvent::Reset(name)),
            window,
            cx,
        );
    }
}

impl Render for EnrollView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = match &self.progress {
            Enrolling::Compare { emoji } => {
                let emoji: [u8; 7] = emoji.as_slice().try_into().unwrap_or_default();
                EnrollProgress::Compare(emoji)
            }
            Enrolling::Enrolled => EnrollProgress::Enrolled,
            Enrolling::Declined => EnrollProgress::Declined,
            Enrolling::Expired => EnrollProgress::Expired,
            Enrolling::NotRequested | Enrolling::Waiting => EnrollProgress::Waiting {
                offline: matches!(self.status, Status::Offline { .. }),
                online: self.state.online,
            },
        };
        self.state.render(
            |this: &mut Self| &mut this.state,
            EnrollCopy {
                title: tr("web.add_title"),
                hint: tr("web.enroll_hint"),
                added_label: tr("web.added"),
                offline_label: tr("web.enroll_offline"),
            },
            progress,
            |this, window, cx| this.ask_again(window, cx),
            |this, window, cx| this.restore(window, cx),
            |this, window, cx| this.offer_reset(window, cx),
            |_, _, cx| cx.emit(EnrollEvent::Cancel),
            window,
            cx,
        )
    }
}
