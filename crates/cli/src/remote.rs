//! Synchronization with the server around a command (docs/cli.md,
//! section 4).

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use refmd_engine::session::{Session, SessionEvent, SyncStatus, run_blocking, tokio_mpsc};
use refmd_engine::{Engine, Enrolling};

use crate::error::{CliError, ErrorKind};

/// How often a synchronization looks whether this device's changes have
/// been sent, once the session has caught up.
const POLL: Duration = Duration::from_millis(50);

/// How long changes may stay queued after the server refused one before a
/// synchronization gives up waiting for them; the server keeps refusing
/// changes that refer to states it has not stored, until they arrive.
const SETTLE: Duration = Duration::from_millis(500);

/// The local engine, and the server it synchronizes with, if any.
pub trait Remote {
    /// The engine of the signed-in account.
    fn engine(&self) -> &Arc<Mutex<Engine>>;

    /// Sends the changes waiting on this device and receives the server's,
    /// returning once both are done. Returns warnings, such as changes the
    /// server refused.
    fn sync(&mut self) -> Result<Vec<String>, CliError>;

    /// Takes note of what synchronization in the background reported,
    /// without waiting.
    fn refresh(&mut self) {}

    /// The live presence hub of this session, if connected to a server.
    fn presence(&self) -> Option<&Arc<refmd_engine::presence::PresenceHub>> {
        None
    }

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
    /// The session has caught up since its connection (re)started.
    caught_up: bool,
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
            caught_up: false,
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
            if self.session.is_full_device() || self.session.is_restricted_device() {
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
                Ok(Some(SessionEvent::Status(SyncStatus::Revoked))) => {
                    return Err(CliError::signed_out(
                        "this device was removed from the account; run `refmd logout --force` and `refmd login`",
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
                Ok(Some(SessionEvent::Status(SyncStatus::Revoked))) => {
                    return Err(CliError::signed_out(
                        "this device was removed from the account; run `refmd logout --force` and `refmd login`",
                    ));
                }
                Ok(Some(_)) => {}
                Ok(None) => return Err(CliError::failure("the session stopped")),
                Err(_) => return Ok(()),
            }
        }
    }

    /// The changes and requests on this device that the server has not
    /// answered yet.
    fn waiting(&self) -> Result<usize, CliError> {
        let engine = self.lock()?;
        let mut waiting = 0;
        for scope in engine.scopes_with_outbox()? {
            waiting += refmd_engine::outbox::pending(engine.store().connection(), scope)
                .map_err(refmd_engine::Error::from)?
                .len();
        }
        Ok(waiting + engine.pending_requests()?.len())
    }
}

impl Remote for Online {
    fn engine(&self) -> &Arc<Mutex<Engine>> {
        self.session.engine()
    }

    fn presence(&self) -> Option<&Arc<refmd_engine::presence::PresenceHub>> {
        Some(self.session.presence())
    }

    fn refresh(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                SessionEvent::Status(SyncStatus::Online) => self.online = true,
                SessionEvent::Status(SyncStatus::Connecting) => {
                    self.online = false;
                    self.caught_up = false;
                }
                SessionEvent::Status(SyncStatus::Offline(reason)) => {
                    self.online = false;
                    self.caught_up = false;
                    self.last_error = Some(reason);
                }
                SessionEvent::CaughtUp => self.caught_up = true,
                _ => {}
            }
        }
    }

    fn sync(&mut self) -> Result<Vec<String>, CliError> {
        self.session.changed();
        let deadline = Instant::now() + self.timeout;
        let mut warnings = Vec::new();
        // After the server refuses a change, the queue is watched until it
        // stops shrinking.
        let mut settling: Option<(usize, Instant)> = None;
        loop {
            if self.caught_up {
                let waiting = self.waiting()?;
                if waiting == 0 {
                    return Ok(warnings);
                }
                if let Some((count, since)) = settling {
                    if count != waiting {
                        settling = Some((waiting, Instant::now()));
                    } else if since.elapsed() >= SETTLE {
                        warnings.push(format!("{waiting} change(s) wait for the server"));
                        return Ok(warnings);
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if self.caught_up {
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
            let wait = if self.caught_up {
                POLL.min(remaining)
            } else {
                remaining
            };
            let event =
                run_blocking(async { tokio::time::timeout(wait, self.events.recv()).await })?;
            match event {
                Ok(Some(SessionEvent::Status(status))) => match status {
                    SyncStatus::Online => self.online = true,
                    SyncStatus::Connecting => {
                        self.online = false;
                        self.caught_up = false;
                    }
                    SyncStatus::Offline(reason) => {
                        self.online = false;
                        self.caught_up = false;
                        self.last_error = Some(reason);
                    }
                    SyncStatus::SignedOut => {
                        return Err(CliError::signed_out(
                            "the sign-in has expired; run `refmd login`",
                        ));
                    }
                    SyncStatus::Revoked => {
                        return Err(CliError::signed_out(
                            "this device was removed from the account; run `refmd logout --force` and `refmd login`",
                        ));
                    }
                },
                // Every joined scope has caught up and the outbox was sent;
                // what is still queued waits for the server.
                Ok(Some(SessionEvent::CaughtUp)) => {
                    self.caught_up = true;
                    let waiting = self.waiting()?;
                    if waiting > 0 {
                        warnings.push(format!("{waiting} change(s) wait for the server"));
                        return Ok(warnings);
                    }
                }
                Ok(Some(SessionEvent::Rejected(reason))) => {
                    warnings.push(format!("the server refused a change: {reason}"));
                    settling = Some((self.waiting()?, Instant::now()));
                }
                Ok(Some(SessionEvent::Warning(message))) => warnings.push(message),
                // Other events, such as local changes, need no action here.
                Ok(Some(_)) => {}
                Ok(None) => return Err(CliError::failure("the session stopped")),
                Err(_) => {}
            }
        }
    }
}
