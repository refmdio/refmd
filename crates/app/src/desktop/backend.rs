//! The account the window works with: a signed-in session, or for tests an
//! engine synchronized with a server held in memory.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use refmd_engine::session::api::{Api, Invited};
use refmd_engine::session::tokio_mpsc::UnboundedReceiver;
use refmd_engine::session::{Session, SessionEvent};
use refmd_engine::{Engine, Error, Id};

/// How invitations reach the server: its HTTP API, or for tests a fixed
/// directory of email addresses whose account logs the engine holds.
#[derive(Clone)]
pub enum Inviter {
    Api(Api),
    Directory(BTreeMap<String, Id>),
}

impl Inviter {
    /// Looks up or invites `email`; runs on a background thread.
    pub fn invite(&self, email: &str, workspace: Id) -> Result<Invited, String> {
        match self {
            Self::Api(api) => refmd_engine::session::run_blocking(api.invite(email, workspace))
                .and_then(|result| result)
                .map_err(|error| error.to_string()),
            Self::Directory(directory) => Ok(directory
                .get(&email.trim().to_lowercase())
                .copied()
                .map_or(Invited::Pending, Invited::Account)),
        }
    }
}

/// The engine of the open account and how to tell it about local changes.
pub struct Backend {
    engine: Arc<Mutex<Engine>>,
    session: RefCell<Option<Session>>,
    events: RefCell<Option<UnboundedReceiver<SessionEvent>>>,
    directory: RefCell<BTreeMap<String, Id>>,
    on_change: Box<dyn Fn()>,
    label: String,
}

impl Backend {
    /// The backend of a session.
    pub fn from_session(mut session: Session) -> Self {
        let label = session.server().origin();
        let events = session.take_events();
        Self {
            engine: session.engine().clone(),
            events: RefCell::new(events),
            directory: RefCell::new(BTreeMap::new()),
            session: RefCell::new(Some(session)),
            on_change: Box::new(|| {}),
            label,
        }
    }

    /// A backend over an engine, which calls `on_change` after each local
    /// change. Used by tests.
    pub fn local(engine: Arc<Mutex<Engine>>, label: &str, on_change: impl Fn() + 'static) -> Self {
        Self {
            engine,
            session: RefCell::new(None),
            events: RefCell::new(None),
            directory: RefCell::new(BTreeMap::new()),
            on_change: Box::new(on_change),
            label: label.to_owned(),
        }
    }

    /// Gives a local backend the events a session would report. Used by
    /// tests.
    pub fn with_events(self, events: UnboundedReceiver<SessionEvent>) -> Self {
        *self.events.borrow_mut() = Some(events);
        self
    }

    /// Makes email addresses known to a local backend's inviter. Used by
    /// tests.
    pub fn with_directory(self, entries: impl IntoIterator<Item = (String, Id)>) -> Self {
        self.directory.borrow_mut().extend(entries);
        self
    }

    /// The server's HTTP API, for a backend with a session.
    pub fn api(&self) -> Option<Api> {
        self.session.borrow().as_ref().map(Session::api)
    }

    /// How to reach the server for invitations.
    pub fn inviter(&self) -> Inviter {
        match self.session.borrow().as_ref() {
            Some(session) => Inviter::Api(session.api()),
            None => Inviter::Directory(self.directory.borrow().clone()),
        }
    }

    pub fn engine(&self) -> MutexGuard<'_, Engine> {
        // A panic while the engine was locked leaves it usable: every change
        // is committed in a database transaction.
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn shared_engine(&self) -> Arc<Mutex<Engine>> {
        self.engine.clone()
    }

    /// Where the account lives, such as `https://refmd.example`.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Tells the synchronization loop that local changes wait to be sent.
    pub fn changed(&self) {
        if let Some(session) = self.session.borrow().as_ref() {
            session.changed();
        }
        (self.on_change)();
    }

    /// The session's events, once.
    pub fn take_events(&self) -> Option<UnboundedReceiver<SessionEvent>> {
        self.events.borrow_mut().take()
    }

    /// Returns the session's events for the next view to take.
    pub fn restore_events(&self, events: UnboundedReceiver<SessionEvent>) {
        *self.events.borrow_mut() = Some(events);
    }

    /// Whether this device holds the account secrets.
    pub fn is_full_device(&self) -> bool {
        self.engine().is_full_device().unwrap_or(false)
    }

    /// Adds this device to its account with the recovery key.
    pub fn restore_with_recovery_key(&self, key: &str) -> Result<(), String> {
        let result =
            self.engine()
                .restore_with_recovery_key(key, now())
                .map_err(|error| match error {
                    Error::Refused(_) => "That recovery key doesn't open this account's backup. \
                     Check the key and try again."
                        .to_owned(),
                    other => describe(&other),
                });
        if result.is_ok() {
            self.changed();
        }
        result
    }

    /// Takes the session out, to sign out.
    pub fn take_session(&self) -> Option<Session> {
        self.session.borrow_mut().take()
    }
}

/// The current time in milliseconds since the Unix epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// A message for the user about an engine failure.
pub fn describe(error: &Error) -> String {
    match error {
        Error::NoWorkspace => {
            "This workspace isn't ready on this device yet. Wait for it to sync, then try again."
                .to_owned()
        }
        Error::NoAccount => "Create your account first.".to_owned(),
        other => format!("Something went wrong: {other}."),
    }
}
