//! The web client: the user interface on the page's main thread, and the
//! engine in a dedicated worker that holds the local store and synchronizes
//! it (docs/storage.md, section 3).
//!
//! The browser signs in with the server's pages, which set the session
//! cookie; the worker obtains socket tokens with it.

// The web client's backend, opening failure helpers, and font manifest; tested on native targets.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod backend;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod fonts_manifest;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod opening;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod route;

#[cfg(target_arch = "wasm32")]
pub(crate) mod appearance;
#[cfg(target_arch = "wasm32")]
mod bridge;
#[cfg(target_arch = "wasm32")]
pub(crate) mod browser;
#[cfg(target_arch = "wasm32")]
mod enroll;
#[cfg(target_arch = "wasm32")]
mod extension_bridge;
#[cfg(target_arch = "wasm32")]
pub(crate) mod fonts;
#[cfg(target_arch = "wasm32")]
mod git_relay;
#[cfg(target_arch = "wasm32")]
pub(crate) mod git_sync;
#[cfg(target_arch = "wasm32")]
mod language;
#[cfg(target_arch = "wasm32")]
pub(crate) mod notifications;
#[cfg(target_arch = "wasm32")]
pub(crate) mod nvim;
#[cfg(target_arch = "wasm32")]
mod passkeys;
#[cfg(target_arch = "wasm32")]
mod plugins;
#[cfg(target_arch = "wasm32")]
mod screens;

#[cfg(target_arch = "wasm32")]
use std::rc::Rc;

#[cfg(target_arch = "wasm32")]
use futures::StreamExt as _;
#[cfg(target_arch = "wasm32")]
use gpui_kit::component::button::{Button, ButtonVariants as _};
#[cfg(target_arch = "wasm32")]
use gpui_kit::component::clipboard::Clipboard;
#[cfg(target_arch = "wasm32")]
use gpui_kit::component::form::{Field, Form};
#[cfg(target_arch = "wasm32")]
use gpui_kit::component::input::{Input, InputEvent, InputState};
#[cfg(target_arch = "wasm32")]
use gpui_kit::component::label::Label;
#[cfg(target_arch = "wasm32")]
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
#[cfg(target_arch = "wasm32")]
use gpui_kit::prelude::FluentBuilder as _;
#[cfg(target_arch = "wasm32")]
use gpui_kit::*;
#[cfg(target_arch = "wasm32")]
use refmd_model::{Call, Enrolling, Reply, Start, Status, WorkerMessage};

#[cfg(target_arch = "wasm32")]
use bridge::Bridge;
#[cfg(target_arch = "wasm32")]
use enroll::{EnrollEvent, EnrollView};

#[cfg(target_arch = "wasm32")]
use crate::i18n::{Language, tr, tr_with};
#[cfg(target_arch = "wasm32")]
use crate::shared::opening::OpeningState;
#[cfg(target_arch = "wasm32")]
use crate::shared::panels::members::{HandleAvailability, is_valid_handle_localpart};
#[cfg(target_arch = "wasm32")]
use crate::shared::theme_parts::{PINNED_MONO, SafeTone, protected_surface, safe_text};
#[cfg(target_arch = "wasm32")]
use crate::shared::workbench::{Workbench, WorkbenchEvent};
#[cfg(target_arch = "wasm32")]
use backend::{self as web_backend, WebBackend};
#[cfg(target_arch = "wasm32")]
use opening::{
    PendingSignOut, WebFailureKind, format_web_failure, is_storage_busy_error,
    resolve_share_link_url,
};

/// The backend of the shared interface, over the engine worker.
#[cfg(target_arch = "wasm32")]
type Backend = WebBackend<Bridge>;

#[cfg(target_arch = "wasm32")]
pub use browser::on_mac;
#[cfg(target_arch = "wasm32")]
use language::choose_language;
#[cfg(target_arch = "wasm32")]
pub use language::{LANGUAGE_STORE, apply_language, language_choice, remove_loading_screen};

/// A message for the user about a failed request.
#[cfg(target_arch = "wasm32")]
fn failure(error: &str) -> String {
    if is_storage_busy_error(error) {
        log_web_diagnostic("request", error);
        return tr("web.storage_busy").to_string();
    }
    tr_with("error.other", &[("error", error)]).to_string()
}

#[cfg(target_arch = "wasm32")]
pub(super) fn log_web_diagnostic(context: &str, error: &str) {
    web_sys::console::warn_1(&wasm_bindgen::JsValue::from_str(&format!(
        "[refmd] {context}: {error}"
    )));
}

#[cfg(target_arch = "wasm32")]
pub(super) fn present_web_failure(
    kind: WebFailureKind,
    context: &str,
    error: &str,
) -> SharedString {
    if is_storage_busy_error(error) {
        log_web_diagnostic(context, error);
    }
    format_web_failure(kind, error)
}

#[cfg(target_arch = "wasm32")]
enum Screen {
    Starting,
    /// Signed out: the page is going to the server's sign-in page.
    SignedOut,
    NeedsAccount {
        creating: bool,
        recovery_key: SharedString,
        saved: bool,
        federation_enabled: bool,
        server_name: SharedString,
    },
    RecoveryKey(SharedString),
    OtherDevice,
    /// This browser waits for another device or the recovery key to add it.
    Enrolling(Entity<EnrollView>),
    /// Another tab of this browser has the notes open.
    OpenElsewhere,
    /// This browser's data was written by an incompatible version.
    Incompatible(Entity<crate::shared::incompatible::IncompatibleView>),
    Failed(SharedString),
    Workbench(Entity<Workbench<Backend>>, Rc<Backend>),
    /// Signing in with a passkey, with the server's options once they are
    /// fetched.
    Passkey {
        options: Option<serde_json::Value>,
        busy: bool,
    },
    /// A password-protected share link waiting for its password.
    UnlockLink {
        url: String,
        password: Entity<InputState>,
        unlocking: bool,
        error: Option<SharedString>,
        _subscription: Subscription,
    },
}

#[cfg(target_arch = "wasm32")]
type PopstateHandler = (
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::Event)>,
    Task<()>,
);

#[cfg(target_arch = "wasm32")]
type FileDropHandler = (
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    Task<()>,
);

#[cfg(target_arch = "wasm32")]
enum FileDropEvent {
    Dragging(bool),
    Dropped(Vec<(String, Vec<u8>)>),
}

/// The root view of the web client.
#[cfg(target_arch = "wasm32")]
pub struct WebShell {
    bridge: Option<Rc<Bridge>>,
    /// The active account ID (base64url) once opened or created, used to scope
    /// per-account appearance storage and wipe it on sign-out.
    active_account: Option<String>,
    /// Tracks an in-flight or failed sign-out so `[再試行]` on `Screen::Failed`
    /// retries sign-out and local data deletion instead of reopening notes.
    pending_sign_out: PendingSignOut,
    /// Retained full share-link URL (including `#secret` before the address bar
    /// strips it) so clicking retry after a transient startup error still opens
    /// an unregistered guest link.
    pending_share_url: Option<String>,
    screen: Screen,
    opening_state: OpeningState,
    recovery_saved: bool,
    recovery_key_focus: FocusHandle,
    /// The latest connection state, which the workbench shows when it opens.
    status: Status,
    persistence_requested: bool,
    /// The fonts loaded at start are in, or waited for long enough: until
    /// then no text is drawn, so that the first frame shows no missing
    /// glyphs (fonts::FIRST_PAINT_WAIT).
    fonts_ready: bool,
    /// The plugins of the page, started with the first workbench.
    plugins: Option<Rc<plugins::WebPlugins>>,
    /// Active plugin block renderers shared with the current workbench.
    renderers: Option<std::sync::Arc<plugins::WebRenderers>>,
    /// The display name entered when creating a new account.
    display_name: Entity<InputState>,
    /// The optional federated handle localpart entered when creating a new account.
    handle: Entity<InputState>,
    /// Live server-side availability check state for `handle`.
    handle_availability: HandleAvailability,
    /// Debounced handle availability check task.
    _handle_check: Option<Task<()>>,
    /// The default editing mode chosen when creating a new account.
    open_mode: crate::shared::layout::OpenMode,
    /// Open mode to apply once the newly created account's workbench starts.
    pending_open_mode: Option<crate::shared::layout::OpenMode>,
    /// Federated handle localpart to claim once the newly created account's
    /// workbench starts and finishes initial sync.
    pending_handle: Option<String>,
    /// The welcome tutorial document to open once the newly created account's
    /// workbench starts.
    pending_welcome: Option<crate::shared::ItemId>,
    /// Last enrollment progress emitted by the worker, kept across screen
    /// transitions so first-attempt enrollment never misses early updates.
    last_enrollment: Option<Enrolling>,
    /// Last count of online full devices reported by the worker.
    devices_online: Option<u32>,
    /// Enrollment prompts received before the workbench finished mounting.
    pending_enrollment_prompts: Option<Vec<refmd_model::EnrollmentPrompt>>,
    /// Important worker messages (warnings, rejections, invitations) received
    /// before the workbench finished mounting.
    pending_workbench_messages: Vec<WorkerMessage>,
    /// Whether the worker has already reported `WorkerMessage::CaughtUp` for
    /// the active session before `Screen::Workbench` mounted.
    caught_up: bool,
    _name_subscription: Subscription,
    _handle_subscription: Subscription,
    _tasks: Vec<Task<()>>,
    /// The plugins' background tasks, which run while a workbench is open.
    _plugin_tasks: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _pageshow: Option<PopstateHandler>,
    _popstate: Option<PopstateHandler>,
    _storage_sync: Option<PopstateHandler>,
    _file_drop: Option<FileDropHandler>,
    /// True while the user is dragging files from the OS over the browser tab.
    file_dragging: bool,
}

#[cfg(target_arch = "wasm32")]
impl WebShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        apply_language();
        fonts::install(cx);
        bridge::register_service_worker();
        let display_name = cx.new(|cx| InputState::new(window, cx));
        let handle = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr("federation.handle_placeholder")));
        let name_subscription = cx.subscribe_in(
            &display_name,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    if matches!(
                        this.screen,
                        Screen::NeedsAccount {
                            creating: false,
                            saved: true,
                            ..
                        }
                    ) {
                        this.create_account(window, cx);
                    }
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        );
        let handle_subscription =
            cx.subscribe_in(&handle, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    if matches!(
                        this.screen,
                        Screen::NeedsAccount {
                            creating: false,
                            saved: true,
                            ..
                        }
                    ) {
                        this.create_account(window, cx);
                    }
                }
                InputEvent::Change => {
                    this.schedule_handle_check(cx);
                    cx.notify();
                }
                _ => {}
            });
        let recovery_key_focus = cx.focus_handle().tab_stop(true);
        let mut shell = Self {
            bridge: None,
            active_account: None,
            pending_sign_out: PendingSignOut::default(),
            pending_share_url: None,
            screen: Screen::Starting,
            opening_state: OpeningState::for_sign_in_check(),
            recovery_saved: false,
            recovery_key_focus,
            status: Status::Connecting,
            persistence_requested: false,
            fonts_ready: false,
            plugins: None,
            renderers: None,
            display_name,
            handle,
            handle_availability: HandleAvailability::Idle,
            _handle_check: None,
            open_mode: crate::shared::layout::OpenMode::Rendered,
            pending_open_mode: None,
            pending_handle: None,
            pending_welcome: None,
            last_enrollment: None,
            devices_online: None,
            pending_enrollment_prompts: None,
            pending_workbench_messages: Vec::new(),
            caught_up: false,
            _name_subscription: name_subscription,
            _handle_subscription: handle_subscription,
            _tasks: Vec::new(),
            _plugin_tasks: None,
            _subscriptions: Vec::new(),
            _pageshow: None,
            _popstate: None,
            _storage_sync: None,
            _file_drop: None,
            file_dragging: false,
        };
        // At most a few hundred milliseconds; the screen is then drawn with
        // whatever fonts are in, fallbacks included.
        let fonts = fonts::ready(cx);
        shell._tasks.push(cx.spawn(async move |this, cx| {
            fonts.await;
            this.update(cx, |this, cx| {
                this.fonts_ready = true;
                cx.notify();
            })
            .ok();
        }));
        if bridge::current_pathname().starts_with("/s/") {
            shell.opening_state = OpeningState::for_notes();
        }
        shell.start(window, cx);
        shell.install_pageshow(window, cx);
        shell
    }

    fn bridge(&self) -> Option<Rc<Bridge>> {
        self.bridge.clone()
    }

    fn ensure_bridge(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.bridge.as_ref().is_some_and(|b| !b.is_shutdown()) {
            return true;
        }
        self.bridge = None;
        let is_guest_link = bridge::current_pathname().starts_with("/s/");
        let started = if is_guest_link {
            Bridge::start_direct()
        } else {
            Bridge::start()
        };
        match started {
            Ok(bridge) => {
                self.listen(&bridge, window, cx);
                self.bridge = Some(bridge);
                true
            }
            Err(error) => {
                log_web_diagnostic("bridge_start", &error);
                self.screen = Screen::Failed(present_web_failure(
                    WebFailureKind::EngineStart,
                    "bridge_start",
                    &error,
                ));
                cx.notify();
                false
            }
        }
    }

    /// Forwards the worker's reports to this view.
    fn listen(&mut self, bridge: &Rc<Bridge>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut events) = bridge.take_events() {
            self._tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Some(message) = events.next().await {
                    if this
                        .update_in(cx, |this, window, cx| {
                            this.on_worker_message(message, window, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }

    /// Opens the signed-in user's account, or shows what is needed first. A
    /// share link's page opens what the link shares instead, as its guest.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ensure_bridge(window, cx) {
            return;
        }
        match bridge::share_link() {
            Some(url) => {
                let resolved = resolve_share_link_url(url, &mut self.pending_share_url);
                self.open_link(resolved, window, cx);
            }
            None if passkeys::requested() => self.prepare_passkey(window, cx),
            None => self.request_start(Call::Start, window, cx),
        }
    }

    pub(super) fn retry_failed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_sign_out.is_active() {
            self.sign_out(window, cx);
        } else {
            self.start(window, cx);
        }
    }

    /// Shows the passkey sign-in, fetching the server's options so that the
    /// browser asks the authenticator within the user's click.
    fn prepare_passkey(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.opening_state = OpeningState::for_notes();
        self.screen = Screen::Passkey {
            options: None,
            busy: false,
        };
        cx.notify();
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let options = passkeys::sign_in_options().await;
            this.update_in(cx, |this, window, cx| {
                match options {
                    Ok(options) => {
                        if let Screen::Passkey { options: slot, .. } = &mut this.screen {
                            *slot = Some(options);
                        }
                    }
                    Err(error) => window
                        .push_notification(tr_with("passkey.failed", &[("error", &error)]), cx),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn sign_in_with_passkey(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Screen::Passkey { options, busy } = &mut self.screen else {
            return;
        };
        let Some(prepared) = options.take() else {
            return;
        };
        *busy = true;
        cx.notify();
        let ceremony = passkeys::sign_in(prepared);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = ceremony.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(path) => {
                    if let Some(browser) = web_sys::window() {
                        let _ = browser.location().assign(&path);
                    }
                }
                Err(error) => {
                    window.push_notification(tr_with("passkey.failed", &[("error", &error)]), cx);
                    // A challenge is used once; the next try fetches another.
                    this.prepare_passkey(window, cx);
                }
            })
            .ok();
        }));
    }

    fn open_link(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if refmd_model::is_password_protected_share_url(&url) {
            let password = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(tr("share.unlock_placeholder"))
            });
            let subscription = cx.subscribe_in(&password, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.unlock_link(window, cx);
                }
            });
            password.update(cx, |input, cx| input.focus(window, cx));
            self.opening_state = OpeningState::for_notes();
            self.screen = Screen::UnlockLink {
                url,
                password,
                unlocking: false,
                error: None,
                _subscription: subscription,
            };
            cx.notify();
            return;
        }
        let Some(bridge) = self.bridge() else {
            return;
        };
        self.opening_state = OpeningState::for_notes();
        self.screen = Screen::Starting;
        cx.notify();
        let request = bridge.call(Call::OpenLink { url });
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.opening_state = OpeningState::for_notes();
                match result {
                    Ok(Reply::Guest { guest }) => {
                        this.pending_share_url = None;
                        this.show_guest_workbench(guest, window, cx);
                    }
                    Ok(_) => {
                        this.screen = Screen::Failed(tr("web.unexpected"));
                        cx.notify();
                    }
                    Err(error) => {
                        this.screen = Screen::Failed(present_web_failure(
                            WebFailureKind::GuestLink,
                            "open_link",
                            &error,
                        ));
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
    }

    fn unlock_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (url, entered) = match &self.screen {
            Screen::UnlockLink {
                url,
                password,
                unlocking: false,
                ..
            } => (url.clone(), password.read(cx).value().to_string()),
            _ => return,
        };
        if entered.is_empty() {
            return;
        }
        let Some(bridge) = self.bridge() else {
            return;
        };
        if let Screen::UnlockLink {
            unlocking, error, ..
        } = &mut self.screen
        {
            *unlocking = true;
            *error = None;
            cx.notify();
        }
        let request = bridge.call(Call::UnlockLink {
            url,
            password: entered,
        });
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Reply::Url { url: Some(plain) }) => {
                    this.open_link(plain, window, cx);
                }
                _ => {
                    if let Screen::UnlockLink {
                        unlocking, error, ..
                    } = &mut this.screen
                    {
                        *unlocking = false;
                        *error = Some(tr("share.unlock_wrong"));
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
    }

    fn request_start(&mut self, call: Call, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = self.bridge() else {
            return;
        };
        self.opening_state = if matches!(call, Call::Start) {
            OpeningState::for_sign_in_check()
        } else {
            OpeningState::for_notes()
        };
        self.screen = Screen::Starting;
        cx.notify();
        let request = bridge.call(call);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                if !matches!(
                    result,
                    Ok(Reply::Started {
                        start: Start::SignedOut
                    })
                ) {
                    this.opening_state = OpeningState::for_notes();
                }
                this.screen = match result {
                    Ok(Reply::Started {
                        start:
                            Start::Open {
                                account,
                                enrolled: true,
                            },
                    }) => {
                        this.active_account = Some(account);
                        this.show_workbench(window, cx);
                        return;
                    }
                    Ok(Reply::Started {
                        start:
                            Start::Open {
                                account,
                                enrolled: false,
                            },
                    }) => {
                        this.active_account = Some(account);
                        this.show_enrollment(window, cx);
                        return;
                    }
                    Ok(Reply::Started {
                        start: Start::SignedOut,
                    }) => {
                        bridge::sign_in();
                        Screen::SignedOut
                    }
                    Ok(Reply::Started {
                        start:
                            Start::NeedsAccount {
                                recovery_key,
                                federation_enabled,
                                server_name,
                            },
                    }) => {
                        let server_name: SharedString = if server_name.is_empty() {
                            crate::shared::workbench::server_host(&bridge::origin())
                        } else {
                            server_name.into()
                        };
                        this.display_name
                            .update(cx, |input, cx| input.focus(window, cx));
                        Screen::NeedsAccount {
                            creating: false,
                            recovery_key: recovery_key.into(),
                            saved: false,
                            federation_enabled,
                            server_name,
                        }
                    }
                    Ok(Reply::Started {
                        start: Start::OtherDevice,
                    }) => Screen::OtherDevice,
                    Ok(Reply::Started {
                        start: Start::OpenElsewhere,
                    }) => Screen::OpenElsewhere,
                    Ok(Reply::Started {
                        start: Start::Incompatible { account },
                    }) => {
                        this.show_incompatible(account, window, cx);
                        return;
                    }
                    Ok(_) => Screen::Failed(tr("web.unexpected")),
                    Err(error) => Screen::Failed(present_web_failure(
                        WebFailureKind::OpenNotes,
                        "request_start",
                        &error,
                    )),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows that this browser's data cannot be read, and removes it once
    /// the user confirms, to start again with signing in.
    fn show_incompatible(&mut self, account: String, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shared::incompatible::{IncompatibleEvent, IncompatibleView};
        let view = cx.new(IncompatibleView::new);
        let subscription = cx.subscribe_in(&view, window, move |this, _, event, window, cx| {
            let IncompatibleEvent::Remove = event;
            let Some(bridge) = this.bridge() else {
                return;
            };
            let request = bridge.call(Call::RemoveLocalData {
                account: account.clone(),
            });
            this._tasks.push(cx.spawn_in(window, async move |this, cx| {
                let result = request.await;
                this.update_in(cx, |this, window, cx| match result {
                    Ok(_) => this.request_start(Call::Start, window, cx),
                    Err(error) => {
                        this.screen = Screen::Failed(present_web_failure(
                            WebFailureKind::OpenNotes,
                            "remove_local_data",
                            &error,
                        ));
                        cx.notify();
                    }
                })
                .ok();
            }));
        });
        self._subscriptions = vec![subscription];
        self.screen = Screen::Incompatible(view);
        cx.notify();
    }

    /// Tears down active workbench/plugin/global state and returns any
    /// active account identifier so callers can wipe per-account storage.
    fn teardown_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let account = self.active_account.take();
        self.caught_up = false;
        self.pending_share_url = None;
        self._subscriptions.clear();
        self._plugin_tasks = None;
        self.plugins = None;
        self.renderers = None;
        self.teardown_browser_listeners();
        crate::web::backend::set_rendered_languages(Vec::new());
        crate::shared::workbench::clear_session_globals(window, cx);
        account
    }

    pub(super) fn reload_plugins_into(
        &mut self,
        workbench: &Entity<Workbench<Backend>>,
        cx: &mut Context<Self>,
    ) {
        let (Some(bridge), Some(plugins), Some(renderers)) =
            (self.bridge(), self.plugins.clone(), self.renderers.clone())
        else {
            return;
        };
        let loaded = plugins.reload_state(bridge);
        let workbench = workbench.downgrade();
        #[cfg(feature = "perf-harness")]
        let perf_guard = crate::perf::track::begin_async();
        self._tasks.push(cx.spawn(async move |_, cx| {
            #[cfg(feature = "perf-harness")]
            let _perf_guard = perf_guard;
            loaded.await;
            renderers.follow(&plugins);
            crate::web::backend::set_rendered_languages(renderers.languages());
            let _ = workbench.update(cx, |workbench, cx| {
                workbench.plugin_state_restored(cx);
            });
        }));
    }

    /// Starts over with a new account for the signed-in user, who lost every
    /// device and the recovery key, then shows its recovery key once.
    fn reset_account(&mut self, display_name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_account_with(display_name, false, window, cx);
    }

    /// Starts over with a new cryptographic identity from an enrolled full
    /// browser, then shows its recovery key once.
    fn reset_enrolled_account(
        &mut self,
        display_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(account) = self.teardown_session(window, cx) {
            self._tasks.push(cx.spawn_in(window, async move |_, _| {
                appearance::clear_account(&account).await;
            }));
        }
        self.reset_account_with(display_name, true, window, cx);
    }

    fn reset_account_with(
        &mut self,
        display_name: String,
        enrolled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bridge) = self.bridge() else {
            return;
        };
        if let Screen::Enrolling(view) = &self.screen {
            view.update(cx, |view, cx| view.set_reset_busy(true, cx));
        }
        let default_workspace = tr("sign_in.default_workspace").to_string();
        let language = Some(crate::i18n::current().tag().to_owned());
        let call = if enrolled {
            Call::ResetEnrolledAccount {
                display_name,
                default_workspace,
                language,
            }
        } else {
            Call::ResetAccount {
                display_name,
                default_workspace,
                language,
            }
        };
        let request = bridge.call(call);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(Reply::AccountCreated {
                        account,
                        recovery_key,
                        welcome_document,
                    }) => {
                        this.active_account = Some(account);
                        this.pending_welcome = welcome_document
                            .as_deref()
                            .and_then(crate::shared::ItemId::decode);
                        this.screen = Screen::RecoveryKey(recovery_key.into());
                    }
                    Ok(_) => this.screen = Screen::Failed(tr("web.unexpected")),
                    Err(error) => {
                        if let Screen::Enrolling(view) = &this.screen {
                            view.update(cx, |view, cx| view.set_reset_busy(false, cx));
                        }
                        window.push_notification(failure(&error), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn mark_recovery_saved(&mut self, cx: &mut Context<Self>) {
        if let Screen::NeedsAccount { saved, .. } = &mut self.screen {
            *saved = true;
            cx.notify();
        }
    }

    fn schedule_handle_check(&mut self, cx: &mut Context<Self>) {
        let Screen::NeedsAccount {
            federation_enabled: true,
            ..
        } = &self.screen
        else {
            self._handle_check = None;
            self.handle_availability = HandleAvailability::Idle;
            return;
        };
        let raw = self.handle.read(cx).value().trim().to_ascii_lowercase();
        if raw.is_empty() || !is_valid_handle_localpart(&raw) {
            self._handle_check = None;
            self.handle_availability = HandleAvailability::Idle;
            return;
        }
        if matches!(
            &self.handle_availability,
            HandleAvailability::Checking(v)
                | HandleAvailability::Available(v)
                | HandleAvailability::Taken(v)
                if v == &raw
        ) {
            return;
        }
        let Some(bridge) = self.bridge() else {
            self._handle_check = None;
            self.handle_availability = HandleAvailability::Idle;
            return;
        };
        self.handle_availability = HandleAvailability::Checking(raw.clone());
        self._handle_check = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let result = bridge
                .call(Call::CheckHandleAvailable {
                    localpart: raw.clone(),
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.handle.read(cx).value().trim().to_ascii_lowercase() != raw {
                    return;
                }
                this.handle_availability = match result {
                    Ok(Reply::HandleAvailable { available: true }) => {
                        HandleAvailability::Available(raw)
                    }
                    Ok(Reply::HandleAvailable { available: false }) => {
                        HandleAvailability::Taken(raw)
                    }
                    _ => HandleAvailability::Idle,
                };
                cx.notify();
            });
        }));
    }

    fn create_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = self.bridge() else {
            return;
        };
        let (recovery_key, saved, federation_enabled, server_name) = match &self.screen {
            Screen::NeedsAccount {
                creating: false,
                recovery_key,
                saved,
                federation_enabled,
                server_name,
            } => (
                recovery_key.clone(),
                *saved,
                *federation_enabled,
                server_name.clone(),
            ),
            _ => return,
        };
        let display_name = self.display_name.read(cx).value().trim().to_owned();
        if display_name.is_empty() {
            window.push_notification(tr("account.name_required").to_string(), cx);
            return;
        }
        let pending_handle = if federation_enabled {
            let raw = self.handle.read(cx).value().trim().to_ascii_lowercase();
            if raw.is_empty() {
                None
            } else if !is_valid_handle_localpart(&raw) {
                window.push_notification(tr("sign_in.setup_handle_invalid").to_string(), cx);
                return;
            } else if matches!(&self.handle_availability, HandleAvailability::Taken(v) if v == &raw)
            {
                window.push_notification(tr("federation.handle_taken").to_string(), cx);
                return;
            } else if matches!(
                &self.handle_availability,
                HandleAvailability::Checking(v) if v == &raw
            ) {
                return;
            } else {
                Some(raw)
            }
        } else {
            None
        };
        if !saved {
            window.push_notification(tr("sign_in.recovery_action_hint").to_string(), cx);
            return;
        }
        self.screen = Screen::NeedsAccount {
            creating: true,
            recovery_key: recovery_key.clone(),
            saved: true,
            federation_enabled,
            server_name: server_name.clone(),
        };
        cx.notify();
        let request = bridge.call(Call::CreateAccount {
            display_name,
            default_workspace: tr("sign_in.default_workspace").to_string(),
            recovery_key: recovery_key.to_string(),
            language: Some(crate::i18n::current().tag().to_owned()),
        });
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(Reply::AccountCreated {
                        account,
                        welcome_document,
                        ..
                    }) => {
                        this.active_account = Some(account);
                        this.pending_open_mode = Some(this.open_mode);
                        this.pending_handle = pending_handle;
                        this.pending_welcome = welcome_document
                            .as_deref()
                            .and_then(crate::shared::ItemId::decode);
                        this.show_workbench(window, cx);
                    }
                    Ok(_) => this.screen = Screen::Failed(tr("web.unexpected")),
                    Err(error) => {
                        this.screen = Screen::NeedsAccount {
                            creating: false,
                            recovery_key,
                            saved: true,
                            federation_enabled,
                            server_name,
                        };
                        window.push_notification(failure(&error), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn show_workbench(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = self.bridge() else {
            return;
        };
        if let Some(account) = self.active_account.clone() {
            appearance::activate_account(&account, window, cx);
        }
        let backend = Rc::new(WebBackend::new(
            bridge,
            bridge::origin(),
            web_backend::status(self.status.clone()),
        ));
        backend.set_language_store(LANGUAGE_STORE);
        backend.set_passkeys(|| Box::pin(passkeys::register()));
        let plugins = self
            .plugins
            .get_or_insert_with(plugins::WebPlugins::new)
            .clone();
        let bridge = self.bridge();
        // Plugins' notifications show as the desktop's do.
        if let Some(mut notices) = plugins.take_notices() {
            self._tasks.push(cx.spawn_in(window, async move |_, cx| {
                while let Some((name, title, body)) = notices.next().await {
                    if cx
                        .update(|window, cx| {
                            crate::shared::workbench::notify(
                                window,
                                format!("{name}: {title}. {body}"),
                                cx,
                            )
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        let renderers = plugins::WebRenderers::start(&plugins, cx);
        self.renderers = Some(renderers.clone());
        // Background tasks run while the workbench is open.
        self._plugin_tasks = Some(plugins.run_tasks(cx));
        let loaded_plugins = bridge.map(|bridge| {
            // Queue `Call::PluginState` before `Workbench::new` issues
            // workspace queries; persisted grants and plugin views refresh as
            // soon as it resolves.
            let loaded = plugins.set_bridge(bridge.clone());
            backend.set_plugin_admin(Rc::new(plugins::WebAdmin {
                plugins: plugins.clone(),
                renderers: renderers.clone(),
                bridge,
            }));
            (loaded, plugins.clone(), renderers.clone())
        });
        let languages = renderers.languages();
        backend.set_plugins(plugins, renderers, languages);
        let initial_document = self.pending_welcome.take();
        let initial_open_mode = self.pending_open_mode.take();
        let initial_handle = self.pending_handle.take();
        let initial_route =
            crate::shared::workbench::AppRoute::from_path(&bridge::current_pathname());
        let shared_capture = bridge::take_shared_capture();
        let view = cx.new(|cx| {
            let mut workbench = Workbench::new(backend.clone(), window, cx);
            if let Some(mode) = initial_open_mode {
                workbench.set_open_mode(mode, cx);
            }
            if let Some(handle) = initial_handle {
                workbench.set_pending_handle(handle, window, cx);
            }
            if let Some((title, body)) = shared_capture {
                workbench.open_shared_capture(title, body, window, cx);
            } else if let Some(doc) = initial_document {
                workbench.open_initial_document(doc, window, cx);
            } else if let Some(route) = initial_route {
                workbench.set_initial_route(route, window, cx);
            }
            workbench
        });
        if let Some((loaded, followed, renderers_now)) = loaded_plugins {
            let workbench = view.downgrade();
            #[cfg(feature = "perf-harness")]
            let perf_guard = crate::perf::track::begin_async();
            self._tasks.push(cx.spawn(async move |_, cx| {
                #[cfg(feature = "perf-harness")]
                let _perf_guard = perf_guard;
                loaded.await;
                renderers_now.follow(&followed);
                crate::web::backend::set_rendered_languages(renderers_now.languages());
                let _ = workbench.update(cx, |workbench, cx| {
                    workbench.plugin_state_restored(cx);
                });
            }));
        }
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                WorkbenchEvent::SignedOut => this.sign_out(window, cx),
                WorkbenchEvent::SwitchAccount => this.switch_account(window, cx),
                WorkbenchEvent::SignInAgain => {
                    this.teardown_session(window, cx);
                    this.opening_state = OpeningState::for_signing_out();
                    this.screen = Screen::SignedOut;
                    if let Some(b) = this.bridge.take() {
                        b.shutdown();
                    }
                    bridge::sign_in();
                    cx.notify();
                }
                WorkbenchEvent::ResetAccount(display_name) => {
                    this.reset_enrolled_account(display_name.clone(), window, cx);
                }
                WorkbenchEvent::RouteChanged { route, replace } => {
                    bridge::set_url_path(&route.to_path(), *replace);
                }
            });
        self._subscriptions = vec![subscription];
        self.install_popstate(view.clone(), window, cx);
        self.install_storage_sync(view.clone(), window, cx);
        self.install_file_drop(view.clone(), window, cx);
        self.screen = Screen::Workbench(view, backend.clone());
        if let Some(prompts) = self.pending_enrollment_prompts.take() {
            backend.report(WorkerMessage::EnrollmentPrompts { prompts });
        }
        for msg in self.pending_workbench_messages.drain(..) {
            backend.report(msg);
        }
        if self.caught_up {
            backend.report(WorkerMessage::CaughtUp);
        }
        cx.notify();
        self.keep_storage(cx);
    }

    /// Opens a share link directly inside the shared `Workbench`, using
    /// `WebBackend::new_guest` so the editor, rendered preview, renderers,
    /// outline, comments, presence, and chrome are 100% shared with accounts.
    fn show_guest_workbench(
        &mut self,
        guest: refmd_model::Guest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bridge) = self.bridge() else {
            return;
        };
        let initial_resource = guest
            .resource
            .as_deref()
            .and_then(crate::shared::ItemId::decode);
        let initial_name = guest.display_name.clone().unwrap_or_default();
        let backend = Rc::new(WebBackend::new_guest(
            bridge,
            guest,
            bridge::origin(),
            web_backend::status(self.status.clone()),
        ));
        backend.set_language_store(LANGUAGE_STORE);
        let plugins = self
            .plugins
            .get_or_insert_with(plugins::WebPlugins::new)
            .clone();
        let renderers = plugins::WebRenderers::start(&plugins, cx);
        self.renderers = Some(renderers.clone());
        let languages = renderers.languages();
        backend.set_plugins(plugins, renderers, languages);
        let view = cx.new(|cx| {
            let mut workbench = Workbench::new(backend.clone(), window, cx);
            workbench.extra.init_guest_name(initial_name, window, cx);
            if let Some(doc) = initial_resource {
                workbench.open_initial_document(doc, window, cx);
            }
            workbench
        });
        self._subscriptions.clear();
        self.install_file_drop(view.clone(), window, cx);
        self.screen = Screen::Workbench(view, backend.clone());
        if let Some(prompts) = self.pending_enrollment_prompts.take() {
            backend.report(WorkerMessage::EnrollmentPrompts { prompts });
        }
        for msg in self.pending_workbench_messages.drain(..) {
            backend.report(msg);
        }
        if self.caught_up {
            backend.report(WorkerMessage::CaughtUp);
        }
        cx.notify();
        self.keep_storage(cx);
    }

    /// Silently asks the browser to persist this origin's storage once per page.
    fn keep_storage(&mut self, cx: &mut Context<Self>) {
        if self.persistence_requested {
            return;
        }
        self.persistence_requested = true;
        self._tasks.push(cx.spawn(async move |_, _| {
            let _ = bridge::request_persistence().await;
        }));
    }

    /// Deletes this browser's data of the account, then ends the server
    /// session.
    /// Adds this browser to the account created on another device.
    fn add_this_device(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_start(Call::AddThisDevice, window, cx);
    }

    fn show_enrollment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.last_enrollment == Some(Enrolling::Enrolled) {
            self.last_enrollment = None;
            self.show_workbench(window, cx);
            return;
        }
        let Some(bridge) = self.bridge() else {
            return;
        };
        let status = self.status.clone();
        let initial_progress = self.last_enrollment.clone();
        let initial_online = self.devices_online;
        let view = cx.new(|cx| {
            let mut view = EnrollView::new(bridge, window, cx);
            view.set_status(status, cx);
            if let Some(progress) = initial_progress {
                view.set_progress(progress, cx);
            }
            if let Some(full) = initial_online {
                view.set_online(full, cx);
            }
            view
        });
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                EnrollEvent::Cancel => this.sign_out(window, cx),
                EnrollEvent::Reset(name) => this.reset_account(name.clone(), window, cx),
            });
        self._subscriptions = vec![subscription];
        self.screen = Screen::Enrolling(view);
        cx.notify();
        // The browser holds nothing worth keeping until it is added; the
        // workbench asks to keep its storage then.
    }

    fn sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let torn_down = self.teardown_session(window, cx);
        self.pending_sign_out.begin(torn_down);
        choose_language(None, cx);
        bridge::set_url_path("/", true);
        self.opening_state = OpeningState::for_signing_out();
        self.screen = Screen::SignedOut;
        cx.notify();
        let bridge_restarted = self.bridge.as_ref().is_none_or(|b| b.is_shutdown());
        if !self.ensure_bridge(window, cx) {
            return;
        }
        let Some(bridge) = self.bridge() else {
            return;
        };
        let fallback_account = if bridge_restarted {
            self.pending_sign_out.account().map(str::to_owned)
        } else {
            None
        };
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = match fallback_account {
                Some(account) => match bridge.call(Call::RemoveLocalData { account }).await {
                    Ok(_) => bridge.call(Call::SignOut).await,
                    Err(err) => Err(err),
                },
                None => bridge.call(Call::SignOut).await,
            };
            match result {
                Ok(_) => {
                    let account = this
                        .update(cx, |this, _| this.pending_sign_out.finish())
                        .ok()
                        .flatten();
                    if let Some(account) = account {
                        appearance::clear_account(&account).await;
                    }
                    let _ = this.update(cx, |this, _| {
                        if let Some(b) = this.bridge.take() {
                            b.shutdown();
                        }
                    });
                    bridge::end_server_session_async().await;
                }
                Err(error) => {
                    log_web_diagnostic("sign_out", &error);
                    let message =
                        present_web_failure(WebFailureKind::DeleteLocalData, "sign_out", &error);
                    let _ = this.update(cx, |this, cx| {
                        this.screen = Screen::Failed(message);
                        cx.notify();
                    });
                }
            }
        }));
    }

    fn switch_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.teardown_session(window, cx);
        bridge::set_url_path("/", true);
        self.opening_state = OpeningState::for_signing_out();
        self.screen = Screen::SignedOut;
        cx.notify();
        let bridge = self.bridge();
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            if let Some(bridge) = bridge
                && let Err(error) = bridge.call(Call::SwitchAccount).await
            {
                log_web_diagnostic("switch_account", &error);
            }
            let _ = this.update(cx, |this, _| {
                if let Some(b) = this.bridge.take() {
                    b.shutdown();
                }
            });
            bridge::end_server_session_async().await;
        }));
    }

    fn on_worker_message(
        &mut self,
        message: WorkerMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let WorkerMessage::OpeningProgress { step, percent } = &message {
            if matches!(self.screen, Screen::Starting)
                && self.opening_state.update((*step).into(), *percent)
            {
                cx.notify();
            }
            return;
        }
        if let WorkerMessage::Status { status } = &message {
            self.status = status.clone();
            if matches!(status, Status::SignedOut)
                && !matches!(self.screen, Screen::Workbench(..) | Screen::Enrolling(..))
            {
                // If another tab signed out while this tab was on a pre-workbench
                // setup screen (e.g. `OtherDevice` or `NeedsAccount`), tear down
                // and navigate to `/login` rather than keeping an orphaned shell.
                if matches!(
                    self.screen,
                    Screen::NeedsAccount { .. }
                        | Screen::RecoveryKey(_)
                        | Screen::OtherDevice
                        | Screen::Incompatible(_)
                        | Screen::OpenElsewhere
                ) {
                    self.teardown_session(window, cx);
                    self.opening_state = OpeningState::for_signing_out();
                    self.screen = Screen::SignedOut;
                    if let Some(b) = self.bridge.take() {
                        b.shutdown();
                    }
                    bridge::sign_in();
                    cx.notify();
                }
                return;
            }
        }
        match &message {
            WorkerMessage::Status {
                status: Status::Connecting,
            } => {
                self.caught_up = false;
            }
            WorkerMessage::CaughtUp => {
                self.caught_up = true;
            }
            WorkerMessage::Enrollment { progress } => {
                if matches!(progress, Enrolling::Enrolled) {
                    self.caught_up = false;
                }
                self.last_enrollment = Some(progress.clone());
            }
            WorkerMessage::DevicesOnline { full } => {
                self.devices_online = Some(*full);
            }
            WorkerMessage::EnrollmentPrompts { prompts }
                if !matches!(self.screen, Screen::Workbench(..)) =>
            {
                self.pending_enrollment_prompts = Some(prompts.clone());
            }
            WorkerMessage::Warning { .. }
            | WorkerMessage::Rejected { .. }
            | WorkerMessage::InvitationAccepted { .. }
                if !matches!(self.screen, Screen::Workbench(..))
                    && self.pending_workbench_messages.len() < 32 =>
            {
                self.pending_workbench_messages.push(message.clone());
            }
            _ => {}
        }
        if let Screen::Enrolling(view) = &self.screen {
            let view = view.clone();
            match message {
                WorkerMessage::Enrollment {
                    progress: Enrolling::Enrolled,
                } => {
                    self.last_enrollment = None;
                    self.show_workbench(window, cx);
                }
                WorkerMessage::Enrollment { progress } => {
                    view.update(cx, |view, cx| view.set_progress(progress, cx));
                }
                WorkerMessage::DevicesOnline { full } => {
                    view.update(cx, |view, cx| view.set_online(full, cx));
                }
                WorkerMessage::Status {
                    status: Status::Revoked,
                } => {
                    self.sign_out(window, cx);
                }
                WorkerMessage::Status {
                    status: Status::SignedOut,
                } => {
                    self.teardown_session(window, cx);
                    self.opening_state = OpeningState::for_signing_out();
                    self.screen = Screen::SignedOut;
                    if let Some(b) = self.bridge.take() {
                        b.shutdown();
                    }
                    bridge::sign_in();
                    cx.notify();
                }
                WorkerMessage::Status { status } => {
                    view.update(cx, |view, cx| view.set_status(status, cx));
                }
                _ => {}
            }
            return;
        }
        // The shared workbench shows the rest, signing in again included.
        if let Screen::Workbench(view, backend) = &self.screen {
            let reload_plugins = matches!(
                &message,
                WorkerMessage::Changed {
                    account_messages: true,
                    ..
                }
            );
            let view = view.clone();
            backend.report(message);
            if reload_plugins {
                self.reload_plugins_into(&view, cx);
            }
        }
    }

    /// Thin `perf-harness-web` facade exposing shell state without leaking
    /// private `WebShell` fields or `Screen` outside `crate::web`.
    #[cfg(feature = "perf-harness-web")]
    pub(crate) fn perf_status(&self, cx: &App) -> serde_json::Value {
        let (screen, failed_error, wb_status) = match &self.screen {
            Screen::Starting => ("starting", None, serde_json::Value::Null),
            Screen::SignedOut => ("signed_out", None, serde_json::Value::Null),
            Screen::NeedsAccount { creating, .. } => (
                if *creating {
                    "creating_account"
                } else {
                    "needs_account"
                },
                None,
                serde_json::Value::Null,
            ),
            Screen::Workbench(wb, _) => (
                "workbench",
                None,
                crate::perf::harness::workbench_status(wb, cx),
            ),
            Screen::Failed(err) => ("failed", Some(err.to_string()), serde_json::Value::Null),
            _ => ("other", None, serde_json::Value::Null),
        };
        serde_json::json!({
            "screen": screen,
            "shell_online": self.status == Status::Online,
            "failed_error": failed_error,
            "workbench": wb_status,
        })
    }

    #[cfg(feature = "perf-harness-web")]
    pub(crate) fn perf_complete_onboarding(
        &mut self,
        display_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<&'static str, String> {
        match &self.screen {
            Screen::NeedsAccount { .. } => {
                self.display_name.update(cx, |inp, cx| {
                    inp.set_value(display_name, window, cx);
                });
                self.mark_recovery_saved(cx);
                self.create_account(window, cx);
                Ok("submitted")
            }
            Screen::Workbench(..) => Ok("already_workbench"),
            Screen::Failed(err) => Err(format!("web shell failed: {err}")),
            _ => Err("not on NeedsAccount screen yet".into()),
        }
    }

    #[cfg(feature = "perf-harness-web")]
    pub(crate) fn perf_workbench(&self) -> Result<Entity<Workbench<Backend>>, String> {
        match &self.screen {
            Screen::Workbench(wb, _) => Ok(wb.clone()),
            Screen::Failed(err) => Err(format!("web shell failed: {err}")),
            _ => Err("workbench is not mounted yet".into()),
        }
    }
}
