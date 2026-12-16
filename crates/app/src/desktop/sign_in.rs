//! Signing in to a server through the system browser, and creating the
//! account on this device the first time.

use crate::shared::theme_parts::{PINNED_MONO, SafeTone, protected_surface, safe_text};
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
use crate::i18n::{tr, tr_with};
use crate::shared::panels::members::{HandleAvailability, is_valid_handle_localpart};

/// A session the sign-in produced, for the window to take.
pub type ReadySession = Rc<RefCell<Option<Session>>>;

pub enum SignInEvent {
    Ready(ReadySession),
    /// Opens an existing account profile already stored on this device.
    Resume(refmd_engine::session::Profile),
    /// Removes a saved local profile's encrypted database and key from this device.
    RemoveProfile(refmd_engine::session::Profile),
    /// The account's data on this device was written by an incompatible
    /// version of RefMD; it must be removed before signing in again.
    Incompatible(refmd_engine::session::Profile),
}

enum Step {
    Server,
    /// Waiting for the user to sign in in the browser.
    Browser {
        url: String,
    },
    /// Signed in to a user without an account.
    CreateAccount {
        signed_in: Rc<RefCell<Option<SignedIn>>>,
        recovery_key: Zeroizing<String>,
        saved: bool,
        federation_enabled: bool,
        server_name: String,
    },
    /// The account exists; the recovery key is shown once.
    RecoveryKey {
        key: Zeroizing<String>,
        session: ReadySession,
        stored: bool,
    },
}

pub struct SignInView {
    platform: Platform,
    server: Entity<InputState>,
    display_name: Entity<InputState>,
    handle: Entity<InputState>,
    handle_availability: HandleAvailability,
    open_mode: crate::shared::layout::OpenMode,
    step: Step,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    busy: bool,
    /// The recovery key's place in the Tab order.
    recovery_focus: FocusHandle,
    /// The main control of the browser and account steps, which takes
    /// focus when the step appears.
    step_focus: FocusHandle,
    /// Whether the step changed and focus should move to its main control
    /// (WCAG 2.4.3), rather than stay on the window.
    refocus: bool,
    /// Cached local profiles and optional labels loaded from disk once on init
    /// so `render_server` never performs synchronous filesystem I/O per frame.
    saved_profiles: Vec<(refmd_engine::session::Profile, Option<String>)>,
    /// The interface's language, which can be chosen before signing in.
    preferences: Entity<super::preferences::PreferencesPanel>,
    _task: Option<Task<()>>,
    _handle_check: Option<Task<()>>,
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
                .placeholder("https://app.refmd.io")
                .default_value(value)
        });
        let display_name = cx.new(|cx| InputState::new(window, cx));
        let handle = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr("federation.handle_placeholder")));
        let subscription = cx.subscribe_in(&server, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.begin(window, cx);
            }
        });
        let name_subscription =
            cx.subscribe_in(&display_name, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { .. } => this.create_account(cx),
                InputEvent::Change => {
                    this.error = None;
                    cx.notify();
                }
                _ => {}
            });
        let handle_subscription =
            cx.subscribe_in(&handle, window, |this, _, event, _, cx| match event {
                InputEvent::PressEnter { .. } => this.create_account(cx),
                InputEvent::Change => {
                    this.error = None;
                    this.schedule_handle_check(cx);
                    cx.notify();
                }
                _ => {}
            });
        let saved_profiles = platform
            .options
            .as_ref()
            .map(|options| {
                options
                    .paths
                    .profiles()
                    .into_iter()
                    .map(|profile| {
                        let label = options.paths.profile_label(&profile);
                        (profile, label)
                    })
                    .collect()
            })
            .unwrap_or_default();
        server.update(cx, |input, cx| input.focus(window, cx));
        Self {
            platform,
            server,
            display_name,
            handle,
            handle_availability: HandleAvailability::Idle,
            open_mode: crate::shared::layout::OpenMode::Rendered,
            step: Step::Server,
            error: None,
            notice: notice.map(Into::into),
            busy: false,
            recovery_focus: cx.focus_handle().tab_stop(true),
            step_focus: cx.focus_handle().tab_stop(true),
            refocus: false,
            saved_profiles,
            preferences: cx.new(super::preferences::PreferencesPanel::for_sign_in),
            _task: None,
            _handle_check: None,
            _subscriptions: vec![subscription, name_subscription, handle_subscription],
        }
    }

    /// Shows the recovery key of an account created elsewhere in the app,
    /// such as one that replaces a lost account, until the user stored it.
    pub fn show_recovery_key(
        &mut self,
        key: Zeroizing<String>,
        session: Session,
        cx: &mut Context<Self>,
    ) {
        self.step = Step::RecoveryKey {
            key,
            session: Rc::new(RefCell::new(Some(session))),
            stored: false,
        };
        self.error = None;
        self.refocus = true;
        cx.notify();
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// What the server address field holds.
    #[cfg(test)]
    pub fn server_text(&self, cx: &App) -> String {
        self.server.read(cx).value().to_string()
    }

    /// Starts signing in: opens the server's sign-in page in the browser.
    fn begin(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.server.read(cx).value().to_string();
        if text.trim().is_empty() {
            self.error = Some(tr("sign_in.enter_address"));
            cx.notify();
            return;
        }
        let server = match Server::parse(&text) {
            Ok(server) => server,
            Err(error) => {
                self.error = Some(tr_with(
                    "sign_in.bad_address",
                    &[("error", &error.to_string())],
                ));
                cx.notify();
                return;
            }
        };
        let Some(options) = self.platform.options.clone() else {
            self.error = Some(tr("sign_in.no_data_folder"));
            cx.notify();
            return;
        };
        let sign_in = match SignIn::begin(options, server) {
            Ok(sign_in) => sign_in,
            Err(error) => {
                self.error = Some(tr_with(
                    "sign_in.start_failed",
                    &[("error", &error.to_string())],
                ));
                cx.notify();
                return;
            }
        };
        self.error = None;
        self.notice = None;
        let url = sign_in.url().to_owned();
        cx.open_url(&url);
        self.refocus = true;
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
                self.refocus = true;
                self.step = Step::Server;
                self.error = Some(tr_with(
                    "sign_in.incomplete",
                    &[("error", &error.to_string())],
                ));
                cx.notify();
                return;
            }
        };
        if signed_in.account().is_none() {
            match refmd_protocol::account::RecoveryKey::generate() {
                Ok(key) => {
                    let federation_enabled = signed_in.federation_enabled();
                    let server_name = signed_in.server_name().to_owned();
                    self.refocus = true;
                    self.step = Step::CreateAccount {
                        signed_in: Rc::new(RefCell::new(Some(signed_in))),
                        recovery_key: key.to_text(),
                        saved: false,
                        federation_enabled,
                        server_name,
                    };
                }
                Err(error) => {
                    self.refocus = true;
                    self.step = Step::Server;
                    self.error = Some(tr_with(
                        "sign_in.create_failed",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        } else if signed_in.has_account_here() {
            let profile = signed_in.profile();
            match signed_in.open() {
                Ok(session) => {
                    cx.emit(SignInEvent::Ready(Rc::new(RefCell::new(Some(session)))));
                    return;
                }
                Err(error) => self.open_failed(error, profile, cx),
            }
        } else {
            // The account's keys are on another device, which adds this one.
            match signed_in.add_this_device() {
                Ok(session) => {
                    cx.emit(SignInEvent::Ready(Rc::new(RefCell::new(Some(session)))));
                    return;
                }
                Err(error) => {
                    self.refocus = true;
                    self.step = Step::Server;
                    self.error = Some(tr_with(
                        "sign_in.prepare_failed",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        }
        cx.notify();
    }

    /// The account's data on this device did not open: data written by an
    /// incompatible version is offered for removal, other failures are
    /// shown.
    pub(crate) fn open_failed(
        &mut self,
        error: SessionError,
        profile: Option<refmd_engine::session::Profile>,
        cx: &mut Context<Self>,
    ) {
        if error.is_incompatible_store()
            && let Some(profile) = profile
        {
            cx.emit(SignInEvent::Incompatible(profile));
            return;
        }
        self.refocus = true;
        self.step = Step::Server;
        self.error = Some(tr_with(
            "sign_in.open_failed",
            &[("error", &error.to_string())],
        ));
        cx.notify();
    }

    fn mark_recovery_saved(&mut self, cx: &mut Context<Self>) {
        if let Step::CreateAccount { saved, .. } = &mut self.step {
            *saved = true;
            self.error = None;
            cx.notify();
        }
    }

    fn download_recovery_key(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let directory = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let path = cx.prompt_for_new_path(&directory, Some("refmd-recovery-key.txt"));
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let result = bg
                .spawn(async move { std::fs::write(&path, format!("{key}\n")) })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(()) => this.mark_recovery_saved(cx),
                Err(error) => {
                    this.error = Some(error.to_string().into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn schedule_handle_check(&mut self, cx: &mut Context<Self>) {
        let Step::CreateAccount {
            signed_in,
            federation_enabled: true,
            ..
        } = &self.step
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
        let check_future = signed_in
            .borrow()
            .as_ref()
            .map(|signed| signed.check_handle_available(raw.clone()));
        let Some(check_future) = check_future else {
            self._handle_check = None;
            self.handle_availability = HandleAvailability::Idle;
            return;
        };
        self.handle_availability = HandleAvailability::Checking(raw.clone());
        self._handle_check = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let result = cx
                .background_executor()
                .spawn(async move { refmd_engine::session::run_blocking(check_future) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.handle.read(cx).value().trim().to_ascii_lowercase() != raw {
                    return;
                }
                this.handle_availability = match result {
                    Ok(Ok(true)) => HandleAvailability::Available(raw),
                    Ok(Ok(false)) => HandleAvailability::Taken(raw),
                    _ => HandleAvailability::Idle,
                };
                cx.notify();
            });
        }));
    }

    fn create_account(&mut self, cx: &mut Context<Self>) {
        let Step::CreateAccount {
            signed_in,
            recovery_key,
            saved,
            federation_enabled,
            ..
        } = &self.step
        else {
            return;
        };
        let display_name = self.display_name.read(cx).value().trim().to_owned();
        if display_name.is_empty() {
            self.error = Some(tr("account.name_required"));
            cx.notify();
            return;
        }
        let pending_handle = if *federation_enabled {
            let raw = self.handle.read(cx).value().trim().to_ascii_lowercase();
            if raw.is_empty() {
                None
            } else if !is_valid_handle_localpart(&raw) {
                self.error = Some(tr("sign_in.setup_handle_invalid"));
                cx.notify();
                return;
            } else if matches!(&self.handle_availability, HandleAvailability::Taken(v) if v == &raw)
            {
                self.error = Some(tr("federation.handle_taken"));
                cx.notify();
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
        if !*saved {
            self.error = Some(tr("sign_in.recovery_action_hint"));
            cx.notify();
            return;
        }
        let recovery = match refmd_protocol::account::RecoveryKey::from_text(recovery_key) {
            Ok(recovery) => recovery,
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
                return;
            }
        };
        let Some(signed_in) = signed_in.borrow_mut().take() else {
            return;
        };
        self.busy = true;
        cx.notify();
        let workspace = tr("sign_in.default_workspace");
        let language = crate::i18n::current().tag();
        match signed_in.create_account_with_profile(
            &display_name,
            &workspace,
            Some(language),
            Some(recovery),
            now(),
        ) {
            Ok((session, _)) => {
                if let Ok(engine) = session.engine().lock() {
                    let _ = engine.set_device_setting(
                        crate::shared::layout::OPEN_MODE_SETTING,
                        Some(self.open_mode.tag().as_bytes()),
                    );
                    if let Some(handle) = pending_handle.as_deref() {
                        let _ = engine.set_device_setting(
                            crate::shared::layout::PENDING_HANDLE_SETTING,
                            Some(handle.as_bytes()),
                        );
                    }
                }
                self.busy = false;
                self.error = None;
                cx.emit(SignInEvent::Ready(Rc::new(RefCell::new(Some(session)))));
                return;
            }
            Err(error) => {
                self.refocus = true;
                self.step = Step::Server;
                self.error = Some(tr_with(
                    "sign_in.create_failed",
                    &[("error", &error.to_string())],
                ));
            }
        }
        self.busy = false;
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self._task = None;
        self.refocus = true;
        self.step = Step::Server;
        cx.notify();
    }

    fn render_server(&self, cx: &mut Context<Self>) -> AnyElement {
        let profiles = &self.saved_profiles;
        v_flex()
            .gap_4()
            .child(heading(tr("sign_in.title")))
            .child(muted(tr("sign_in.encrypted"), cx))
            .when_some(self.notice.clone(), |this, notice| {
                this.child(message(notice, IconName::Info, cx))
            })
            .when(!profiles.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(safe_text(
                                    tr("sign_in.saved_accounts"),
                                    SafeTone::Muted,
                                    cx,
                                )),
                        )
                        .children(profiles.iter().enumerate().map(|(index, (profile, saved_label))| {
                            let host = crate::shared::workbench::server_host(&profile.server);
                            let short = crate::shared::ItemId::from(profile.account).encode();
                            let short = &short[..short.len().min(8)];
                            let host_short = format!("{host} ({short})");
                            let primary_label: SharedString = saved_label
                                .clone()
                                .unwrap_or_else(|| host_short.clone())
                                .into();
                            let secondary_label = saved_label.as_ref().map(|_| SharedString::from(host_short));
                            let resume_profile = profile.clone();
                            let remove_profile = profile.clone();
                            let remove_label = primary_label.clone();
                            h_flex()
                                .px_3()
                                .py_2()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_color(cx.theme().border)
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .child(div().text_sm().child(primary_label))
                                        .when_some(secondary_label, |this, sub| {
                                            this.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(sub),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Button::new(("resume-profile", index))
                                                .small()
                                                .label(tr("sign_in.open_account"))
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(SignInEvent::Resume(
                                                        resume_profile.clone(),
                                                    ));
                                                })),
                                        )
                                        .child(
                                            Button::new(("remove-profile", index))
                                                .ghost()
                                                .small()
                                                .label(tr("common.remove"))
                                                .on_click(cx.listener(
                                                    move |_, _, window, cx| {
                                                        use crate::shared::theme_parts::alert_part;
                                                        use gpui_kit::component::WindowExt as _;
                                                        use gpui_kit::component::button::ButtonVariant;
                                                        let profile = remove_profile.clone();
                                                        let name = remove_label.clone();
                                                        let this = cx.entity().downgrade();
                                                        window.open_alert_dialog(
                                                            cx,
                                                            alert_part(
                                                                move |alert, _, _| {
                                                                    let profile = profile.clone();
                                                                    let this = this.clone();
                                                                    alert
                                                                        .title(tr_with(
                                                                            "sign_in.remove_profile_title",
                                                                            &[("name", &name)],
                                                                        ))
                                                                        .description(tr(
                                                                            "sign_in.remove_profile_hint",
                                                                        ))
                                                                        .confirm()
                                                                        .ok_text(tr("common.remove"))
                                                                        .ok_variant(
                                                                            ButtonVariant::Danger,
                                                                        )
                                                                        .on_ok(move |_, _, cx| {
                                                                            let profile =
                                                                                profile.clone();
                                                                            let _ = this.update(
                                                                                cx,
                                                                                |_, cx| {
                                                                                    cx.emit(SignInEvent::RemoveProfile(profile));
                                                                                },
                                                                            );
                                                                            true
                                                                        })
                                                                },
                                                            ),
                                                        );
                                                    },
                                                )),
                                        ),
                                )
                        })),
                )
            })
            .child(
                Form::new()
                    .child(
                        Field::new()
                            .label(tr("sign_in.server"))
                            .description(tr("sign_in.server_hint"))
                            // The field's label names it to assistive
                            // technology, not its placeholder.
                            .child(
                                Input::new(&self.server)
                                    .id("server-address")
                                    .aria_label(tr("sign_in.server")),
                            ),
                    )
                    .when_some(self.error.clone(), |form, error| {
                        form.child(Field::new().child(message(error, IconName::CircleAlert, cx)))
                    })
                    .footer(
                        Button::new("sign-in")
                            .primary()
                            .label(tr("sign_in.continue_in_browser"))
                            .on_click(cx.listener(|this, _, window, cx| this.begin(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_browser(&self, url: &str, cx: &mut Context<Self>) -> AnyElement {
        let url = url.to_owned();
        v_flex()
            .gap_4()
            .child(heading(tr("sign_in.browser_title")))
            .child(muted(tr("sign_in.browser_hint"), cx))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cancel-sign-in")
                            .ghost()
                            .label(tr("common.cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        Button::new("open-browser")
                            .track_focus(&self.step_focus)
                            .label(tr("sign_in.open_again"))
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    ),
            )
            .into_any_element()
    }

    fn render_create(
        &self,
        recovery_key: &str,
        saved: bool,
        federation_enabled: bool,
        server_name: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let empty = self.display_name.read(cx).value().trim().is_empty();
        let handle_raw = self.handle.read(cx).value().trim().to_ascii_lowercase();
        let handle_invalid =
            federation_enabled && !handle_raw.is_empty() && !is_valid_handle_localpart(&handle_raw);
        let handle_checking = federation_enabled
            && !handle_raw.is_empty()
            && matches!(&self.handle_availability, HandleAvailability::Checking(v) if v == &handle_raw);
        let handle_available = federation_enabled
            && !handle_raw.is_empty()
            && matches!(&self.handle_availability, HandleAvailability::Available(v) if v == &handle_raw);
        let handle_taken = federation_enabled
            && !handle_raw.is_empty()
            && matches!(&self.handle_availability, HandleAvailability::Taken(v) if v == &handle_raw);
        let copy_key = recovery_key.to_owned();
        let download_key = recovery_key.to_owned();
        let display_key: SharedString = recovery_key.to_owned().into();
        let server_label = server_name.to_owned();
        v_flex()
            .gap_4()
            .child(heading(tr("sign_in.setup_title")))
            .child(muted(tr("sign_in.setup_hint"), cx))
            .child(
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
                            tr_with("sign_in.setup_handle_hint", &[("server", &server_label)])
                        } else if handle_checking {
                            tr("sign_in.setup_handle_checking")
                        } else if handle_available {
                            tr_with(
                                "sign_in.setup_handle_available",
                                &[("handle", &handle_raw), ("server", &server_label)],
                            )
                        } else {
                            tr_with(
                                "sign_in.setup_handle_preview",
                                &[("handle", &handle_raw), ("server", &server_label)],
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
                                            .p_3()
                                            .rounded(cx.theme().radius)
                                            .border_1()
                                            .font_family(PINNED_MONO)
                                            .text_sm()
                                            .child(
                                                div()
                                                    .id("recovery-key")
                                                    .aria_label(tr("common.recovery_key"))
                                                    .child(display_key),
                                            ),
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
                                                            this.mark_recovery_saved(cx);
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("download-recovery-key")
                                                    .label(tr("common.download"))
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.download_recovery_key(
                                                                download_key.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .when(saved, |row| {
                                                row.child(
                                                    safe_text(
                                                        tr("sign_in.recovery_saved"),
                                                        SafeTone::Muted,
                                                        cx,
                                                    )
                                                    .text_sm(),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .when_some(self.error.clone(), |form, error| {
                        form.child(Field::new().child(message(error, IconName::CircleAlert, cx)))
                    })
                    .footer(
                        h_flex().child(
                            Button::new("create-account")
                                .primary()
                                .label(tr("common.done"))
                                .loading(self.busy)
                                .disabled(
                                    self.busy
                                        || empty
                                        || !saved
                                        || handle_invalid
                                        || handle_taken
                                        || handle_checking,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.create_account(cx))),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_recovery(&self, key: &str, stored: bool, cx: &mut Context<Self>) -> AnyElement {
        let copy = key.to_owned();
        v_flex()
            .gap_4()
            .child(heading(tr("sign_in.recovery_title")))
            .child(safe_text(tr("sign_in.recovery_hint"), SafeTone::Muted, cx))
            .child(recovery_key(key, &self.recovery_focus, cx))
            .child(
                h_flex().child(
                    Button::new("copy-recovery-key")
                        .small()
                        .icon(IconName::Copy)
                        .label(tr("common.copy"))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                ),
            )
            .child(
                Checkbox::new("recovery-key-stored")
                    .label(tr("sign_in.recovery_stored"))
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
                        .label(tr("common.continue"))
                        .disabled(!stored)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Step::RecoveryKey {
                                session,
                                stored: true,
                                ..
                            } = &this.step
                            {
                                cx.emit(SignInEvent::Ready(session.clone()));
                            }
                        })),
                ),
            )
            .into_any_element()
    }
}

/// The recovery key as it is shown once: a protected part (themes section
/// 8), whose text assistive technology reads out, not only shows.
pub(crate) fn recovery_key(key: &str, focus: &FocusHandle, cx: &App) -> impl IntoElement {
    protected_surface(false, cx)
        .id("recovery-key")
        .role(Role::Label)
        // AT-SPI names a label by its value, other platforms by its label.
        .aria_label(SharedString::from(key.to_owned()))
        .aria_value(SharedString::from(key.to_owned()))
        .aria_description(tr("common.recovery_key"))
        // Reached with Tab, so that a screen reader reads it out where the
        // user meets it, before copying it or confirming it is stored.
        .test_support()
        .track_focus(focus)
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .focus_visible(|style| style.border_color(cx.theme().ring))
        .font_family(PINNED_MONO)
        .child(key.to_owned())
}

/// The title of a step of signing in: the screen's heading.
fn heading(text: SharedString) -> impl IntoElement {
    div()
        .id("sign-in-heading")
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(text.clone())
        .test_support()
        .child(Label::new(text).text_xl().font_weight(FontWeight::SEMIBOLD))
}

/// What a step of signing in is, announced when the step changes: the
/// control that moved to it is gone, so focus alone tells nothing.
fn step_announcement(step: &Step) -> SharedString {
    let (title, hint) = match step {
        Step::Server => ("sign_in.title", "sign_in.encrypted"),
        Step::Browser { .. } => ("sign_in.browser_title", "sign_in.browser_hint"),
        Step::CreateAccount { .. } => ("sign_in.setup_title", "sign_in.setup_hint"),
        Step::RecoveryKey { .. } => ("sign_in.recovery_title", "sign_in.recovery_hint"),
    };
    format!("{}. {}", tr(title), tr(hint)).into()
}

fn muted(text: SharedString, cx: &App) -> impl IntoElement {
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
        // The message wraps within the screen's column.
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Label::new(text.clone()).text_color(color)),
        )
}

impl Render for SignInView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.refocus) {
            match &self.step {
                Step::Server => self
                    .server
                    .update(cx, |server, cx| server.focus(window, cx)),
                Step::CreateAccount { .. } => self
                    .display_name
                    .update(cx, |name, cx| name.focus(window, cx)),
                Step::RecoveryKey { .. } => window.focus(&self.recovery_focus, cx),
                Step::Browser { .. } => window.focus(&self.step_focus, cx),
            }
        }
        let content = match &self.step {
            Step::Server => self.render_server(cx),
            Step::Browser { url } => self.render_browser(&url.clone(), cx),
            Step::CreateAccount {
                recovery_key,
                saved,
                federation_enabled,
                server_name,
                ..
            } => {
                let (key, saved, federation_enabled, server_name) = (
                    recovery_key.to_string(),
                    *saved,
                    *federation_enabled,
                    server_name.clone(),
                );
                self.render_create(&key, saved, federation_enabled, &server_name, cx)
            }
            Step::RecoveryKey { key, stored, .. } => {
                let (key, stored) = (key.to_string(), *stored);
                self.render_recovery(&key, stored, cx)
            }
        };
        // Sign-in is a protected part (themes section 8): its colors and face
        // are the client's own, legible whatever the theme, and so are its
        // fields while it is shown.
        crate::shared::theme_parts::protect_controls(cx);
        protected_surface(false, cx)
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .child(div().w(px(440.)).max_w_full().p_6().child(content))
            .child(
                gpui_kit::component::live_region::LiveRegion::new(
                    "sign-in-step",
                    step_announcement(&self.step),
                )
                .absolute()
                .size_0()
                .overflow_hidden(),
            )
            .child(
                div()
                    .w(px(440.))
                    .max_w_full()
                    .px_6()
                    .child(self.preferences.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use zeroize::Zeroizing;

    use super::{Platform, SignInView, Step, step_announcement};
    use crate::i18n::tr;
    use crate::shared::panels::members::{HandleAvailability, is_valid_handle_localpart};

    #[test]
    fn each_step_is_announced_by_its_title_and_hint() {
        let text = step_announcement(&Step::Server);
        assert_eq!(
            text.to_string(),
            format!("{}. {}", tr("sign_in.title"), tr("sign_in.encrypted"))
        );
        let browser = step_announcement(&Step::Browser { url: String::new() });
        assert!(browser.starts_with(&*tr("sign_in.browser_title")));
    }

    #[test]
    fn handle_localpart_validation_matches_federation_rules() {
        assert!(is_valid_handle_localpart("alice"));
        assert!(is_valid_handle_localpart("Alice.Smith_01-dev"));
        assert!(is_valid_handle_localpart("abc"));
        assert!(is_valid_handle_localpart(&"a".repeat(32)));
        assert!(!is_valid_handle_localpart("a"));
        assert!(!is_valid_handle_localpart("ab"));
        assert!(!is_valid_handle_localpart(""));
        assert!(!is_valid_handle_localpart("   "));
        assert!(!is_valid_handle_localpart(".alice"));
        assert!(!is_valid_handle_localpart("alice."));
        assert!(!is_valid_handle_localpart("a..b"));
        assert!(!is_valid_handle_localpart("alice@example.com"));
        assert!(!is_valid_handle_localpart("admin"));
        assert!(!is_valid_handle_localpart("refmd"));
        assert!(!is_valid_handle_localpart("webmaster"));
        assert!(!is_valid_handle_localpart("no-reply"));
        assert!(!is_valid_handle_localpart("server"));
        assert!(!is_valid_handle_localpart(&"a".repeat(33)));
    }

    #[gpui_kit::test]
    fn setup_shows_optional_handle_only_when_federation_is_enabled(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let platform = Platform {
            options: None,
            default_server: "https://app.refmd.io".into(),
        };
        let (handle, view) =
            crate::shared::open_test_window(Default::default(), cx, |window, cx| {
                let view = cx.new(|cx| SignInView::new(platform, None, None, window, cx));
                view.update(cx, |this, cx| {
                    this.step = Step::CreateAccount {
                        signed_in: Rc::new(RefCell::new(None)),
                        recovery_key: Zeroizing::new("ABCD-EFGH-JKMN".into()),
                        saved: true,
                        federation_enabled: false,
                        server_name: "app.refmd.io".into(),
                    };
                    cx.notify();
                });
                view
            })
            .expect("open test window");
        cx.run_until_parked();

        // Federation disabled: no handle input is rendered.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("setup-handle").is_none());
            assert!(window.try_find("setup-display-name").is_some());
        })
        .unwrap();

        // Enable federation: optional handle input appears, empty handle stays allowed,
        // invalid handle disables Done, valid handle re-enables Done.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.step = Step::CreateAccount {
                    signed_in: Rc::new(RefCell::new(None)),
                    recovery_key: Zeroizing::new("ABCD-EFGH-JKMN".into()),
                    saved: true,
                    federation_enabled: true,
                    server_name: "app.refmd.io".into(),
                };
                this.display_name
                    .update(cx, |input, cx| input.set_value("Alice", window, cx));
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("setup-handle").is_some());
            assert_eq!(window.find("create-account").disabled(), None);

            // Reserved / invalid handle disables Done.
            view.update(cx, |this, cx| {
                this.handle
                    .update(cx, |input, cx| input.set_value("admin", window, cx));
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(window.find("create-account").disabled(), Some(true));

            // Valid handle re-enables Done.
            view.update(cx, |this, cx| {
                this.handle
                    .update(cx, |input, cx| input.set_value("alice", window, cx));
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(window.find("create-account").disabled(), None);

            // Taken handle disables Done.
            view.update(cx, |this, cx| {
                this.handle_availability = HandleAvailability::Taken("alice".into());
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(window.find("create-account").disabled(), Some(true));

            // Available handle re-enables Done.
            view.update(cx, |this, cx| {
                this.handle_availability = HandleAvailability::Available("alice".into());
                cx.notify();
            });
            window.render_frame(cx);
            assert_eq!(window.find("create-account").disabled(), None);
        })
        .unwrap();
    }
}
