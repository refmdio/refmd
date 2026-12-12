//! The desktop client: signing in, and the workbench of a signed-in account.

pub mod appearance;
pub mod attachments;
pub mod backend;
/// The shared document editor, over the desktop's backend.
pub mod editor {
    pub use crate::shared::editor::{EditorEvent, SAVE_DELAY};
    pub type DocumentEditor = crate::shared::editor::DocumentEditor<super::backend::Backend>;
}
pub mod enroll;
pub mod manage;
pub mod notifications;
pub mod nvim;
pub mod palette;
pub mod plugins;
pub mod preferences;
pub mod preview;
pub mod sign_in;
pub mod updater;
pub mod workbench;

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::*;
use refmd_engine::platform_keys::PlatformKeyStorage;
use refmd_engine::session::{
    AuthError, Paths, Profile, Session, SessionError, SessionOptions, auth, resume,
};

use crate::i18n::{tr, tr_with};
use backend::Backend;
use enroll::{EnrollEvent, EnrollView};
use sign_in::{SignInEvent, SignInView};
use workbench::{Workbench, WorkbenchEvent};

/// What the desktop client needs from the system.
#[derive(Clone)]
pub struct Platform {
    /// Session options, unless the system has no data directory.
    pub options: Option<SessionOptions>,
    /// The server address suggested on the sign-in screen.
    pub default_server: String,
}

impl Platform {
    /// The system's data directory and credential store.
    pub fn system() -> Self {
        let options = Paths::platform().map(|paths| SessionOptions {
            keys: Arc::new(PlatformKeyStorage::new(
                "RefMD",
                Some(paths.key_directory()),
            )),
            paths,
            client: auth::DESKTOP_CLIENT,
        });
        Self {
            options,
            default_server: std::env::var("REFMD_SERVER")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "https://app.refmd.io".into()),
        }
    }
}

/// The file in the data directory that records the language the user chose
/// on this device.
const LANGUAGE_FILE: &str = "language";

/// The language the user chose on this device, if any.
pub fn chosen_language(platform: &Platform) -> Option<crate::i18n::Language> {
    let paths = &platform.options.as_ref()?.paths;
    let text = std::fs::read_to_string(paths.root().join(LANGUAGE_FILE)).ok()?;
    crate::i18n::Language::from_tag(text.trim())
}

/// Records the language the user chose, or `None` to follow the system, and
/// applies it.
pub fn choose_language(platform: &Platform, language: Option<crate::i18n::Language>) {
    if let Some(options) = &platform.options {
        let path = options.paths.root().join(LANGUAGE_FILE);
        let _ = match language {
            Some(language) => std::fs::create_dir_all(options.paths.root())
                .and_then(|()| std::fs::write(&path, language.tag())),
            None => std::fs::remove_file(&path).or(Ok(())),
        };
    }
    crate::i18n::apply(language, crate::i18n::system_language().as_deref());
}

/// Applies the language the user chose, or the system's.
pub fn apply_language(platform: &Platform) {
    crate::i18n::apply(
        chosen_language(platform),
        crate::i18n::system_language().as_deref(),
    );
}

enum Screen {
    Starting,
    SignIn(Entity<SignInView>),
    Enroll(Entity<EnrollView>),
    Workbench(Entity<Workbench>),
    /// This device's data was written by an incompatible version.
    Incompatible(Entity<crate::shared::incompatible::IncompatibleView>),
}

/// The root view of the application window.
pub struct RefmdApp {
    platform: Platform,
    screen: Screen,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl RefmdApp {
    pub fn new(platform: Platform, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(preferences::PlatformGlobal(platform.clone()));
        preferences::warn_missing_font(window, cx);
        let mut app = Self {
            platform,
            screen: Screen::Starting,
            _task: None,
            _subscriptions: Vec::new(),
        };
        let profile = app
            .platform
            .options
            .as_ref()
            .and_then(|options| options.paths.profiles().into_iter().next());
        match (profile, app.platform.options.clone()) {
            (Some(profile), Some(options)) => app.resume(options, profile, window, cx),
            _ => app.show_sign_in(None, None, window, cx),
        }
        app
    }

    /// Opens the last used account without the browser.
    fn resume(
        &mut self,
        options: SessionOptions,
        profile: Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opening = profile.clone();
        let options_for_removal = options.clone();
        let task = cx.background_spawn(async move { resume(options, &opening) });
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(session) => this.show_session(session, window, cx),
                Err(error) if error.is_incompatible_store() => {
                    this.show_incompatible(options_for_removal.clone(), profile.clone(), window, cx)
                }
                Err(SessionError::Auth(AuthError::SignedOut)) => this.show_sign_in(
                    Some(profile.server.clone()),
                    Some(tr("app.sign_in_expired").to_string()),
                    window,
                    cx,
                ),
                Err(error) => this.show_sign_in(
                    Some(profile.server.clone()),
                    Some(tr_with("app.open_failed", &[("error", &error.to_string())]).to_string()),
                    window,
                    cx,
                ),
            })
            .ok();
        }));
    }

    /// Shows that this device's data cannot be read, and removes it once the
    /// user confirms, to sign in and add the device again.
    pub fn show_incompatible(
        &mut self,
        options: SessionOptions,
        profile: Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shared::incompatible::{IncompatibleEvent, IncompatibleView};
        let view = cx.new(IncompatibleView::new);
        let subscription = cx.subscribe_in(&view, window, move |this, _, event, window, cx| {
            let IncompatibleEvent::Remove = event;
            let notice = match refmd_engine::session::remove_local_data(&options, &profile) {
                Ok(()) => None,
                Err(error) => {
                    Some(tr_with("app.open_failed", &[("error", &error.to_string())]).to_string())
                }
            };
            this.show_sign_in(Some(profile.server.clone()), notice, window, cx);
        });
        self._subscriptions = vec![subscription];
        self.screen = Screen::Incompatible(view);
        cx.notify();
    }

    pub fn show_sign_in(
        &mut self,
        server: Option<String>,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let platform = self.platform.clone();
        let view = cx.new(|cx| SignInView::new(platform, server, notice, window, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                SignInEvent::Ready(session) => {
                    if let Some(session) = session.borrow_mut().take() {
                        this.show_session(session, window, cx);
                    }
                }
                SignInEvent::Resume(profile) => {
                    if let Some(options) = this.platform.options.clone() {
                        let _ = options.paths.remember(profile);
                        this.resume(options, profile.clone(), window, cx);
                    }
                }
                SignInEvent::RemoveProfile(profile) => {
                    if let Some(options) = this.platform.options.clone() {
                        let _ = refmd_engine::session::remove_local_data(&options, profile);
                        this.show_sign_in(None, None, window, cx);
                    }
                }
                SignInEvent::Incompatible(profile) => {
                    if let Some(options) = this.platform.options.clone() {
                        this.show_incompatible(options, profile.clone(), window, cx);
                    }
                }
            });
        self._subscriptions = vec![subscription];
        self.screen = Screen::SignIn(view);
        cx.notify();
    }

    fn show_session(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        let welcome = session.welcome_document().map(crate::shared::ItemId::from);
        let backend = Rc::new(Backend::from_session(session));
        // Cache display name on the saved profile so the sign-in screen shows a
        // recognizable label instead of only an 8-char account ID.
        if let (Some(options), Some(account)) = (self.platform.options.as_ref(), backend.account())
        {
            let profile = refmd_engine::session::Profile {
                server: backend.label().to_owned(),
                account,
            };
            if let Ok(Some(name)) = backend.engine().own_display_name() {
                let _ = options.paths.set_profile_label(&profile, &name);
            }
        }
        if backend.is_full_device() || backend.is_restricted_device() {
            self.show_workbench_with_initial(backend, welcome, window, cx);
        } else {
            self.show_enroll(backend, window, cx);
        }
    }

    /// Shows the screen of a device waiting to be added to its account.
    pub fn show_enroll(
        &mut self,
        backend: Rc<Backend>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| EnrollView::new(backend.clone(), window, cx));
        let subscription =
            cx.subscribe_in(
                &view,
                window,
                move |this, _, event, window, cx| match event {
                    EnrollEvent::Enrolled => this.show_workbench(backend.clone(), window, cx),
                    EnrollEvent::Cancel => {
                        let server = backend.label().to_owned();
                        let account = backend.account();
                        attachments::clear_open_directory(cx);
                        preview::Renderers::clear_global(cx);
                        workbench::clear_nvim_home();
                        crate::shared::workbench::clear_session_globals(window, cx);
                        if let Some(account) = account {
                            appearance::clear_account(&this.platform, &server, &account);
                        }
                        if let Some(session) = backend.take_session() {
                            let _ = session.sign_out();
                        }
                        this.show_sign_in(Some(server), None, window, cx);
                    }
                    EnrollEvent::Reset(display_name) => {
                        let server = backend.label().to_owned();
                        let Some(session) = backend.take_session() else {
                            return;
                        };
                        let created = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |elapsed| elapsed.as_millis() as u64);
                        match session.reset_account(
                            display_name,
                            &tr("sign_in.default_workspace"),
                            Some(crate::i18n::current().tag()),
                            created,
                        ) {
                            Ok((session, key)) => {
                                this.show_sign_in(Some(server), None, window, cx);
                                if let Screen::SignIn(view) = &this.screen {
                                    view.update(cx, |view, cx| {
                                        view.show_recovery_key(key, session, cx)
                                    });
                                }
                            }
                            Err(error) => this.show_sign_in(
                                Some(server),
                                Some(
                                    tr_with(
                                        "sign_in.create_failed",
                                        &[("error", &error.to_string())],
                                    )
                                    .to_string(),
                                ),
                                window,
                                cx,
                            ),
                        }
                    }
                },
            );
        self._subscriptions = vec![subscription];
        self.screen = Screen::Enroll(view);
        cx.notify();
    }

    pub fn enroll(&self) -> Option<&Entity<EnrollView>> {
        match &self.screen {
            Screen::Enroll(view) => Some(view),
            _ => None,
        }
    }

    /// Shows the workbench of an account.
    pub fn show_workbench(
        &mut self,
        backend: Rc<Backend>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_workbench_with_initial(backend, None, window, cx);
    }

    fn show_workbench_with_initial(
        &mut self,
        backend: Rc<Backend>,
        initial_document: Option<crate::shared::ItemId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(account) = backend.account() {
            appearance::activate_account(&self.platform, backend.label(), &account, window, cx);
        }
        let view = cx.new(|cx| {
            let mut workbench = Workbench::new(backend, window, cx);
            if let Some(doc) = initial_document {
                workbench.open_initial_document(doc, window, cx);
            }
            workbench
        });
        let subscription = cx.subscribe_in(&view, window, |this, view, event, window, cx| {
            let backend = view.read(cx).backend().clone();
            let server = backend.label().to_owned();
            match event {
                WorkbenchEvent::SignedOut => {
                    let account = backend.account();
                    let session = backend.take_session();
                    drop(backend);
                    attachments::clear_open_directory(cx);
                    preview::Renderers::clear_global(cx);
                    workbench::clear_nvim_home();
                    crate::shared::workbench::clear_session_globals(window, cx);
                    if let Some(account) = account {
                        appearance::clear_account(&this.platform, &server, &account);
                    }
                    choose_language(&this.platform, None);
                    if let Some(session) = session
                        && let Err(error) = session.sign_out()
                    {
                        crate::shared::workbench::notify(
                            window,
                            tr_with("app.delete_failed", &[("error", &error.to_string())]),
                            cx,
                        );
                    }
                    this.show_sign_in(Some(server), None, window, cx);
                }
                WorkbenchEvent::SwitchAccount => {
                    drop(backend.take_session());
                    attachments::clear_open_directory(cx);
                    preview::Renderers::clear_global(cx);
                    workbench::clear_nvim_home();
                    crate::shared::workbench::clear_session_globals(window, cx);
                    this.show_sign_in(Some(server), None, window, cx);
                }
                WorkbenchEvent::SignInAgain => {
                    drop(backend.take_session());
                    attachments::clear_open_directory(cx);
                    preview::Renderers::clear_global(cx);
                    workbench::clear_nvim_home();
                    crate::shared::workbench::clear_session_globals(window, cx);
                    this.show_sign_in(
                        Some(server),
                        Some(tr("app.sign_in_expired").to_string()),
                        window,
                        cx,
                    );
                }
                WorkbenchEvent::ResetAccount(display_name) => {
                    let display_name = display_name.clone();
                    let account = backend.account();
                    let session = backend.take_session();
                    drop(backend);
                    attachments::clear_open_directory(cx);
                    preview::Renderers::clear_global(cx);
                    workbench::clear_nvim_home();
                    crate::shared::workbench::clear_session_globals(window, cx);
                    if let Some(account) = account {
                        appearance::clear_account(&this.platform, &server, &account);
                    }
                    let Some(session) = session else {
                        this.show_sign_in(Some(server), None, window, cx);
                        return;
                    };
                    let created = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |elapsed| elapsed.as_millis() as u64);
                    match session.reset_enrolled_account(
                        &display_name,
                        &tr("sign_in.default_workspace"),
                        Some(crate::i18n::current().tag()),
                        created,
                    ) {
                        Ok((session, key)) => {
                            this.show_sign_in(Some(server), None, window, cx);
                            if let Screen::SignIn(view) = &this.screen {
                                view.update(cx, |view, cx| {
                                    view.show_recovery_key(key, session, cx)
                                });
                            }
                        }
                        Err(error) => this.show_sign_in(
                            Some(server),
                            Some(
                                tr_with("sign_in.create_failed", &[("error", &error.to_string())])
                                    .to_string(),
                            ),
                            window,
                            cx,
                        ),
                    }
                }
                WorkbenchEvent::RouteChanged { .. } => {}
            }
        });
        self._subscriptions = vec![subscription];
        self.screen = Screen::Workbench(view);
        cx.notify();
    }

    pub fn workbench(&self) -> Option<&Entity<Workbench>> {
        match &self.screen {
            Screen::Workbench(view) => Some(view),
            _ => None,
        }
    }

    pub fn sign_in(&self) -> Option<&Entity<SignInView>> {
        match &self.screen {
            Screen::SignIn(view) => Some(view),
            _ => None,
        }
    }
}

impl Render for RefmdApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let with_titlebar = |content: AnyElement, cx: &App| {
            let theme = cx.theme();
            v_flex()
                .size_full()
                .bg(theme.background)
                .child(
                    gpui_kit::component::TitleBar::new()
                        .bg(theme.sidebar)
                        .border_color(theme.sidebar_border),
                )
                .child(div().flex_1().min_h_0().w_full().child(content))
                .into_any_element()
        };
        match &self.screen {
            Screen::Starting => with_titlebar(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .bg(cx.theme().background)
                    .child(Label::new(tr("app.opening")).text_color(cx.theme().muted_foreground))
                    .into_any_element(),
                cx,
            ),
            Screen::SignIn(view) => with_titlebar(view.clone().into_any_element(), cx),
            Screen::Enroll(view) => with_titlebar(view.clone().into_any_element(), cx),
            Screen::Workbench(view) => view.clone().into_any_element(),
            Screen::Incompatible(view) => with_titlebar(view.clone().into_any_element(), cx),
        }
    }
}

#[cfg(test)]
mod accessibility_tests;
#[cfg(test)]
mod conformance_tests;
#[cfg(test)]
mod fork_tests;
#[cfg(test)]
mod offline_tests;
#[cfg(test)]
mod plugin_tests;
#[cfg(test)]
mod sharing_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transfer_tests;
