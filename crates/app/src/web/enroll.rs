//! Adding this browser to an account created on another device: the
//! browser asks to join, and another device of the account approves it after
//! both show the same emoji, or the recovery key restores the account here
//! (key hierarchy, sections 2.5 and 2.7).

use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use refmd_web_api::{Call, Enrolling, Status};

use super::bridge::Bridge;
use crate::i18n::{tr, tr_with};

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
            Enrolling::Compare { emoji } => {
                let emoji: [u8; 7] = emoji.as_slice().try_into().unwrap_or_default();
                EnrollProgress::Compare(emoji)
            }
            Enrolling::Enrolled => EnrollProgress::Enrolled,
            Enrolling::Declined => EnrollProgress::Declined,
            Enrolling::Expired => EnrollProgress::Expired,
            Enrolling::NotRequested | Enrolling::Waiting => EnrollProgress::Waiting {
                offline: matches!(self.status, Status::Offline { .. }),
                online: self.online,
            },
        };
        render_enroll_screen(
            EnrollScreenProps {
                title: tr("web.add_title"),
                hint: tr("web.enroll_hint"),
                added_label: tr("web.added"),
                offline_label: tr("web.enroll_offline"),
                progress,
                main_focus: &self.main_focus,
                recovery_input: &self.recovery,
                using_recovery_key: self.using_recovery_key,
                restoring: self.restoring,
                error: self.error.clone(),
                reset: self.reset.clone(),
            },
            EnrollHandlers {
                on_ask_again: Box::new(
                    cx.listener(|this, _, window, cx| this.ask_again(window, cx)),
                ),
                on_back: Box::new(cx.listener(|this, _, _, cx| {
                    this.using_recovery_key = false;
                    this.error = None;
                    cx.notify();
                })),
                on_restore: Box::new(cx.listener(|this, _, window, cx| this.restore(window, cx))),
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
