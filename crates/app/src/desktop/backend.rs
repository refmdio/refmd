//! The account the window works with: a signed-in session, or for tests an
//! engine synchronized with a server held in memory.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard};

use refmd_engine::session::{Session, SessionEvent};
use refmd_engine::{Engine, Error};

/// The engine of the open account and how to tell it about local changes.
pub struct Backend {
    engine: Arc<Mutex<Engine>>,
    session: RefCell<Option<Session>>,
    on_change: Box<dyn Fn()>,
    label: String,
}

impl Backend {
    /// The backend of a session.
    pub fn from_session(session: Session) -> Self {
        let label = session.server().origin();
        Self {
            engine: session.engine().clone(),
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
            on_change: Box::new(on_change),
            label: label.to_owned(),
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
    pub fn take_events(
        &self,
    ) -> Option<refmd_engine::session::tokio_mpsc::UnboundedReceiver<SessionEvent>> {
        self.session
            .borrow_mut()
            .as_mut()
            .and_then(Session::take_events)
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
