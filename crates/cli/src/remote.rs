//! Synchronization with the server around a command (docs/cli.md,
//! section 4).

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use refmd_engine::session::{Session, SessionEvent, SyncStatus, run_blocking, tokio_mpsc};
use refmd_engine::{Engine, Enrolling};

use crate::error::{CliError, ErrorKind};

/// How long the server must stay silent before a synchronization counts as
/// complete.
const QUIET: Duration = Duration::from_millis(1000);

/// The local engine, and the server it synchronizes with, if any.
pub trait Remote {
    /// The engine of the signed-in account.
    fn engine(&self) -> &Arc<Mutex<Engine>>;

    /// Sends the changes waiting on this device and receives the server's,
    /// returning once both are done. Returns warnings, such as changes the
    /// server refused.
    fn sync(&mut self) -> Result<Vec<String>, CliError>;

    /// Locks the engine.
    fn lock(&self) -> Result<MutexGuard<'_, Engine>, CliError> {
        self.engine()
            .lock()
            .map_err(|_| CliError::failure("the engine is unavailable"))
    }
}

/// An engine used without the server, for `--offline` and reads.
pub struct Offline {
    engine: Arc<Mutex<Engine>>,
}

impl Offline {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine: Arc::new(Mutex::new(engine)),
        }
    }
}

impl Remote for Offline {
    fn engine(&self) -> &Arc<Mutex<Engine>> {
        &self.engine
    }

    fn sync(&mut self) -> Result<Vec<String>, CliError> {
        Ok(Vec::new())
    }
}

/// A signed-in session, synchronizing in the background.
pub struct Online {
    session: Session,
    events: tokio_mpsc::UnboundedReceiver<SessionEvent>,
    online: bool,
    last_error: Option<String>,
    timeout: Duration,
}

impl Online {
    pub fn new(mut session: Session, timeout: Duration) -> Result<Self, CliError> {
        let events = session
            .take_events()
            .ok_or_else(|| CliError::failure("the session's events were taken"))?;
        Ok(Self {
            session,
            events,
            online: false,
            last_error: None,
            timeout,
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Waits until another device of the account has added this one, calling
    /// `progress` with each step, such as the code to compare.
    pub fn wait_for_enrollment(
        &mut self,
        timeout: Duration,
        mut progress: impl FnMut(&Enrolling),
    ) -> Result<(), CliError> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.session.is_full_device() {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(CliError::new(
                    ErrorKind::Offline,
                    "this device was not added in time; run `refmd login` again to continue",
                ));
            }
            let event =
                run_blocking(async { tokio::time::timeout(remaining, self.events.recv()).await })?;
            match event {
                Ok(Some(SessionEvent::Enrollment(step))) => {
                    progress(&step);
                    if step == Enrolling::Enrolled {
                        return Ok(());
                    }
                }
                Ok(Some(SessionEvent::Status(SyncStatus::Online))) => self.online = true,
                Ok(Some(SessionEvent::Status(SyncStatus::SignedOut))) => {
                    return Err(CliError::signed_out(
                        "the sign-in has expired; run `refmd login`",
                    ));
                }
                Ok(Some(SessionEvent::Status(SyncStatus::Offline(reason)))) => {
                    self.online = false;
                    self.last_error = Some(reason);
                }
                Ok(Some(SessionEvent::Status(SyncStatus::Connecting))) => self.online = false,
                Ok(Some(_)) => {}
                Ok(None) => return Err(CliError::failure("the session stopped")),
                Err(_) => {}
            }
        }
    }

    /// Processes the session's events for up to `wait`.
    pub fn pump(&mut self, wait: Duration) -> Result<(), CliError> {
        let deadline = Instant::now() + wait;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            let event =
                run_blocking(async { tokio::time::timeout(remaining, self.events.recv()).await })?;
            match event {
                Ok(Some(SessionEvent::Status(SyncStatus::Online))) => self.online = true,
                Ok(Some(SessionEvent::Status(SyncStatus::Connecting))) => self.online = false,
                Ok(Some(SessionEvent::Status(SyncStatus::Offline(reason)))) => {
                    self.online = false;
                    self.last_error = Some(reason);
                }
                Ok(Some(SessionEvent::Status(SyncStatus::SignedOut))) => {
                    return Err(CliError::signed_out(
                        "the sign-in has expired; run `refmd login`",
                    ));
                }
                Ok(Some(_)) => {}
                Ok(None) => return Err(CliError::failure("the session stopped")),
                Err(_) => return Ok(()),
            }
        }
    }

    fn outbox_empty(&self) -> Result<bool, CliError> {
        Ok(self.lock()?.scopes_with_outbox()?.is_empty())
    }
}

impl Remote for Online {
    fn engine(&self) -> &Arc<Mutex<Engine>> {
        self.session.engine()
    }

    fn sync(&mut self) -> Result<Vec<String>, CliError> {
        self.session.changed();
        let deadline = Instant::now() + self.timeout;
        let mut warnings = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if self.online {
                    warnings.push("some changes are still waiting to be sent".into());
                    return Ok(warnings);
                }
                let reason = self
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "no connection".into());
                return Err(CliError::new(
                    ErrorKind::Offline,
                    format!(
                        "the server could not be reached ({reason}); changes made on this device \
                         are kept and sent later"
                    ),
                ));
            }
            let wait = if self.online {
                QUIET.min(remaining)
            } else {
                remaining
            };
            let event =
                run_blocking(async { tokio::time::timeout(wait, self.events.recv()).await })?;
            match event {
                Ok(Some(SessionEvent::Status(status))) => match status {
                    SyncStatus::Online => self.online = true,
                    SyncStatus::Connecting => self.online = false,
                    SyncStatus::Offline(reason) => {
                        self.online = false;
                        self.last_error = Some(reason);
                    }
                    SyncStatus::SignedOut => {
                        return Err(CliError::signed_out(
                            "the sign-in has expired; run `refmd login`",
                        ));
                    }
                },
                Ok(Some(SessionEvent::Changed(_) | SessionEvent::Enrollment(_))) => {}
                // Every scope has caught up and the outbox was sent.
                Ok(Some(SessionEvent::CaughtUp)) => {
                    if self.outbox_empty()? {
                        return Ok(warnings);
                    }
                }
                Ok(Some(SessionEvent::Rejected(reason))) => {
                    warnings.push(format!("the server refused a change: {reason}"));
                }
                Ok(None) => return Err(CliError::failure("the session stopped")),
                Err(_) if self.online && self.outbox_empty()? => return Ok(warnings),
                Err(_) => {}
            }
        }
    }
}
