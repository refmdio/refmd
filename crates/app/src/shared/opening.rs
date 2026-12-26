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
#[cfg(any(target_arch = "wasm32", test))]
use crate::i18n::tr_with;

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
impl From<refmd_web_api::OpeningStep> for StartupStep {
    fn from(step: refmd_web_api::OpeningStep) -> Self {
        match step {
            refmd_web_api::OpeningStep::CheckingSignIn => Self::CheckingSignIn,
            refmd_web_api::OpeningStep::LoadingWorkspaces => Self::LoadingWorkspaces,
            refmd_web_api::OpeningStep::OpeningNotes => Self::OpeningNotes,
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

/// Context in which a web shell operation failed, determining the localized
/// user-facing message template when the error is not a storage-busy condition.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebFailureKind {
    EngineStart,
    OpenNotes,
    DeleteLocalData,
    GuestLink,
}

/// Whether `error` is a raw browser OPFS / synchronous-access-handle contention
/// message that should never be exposed verbatim in user-facing UI.
///
/// Explicitly excludes non-contention DOM exceptions (`QuotaExceededError`,
/// `SecurityError`, `NotSupportedError`, `NotAllowedError`), which `sqlite-wasm-vfs`
/// also prefixes with `"acquire sync access handle: ..."`.
#[cfg(any(target_arch = "wasm32", test))]
pub fn is_storage_busy_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if lower.contains("quotaexceedederror")
        || lower.contains("securityerror")
        || lower.contains("notsupportederror")
        || lower.contains("notallowederror")
    {
        return false;
    }
    lower.contains("nomodificationallowederror")
        || lower.contains("another open access handle")
        || lower.contains("access handle is already open")
        || lower.contains("already owned by another pool")
        || lower.contains("directoryinuse")
        || lower.contains("directory is already in use")
        || lower.contains("pool has open files")
        || lower.contains("another pool management operation is in progress")
        || lower.contains("file is in use")
        || lower.contains("database is locked")
        || lower.contains("locked")
}

/// Tracks whether a sign-out is in flight or failed awaiting retry so clicking
/// `[再試行]` on `Screen::Failed` retries sign-out (and wipes `account`) rather
/// than reopening the account via `Call::Start`.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingSignOut {
    active: bool,
    account: Option<String>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl PendingSignOut {
    pub fn begin(&mut self, torn_down_account: Option<String>) {
        if let Some(account) = torn_down_account {
            self.account = Some(account);
        }
        self.active = true;
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    pub fn finish(&mut self) -> Option<String> {
        self.active = false;
        self.account.take()
    }
}

/// Resolves the share-link URL to open on initial load or retry: records the
/// full URL when `#secret` is present, and restores the saved `#secret` URL on
/// retry when the browser address bar has stripped the fragment (even if query
/// parameters are present).
#[cfg(any(target_arch = "wasm32", test))]
pub fn resolve_share_link_url(
    current_url: String,
    pending_share_url: &mut Option<String>,
) -> String {
    if current_url.contains('#') {
        *pending_share_url = Some(current_url.clone());
        current_url
    } else if let Some(saved) = pending_share_url.as_ref()
        && saved.split(['?', '#']).next() == current_url.split(['?', '#']).next()
    {
        saved.clone()
    } else {
        current_url
    }
}

/// Maps a raw web worker or browser error string to clean, localized
/// user-facing copy without leaking internal DOM/VFS exception dumps.
#[cfg(any(target_arch = "wasm32", test))]
pub fn format_web_failure(kind: WebFailureKind, error: &str) -> SharedString {
    if is_storage_busy_error(error) {
        return tr("web.storage_busy");
    }
    match kind {
        WebFailureKind::EngineStart => tr_with("web.engine_failed", &[("error", error)]),
        WebFailureKind::OpenNotes => tr_with("web.open_failed", &[("error", error)]),
        WebFailureKind::DeleteLocalData => tr_with("web.delete_failed", &[("error", error)]),
        WebFailureKind::GuestLink => SharedString::from(error.to_owned()),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, Render,
        Styled as _, TestAppContext, Window, WindowBounds, WindowOptions, div, px, size,
    };
    use refmd_web_api::OpeningStep;

    use super::{
        OpeningState, PendingSignOut, StartupStep, WebFailureKind, format_web_failure,
        is_storage_busy_error, render_opening_screen, resolve_share_link_url,
    };

    struct OpeningHarness {
        state: OpeningState,
        is_starting: bool,
    }

    impl OpeningHarness {
        fn on_worker_message(
            &mut self,
            msg: &refmd_web_api::WorkerMessage,
            cx: &mut Context<Self>,
        ) {
            if let refmd_web_api::WorkerMessage::OpeningProgress { step, percent } = msg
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

    #[test]
    fn storage_busy_errors_map_to_clean_localized_copy_without_browser_jargon() {
        let raw_opfs = "acquire sync access handle: NoModificationAllowedError: Failed to execute 'createSyncAccessHandle' on 'FileSystemFileHandle': Access Handles cannot be created if there is another open Access Handle or Writable stream associated with the same file.";
        assert!(is_storage_busy_error(raw_opfs));
        assert!(is_storage_busy_error(
            "directory is already owned by another pool: \"refmd\""
        ));
        assert!(is_storage_busy_error(
            "DirectoryInUse(\"refmd-guest-abc-def\")"
        ));
        assert!(is_storage_busy_error("pool has open files"));
        assert!(is_storage_busy_error("database is locked"));

        // Non-contention `createSyncAccessHandle` DOMExceptions must NOT be
        // misclassified as transient storage-busy errors.
        let quota_err = "acquire sync access handle: QuotaExceededError: The requested file operation failed because there is not enough remaining storage quota.";
        assert!(!is_storage_busy_error(quota_err));
        assert!(!is_storage_busy_error(
            "acquire sync access handle: SecurityError: The operation is insecure."
        ));
        assert!(!is_storage_busy_error(
            "acquire sync access handle: NotSupportedError: SyncAccessHandle is unavailable."
        ));
        assert!(!is_storage_busy_error(
            "the server answered with status 503"
        ));
        assert_ne!(
            format_web_failure(WebFailureKind::OpenNotes, quota_err).as_ref(),
            "Another tab or a closing page is still releasing this browser's storage. Wait a moment and try again."
        );

        for contention in [
            raw_opfs,
            "directory is already owned by another pool: \"refmd\"",
            "pool has open files",
        ] {
            for kind in [
                WebFailureKind::EngineStart,
                WebFailureKind::OpenNotes,
                WebFailureKind::DeleteLocalData,
                WebFailureKind::GuestLink,
            ] {
                let rendered = format_web_failure(kind, contention);
                assert_eq!(
                    rendered.as_ref(),
                    "Another tab or a closing page is still releasing this browser's storage. Wait a moment and try again."
                );
                for jargon in [
                    "createSyncAccessHandle",
                    "FileSystemFileHandle",
                    "NoModificationAllowedError",
                    "OPFS",
                    "VFS",
                ] {
                    assert!(
                        !rendered.contains(jargon),
                        "leaked internal jargon {jargon:?} in {rendered:?}"
                    );
                }
            }
        }

        let ja_busy = rust_i18n::t!("web.storage_busy", locale = "ja");
        assert_eq!(
            ja_busy,
            "別のタブまたは前回の読み込みがこのブラウザのデータを閉じています。少し待ってから再試行してください。"
        );
        for jargon in [
            "createSyncAccessHandle",
            "FileSystemFileHandle",
            "NoModificationAllowedError",
            "OPFS",
        ] {
            assert!(!ja_busy.contains(jargon));
        }

        assert_eq!(
            format_web_failure(
                WebFailureKind::GuestLink,
                "This link is open in another tab."
            )
            .as_ref(),
            "This link is open in another tab."
        );
        assert_eq!(
            format_web_failure(
                WebFailureKind::OpenNotes,
                "the server answered with status 503"
            )
            .as_ref(),
            "Couldn't open your notes: the server answered with status 503."
        );
    }

    #[test]
    fn pending_sign_out_preserves_retry_target_and_share_link_url_ignores_query_strings() {
        let mut sign_out = PendingSignOut::default();
        assert!(!sign_out.is_active());
        assert_eq!(sign_out.account(), None);

        // Initial sign-out tears down the active account; if `Call::SignOut` fails,
        // `is_active()` stays true so `[再試行]` retries sign-out, and a retry
        // (`begin(None)`) keeps the original account ID for cleanup.
        sign_out.begin(Some("AAAAAAAAAAAAAAAAAAAAAA".to_owned()));
        assert!(sign_out.is_active());
        assert_eq!(sign_out.account(), Some("AAAAAAAAAAAAAAAAAAAAAA"));

        sign_out.begin(None);
        assert!(sign_out.is_active());
        assert_eq!(sign_out.account(), Some("AAAAAAAAAAAAAAAAAAAAAA"));

        assert_eq!(sign_out.finish().as_deref(), Some("AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(!sign_out.is_active());
        assert_eq!(sign_out.account(), None);

        // Share-link retry preserves `#secret` even when query parameters exist
        // and the browser address bar stripped the fragment after first read.
        let mut pending_url = None;
        let initial =
            "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ?locale=ja#secret-key"
                .to_owned();
        assert_eq!(
            resolve_share_link_url(initial.clone(), &mut pending_url),
            initial
        );
        assert_eq!(
            resolve_share_link_url(
                "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ".to_owned(),
                &mut pending_url,
            ),
            initial
        );
        assert_eq!(
            resolve_share_link_url(
                "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/AQEBAQEBAQEBAQEBAQEBAQ?locale=en"
                    .to_owned(),
                &mut pending_url,
            ),
            initial
        );
        // Different share-link path does not reuse an unrelated link's secret.
        let other =
            "https://app.refmd.io/s/AAAAAAAAAAAAAAAAAAAAAA/BBBBBBBBBBBBBBBBBBBBBB".to_owned();
        assert_eq!(
            resolve_share_link_url(other.clone(), &mut pending_url),
            other
        );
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
                    &refmd_web_api::WorkerMessage::OpeningProgress {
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
                    &refmd_web_api::WorkerMessage::OpeningProgress {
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
                    &refmd_web_api::WorkerMessage::OpeningProgress {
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
