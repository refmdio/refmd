//! Shared startup screen and progress state for Web and Desktop clients.
//!
//! Displays a calm, restrained user-facing step phrase above a small GPUI Kit
//! [`Progress`] bar (indeterminate when no percentage is known yet, or smooth
//! `0..=100%` determinate progress when reported).

use gpui_kit::component::label::Label;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::*;

use crate::i18n::tr;

/// High-level user-facing startup step shown while opening notes or signing out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StartupStep {
    /// Confirming session before local workspaces load.
    #[cfg(any(target_arch = "wasm32", test))]
    CheckingSignIn,
    /// Loading account and workspaces from local storage.
    #[cfg(any(target_arch = "wasm32", test))]
    LoadingWorkspaces,
    /// Finalizing and opening notes into the workbench.
    #[default]
    OpeningNotes,
    /// Ending the current session and returning to sign-in.
    #[cfg(any(target_arch = "wasm32", test))]
    SigningOut,
}

impl StartupStep {
    /// Localized user-facing status phrase for this step.
    pub fn label(self) -> SharedString {
        match self {
            #[cfg(any(target_arch = "wasm32", test))]
            Self::CheckingSignIn => tr("app.opening_checking_sign_in"),
            #[cfg(any(target_arch = "wasm32", test))]
            Self::LoadingWorkspaces => tr("app.opening_workspaces"),
            Self::OpeningNotes => tr("app.opening"),
            #[cfg(any(target_arch = "wasm32", test))]
            Self::SigningOut => tr("app.signing_out"),
        }
    }
}

#[cfg(any(target_arch = "wasm32", test))]
impl From<refmd_model::OpeningStep> for StartupStep {
    fn from(step: refmd_model::OpeningStep) -> Self {
        match step {
            refmd_model::OpeningStep::CheckingSignIn => Self::CheckingSignIn,
            refmd_model::OpeningStep::LoadingWorkspaces => Self::LoadingWorkspaces,
            refmd_model::OpeningStep::OpeningNotes => Self::OpeningNotes,
        }
    }
}

/// Retained state of the startup progress indicator while `Screen::Starting` is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpeningState {
    step: StartupStep,
    percent: Option<u8>,
}

impl Default for OpeningState {
    fn default() -> Self {
        Self::for_notes()
    }
}

impl OpeningState {
    /// Initial state when starting an authenticated account session (`Call::Start`).
    #[cfg(any(target_arch = "wasm32", test))]
    pub const fn for_sign_in_check() -> Self {
        Self {
            step: StartupStep::CheckingSignIn,
            percent: None,
        }
    }

    /// Initial state when opening notes directly (desktop startup or guest share link).
    pub const fn for_notes() -> Self {
        Self {
            step: StartupStep::OpeningNotes,
            percent: None,
        }
    }

    /// State shown while ending the session or switching accounts on the web client.
    #[cfg(any(target_arch = "wasm32", test))]
    pub const fn for_signing_out() -> Self {
        Self {
            step: StartupStep::SigningOut,
            percent: None,
        }
    }

    pub const fn step(self) -> StartupStep {
        self.step
    }

    pub const fn percent(self) -> Option<u8> {
        self.percent
    }

    /// Applies an incoming `(step, percent)` update, clamping `percent` to `0..=100`.
    /// Returns `true` if the visible state changed.
    #[cfg(any(target_arch = "wasm32", test))]
    pub fn update(&mut self, step: StartupStep, percent: Option<u8>) -> bool {
        let clamped = percent.map(|pct| pct.min(100));
        if self.step == step && self.percent == clamped {
            return false;
        }
        self.step = step;
        self.percent = clamped;
        true
    }
}

/// Renders the centered startup screen shared across Web and Desktop.
pub fn render_opening_screen(state: OpeningState, cx: &App) -> AnyElement {
    let step_label = state.step().label();
    let progress = match state.percent() {
        Some(pct) => Progress::new("app-opening-progress")
            .small()
            .loading(false)
            .value(f32::from(pct))
            .accessibility_label(step_label.clone()),
        None => Progress::new("app-opening-progress")
            .small()
            .loading(true)
            .accessibility_label(step_label.clone()),
    };
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(cx.theme().background)
        .child(
            v_flex()
                .w_56()
                .max_w_full()
                .px_6()
                .items_center()
                .gap_3()
                .child(
                    Label::new(step_label)
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(progress),
        )
        .into_any_element()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, Render,
        Styled as _, TestAppContext, Window, WindowBounds, WindowOptions, div, px, size,
    };
    use refmd_model::OpeningStep;

    use super::{OpeningState, StartupStep, render_opening_screen};

    struct OpeningHarness {
        state: OpeningState,
        is_starting: bool,
    }

    impl OpeningHarness {
        fn on_worker_message(&mut self, msg: &refmd_model::WorkerMessage, cx: &mut Context<Self>) {
            if let refmd_model::WorkerMessage::OpeningProgress { step, percent } = msg
                && self.is_starting
                && self.state.update((*step).into(), *percent)
            {
                cx.notify();
            }
        }
    }

    impl Render for OpeningHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if self.is_starting {
                render_opening_screen(self.state, cx)
            } else {
                div().id("workbench-mounted").size_full().into_any_element()
            }
        }
    }

    #[test]
    fn opening_state_tracks_steps_clamps_percent_and_resets() {
        let mut state = OpeningState::for_sign_in_check();
        assert_eq!(state.step(), StartupStep::CheckingSignIn);
        assert_eq!(state.percent(), None);

        // Duplicate update returns false so callers don't schedule redundant redraws.
        assert!(!state.update(StartupStep::CheckingSignIn, None));

        // Transition to LoadingWorkspaces with determinate progress.
        assert!(state.update(OpeningStep::LoadingWorkspaces.into(), Some(45)));
        assert_eq!(state.step(), StartupStep::LoadingWorkspaces);
        assert_eq!(state.percent(), Some(45));

        // Out-of-range percentages clamp cleanly to 100.
        assert!(state.update(OpeningStep::OpeningNotes.into(), Some(180)));
        assert_eq!(state.step(), StartupStep::OpeningNotes);
        assert_eq!(state.percent(), Some(100));

        // Resetting for guest share-link startup starts at OpeningNotes with indeterminate bar.
        state = OpeningState::for_notes();
        assert_eq!(state.step(), StartupStep::OpeningNotes);
        assert_eq!(state.percent(), None);

        // Signing out / switching account starts at SigningOut with indeterminate bar.
        state = OpeningState::for_signing_out();
        assert_eq!(state.step(), StartupStep::SigningOut);
        assert_eq!(state.percent(), None);
    }

    #[gpui_kit::test]
    fn opening_screen_renders_progress_steps_without_technical_jargon(cx: &mut TestAppContext) {
        assert_eq!(
            rust_i18n::t!("app.opening_checking_sign_in", locale = "ja"),
            "サインインを確認しています"
        );
        assert_eq!(
            rust_i18n::t!("app.opening_workspaces", locale = "ja"),
            "ワークスペースを読み込んでいます"
        );
        assert_eq!(
            rust_i18n::t!("app.opening", locale = "ja"),
            "ノートを開いています"
        );
        assert_eq!(
            rust_i18n::t!("app.signing_out", locale = "ja"),
            "サインアウトしています"
        );
        assert_eq!(
            rust_i18n::t!("app.signing_out", locale = "en"),
            "Signing out"
        );

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });

        let (handle, harness) = crate::shared::open_test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(900.), px(600.)),
                ))),
                ..Default::default()
            },
            cx,
            |_, cx| {
                cx.new(|_| OpeningHarness {
                    state: OpeningState::for_sign_in_check(),
                    is_starting: true,
                })
            },
        )
        .expect("open test window");

        // 1. Initial `Call::Start` screen: "Checking your sign-in" + indeterminate Progress.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let bar = window.find("app-opening-progress");
            assert!(bar.visible());
            assert_eq!(bar.label(), Some("Checking your sign-in"));
        })
        .unwrap();

        // 2. Worker reports `LoadingWorkspaces` at 40%.
        cx.update_window(handle, |_, window, cx| {
            harness.update(cx, |h, cx| {
                h.on_worker_message(
                    &refmd_model::WorkerMessage::OpeningProgress {
                        step: OpeningStep::LoadingWorkspaces,
                        percent: Some(40),
                    },
                    cx,
                );
            });
            window.render_frame(cx);
            let bar = window.find("app-opening-progress");
            assert!(bar.visible());
            assert_eq!(bar.label(), Some("Loading your workspaces"));
        })
        .unwrap();

        // 3. Worker reports `OpeningNotes` at 85%.
        cx.update_window(handle, |_, window, cx| {
            harness.update(cx, |h, cx| {
                h.on_worker_message(
                    &refmd_model::WorkerMessage::OpeningProgress {
                        step: OpeningStep::OpeningNotes,
                        percent: Some(85),
                    },
                    cx,
                );
            });
            window.render_frame(cx);
            let bar = window.find("app-opening-progress");
            assert!(bar.visible());
            assert_eq!(bar.label(), Some("Opening your notes"));
        })
        .unwrap();

        // 4. Signing out screen renders "Signing out" with an indeterminate progress bar.
        cx.update_window(handle, |_, window, cx| {
            harness.update(cx, |h, cx| {
                h.state = OpeningState::for_signing_out();
                cx.notify();
            });
            window.render_frame(cx);
            let bar = window.find("app-opening-progress");
            assert!(bar.visible());
            assert_eq!(bar.label(), Some("Signing out"));
        })
        .unwrap();

        // 5. Once leaving `Screen::Starting`, late `OpeningProgress` messages are ignored.
        cx.update_window(handle, |_, window, cx| {
            harness.update(cx, |h, cx| {
                h.is_starting = false;
                h.state = OpeningState::for_sign_in_check();
                h.on_worker_message(
                    &refmd_model::WorkerMessage::OpeningProgress {
                        step: OpeningStep::OpeningNotes,
                        percent: Some(99),
                    },
                    cx,
                );
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("app-opening-progress").is_none());
            assert_eq!(harness.read(cx).state.percent(), None);
        })
        .unwrap();
    }
}
