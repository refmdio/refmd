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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalStatus {
    SignedOut,
    Revoked,
}

impl TerminalStatus {
    fn into_error(self) -> CliError {
        match self {
            Self::SignedOut => CliError::signed_out("the sign-in has expired; run `refmd login`"),
            Self::Revoked => CliError::signed_out(
                "this device was removed from the account; run `refmd logout --force` and `refmd login`",
            ),
        }
    }
}

/// A signed-in session, synchronizing in the background.
pub struct Online {
    session: Session,
    events: tokio_mpsc::UnboundedReceiver<SessionEvent>,
    /// The session has caught up since its connection (re)started.
    caught_up: bool,
    last_error: Option<String>,
    terminal: Option<TerminalStatus>,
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
            caught_up: false,
            last_error: None,
            terminal: None,
            timeout,
        })
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn api(&self) -> refmd_engine::session::api::Api {
        self.session.api()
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
            if let Some(terminal) = self.terminal {
                return Err(terminal.into_error());
            }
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
                Ok(Some(SessionEvent::Status(SyncStatus::SignedOut))) => {
                    let terminal = TerminalStatus::SignedOut;
                    self.terminal = Some(terminal);
                    return Err(terminal.into_error());
                }
                Ok(Some(SessionEvent::Status(SyncStatus::Revoked))) => {
                    let terminal = TerminalStatus::Revoked;
                    self.terminal = Some(terminal);
                    return Err(terminal.into_error());
                }
                Ok(Some(SessionEvent::Status(SyncStatus::Offline(reason)))) => {
                    self.last_error = Some(reason);
                }
                Ok(Some(_)) => {}
                Ok(None) => return Err(CliError::failure("the session stopped")),
                Err(_) => {}
            }
        }
    }

    /// Processes the session's events for up to `wait`.
    pub fn pump(&mut self, wait: Duration) -> Result<(), CliError> {
        if let Some(terminal) = self.terminal {
            return Err(terminal.into_error());
        }
        let deadline = Instant::now() + wait;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            let event =
                run_blocking(async { tokio::time::timeout(remaining, self.events.recv()).await })?;
            match event {
                Ok(Some(SessionEvent::Status(SyncStatus::Offline(reason)))) => {
                    self.last_error = Some(reason);
                }
                Ok(Some(SessionEvent::Status(SyncStatus::SignedOut))) => {
                    let terminal = TerminalStatus::SignedOut;
                    self.terminal = Some(terminal);
                    return Err(terminal.into_error());
                }
                Ok(Some(SessionEvent::Status(SyncStatus::Revoked))) => {
                    let terminal = TerminalStatus::Revoked;
                    self.terminal = Some(terminal);
                    return Err(terminal.into_error());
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
                SessionEvent::Status(SyncStatus::Connecting) => {
                    self.caught_up = false;
                }
                SessionEvent::Status(SyncStatus::Offline(reason)) => {
                    self.caught_up = false;
                    self.last_error = Some(reason);
                }
                SessionEvent::Status(SyncStatus::SignedOut) => {
                    self.caught_up = false;
                    self.terminal = Some(TerminalStatus::SignedOut);
                }
                SessionEvent::Status(SyncStatus::Revoked) => {
                    self.caught_up = false;
                    self.terminal = Some(TerminalStatus::Revoked);
                }
                SessionEvent::CaughtUp => self.caught_up = true,
                _ => {}
            }
        }
    }

    fn sync(&mut self) -> Result<Vec<String>, CliError> {
        if let Some(terminal) = self.terminal {
            return Err(terminal.into_error());
        }
        self.session.changed();
        let deadline = Instant::now() + self.timeout;
        let mut warnings = Vec::new();
        loop {
            if self.caught_up && self.waiting()? == 0 {
                return Ok(warnings);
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
                    SyncStatus::Online => {}
                    SyncStatus::Connecting => {
                        self.caught_up = false;
                    }
                    SyncStatus::Offline(reason) => {
                        self.caught_up = false;
                        self.last_error = Some(reason);
                    }
                    SyncStatus::SignedOut => {
                        let terminal = TerminalStatus::SignedOut;
                        self.caught_up = false;
                        self.terminal = Some(terminal);
                        return Err(terminal.into_error());
                    }
                    SyncStatus::Revoked => {
                        let terminal = TerminalStatus::Revoked;
                        self.caught_up = false;
                        self.terminal = Some(terminal);
                        return Err(terminal.into_error());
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
                    return Err(CliError::failure(format!(
                        "the server refused a change: {reason}"
                    )));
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

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use refmd_engine::keystore::MemoryKeyStorage;
    use refmd_engine::session::{Paths, Profile, Server, SessionOptions, auth, resume};
    use refmd_engine::store::{DatabaseKey, Store};

    use super::{Online, Remote};
    use crate::error::ErrorKind;

    fn read_http_request(socket: &mut std::net::TcpStream) -> String {
        use std::io::Read as _;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = socket.read(&mut chunk).unwrap_or(0);
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(head_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..head_end]);
                let length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                let body = &buffer[head_end + 4..];
                if body.len() >= length || read == 0 {
                    return String::from_utf8_lossy(&buffer).into_owned();
                }
            } else if read == 0 {
                return String::from_utf8_lossy(&buffer).into_owned();
            }
        }
    }

    #[test]
    fn refresh_latches_signed_out_so_subsequent_sync_and_pump_fail_fast() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(MemoryKeyStorage::default());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let token_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let srv_hits = token_hits.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(mut socket) = socket else { return };
                let req = read_http_request(&mut socket);
                if req.is_empty() {
                    continue;
                }
                let (status, body) = if req.starts_with("POST /oauth/token") {
                    srv_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ("400 Bad Request", r#"{"error":"invalid_grant"}"#)
                } else {
                    ("200 OK", r#"{"retention":{}}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes());
                let _ = socket.flush();
                let _ = socket.shutdown(std::net::Shutdown::Write);
            }
        });

        let server = Server::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let paths = Paths::at(dir.path());
        let opts = SessionOptions {
            paths: paths.clone(),
            keys: keys.clone(),
            client: auth::CLI_CLIENT,
        };

        // Seed an encrypted account store with a refresh token + DPoP key.
        let mut mem_engine = refmd_engine::Engine::open(
            Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap(),
        )
        .unwrap();
        let created = mem_engine.create_account(1).unwrap();
        let account = created.account;
        let db_path = paths.database(&server, &account);
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let db_key =
            refmd_engine::keystore::load_or_create(&*keys, &Paths::key_name(&server, &account))
                .unwrap();
        mem_engine.store().export(&db_path, &db_key).unwrap();
        drop(mem_engine);
        {
            let store = Store::open(&db_path, &db_key).unwrap();
            let dpop = refmd_engine::session::dpop::DpopKey::generate(
                refmd_engine::session::dpop::DpopAlg::MlDsa87,
            )
            .unwrap();
            store
                .connection()
                .execute(
                    "INSERT INTO secrets (name, value) VALUES ('oauth.refresh-token', ?1), ('oauth.dpop-key', ?2)",
                    (&b"revoked-token"[..], dpop.encode_secret().as_slice()),
                )
                .unwrap();
        }
        let profile = Profile {
            server: server.origin(),
            account,
        };
        paths.remember(&profile).unwrap();

        // Give `Online` a long 5s timeout so an unlatched `sync()` would hang for 5s.
        let session = resume(opts, &profile).unwrap();
        let mut online = Online::new(session, Duration::from_secs(5)).unwrap();

        // Poll `refresh()` (as `refmd mcp` does before every request) until the
        // background session emits `SyncStatus::SignedOut` and latches `terminal`.
        let deadline = Instant::now() + Duration::from_secs(10);
        online.refresh();
        while online.terminal != Some(super::TerminalStatus::SignedOut) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for SignedOut latch (last_error={:?}, token_hits={})",
                online.last_error,
                token_hits.load(std::sync::atomic::Ordering::SeqCst),
            );
            std::thread::sleep(Duration::from_millis(10));
            online.refresh();
        }
        assert_eq!(token_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Both `sync()` and `pump()` must now fail fast (< 250ms, NOT 5s!) with
        // `ErrorKind::SignedOut` and 0 additional `/oauth/token` hits!
        let hits_before = token_hits.load(std::sync::atomic::Ordering::SeqCst);
        let started = Instant::now();
        let err1 = online.sync().unwrap_err();
        assert_eq!(err1.kind, ErrorKind::SignedOut);
        let err2 = online.pump(Duration::from_secs(5)).unwrap_err();
        assert_eq!(err2.kind, ErrorKind::SignedOut);
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "latched SignedOut must fail fast without waiting for timeout"
        );
        assert_eq!(
            token_hits.load(std::sync::atomic::Ordering::SeqCst),
            hits_before
        );
    }

    #[test]
    fn offline_remote_and_terminal_status_errors() {
        let mut offline = super::Offline::new(
            refmd_engine::Engine::open(
                Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap(),
            )
            .unwrap(),
        );
        assert!(offline.presence().is_none());
        offline.refresh();
        assert!(offline.sync().unwrap().is_empty());
        assert!(offline.lock().is_ok());

        let so = super::TerminalStatus::SignedOut.into_error();
        assert_eq!(so.kind, ErrorKind::SignedOut);
        assert!(so.message.contains("expired"));

        let rev = super::TerminalStatus::Revoked.into_error();
        assert_eq!(rev.kind, ErrorKind::SignedOut);
        assert!(rev.message.contains("removed"));
    }

    #[test]
    fn online_sync_returns_error_when_server_rejects_change() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(MemoryKeyStorage::default());
        let server = Server::parse("http://127.0.0.1:9").unwrap();
        let paths = Paths::at(dir.path());
        let opts = SessionOptions {
            paths: paths.clone(),
            keys: keys.clone(),
            client: auth::CLI_CLIENT,
        };

        let mut mem_engine = refmd_engine::Engine::open(
            Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap(),
        )
        .unwrap();
        let created = mem_engine.create_account(1).unwrap();
        let account = created.account;
        let db_path = paths.database(&server, &account);
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let db_key =
            refmd_engine::keystore::load_or_create(&*keys, &Paths::key_name(&server, &account))
                .unwrap();
        mem_engine.store().export(&db_path, &db_key).unwrap();
        drop(mem_engine);
        {
            let store = Store::open(&db_path, &db_key).unwrap();
            let dpop = refmd_engine::session::dpop::DpopKey::generate(
                refmd_engine::session::dpop::DpopAlg::MlDsa87,
            )
            .unwrap();
            store
                .connection()
                .execute(
                    "INSERT INTO secrets (name, value) VALUES ('oauth.refresh-token', ?1), ('oauth.dpop-key', ?2)",
                    (&b"test-token"[..], dpop.encode_secret().as_slice()),
                )
                .unwrap();
        }

        let profile = Profile {
            server: server.origin(),
            account,
        };
        paths.remember(&profile).unwrap();

        let session = resume(opts, &profile).unwrap();
        let mut online = Online::new(session, Duration::from_secs(2)).unwrap();
        let (tx, rx) = refmd_engine::session::tokio_mpsc::unbounded_channel();
        online.events = rx;
        tx.send(refmd_engine::session::SessionEvent::Rejected(
            "permission denied".into(),
        ))
        .unwrap();
        tx.send(refmd_engine::session::SessionEvent::CaughtUp)
            .unwrap();

        let err = online
            .sync()
            .expect_err("server rejection must fail sync instead of returning Ok(warnings)");
        assert_eq!(err.kind, ErrorKind::Failure);
        assert!(
            err.message.contains("permission denied"),
            "unexpected rejection error message: {}",
            err.message
        );
    }
}
