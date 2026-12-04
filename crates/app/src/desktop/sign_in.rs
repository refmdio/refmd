//! Signing in to a server through the system browser, and creating the
//! account on this device the first time.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use refmd_engine::session::{Server, Session, SessionError, SignIn, SignedIn};
use zeroize::Zeroizing;

use super::Platform;
use super::backend::now;

/// A session the sign-in produced, for the window to take.
pub type ReadySession = Rc<RefCell<Option<Session>>>;

pub enum SignInEvent {
    Ready(ReadySession),
}

enum Step {
    Server,
    /// Waiting for the user to sign in in the browser.
    Browser {
        url: String,
    },
    /// Signed in to a user without an account.
    CreateAccount(Rc<RefCell<Option<SignedIn>>>),
    /// The account exists; the recovery key is shown once.
    RecoveryKey {
        key: Zeroizing<String>,
        session: ReadySession,
        stored: bool,
    },
    /// The user's account was created on another device.
    OtherDevice,
}

pub struct SignInView {
    platform: Platform,
    server: Entity<InputState>,
    step: Step,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    busy: bool,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SignInEvent> for SignInView {}

impl SignInView {
    pub fn new(
        platform: Platform,
        server: Option<String>,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = server.unwrap_or_else(|| platform.default_server.clone());
        let server = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("refmd.example.com")
                .default_value(value)
        });
        let subscription = cx.subscribe_in(&server, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.begin(window, cx);
            }
        });
        server.update(cx, |input, cx| input.focus(window, cx));
        Self {
            platform,
            server,
            step: Step::Server,
            error: None,
            notice: notice.map(Into::into),
            busy: false,
            _task: None,
            _subscriptions: vec![subscription],
        }
    }

    pub fn server_input(&self) -> &Entity<InputState> {
        &self.server
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Starts signing in: opens the server's sign-in page in the browser.
    fn begin(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.server.read(cx).value().to_string();
        if text.trim().is_empty() {
            self.error = Some("Enter the address of your RefMD server.".into());
            cx.notify();
            return;
        }
        let server = match Server::parse(&text) {
            Ok(server) => server,
            Err(error) => {
                self.error = Some(format!("Check the server address: {error}.").into());
                cx.notify();
                return;
            }
        };
        let Some(options) = self.platform.options.clone() else {
            self.error = Some("This system has no folder for application data.".into());
            cx.notify();
            return;
        };
        let sign_in = match SignIn::begin(options, server) {
            Ok(sign_in) => sign_in,
            Err(error) => {
                self.error = Some(format!("Couldn't start signing in: {error}.").into());
                cx.notify();
                return;
            }
        };
        self.error = None;
        self.notice = None;
        let url = sign_in.url().to_owned();
        cx.open_url(&url);
        self.step = Step::Browser { url };
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = sign_in.finish().await;
            this.update(cx, |this, cx| this.signed_in(result, cx)).ok();
        }));
        cx.notify();
    }

    fn signed_in(&mut self, result: Result<SignedIn, SessionError>, cx: &mut Context<Self>) {
        self._task = None;
        let signed_in = match result {
            Ok(signed_in) => signed_in,
            Err(error) => {
                self.step = Step::Server;
                self.error = Some(format!("The sign-in didn't complete: {error}.").into());
                cx.notify();
                return;
            }
        };
        if signed_in.account().is_none() {
            self.step = Step::CreateAccount(Rc::new(RefCell::new(Some(signed_in))));
        } else if signed_in.has_account_here() {
            match signed_in.open() {
                Ok(session) => {
                    cx.emit(SignInEvent::Ready(Rc::new(RefCell::new(Some(session)))));
                    return;
                }
                Err(error) => {
                    self.step = Step::Server;
                    self.error = Some(format!("Couldn't open your account: {error}.").into());
                }
            }
        } else {
            self.step = Step::OtherDevice;
        }
        cx.notify();
    }

    fn create_account(&mut self, cx: &mut Context<Self>) {
        let Step::CreateAccount(signed_in) = &self.step else {
            return;
        };
        let Some(signed_in) = signed_in.borrow_mut().take() else {
            return;
        };
        self.busy = true;
        cx.notify();
        match signed_in.create_account(now()) {
            Ok((session, key)) => {
                self.step = Step::RecoveryKey {
                    key,
                    session: Rc::new(RefCell::new(Some(session))),
                    stored: false,
                };
                self.error = None;
            }
            Err(error) => {
                self.step = Step::Server;
                self.error = Some(format!("Couldn't create your account: {error}.").into());
            }
        }
        self.busy = false;
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self._task = None;
        self.step = Step::Server;
        cx.notify();
    }

    fn render_server(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_4()
            .child(heading("Sign in to RefMD"))
            .child(muted(
                "Your notes are encrypted on this device. The server stores only encrypted data.",
                cx,
            ))
            .when_some(self.notice.clone(), |this, notice| {
                this.child(message(notice, IconName::Info, cx))
            })
            .child(
                Form::new()
                    .child(
                        Field::new()
                            .label("Server")
                            .description("The address your organization or host gave you.")
                            .child(Input::new(&self.server).id("server-address")),
                    )
                    .when_some(self.error.clone(), |form, error| {
                        form.child(Field::new().child(message(error, IconName::CircleAlert, cx)))
                    })
                    .footer(
                        Button::new("sign-in")
                            .primary()
                            .label("Continue in Browser")
                            .on_click(cx.listener(|this, _, window, cx| this.begin(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_browser(&self, url: &str, cx: &mut Context<Self>) -> AnyElement {
        let url = url.to_owned();
        v_flex()
            .gap_4()
            .child(heading("Continue in your browser"))
            .child(muted(
                "Sign in on the page that opened in your browser. RefMD continues when you're done.",
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cancel-sign-in")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        Button::new("open-browser")
                            .label("Open Sign-In Page Again")
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    ),
            )
            .into_any_element()
    }

    fn render_create(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_4()
            .child(heading("Set up your account"))
            .child(muted(
                "This device will hold your account's keys. You can add your other devices later.",
                cx,
            ))
            .when_some(self.error.clone(), |this, error| {
                this.child(message(error, IconName::CircleAlert, cx))
            })
            .child(
                h_flex().justify_end().child(
                    Button::new("create-account")
                        .primary()
                        .label("Create Account")
                        .loading(self.busy)
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.create_account(cx))),
                ),
            )
            .into_any_element()
    }

    fn render_recovery(&self, key: &str, stored: bool, cx: &mut Context<Self>) -> AnyElement {
        let copy = key.to_owned();
        v_flex()
            .gap_4()
            .child(heading("Save your recovery key"))
            .child(muted(
                "You need this key to remove a lost device or to recover your account. RefMD shows it only once and can't recover it for you.",
                cx,
            ))
            .child(
                div()
                    .id("recovery-key")
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(key.to_owned()),
            )
            .child(
                h_flex().child(
                    Button::new("copy-recovery-key")
                        .small()
                        .icon(IconName::Copy)
                        .label("Copy")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                ),
            )
            .child(
                Checkbox::new("recovery-key-stored")
                    .label("I've stored my recovery key somewhere safe")
                    .checked(stored)
                    .on_change(cx.listener(|this, value, _, cx| {
                        if let Step::RecoveryKey { stored, .. } = &mut this.step {
                            *stored = *value;
                            cx.notify();
                        }
                    })),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new("finish-setup")
                        .primary()
                        .label("Continue")
                        .disabled(!stored)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Step::RecoveryKey { session, stored: true, .. } = &this.step {
                                cx.emit(SignInEvent::Ready(session.clone()));
                            }
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_other_device(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_4()
            .child(heading("Add this device from another one"))
            .child(muted(
                "Your account was set up on another device, which holds its keys. Adding devices isn't available in this version yet.",
                cx,
            ))
            .child(
                h_flex().justify_end().child(
                    Button::new("back-to-server")
                        .label("Use Another Server")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                ),
            )
            .into_any_element()
    }
}

fn heading(text: &'static str) -> impl IntoElement {
    Label::new(text).text_xl().font_weight(FontWeight::SEMIBOLD)
}

fn muted(text: &'static str, cx: &App) -> impl IntoElement {
    Label::new(text).text_color(cx.theme().muted_foreground)
}

fn message(text: SharedString, icon: IconName, cx: &App) -> impl IntoElement {
    let color = match icon {
        IconName::CircleAlert => cx.theme().danger,
        _ => cx.theme().muted_foreground,
    };
    h_flex()
        .id("sign-in-message")
        .role(Role::Status)
        .aria_label(text.clone())
        .gap_2()
        .items_start()
        .text_color(color)
        .child(gpui_kit::component::Icon::new(icon).small())
        .child(Label::new(text.clone()).text_color(color))
}

impl Render for SignInView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.step {
            Step::Server => self.render_server(cx),
            Step::Browser { url } => self.render_browser(&url.clone(), cx),
            Step::CreateAccount(_) => self.render_create(cx),
            Step::RecoveryKey { key, stored, .. } => {
                let (key, stored) = (key.to_string(), *stored);
                self.render_recovery(&key, stored, cx)
            }
            Step::OtherDevice => self.render_other_device(cx),
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(div().w(px(440.)).max_w_full().p_6().child(content))
    }
}
