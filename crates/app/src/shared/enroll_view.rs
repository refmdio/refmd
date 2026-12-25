//! Shared state and rendering controller for the device-enrollment screens on
//! both desktop (`desktop::enroll`) and web (`web::enroll`).
//!
//! Keeps focus management, recovery-key input normalization, and the
//! account-reset confirmation dialog (with bounded single-slot subscription
//! cleanup) in one place.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use crate::i18n::tr;
use crate::shared::account_reset::{ResetEvent, ResetForm};
use crate::shared::enrollment::{
    EnrollHandlers, EnrollProgress, EnrollScreenProps, render_enroll_screen,
};

/// Localized copy that differs between the desktop ("device") and web
/// ("browser") enrollment screens.
pub struct EnrollCopy {
    pub title: SharedString,
    pub hint: SharedString,
    pub added_label: SharedString,
    pub offline_label: SharedString,
}

/// Shared UI state owned by both desktop and web `EnrollView`.
pub struct EnrollState {
    pub main_focus: FocusHandle,
    pub refocus: bool,
    /// How many full devices of the account are connected, once known.
    pub online: Option<u32>,
    pub recovery: Entity<InputState>,
    pub using_recovery_key: bool,
    pub restoring: bool,
    /// The confirmation of starting over with a new account, while shown.
    pub reset: Option<Entity<ResetForm>>,
    pub error: Option<SharedString>,
    /// Single-slot subscription for the active `ResetForm`; dropped on close or
    /// re-open so repeated cancel/reopen cycles never accumulate subscriptions.
    reset_subscription: Option<Subscription>,
    _recovery_subscription: Subscription,
}

impl EnrollState {
    pub fn new<V: 'static>(
        placeholder: &'static str,
        on_enter: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let recovery = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .masked(true)
        });
        let recovery_subscription =
            cx.subscribe_in(&recovery, window, move |this, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    on_enter(this, window, cx);
                }
            });
        Self {
            main_focus: cx.focus_handle().tab_stop(true),
            refocus: true,
            online: None,
            recovery,
            using_recovery_key: false,
            restoring: false,
            reset: None,
            error: None,
            reset_subscription: None,
            _recovery_subscription: recovery_subscription,
        }
    }

    /// Reads and normalizes the recovery key input, returning a user-facing
    /// error message when empty.
    pub fn recovery_key(&self, cx: &App) -> Result<String, SharedString> {
        let key = self.recovery.read(cx).value().trim().to_ascii_uppercase();
        if key.is_empty() {
            Err(tr("enroll.enter_recovery_key"))
        } else {
            Ok(key)
        }
    }

    /// Opens the account-reset confirmation form, replacing any prior reset
    /// subscription cleanly.
    pub fn offer_reset<V: 'static>(
        &mut self,
        get_state: fn(&mut V) -> &mut Self,
        on_confirm: impl Fn(&mut V, String, &mut Context<V>) + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let form = cx.new(|cx| ResetForm::new(window, cx));
        self.reset_subscription =
            Some(cx.subscribe(&form, move |this, _, event, cx| match event {
                ResetEvent::Confirm(name) => on_confirm(this, name.clone(), cx),
                ResetEvent::Cancel => {
                    let state = get_state(this);
                    state.reset = None;
                    state.reset_subscription = None;
                    cx.notify();
                }
            }));
        self.reset = Some(form);
        cx.notify();
    }

    /// Sets the busy state of the open account-reset form, if any.
    #[cfg(target_arch = "wasm32")]
    pub fn set_reset_busy(&self, busy: bool, cx: &mut App) {
        if let Some(form) = &self.reset {
            form.update(cx, |form, cx| form.set_busy(busy, cx));
        }
    }

    /// Renders the enrollment screen and handles focus + shared UI transitions.
    #[allow(clippy::too_many_arguments)]
    pub fn render<V: 'static>(
        &mut self,
        get_state: fn(&mut V) -> &mut Self,
        copy: EnrollCopy,
        progress: EnrollProgress,
        on_ask_again: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        on_restore: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        on_offer_reset: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        on_cancel: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> impl IntoElement {
        if std::mem::take(&mut self.refocus) && !self.using_recovery_key {
            window.focus(&self.main_focus, cx);
        }
        render_enroll_screen(
            EnrollScreenProps {
                title: copy.title,
                hint: copy.hint,
                added_label: copy.added_label,
                offline_label: copy.offline_label,
                progress,
                main_focus: &self.main_focus,
                recovery_input: &self.recovery,
                using_recovery_key: self.using_recovery_key,
                restoring: self.restoring,
                error: self.error.clone(),
                reset: self.reset.clone(),
            },
            EnrollHandlers {
                on_ask_again: Box::new(cx.listener(move |this, _, window, cx| {
                    on_ask_again(this, window, cx);
                })),
                on_back: Box::new(cx.listener(move |this, _, _, cx| {
                    let state = get_state(this);
                    state.using_recovery_key = false;
                    state.error = None;
                    cx.notify();
                })),
                on_restore: Box::new(cx.listener(move |this, _, window, cx| {
                    on_restore(this, window, cx);
                })),
                on_offer_reset: Box::new(cx.listener(move |this, _, window, cx| {
                    on_offer_reset(this, window, cx);
                })),
                on_cancel: Box::new(cx.listener(move |this, _, window, cx| {
                    on_cancel(this, window, cx);
                })),
                on_use_recovery_key: Box::new(cx.listener(move |this, _, window, cx| {
                    let state = get_state(this);
                    state.using_recovery_key = true;
                    state
                        .recovery
                        .update(cx, |input, cx| input.focus(window, cx));
                    cx.notify();
                })),
            },
            cx,
        )
    }
}
