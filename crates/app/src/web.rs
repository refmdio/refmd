//! The web client: the user interface on the page's main thread, and the
//! engine in a dedicated worker that holds the local store and synchronizes
//! it (docs/storage.md, section 3).
//!
//! The browser signs in with the server's pages, which set the session
//! cookie; the worker obtains socket tokens with it.

mod bridge;
mod enroll;
mod guest;
mod guest_comments;

use std::rc::Rc;

use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use refmd_web_api::{Call, Enrolling, Reply, Start, Status, WorkerMessage};

use bridge::Bridge;
use enroll::{EnrollEvent, EnrollView};
use guest::GuestView;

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
    format!("Something went wrong: {error}.")
}

enum Screen {
    Starting,
    SignedOut,
    NeedsAccount {
        creating: bool,
    },
    RecoveryKey(SharedString),
    OtherDevice,
    /// This browser waits for another device or the recovery key to add it.
    Enrolling(Entity<EnrollView>),
    /// Another tab of this browser has the notes open.
    OpenElsewhere,
    Failed(SharedString),
    Workbench(Entity<Workbench<Backend>>, Rc<Backend>),
    /// What a share link shares, opened as its guest.
    Guest(Entity<GuestView>),
}

/// The root view of the web client.
pub struct WebShell {
    bridge: Option<Rc<Bridge>>,
    screen: Screen,
    /// The latest connection state, which the workbench shows when it opens.
    status: Status,
    persistence_requested: bool,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl WebShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut shell = Self {
            bridge: None,
            screen: Screen::Starting,
            status: Status::Connecting,
            persistence_requested: false,
            _tasks: Vec::new(),
            _subscriptions: Vec::new(),
        };
        match Bridge::start() {
            Ok(bridge) => {
                shell.listen(&bridge, window, cx);
                shell.bridge = Some(bridge);
                shell.start(window, cx);
            }
            Err(error) => {
                shell.screen =
                    Screen::Failed(format!("The engine couldn't start: {error}.").into());
            }
        }
        shell
    }

    fn bridge(&self) -> Option<Rc<Bridge>> {
        self.bridge.clone()
    }

    /// Starts a new engine worker, after the previous one stopped.
    fn restart_engine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The previous worker's report stream ends when its bridge is dropped.
        match Bridge::start() {
            Ok(bridge) => {
                self.listen(&bridge, window, cx);
                self.bridge = Some(bridge);
            }
            Err(error) => {
                self.bridge = None;
                self.screen = Screen::Failed(format!("The engine couldn't start: {error}.").into());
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
        match bridge::share_link() {
            Some(url) => self.open_link(url, window, cx),
            None => self.request_start(Call::Start, window, cx),
        }
    }

    fn open_link(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = self.bridge() else {
            return;
        };
        self.screen = Screen::Starting;
        cx.notify();
        let request = bridge.call(Call::OpenLink { url });
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                this.screen = match result {
                    Ok(Reply::Guest { guest }) => {
                        let bridge = this.bridge.clone().expect("the engine started");
                        let status = this.status.clone();
                        let view = cx.new(|cx| GuestView::new(bridge, guest, status, window, cx));
                        this.keep_storage(window, cx);
                        Screen::Guest(view)
                    }
                    Ok(_) => Screen::Failed("The engine answered unexpectedly.".into()),
                    Err(error) => Screen::Failed(error.into()),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    /// Asks the tab that has the notes open to release them, then opens them
    /// here.
    fn take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_start(Call::TakeOver, window, cx);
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
                        start: Start::Open { enrolled: true, .. },
                    }) => {
                        this.show_workbench(window, cx);
                        return;
                    }
                    Ok(Reply::Started {
                        start:
                            Start::Open {
                                enrolled: false, ..
                            },
                    }) => {
                        this.show_enrollment(window, cx);
                        return;
                    }
                    Ok(Reply::Started {
                        start: Start::SignedOut,
                    }) => Screen::SignedOut,
                    Ok(Reply::Started {
                        start: Start::NeedsAccount,
                    }) => Screen::NeedsAccount { creating: false },
                    Ok(Reply::Started {
                        start: Start::OtherDevice,
                    }) => Screen::OtherDevice,
                    Ok(Reply::Started {
                        start: Start::OpenElsewhere,
                    }) => Screen::OpenElsewhere,
                    Ok(_) => Screen::Failed("The engine answered unexpectedly.".into()),
                    Err(error) => {
                        Screen::Failed(format!("Couldn't open your notes: {error}.").into())
                    }
                };
                cx.notify();
            })
            .ok();
        }));
    }

    fn create_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = self.bridge() else {
            return;
        };
        self.screen = Screen::NeedsAccount { creating: true };
        cx.notify();
        let request = bridge.call(Call::CreateAccount);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(Reply::AccountCreated { recovery_key, .. }) => {
                        this.screen = Screen::RecoveryKey(recovery_key.into());
                    }
                    Ok(_) => {
                        this.screen = Screen::Failed("The engine answered unexpectedly.".into())
                    }
                    Err(error) => {
                        this.screen = Screen::NeedsAccount { creating: false };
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
        let backend = Rc::new(WebBackend::new(
            bridge,
            bridge::origin(),
            web_backend::status(self.status.clone()),
        ));
        let view = cx.new(|cx| Workbench::new(backend.clone(), window, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                WorkbenchEvent::SignedOut => this.sign_out(window, cx),
                WorkbenchEvent::SignInAgain => {
                    this._subscriptions.clear();
                    this.screen = Screen::SignedOut;
                    cx.notify();
                }
            });
        self._subscriptions = vec![subscription];
        self.screen = Screen::Workbench(view, backend);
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
                cx.update(|window, cx| {
                    window.push_notification(
                        "This browser may delete your notes' local copy when it runs low on space. Changes that haven't synced yet would be lost, and you would need to add this browser to your account again.",
                        cx,
                    )
                })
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
        let Some(bridge) = self.bridge() else {
            return;
        };
        let status = self.status.clone();
        let view = cx.new(|cx| {
            let mut view = EnrollView::new(bridge, window, cx);
            view.set_status(status, cx);
            view
        });
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                EnrollEvent::Cancel => this.sign_out(window, cx),
            });
        self._subscriptions = vec![subscription];
        self.screen = Screen::Enrolling(view);
        cx.notify();
        self.keep_storage(window, cx);
    }

    fn sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bridge) = self.bridge() else {
            bridge::end_server_session();
            return;
        };
        let request = bridge.call(Call::SignOut);
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |_, window, cx| match result {
                Ok(_) => bridge::end_server_session(),
                Err(error) => window.push_notification(
                    format!("Some data in this browser couldn't be deleted: {error}."),
                    cx,
                ),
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
        if let WorkerMessage::Released = message {
            // Another tab took the notes over; this tab's engine has stopped.
            self._subscriptions.clear();
            self.screen = Screen::OpenElsewhere;
            self.restart_engine(window, cx);
            cx.notify();
            return;
        }
        if let WorkerMessage::Status { status } = &message {
            self.status = status.clone();
            if matches!(status, Status::SignedOut) && !matches!(self.screen, Screen::Workbench(..))
            {
                return;
            }
        }
        if let Screen::Enrolling(view) = &self.screen {
            let view = view.clone();
            match message {
                WorkerMessage::Enrollment {
                    progress: Enrolling::Enrolled,
                } => self.show_workbench(window, cx),
                WorkerMessage::Enrollment { progress } => {
                    view.update(cx, |view, cx| view.set_progress(progress, cx));
                }
                WorkerMessage::Status {
                    status: Status::SignedOut,
                } => {
                    self.screen = Screen::SignedOut;
                    self._subscriptions.clear();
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
        match &self.screen {
            Screen::Workbench(_, backend) => backend.report(message),
            Screen::Guest(view) => {
                let view = view.clone();
                view.update(cx, |view, cx| view.on_message(message, window, cx));
            }
            _ => {}
        }
    }
}

/// A centered screen with a title, a description, and actions.
fn panel(title: &str, description: &str, cx: &App) -> Div {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .bg(cx.theme().background)
        .text_color(cx.theme().foreground)
        .child(
            Label::new(title.to_owned())
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            div()
                .max_w(px(520.))
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(description.to_owned()),
        )
}

impl Render for WebShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.screen {
            Screen::Starting => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(cx.theme().background)
                .child(Label::new("Opening your notes").text_color(cx.theme().muted_foreground))
                .into_any_element(),
            Screen::SignedOut => panel(
                "Sign in to RefMD",
                "Your notes are encrypted in this browser. Sign in to open them.",
                cx,
            )
            .child(
                Button::new("sign-in")
                    .primary()
                    .label("Sign In")
                    .on_click(|_, _, _| bridge::sign_in()),
            )
            .into_any_element(),
            Screen::NeedsAccount { creating } => panel(
                "Create your account",
                "Your account's keys are created in this browser and never leave your devices. The server stores only encrypted data.",
                cx,
            )
            .child(
                Button::new("create-account")
                    .primary()
                    .label(if *creating { "Creating Account" } else { "Create Account" })
                    .loading(*creating)
                    .disabled(*creating)
                    .on_click(cx.listener(|this, _, window, cx| this.create_account(window, cx))),
            )
            .into_any_element(),
            Screen::RecoveryKey(key) => panel(
                "Save your recovery key",
                "You need this key to add a device or replace a lost one. It is shown only now and can't be recovered: store it somewhere safe, outside this browser.",
                cx,
            )
            .child(
                h_flex()
                    .gap_2()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .font_family("monospace")
                    .child(
                        div()
                            .id("recovery-key")
                            .aria_label("Recovery key")
                            .child(key.clone()),
                    )
                    .child(Clipboard::new("copy-recovery-key").value(key.clone())),
            )
            .child(
                Button::new("recovery-key-saved")
                    .primary()
                    .label("I've Saved It")
                    .on_click(cx.listener(|this, _, window, cx| this.show_workbench(window, cx))),
            )
            .into_any_element(),
            Screen::OtherDevice => panel(
                "Add this browser to your account",
                "Your account was created on another device. Add this browser with that device or with your recovery key.",
                cx,
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("sign-out-other")
                            .label("Sign Out")
                            .on_click(|_, _, _| bridge::end_server_session()),
                    )
                    .child(
                        Button::new("add-this-browser")
                            .primary()
                            .label("Add This Browser")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_this_device(window, cx)),
                            ),
                    ),
            )
            .into_any_element(),
            Screen::Enrolling(view) => view.clone().into_any_element(),
            Screen::OpenElsewhere => panel(
                "Your notes are open in another tab",
                "Notes can be open in one tab of this browser at a time. Use them here instead, or return to the other tab.",
                cx,
            )
            .child(
                Button::new("use-here")
                    .primary()
                    .label("Use Here")
                    .on_click(cx.listener(|this, _, window, cx| this.take_over(window, cx))),
            )
            .into_any_element(),
            Screen::Failed(message) => panel("Something went wrong", message, cx)
                .child(
                    Button::new("try-again")
                        .label("Try Again")
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                )
                .into_any_element(),
            Screen::Workbench(view, _) => view.clone().into_any_element(),
            Screen::Guest(view) => view.clone().into_any_element(),
        }
    }
}
