//! The web client: the user interface on the page's main thread, and the
//! engine in a dedicated worker that holds the local store and synchronizes
//! it (docs/storage.md, section 3).
//!
//! The browser signs in with the server's pages, which set the session
//! cookie; the worker obtains socket tokens with it.

pub(crate) mod appearance;
mod bridge;
mod enroll;
pub(crate) mod fonts;
mod git_relay;
pub(crate) mod git_sync;
pub(crate) mod nvim;
mod passkeys;
mod plugins;

use std::rc::Rc;

use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_web_api::{Call, Enrolling, Reply, Start, Status, WorkerMessage};

use bridge::Bridge;
use enroll::{EnrollEvent, EnrollView};

use crate::i18n::{Language, tr, tr_with};
use crate::shared::panels::members::{HandleAvailability, is_valid_handle_localpart};
use crate::shared::theme_parts::{PINNED_MONO, SafeTone, protected_surface, safe_text};
use crate::shared::workbench::{Workbench, WorkbenchEvent};
use crate::web_backend::{self, WebBackend};

/// The backend of the shared interface, over the engine worker.
type Backend = WebBackend<Bridge>;

/// Whether the browser runs on macOS (or iPadOS), whose shortcuts use the
/// Command key.
pub fn on_mac() -> bool {
    web_sys::window()
        .map(|window| window.navigator())
        .and_then(|navigator| {
            navigator
                .platform()
                .ok()
                .or_else(|| navigator.user_agent().ok())
        })
        .is_some_and(|platform| platform.contains("Mac") || platform.contains("iP"))
}

/// A message for the user about a failed request.
fn failure(error: &str) -> String {
    tr_with("error.other", &[("error", error)]).to_string()
}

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
        error: Option<SharedString>,
        _subscription: Subscription,
    },
}

type PopstateHandler = (
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::Event)>,
    Task<()>,
);

type FileDropHandler = (
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    wasm_bindgen::closure::Closure<dyn FnMut(web_sys::DragEvent)>,
    Task<()>,
);

enum FileDropEvent {
    Dragging(bool),
    Dropped(Vec<(String, Vec<u8>)>),
}

/// The root view of the web client.
pub struct WebShell {
    bridge: Option<Rc<Bridge>>,
    /// The active account ID (base64url) once opened or created, used to scope
    /// per-account appearance storage and wipe it on sign-out.
    active_account: Option<String>,
    screen: Screen,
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
    pending_enrollment_prompts: Option<Vec<refmd_web_api::EnrollmentPrompt>>,
    /// Important worker messages (warnings, rejections, invitations) received
    /// before the workbench finished mounting.
    pending_workbench_messages: Vec<WorkerMessage>,
    _name_subscription: Subscription,
    _handle_subscription: Subscription,
    _tasks: Vec<Task<()>>,
    /// The plugins' background tasks, which run while a workbench is open.
    _plugin_tasks: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _popstate: Option<PopstateHandler>,
    _file_drop: Option<FileDropHandler>,
    /// True while the user is dragging files from the OS over the browser tab.
    file_dragging: bool,
}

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
            screen: Screen::Starting,
            recovery_saved: false,
            recovery_key_focus,
            status: Status::Connecting,
            persistence_requested: false,
            fonts_ready: false,
            plugins: None,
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
            _name_subscription: name_subscription,
            _handle_subscription: handle_subscription,
            _tasks: Vec::new(),
            _plugin_tasks: None,
            _subscriptions: Vec::new(),
            _popstate: None,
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
        let is_guest_link = bridge::current_pathname().starts_with("/s/");
        let started = if is_guest_link {
            Bridge::start_direct()
        } else {
            Bridge::start()
        };
        match started {
            Ok(bridge) => {
                shell.listen(&bridge, window, cx);
                shell.bridge = Some(bridge);
                shell.start(window, cx);
            }
            Err(error) => {
                shell.screen = Screen::Failed(tr_with("web.engine_failed", &[("error", &error)]));
            }
        }
        shell
    }

    fn bridge(&self) -> Option<Rc<Bridge>> {
        self.bridge.clone()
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
        match bridge::share_link() {
            Some(url) => self.open_link(url, window, cx),
            None if passkeys::requested() => self.prepare_passkey(window, cx),
            None => self.request_start(Call::Start, window, cx),
        }
    }

    /// Shows the passkey sign-in, fetching the server's options so that the
    /// browser asks the authenticator within the user's click.
    fn prepare_passkey(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        if refmd_web_api::is_password_protected_share_url(&url) {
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
            self.screen = Screen::UnlockLink {
                url,
                password,
                error: None,
                _subscription: subscription,
            };
            cx.notify();
            return;
        }
        let Some(bridge) = self.bridge() else {
            return;
        };
        self.screen = Screen::Starting;
        cx.notify();
        let request = bridge.call(Call::OpenLink { url });
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(Reply::Guest { guest }) => {
                    this.show_guest_workbench(guest, window, cx);
                }
                Ok(_) => {
                    this.screen = Screen::Failed(tr("web.unexpected"));
                    cx.notify();
                }
                Err(error) => {
                    this.screen = Screen::Failed(error.into());
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn unlock_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (url, entered) = match &self.screen {
            Screen::UnlockLink { url, password, .. } => {
                (url.clone(), password.read(cx).value().to_string())
            }
            _ => return,
        };
        if entered.is_empty() {
            return;
        }
        let Some(bridge) = self.bridge() else {
            return;
        };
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
                    if let Screen::UnlockLink { error, .. } = &mut this.screen {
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
        self.screen = Screen::Starting;
        cx.notify();
        let request = bridge.call(call);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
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
                    Err(error) => Screen::Failed(tr_with("web.open_failed", &[("error", &error)])),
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
                        this.screen =
                            Screen::Failed(tr_with("web.open_failed", &[("error", &error)]));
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
        self._subscriptions.clear();
        self._plugin_tasks = None;
        self.plugins = None;
        crate::web_backend::set_rendered_languages(Vec::new());
        crate::shared::workbench::clear_session_globals(window, cx);
        account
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
                    Err(error) => window.push_notification(failure(&error), cx),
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
        // Background tasks run while the workbench is open.
        self._plugin_tasks = Some(plugins.run_tasks(cx));
        if let Some(bridge) = bridge {
            // The plugins this browser recorded take effect once read.
            let loaded = plugins.set_bridge(bridge.clone());
            let (followed, renderers_now) = (plugins.clone(), renderers.clone());
            wasm_bindgen_futures::spawn_local(async move {
                loaded.await;
                renderers_now.follow(&followed);
                crate::web_backend::set_rendered_languages(renderers_now.languages());
            });
            backend.set_plugin_admin(Rc::new(plugins::WebAdmin {
                plugins: plugins.clone(),
                renderers: renderers.clone(),
                bridge,
            }));
        }
        let languages = renderers.languages();
        backend.set_plugins(plugins, renderers, languages);
        let initial_document = self.pending_welcome.take();
        let initial_open_mode = self.pending_open_mode.take();
        let initial_handle = self.pending_handle.take();
        let initial_route =
            crate::shared::workbench::AppRoute::from_path(&bridge::current_pathname());
        let view = cx.new(|cx| {
            let mut workbench = Workbench::new(backend.clone(), window, cx);
            if let Some(mode) = initial_open_mode {
                workbench.set_open_mode(mode, cx);
            }
            if let Some(handle) = initial_handle {
                workbench.set_pending_handle(handle, window, cx);
            }
            if let Some(doc) = initial_document {
                workbench.open_initial_document(doc, window, cx);
            } else if let Some(route) = initial_route {
                workbench.set_initial_route(route, window, cx);
            }
            workbench
        });
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                WorkbenchEvent::SignedOut => this.sign_out(window, cx),
                WorkbenchEvent::SwitchAccount => this.switch_account(window, cx),
                WorkbenchEvent::SignInAgain => {
                    this.teardown_session(window, cx);
                    this.screen = Screen::SignedOut;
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
        self.install_file_drop(view.clone(), window, cx);
        self.screen = Screen::Workbench(view, backend.clone());
        if let Some(prompts) = self.pending_enrollment_prompts.take() {
            backend.report(WorkerMessage::EnrollmentPrompts { prompts });
        }
        for msg in self.pending_workbench_messages.drain(..) {
            backend.report(msg);
        }
        cx.notify();
        self.keep_storage(window, cx);
    }

    fn install_popstate(
        &mut self,
        workbench: Entity<Workbench<WebBackend<Bridge>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use wasm_bindgen::JsCast as _;
        if let Some((old_closure, _)) = self._popstate.take()
            && let Some(browser) = web_sys::window()
        {
            let _ = browser.remove_event_listener_with_callback(
                "popstate",
                old_closure.as_ref().unchecked_ref(),
            );
        }
        let Some(browser) = web_sys::window() else {
            return;
        };
        use futures::StreamExt as _;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::Event)>::new(
            move |_: web_sys::Event| {
                let _ = tx.unbounded_send(());
            },
        );
        if browser
            .add_event_listener_with_callback("popstate", closure.as_ref().unchecked_ref())
            .is_err()
        {
            return;
        }
        let task = cx.spawn_in(window, async move |_, cx| {
            while rx.next().await.is_some() {
                let Some(route) =
                    crate::shared::workbench::AppRoute::from_path(&bridge::current_pathname())
                else {
                    continue;
                };
                if cx
                    .update(|window, cx| {
                        workbench.update(cx, |workbench, cx| {
                            workbench.navigate_route(route, window, cx);
                        });
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self._popstate = Some((closure, task));
    }

    fn install_file_drop(
        &mut self,
        workbench: Entity<Workbench<WebBackend<Bridge>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use futures::StreamExt as _;
        use std::cell::Cell;
        use wasm_bindgen::JsCast as _;
        if let Some((old_enter, old_over, old_leave, old_drop, _)) = self._file_drop.take()
            && let Some(browser) = web_sys::window()
        {
            let _ = browser.remove_event_listener_with_callback(
                "dragenter",
                old_enter.as_ref().unchecked_ref(),
            );
            let _ = browser
                .remove_event_listener_with_callback("dragover", old_over.as_ref().unchecked_ref());
            let _ = browser.remove_event_listener_with_callback(
                "dragleave",
                old_leave.as_ref().unchecked_ref(),
            );
            let _ = browser
                .remove_event_listener_with_callback("drop", old_drop.as_ref().unchecked_ref());
        }
        self.file_dragging = false;
        let Some(browser) = web_sys::window() else {
            return;
        };
        let has_files = |event: &web_sys::DragEvent| -> bool {
            event
                .data_transfer()
                .map(|dt| {
                    dt.types()
                        .iter()
                        .any(|t| t.as_string().as_deref() == Some("Files"))
                })
                .unwrap_or(false)
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<FileDropEvent>();
        let depth = Rc::new(Cell::new(0i32));

        let tx_enter = tx.clone();
        let depth_enter = depth.clone();
        let on_dragenter = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |event: web_sys::DragEvent| {
                if !has_files(&event) {
                    return;
                }
                event.prevent_default();
                let next = depth_enter.get().saturating_add(1);
                depth_enter.set(next);
                if next == 1 {
                    let _ = tx_enter.unbounded_send(FileDropEvent::Dragging(true));
                }
            },
        );

        let on_dragover = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |event: web_sys::DragEvent| {
                if has_files(&event) {
                    event.prevent_default();
                    if let Some(dt) = event.data_transfer() {
                        dt.set_drop_effect("copy");
                    }
                }
            },
        );

        let tx_leave = tx.clone();
        let depth_leave = depth.clone();
        let on_dragleave = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |_event: web_sys::DragEvent| {
                let current = depth_leave.get();
                if current <= 1 {
                    depth_leave.set(0);
                    if current > 0 {
                        let _ = tx_leave.unbounded_send(FileDropEvent::Dragging(false));
                    }
                } else {
                    depth_leave.set(current - 1);
                }
            },
        );

        let depth_drop = depth.clone();
        let on_drop = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::DragEvent)>::new(
            move |event: web_sys::DragEvent| {
                depth_drop.set(0);
                let _ = tx.unbounded_send(FileDropEvent::Dragging(false));
                let Some(files) = event.data_transfer().and_then(|dt| dt.files()) else {
                    return;
                };
                if files.length() == 0 {
                    return;
                }
                event.prevent_default();
                let mut list = Vec::with_capacity(files.length() as usize);
                for i in 0..files.length() {
                    if let Some(file) = files.get(i) {
                        list.push(file);
                    }
                }
                let tx = tx.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let mut loaded = Vec::with_capacity(list.len());
                    for file in list {
                        let name = file.name();
                        if let Ok(buf) =
                            wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await
                        {
                            let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                            loaded.push((name, bytes));
                        }
                    }
                    if !loaded.is_empty() {
                        let _ = tx.unbounded_send(FileDropEvent::Dropped(loaded));
                    }
                });
            },
        );

        if browser
            .add_event_listener_with_callback("dragenter", on_dragenter.as_ref().unchecked_ref())
            .is_err()
            || browser
                .add_event_listener_with_callback("dragover", on_dragover.as_ref().unchecked_ref())
                .is_err()
            || browser
                .add_event_listener_with_callback(
                    "dragleave",
                    on_dragleave.as_ref().unchecked_ref(),
                )
                .is_err()
            || browser
                .add_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref())
                .is_err()
        {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = rx.next().await {
                match event {
                    FileDropEvent::Dragging(active) => {
                        let handled_by_plugin = cx
                            .update(|_, cx| {
                                workbench.update(cx, |wb, cx| wb.set_file_drop_active(active, cx))
                            })
                            .unwrap_or(false);
                        let show_overlay = active && !handled_by_plugin;
                        if this
                            .update(cx, |this, cx| {
                                if this.file_dragging != show_overlay {
                                    this.file_dragging = show_overlay;
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    FileDropEvent::Dropped(files) => {
                        if cx
                            .update(|window, cx| {
                                workbench.update(cx, |workbench, cx| {
                                    workbench.set_file_drop_active(false, cx);
                                    workbench.attach_dropped_bytes(files, window, cx);
                                });
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });
        self._file_drop = Some((on_dragenter, on_dragover, on_dragleave, on_drop, task));
    }

    /// Opens a share link directly inside the shared `Workbench`, using
    /// `WebBackend::new_guest` so the editor, rendered preview, renderers,
    /// outline, comments, presence, and chrome are 100% shared with accounts.
    fn show_guest_workbench(
        &mut self,
        guest: refmd_web_api::Guest,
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
        cx.notify();
        self.keep_storage(window, cx);
    }

    /// Asks the browser to keep this origin's storage, once per page, and
    /// tells the user what may be lost if it does not.
    fn keep_storage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.persistence_requested {
            return;
        }
        self.persistence_requested = true;
        self._tasks.push(cx.spawn_in(window, async move |_, cx| {
            if bridge::request_persistence().await == Some(false) {
                cx.update(|window, cx| window.push_notification(tr("web.storage_hint"), cx))
                    .ok();
            }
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
        let account = self.teardown_session(window, cx);
        choose_language(None, cx);
        bridge::set_url_path("/", true);
        self.screen = Screen::SignedOut;
        cx.notify();
        let Some(bridge) = self.bridge() else {
            self._tasks.push(cx.spawn_in(window, async move |_, _| {
                if let Some(account) = account {
                    appearance::clear_account(&account).await;
                }
                bridge::end_server_session();
            }));
            return;
        };
        let request = bridge.call(Call::SignOut);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            if result.is_ok()
                && let Some(account) = account
            {
                appearance::clear_account(&account).await;
            }
            this.update_in(cx, |_, window, cx| match result {
                Ok(_) => bridge::end_server_session(),
                Err(error) => {
                    window.push_notification(tr_with("web.delete_failed", &[("error", &error)]), cx)
                }
            })
            .ok();
        }));
    }

    fn switch_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.teardown_session(window, cx);
        bridge::set_url_path("/", true);
        self.screen = Screen::SignedOut;
        cx.notify();
        let Some(bridge) = self.bridge() else {
            bridge::end_server_session();
            return;
        };
        let request = bridge.call(Call::SwitchAccount);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |_, window, cx| match result {
                Ok(_) => bridge::end_server_session(),
                Err(error) => {
                    window.push_notification(tr_with("web.delete_failed", &[("error", &error)]), cx)
                }
            })
            .ok();
        }));
    }

    fn on_worker_message(
        &mut self,
        message: WorkerMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let WorkerMessage::Status { status } = &message {
            self.status = status.clone();
            if matches!(status, Status::SignedOut)
                && !matches!(self.screen, Screen::Workbench(..) | Screen::Enrolling(..))
            {
                return;
            }
        }
        match &message {
            WorkerMessage::Enrollment { progress } => {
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
                    self.screen = Screen::SignedOut;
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
        if let Screen::Workbench(_, backend) = &self.screen {
            backend.report(message);
        }
    }
}

/// Where the language the user chose is kept in this browser.
const LANGUAGE_KEY: &str = "refmd.language";

fn local_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// The language the user chose in this browser, if any.
fn chosen_language() -> Option<Language> {
    local_storage()?
        .get_item(LANGUAGE_KEY)
        .ok()
        .flatten()
        .and_then(|tag| Language::from_tag(&tag))
}

/// Removes the page's loading screen (`#app-loading`), which covers the
/// window until it has drawn.
pub fn remove_loading_screen() {
    if let Some(screen) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id("app-loading"))
    {
        screen.remove();
    }
}

/// Applies the language the user chose, or the browser's.
pub fn apply_language() {
    let system = web_sys::window().and_then(|window| window.navigator().language());
    crate::i18n::apply(chosen_language(), system.as_deref());
    // The page states the interface's language (WCAG 3.1.1), for assistive
    // technology and the browser's own text handling.
    if let Some(root) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.document_element())
    {
        let _ = root.set_attribute("lang", crate::i18n::current().tag());
    }
}

/// Records `choice` in local storage (or clears it for `None` to follow the
/// browser) and applies it without triggering outbound account sync.
fn apply_language_choice(choice: Option<Language>, cx: &mut App) {
    if let Some(storage) = local_storage() {
        let _ = match choice {
            Some(language) => storage.set_item(LANGUAGE_KEY, language.tag()),
            None => storage.remove_item(LANGUAGE_KEY),
        };
    }
    apply_language();
    fonts::interface_language_changed(crate::i18n::current(), cx);
}

/// Records the language the user chose, or `None` to follow the browser,
/// applies it, and notifies account sync.
fn choose_language(choice: Option<Language>, cx: &mut App) {
    apply_language_choice(choice, cx);
    crate::shared::appearance::LanguageSync::notify(choice, cx);
}

/// How this browser keeps the user's choice of language.
pub const LANGUAGE_STORE: web_backend::LanguageStore = web_backend::LanguageStore {
    chosen: chosen_language,
    choose: choose_language,
    apply_synced: apply_language_choice,
};

/// The choice of the interface's language.
pub fn language_choice() -> AnyElement {
    web_backend::language_choice(LANGUAGE_STORE)
}

/// A centered screen with a title, a description, and actions. The screens
/// before the notes open, signing in, creating the account, and its recovery
/// key, are a protected part (themes section 8): their colors and face are
/// the client's own, legible whatever the theme.
fn panel(title: &str, description: &str, cx: &App) -> Div {
    protected_surface(false, cx)
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .child(
            safe_text(title.to_owned(), SafeTone::Normal, cx)
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(div().max_w(px(520.)).text_center().child(safe_text(
            description.to_owned(),
            SafeTone::Muted,
            cx,
        )))
}

impl Render for WebShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        appearance::sync_browser_theme_color(cx.theme().sidebar);
        if !self.fonts_ready {
            return div()
                .size_full()
                .bg(cx.theme().background)
                .into_any_element();
        }
        // The screens before the notes open are protected with their fields
        // (themes section 8); the workbench releases them once shown.
        if !matches!(self.screen, Screen::Workbench(..)) {
            crate::shared::theme_parts::protect_controls(cx);
        }
        // The screens before the notes open offer the choice of language.
        let choose = matches!(
            self.screen,
            Screen::Passkey { .. }
                | Screen::UnlockLink { .. }
                | Screen::NeedsAccount { .. }
                | Screen::OtherDevice
                | Screen::OpenElsewhere
                | Screen::Failed(_)
        );
        let screen = match &self.screen {
            // Signed out, the page is on its way to the server's sign-in
            // page, the one place where users sign in.
            Screen::Starting | Screen::SignedOut => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(cx.theme().background)
                .child(Label::new(tr("app.opening")).text_color(cx.theme().muted_foreground))
                .into_any_element(),
            Screen::NeedsAccount {
                creating,
                recovery_key,
                saved,
                federation_enabled,
                server_name,
            } => {
                let empty = self.display_name.read(cx).value().trim().is_empty();
                let handle_raw = self.handle.read(cx).value().trim().to_ascii_lowercase();
                let federation_enabled = *federation_enabled;
                let server_label = server_name.to_string();
                let handle_invalid = federation_enabled
                    && !handle_raw.is_empty()
                    && !is_valid_handle_localpart(&handle_raw);
                let handle_checking = federation_enabled
                    && !handle_raw.is_empty()
                    && matches!(&self.handle_availability, HandleAvailability::Checking(v) if v == &handle_raw);
                let handle_available = federation_enabled
                    && !handle_raw.is_empty()
                    && matches!(&self.handle_availability, HandleAvailability::Available(v) if v == &handle_raw);
                let handle_taken = federation_enabled
                    && !handle_raw.is_empty()
                    && matches!(&self.handle_availability, HandleAvailability::Taken(v) if v == &handle_raw);
                let copy_key = recovery_key.to_string();
                let download_key = recovery_key.to_string();
                let display_key = recovery_key.clone();
                let saved = *saved;
                let creating = *creating;
                panel(&tr("sign_in.setup_title"), &tr("sign_in.setup_hint"), cx)
                    .child(
                        div().w(px(500.)).max_w_full().child(
                            Form::new()
                                .child(
                                    Field::new()
                                        .label(tr("sign_in.setup_name_label"))
                                        .description(tr("sign_in.setup_name_hint"))
                                        .child(
                                            Input::new(&self.display_name)
                                                .id("setup-display-name")
                                                .aria_label(tr("sign_in.setup_name_label")),
                                        ),
                                )
                                .when(federation_enabled, |form| {
                                    let description = if handle_raw.is_empty() {
                                        tr_with(
                                            "sign_in.setup_handle_hint",
                                            &[("server", &server_label)],
                                        )
                                    } else if handle_checking {
                                        tr("sign_in.setup_handle_checking")
                                    } else if handle_available {
                                        tr_with(
                                            "sign_in.setup_handle_available",
                                            &[
                                                ("handle", &handle_raw),
                                                ("server", &server_label),
                                            ],
                                        )
                                    } else {
                                        tr_with(
                                            "sign_in.setup_handle_preview",
                                            &[
                                                ("handle", &handle_raw),
                                                ("server", &server_label),
                                            ],
                                        )
                                    };
                                    let field_error = if handle_invalid {
                                        Some(tr("sign_in.setup_handle_invalid"))
                                    } else if handle_taken {
                                        Some(tr("federation.handle_taken"))
                                    } else {
                                        None
                                    };
                                    let field = Field::new()
                                        .label(tr("sign_in.setup_handle_label"))
                                        .description(description)
                                        .when_some(field_error, |field, error| field.error(error))
                                        .child(
                                            Input::new(&self.handle)
                                                .id("setup-handle")
                                                .aria_label(tr("sign_in.setup_handle_label")),
                                        );
                                    form.child(field)
                                })
                                .child(
                                    Field::new()
                                        .label(tr("sign_in.setup_mode_label"))
                                        .description(tr("sign_in.setup_mode_hint"))
                                        .child(crate::shared::open_mode_picker::open_mode_picker(
                                            self.open_mode,
                                            {
                                                let entity = cx.entity().downgrade();
                                                move |mode, _, cx| {
                                                    let _ = entity.update(cx, |this, cx| {
                                                        this.open_mode = mode;
                                                        cx.notify();
                                                    });
                                                }
                                            },
                                            cx,
                                        )),
                                )
                                .child(
                                    Field::new()
                                        .label(tr("common.recovery_key"))
                                        .description(tr("sign_in.setup_recovery_hint"))
                                        .child(
                                            v_flex()
                                                .gap_2()
                                                .child(
                                                    protected_surface(false, cx)
                                                        .id("recovery-key")
                                                        .role(Role::Label)
                                                        .aria_label(display_key.clone())
                                                        .aria_value(display_key.clone())
                                                        .aria_description(tr("common.recovery_key"))
                                                        .test_support()
                                                        .track_focus(&self.recovery_key_focus)
                                                        .p_3()
                                                        .rounded(cx.theme().radius)
                                                        .border_1()
                                                        .focus_visible(|style| {
                                                            style.border_color(cx.theme().ring)
                                                        })
                                                        .font_family(PINNED_MONO)
                                                        .text_sm()
                                                        .child(display_key),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .items_center()
                                                        .flex_wrap()
                                                        .child(
                                                            Button::new("copy-recovery-key")
                                                                .label(tr("common.copy"))
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        cx.write_to_clipboard(
                                                                            ClipboardItem::new_string(
                                                                                copy_key.clone(),
                                                                            ),
                                                                        );
                                                                        this.mark_recovery_saved(
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                        )
                                                        .child(
                                                            Button::new("download-recovery-key")
                                                                .label(tr("common.download"))
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        let content = format!(
                                                                            "{download_key}\n"
                                                                        );
                                                                        match crate::web_backend::transfer::picker::download(
                                                                            "refmd-recovery-key.txt",
                                                                            content.as_bytes(),
                                                                            "text/plain",
                                                                        ) {
                                                                            Ok(()) => {
                                                                                this.mark_recovery_saved(cx);
                                                                            }
                                                                            Err(error) => {
                                                                                window.push_notification(
                                                                                    failure(&error),
                                                                                    cx,
                                                                                );
                                                                            }
                                                                        }
                                                                    },
                                                                )),
                                                        )
                                                        .children(saved.then(|| {
                                                            safe_text(
                                                                tr("sign_in.recovery_saved"),
                                                                SafeTone::Muted,
                                                                cx,
                                                            )
                                                            .text_sm()
                                                        })),
                                                ),
                                        ),
                                )
                                .footer(
                                    h_flex().child(
                                        Button::new("create-account")
                                            .primary()
                                            .label(if creating {
                                                tr("web.creating_account")
                                            } else {
                                                tr("common.done")
                                            })
                                            .loading(creating)
                                            .disabled(
                                                creating
                                                    || empty
                                                    || !saved
                                                    || handle_invalid
                                                    || handle_taken
                                                    || handle_checking,
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.create_account(window, cx)
                                            })),
                                    ),
                                ),
                        ),
                    )
                    .into_any_element()
            }
            Screen::RecoveryKey(key) => {
                let confirmed = self.recovery_saved;
                panel(&tr("sign_in.recovery_title"), &tr("web.recovery_hint"), cx)
                    .child(
                        // The recovery key: a protected part (themes section 8).
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                protected_surface(false, cx)
                                    .id("recovery-key")
                                    .role(Role::Label)
                                    .aria_label(key.clone())
                                    .aria_value(key.clone())
                                    .aria_description(tr("common.recovery_key"))
                                    .test_support()
                                    .track_focus(&self.recovery_key_focus)
                                    .p_3()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .focus_visible(|style| style.border_color(cx.theme().ring))
                                    .font_family(PINNED_MONO)
                                    .child(key.clone()),
                            )
                            .child(Clipboard::new("copy-recovery-key").value(key.clone())),
                    )
                    .child(
                        gpui_kit::component::checkbox::Checkbox::new("recovery-key-confirm")
                            .checked(confirmed)
                            .label(tr("sign_in.recovery_stored"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.recovery_saved = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("recovery-key-saved")
                            .primary()
                            .label(tr("web.saved_it"))
                            .disabled(!confirmed)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.recovery_saved = false;
                                this.show_workbench(window, cx);
                            })),
                    )
                    .into_any_element()
            }
            Screen::OtherDevice => panel(&tr("web.add_title"), &tr("web.add_hint"), cx)
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("sign-out-other")
                                .label(tr("web.sign_out"))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.sign_out(window, cx)),
                                ),
                        )
                        .child(
                            Button::new("add-this-browser")
                                .primary()
                                .label(tr("web.add_browser"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_this_device(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
            Screen::Enrolling(view) => view.clone().into_any_element(),
            Screen::Incompatible(view) => view.clone().into_any_element(),
            Screen::OpenElsewhere => {
                panel(&tr("web.other_tab_title"), &tr("web.other_tab_hint"), cx)
                    .child(
                        Button::new("use-here")
                            .primary()
                            .label(tr("web.try_again"))
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    )
                    .into_any_element()
            }
            Screen::Failed(message) => panel(&tr("web.failed_title"), message, cx)
                .child(
                    Button::new("try-again")
                        .label(tr("web.try_again"))
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                )
                .into_any_element(),
            Screen::Workbench(view, _) => view.clone().into_any_element(),
            Screen::Passkey { options, busy } => {
                let ready = options.is_some() && !*busy;
                panel(&tr("passkey.title"), &tr("passkey.hint"), cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("passkey-other-ways")
                                    .label(tr("passkey.other_ways"))
                                    .on_click(|_, _, _| bridge::sign_in()),
                            )
                            .child(
                                Button::new("passkey-sign-in")
                                    .primary()
                                    .label(tr("passkey.use"))
                                    .loading(!ready)
                                    .disabled(!ready)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.sign_in_with_passkey(window, cx)
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            Screen::UnlockLink {
                password, error, ..
            } => {
                let mut content = panel(&tr("share.unlock_title"), &tr("share.unlock_body"), cx)
                    .child(
                        Input::new(password)
                            .id("share-unlock-password")
                            .aria_label(tr("share.password")),
                    );
                if let Some(message) = error {
                    content = content.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(message.clone()),
                    );
                }
                content
                    .child(
                        h_flex().justify_end().child(
                            Button::new("share-unlock-submit")
                                .primary()
                                .label(tr("share.unlock_action"))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.unlock_link(window, cx)),
                                ),
                        ),
                    )
                    .into_any_element()
            }
        };
        if !choose {
            if self.file_dragging && matches!(self.screen, Screen::Workbench(..)) {
                let theme = cx.theme();
                return div()
                    .relative()
                    .size_full()
                    .child(screen)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .p_6()
                            .bg(theme.background.opacity(0.75))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                v_flex()
                                    .w_full()
                                    .h_full()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .rounded_xl()
                                    .border_2()
                                    .border_dashed()
                                    .border_color(theme.primary)
                                    .bg(theme.popover.opacity(0.92))
                                    .child(
                                        gpui_kit::component::Icon::new(
                                            gpui_kit::assets::IconName::Plus,
                                        )
                                        .size(px(32.))
                                        .text_color(theme.primary),
                                    )
                                    .child(
                                        Label::new(tr("attach.drop_title"))
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.popover_foreground),
                                    )
                                    .child(
                                        Label::new(tr("attach.drop_hint"))
                                            .text_xs()
                                            .text_color(theme.muted_foreground),
                                    ),
                            ),
                    )
                    .into_any_element();
            }
            return screen;
        }
        protected_surface(false, cx)
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex_1().min_h_0().child(screen))
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .p_3()
                    .child(language_choice()),
            )
            .into_any_element()
    }
}
