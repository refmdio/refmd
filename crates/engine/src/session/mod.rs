//! A signed-in session on native targets: the local store of one account on
//! one server, its credentials, and a background loop that keeps the store
//! synchronized (docs/sync.md, docs/storage.md).
//!
//! The session runs on its own thread with its own asynchronous runtime, so
//! that an application's user interface only locks the engine for reads and
//! local changes, calls [`Session::changed`] after a local change, and
//! receives [`SessionEvent`]s.

pub mod api;
pub mod auth;
pub mod client;
pub mod dpop;
pub mod guest;
pub mod http;
pub mod presence;
pub mod profile;
mod sync;

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use refmd_protocol::wire::{Id, Timestamp};
use tokio::sync::{Notify, mpsc, oneshot};
use zeroize::Zeroizing;

pub use auth::{AuthError, Credentials, Server, SocketToken, Tokens};
pub use profile::{Paths, Profile};
/// The channel type of session events.
pub use tokio::sync::mpsc as tokio_mpsc;

use crate::keystore::{KeyStorage, KeyStorageError, load_or_create};
use crate::store::{DatabaseKey, Store};
use crate::{Changes, Engine, Error};

/// The name of the stored refresh token.
const REFRESH_TOKEN: &str = "oauth.refresh-token";
/// The device-local DPoP private signing key seed (RFC 9449 / RFC 9964).
const DPOP_KEY: &str = "oauth.dpop-key";
/// The canonical issuer origin used for DPoP `htu` when distinct from the
/// server's transport address (loopback HTTP development/CI).
const DPOP_ORIGIN: &str = "oauth.dpop-origin";

/// The latest refresh token of a session. The server rotates it on every
/// use and treats a second use of a spent token as theft, revoking every
/// token of the authorization; so once the session's store is open, each new
/// token is written to it as soon as the server returns it, before it or the
/// access token that came with it is used. A client that quits or is killed
/// while connected then resumes with the token the server expects.
enum LatestRefreshToken {
    Present(Zeroizing<String>),
    Cleared,
    Unset,
}

pub(crate) struct RefreshToken {
    latest: Mutex<LatestRefreshToken>,
    /// The engine whose store keeps the token, once the session opens.
    store: Mutex<Option<Arc<Mutex<Engine>>>>,
}

impl RefreshToken {
    fn new(token: Option<&str>) -> Arc<Self> {
        let initial = match token {
            Some(token) => LatestRefreshToken::Present(Zeroizing::new(token.to_owned())),
            None => LatestRefreshToken::Unset,
        };
        Arc::new(Self {
            latest: Mutex::new(initial),
            store: Mutex::new(None),
        })
    }

    /// Keeps the token in `engine`'s store from now on, starting with the
    /// latest.
    fn attach(&self, engine: Arc<Mutex<Engine>>) {
        if let Ok(mut store) = self.store.lock() {
            *store = Some(engine);
        }
        self.persist();
    }

    /// Records the token the server just returned, and stores it before the
    /// caller uses it.
    fn rotated(&self, token: &str) {
        if let Ok(mut latest) = self.latest.lock() {
            *latest = LatestRefreshToken::Present(Zeroizing::new(token.to_owned()));
        }
        self.persist();
    }

    /// Clears a terminally rejected refresh token in memory and durably deletes
    /// `oauth.refresh-token` from the encrypted SQLite `secrets` table, while
    /// keeping all local documents, database keys, profiles, and outboxes intact.
    pub(crate) fn clear(&self) {
        if let Ok(mut latest) = self.latest.lock() {
            *latest = LatestRefreshToken::Cleared;
        }
        self.persist();
    }

    /// Writes (or deletes, if cleared) the latest token in the store, durably,
    /// in one statement. Returns whether the store operation succeeded; when it
    /// does not, the state stays in memory and the next call applies it.
    pub(crate) fn persist(&self) -> bool {
        enum Action {
            Store(Zeroizing<Vec<u8>>),
            Delete,
        }
        let action = self.latest.lock().ok().and_then(|latest| match &*latest {
            LatestRefreshToken::Present(token) => {
                Some(Action::Store(Zeroizing::new(token.as_bytes().to_vec())))
            }
            LatestRefreshToken::Cleared => Some(Action::Delete),
            LatestRefreshToken::Unset => None,
        });
        let engine = self.store.lock().ok().and_then(|store| store.clone());
        let (Some(action), Some(engine)) = (action, engine) else {
            return false;
        };
        let Ok(engine) = engine.lock() else {
            return false;
        };
        match action {
            Action::Store(token) => store_durably(engine.store().connection(), &token).is_ok(),
            Action::Delete => delete_durably(engine.store().connection()).is_ok(),
        }
    }
}

/// Stores the refresh token with the write synced to disk before it
/// returns, whatever the store's synchronous setting for other writes.
fn store_durably(connection: &rusqlite::Connection, token: &[u8]) -> rusqlite::Result<()> {
    let previous: i64 = connection.query_row("PRAGMA synchronous", [], |row| row.get(0))?;
    if previous < 2 {
        connection.execute_batch("PRAGMA synchronous = FULL")?;
    }
    let result = crate::secrets::put(connection, REFRESH_TOKEN, token);
    if previous < 2 {
        connection.execute_batch(&format!("PRAGMA synchronous = {previous}"))?;
    }
    result
}

/// Deletes `oauth.refresh-token` with `PRAGMA synchronous = FULL` so a process
/// restart never replays a terminally revoked refresh token.
fn delete_durably(connection: &rusqlite::Connection) -> rusqlite::Result<()> {
    let previous: i64 = connection.query_row("PRAGMA synchronous", [], |row| row.get(0))?;
    if previous < 2 {
        connection.execute_batch("PRAGMA synchronous = FULL")?;
    }
    let result = connection
        .execute("DELETE FROM secrets WHERE name = ?1", [REFRESH_TOKEN])
        .map(|_| ());
    if previous < 2 {
        connection.execute_batch(&format!("PRAGMA synchronous = {previous}"))?;
    }
    result
}

/// A failure of a session.
#[derive(Debug)]
pub enum SessionError {
    Auth(AuthError),
    Engine(Error),
    Keys(KeyStorageError),
    Io(std::io::Error),
    /// The server binds the user to an account whose keys are not on this
    /// device; adding a device to an existing account needs another device
    /// of the account.
    OtherDevice(Id),
    /// The connection failed.
    Connection(String),
}

impl core::fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Auth(error) => write!(formatter, "{error}"),
            Self::Engine(error) => write!(formatter, "{error}"),
            Self::Keys(error) => write!(formatter, "{error}"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::OtherDevice(_) => formatter.write_str(
                "this user's account was created on another device, which must add this device",
            ),
            Self::Connection(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl SessionError {
    /// Whether the device's data was written by an incompatible version of
    /// RefMD, so that it must be removed and the device added again.
    pub fn is_incompatible_store(&self) -> bool {
        matches!(
            self,
            Self::Engine(Error::Store(crate::store::StoreError::Incompatible))
        )
    }
}

impl From<AuthError> for SessionError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<Error> for SessionError {
    fn from(error: Error) -> Self {
        Self::Engine(error)
    }
}

impl From<crate::store::StoreError> for SessionError {
    fn from(error: crate::store::StoreError) -> Self {
        Self::Engine(Error::Store(error))
    }
}

impl From<rusqlite::Error> for SessionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Engine(Error::from(error))
    }
}

impl From<KeyStorageError> for SessionError {
    fn from(error: KeyStorageError) -> Self {
        Self::Keys(error)
    }
}

impl From<std::io::Error> for SessionError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// What a session needs from its platform.
#[derive(Clone)]
pub struct SessionOptions {
    pub paths: Paths,
    pub keys: Arc<dyn KeyStorage + Send + Sync>,
    /// The OAuth client, [`auth::DESKTOP_CLIENT`] or [`auth::CLI_CLIENT`].
    pub client: &'static str,
}

/// How this device describes itself in its certificate or request to join
/// the account, by its OAuth client.
fn device_description(client: &str) -> String {
    crate::native_description(if client == auth::CLI_CLIENT {
        "RefMD command line"
    } else {
        "RefMD"
    })
}

/// The state of the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncStatus {
    Connecting,
    Online,
    /// Not connected; the session retries on its own.
    Offline(String),
    /// The sign-in expired; the user must sign in again.
    SignedOut,
    /// This device was revoked from another device; local data must be deleted.
    Revoked,
}

/// Something the user interface may need to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Status(SyncStatus),
    /// The local state changed.
    Changed(Changes),
    /// The server rejected a local change with this reason.
    Rejected(String),
    /// The progress of adding this device to its account.
    Enrollment(crate::Enrolling),
    /// On a full device: the requests to join the account that the user
    /// may approve now; empty when none is open (sync, section 11.2).
    EnrollmentPrompts(Vec<crate::EnrollmentPrompt>),
    /// How many full devices of the account are connected, for a device
    /// waiting to be added.
    DevicesOnline(u32),
    /// An invited address created an account, which a member must confirm
    /// before it is added (sync, section 11.3).
    InvitationAccepted(crate::AcceptedInvitation),
    /// Something the user should know, such as a server change that the
    /// device undid.
    Warning(String),
    /// Every joined scope has caught up since the connection (re)started,
    /// and the outbox was sent; what remains queued waits for the server.
    CaughtUp,
}

/// Runs a future on a runtime of its own, for callers without one.
fn block_on<T>(future: impl std::future::Future<Output = T>) -> Result<T, SessionError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(runtime.block_on(future))
}

/// A sign-in waiting for the user to complete it in the browser.
pub struct SignIn {
    url: String,
    result: oneshot::Receiver<Result<SignedIn, SessionError>>,
}

impl SignIn {
    /// Starts signing in to `server`: listens on a loopback address and
    /// returns the URL to open in the system browser.
    pub fn begin(options: SessionOptions, server: Server) -> Result<Self, SessionError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let authorization =
            runtime.block_on(auth::Authorization::begin(&server, options.client))?;
        let url = authorization.url().to_owned();
        let (sender, result) = oneshot::channel();
        std::thread::Builder::new()
            .name("refmd-sign-in".into())
            .spawn(move || {
                let outcome = runtime.block_on(async move {
                    let tokens = authorization.finish().await?;
                    SignedIn::with_tokens(options, server, tokens).await
                });
                let _ = sender.send(outcome);
            })?;
        Ok(Self { url, result })
    }

    /// The URL to open in the system browser.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits until the user has signed in.
    pub async fn finish(self) -> Result<SignedIn, SessionError> {
        self.result
            .await
            .map_err(|_| SessionError::Connection("the sign-in was interrupted".into()))?
    }
}

/// A signed-in user, before the session opens.
pub struct SignedIn {
    options: SessionOptions,
    server: Server,
    refresh: Arc<RefreshToken>,
    credentials: Arc<Credentials>,
    account: Option<Id>,
    federation_enabled: bool,
    server_name: String,
}

impl SignedIn {
    async fn with_tokens(
        options: SessionOptions,
        server: Server,
        tokens: Tokens,
    ) -> Result<Self, SessionError> {
        let refresh = RefreshToken::new(tokens.refresh_token());
        let latest = refresh.clone();
        let credentials = Arc::new(Credentials::new(
            server.clone(),
            options.client,
            tokens,
            move |token| match token {
                Some(token) => latest.rotated(token),
                None => latest.clear(),
            },
        ));
        let token = credentials.socket_token().await?;
        let info = api::server_info(&server).await.ok();
        let federation_enabled = info.as_ref().is_some_and(|info| info.federation_enabled);
        let server_name = info
            .and_then(|info| info.server_name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| server.url().host_str().unwrap_or_default().to_owned());
        Ok(Self {
            options,
            server,
            refresh,
            credentials,
            account: token.account,
            federation_enabled,
            server_name,
        })
    }

    /// The server.
    pub fn server(&self) -> &Server {
        &self.server
    }

    /// Whether the server advertises federation support.
    pub fn federation_enabled(&self) -> bool {
        self.federation_enabled
    }

    /// The canonical server name advertised by the server (or its host).
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Checks whether `localpart` is available on this server before creating
    /// the account.
    pub fn check_handle_available(
        &self,
        localpart: String,
    ) -> impl std::future::Future<Output = Result<bool, SessionError>> + Send + 'static {
        let credentials = Arc::clone(&self.credentials);
        async move { api::check_handle_available(credentials, &localpart).await }
    }

    /// The account the server binds the user to, if the user has created
    /// one.
    pub fn account(&self) -> Option<Id> {
        self.account
    }

    /// The profile of the user's account on this server, if the user has
    /// created one.
    pub fn profile(&self) -> Option<Profile> {
        self.account.map(|account| Profile {
            server: self.server.origin(),
            account,
        })
    }

    /// Whether this device holds the user's account.
    pub fn has_account_here(&self) -> bool {
        self.account
            .is_some_and(|account| self.options.paths.database(&self.server, &account).exists())
    }

    /// Opens the session of the user's account on this device.
    pub fn open(self) -> Result<Session, SessionError> {
        let account = self.account.ok_or(Error::NoAccount)?;
        if !self.has_account_here() {
            return Err(SessionError::OtherDevice(account));
        }
        let store = open_store(&self.options, &self.server, &account)?;
        Session::start(
            self.options,
            self.server,
            account,
            store,
            self.credentials,
            self.refresh,
        )
    }

    /// Starts adding this device to the user's account, which another device
    /// of the account approves, or the recovery key restores
    /// ([`Session::restore_with_recovery_key`]). The session reports the
    /// progress with [`SessionEvent::Enrollment`].
    pub fn add_this_device(self) -> Result<Session, SessionError> {
        let account = self.account.ok_or(Error::NoAccount)?;
        if self.has_account_here() {
            return self.open();
        }
        let mut engine = Engine::open(Store::open_in_memory(&DatabaseKey::generate()?)?)?;
        engine.prepare_device(account)?;
        let path = self.options.paths.database(&self.server, &account);
        std::fs::create_dir_all(path.parent().expect("server directory"))?;
        let name = Paths::key_name(&self.server, &account);
        let key = load_or_create(&*self.options.keys, &name)?;
        engine.store().export(&path, &key)?;
        drop(engine);
        let store = Store::open(&path, &key)?;
        Session::start(
            self.options,
            self.server,
            account,
            store,
            self.credentials,
            self.refresh,
        )
    }

    /// Creates the user's account on this device, as its first device, and
    /// opens its session. Returns the recovery key, which is shown to the user
    /// once and never stored.
    pub fn create_account(
        self,
        created: Timestamp,
    ) -> Result<(Session, Zeroizing<String>), SessionError> {
        self.create_account_inner(None, None, None, None, created)
    }

    /// Creates the user's account on this device with a required display name,
    /// an initial personal workspace seeded with starter tutorials for
    /// `language`, and an optional pre-generated recovery key, and opens its
    /// session.
    pub fn create_account_with_profile(
        self,
        display_name: &str,
        default_workspace: &str,
        language: Option<&str>,
        recovery_key: Option<refmd_protocol::account::RecoveryKey>,
        created: Timestamp,
    ) -> Result<(Session, Zeroizing<String>), SessionError> {
        let display_name = display_name.trim();
        if display_name.is_empty() {
            return Err(SessionError::Engine(Error::Refused(
                "display name is required",
            )));
        }
        let workspace = default_workspace.trim();
        let workspace = if workspace.is_empty() {
            "Personal"
        } else {
            workspace
        };
        self.create_account_inner(
            Some(display_name),
            Some(workspace),
            language,
            recovery_key,
            created,
        )
    }

    fn create_account_inner(
        self,
        display_name: Option<&str>,
        default_workspace: Option<&str>,
        language: Option<&str>,
        recovery_key: Option<refmd_protocol::account::RecoveryKey>,
        created: Timestamp,
    ) -> Result<(Session, Zeroizing<String>), SessionError> {
        if let Some(account) = self.account {
            return Err(SessionError::OtherDevice(account));
        }
        // The account's identifier names its database, so the account is
        // created in memory first and then written to its file.
        let mut engine = Engine::open(Store::open_in_memory(&DatabaseKey::generate()?)?)?;
        let description = device_description(self.options.client);
        let created_account = match recovery_key {
            Some(recovery) => {
                engine.create_account_with_recovery(&description, recovery, created)?
            }
            None => engine.create_account_named(&description, created)?,
        };
        let welcome_document = if let Some(workspace_name) = default_workspace {
            let workspace = engine.create_workspace(workspace_name, created)?;
            Some(crate::starter::seed_starter_documents(
                &mut engine,
                workspace,
                language,
                created,
            )?)
        } else {
            None
        };
        if let Some(name) = display_name {
            engine.set_display_name(name, created)?;
        }
        let account = created_account.account;
        let path = self.options.paths.database(&self.server, &account);
        std::fs::create_dir_all(path.parent().expect("server directory"))?;
        let name = Paths::key_name(&self.server, &account);
        let key = load_or_create(&*self.options.keys, &name)?;
        engine.store().export(&path, &key)?;
        drop(engine);
        let store = Store::open(&path, &key)?;
        let mut session = Session::start(
            self.options,
            self.server,
            account,
            store,
            self.credentials,
            self.refresh,
        )?;
        session.welcome_document = welcome_document;
        Ok((session, created_account.recovery_key))
    }
}

impl From<getrandom::Error> for SessionError {
    fn from(_: getrandom::Error) -> Self {
        Self::Engine(Error::Internal("the random number generator failed"))
    }
}

fn open_store(
    options: &SessionOptions,
    server: &Server,
    account: &Id,
) -> Result<Store, SessionError> {
    let name = Paths::key_name(server, account);
    let key = options
        .keys
        .load(&name)?
        .ok_or_else(|| KeyStorageError("the database key is missing".into()))?;
    Ok(Store::open(&options.paths.database(server, account), &key)?)
}

/// Opens the session of a profile held on this device with its stored
/// refresh token, without opening a browser.
/// Deletes this device's data of `profile`: its database, its key, and the
/// profile itself, as signing out does, without opening the database, which
/// may be unreadable.
pub fn remove_local_data(options: &SessionOptions, profile: &Profile) -> Result<(), SessionError> {
    let server = Server::parse(&profile.server).map_err(SessionError::Connection)?;
    let path = options.paths.database(&server, &profile.account);
    for suffix in ["", "-wal", "-shm"] {
        let file = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
        match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.into());
            }
            _ => {}
        }
    }
    options
        .keys
        .delete(&Paths::key_name(&server, &profile.account))?;
    options.paths.forget(profile)?;
    Ok(())
}

pub fn resume(options: SessionOptions, profile: &Profile) -> Result<Session, SessionError> {
    let server = Server::parse(&profile.server).map_err(SessionError::Connection)?;
    let store = open_store(&options, &server, &profile.account)?;
    let refresh_token = crate::secrets::get(store.connection(), REFRESH_TOKEN)?
        .and_then(|token| String::from_utf8(token.to_vec()).ok())
        .ok_or(AuthError::SignedOut)?;
    let dpop_key = crate::secrets::get(store.connection(), DPOP_KEY)?
        .and_then(|bytes| dpop::DpopKey::decode_secret(bytes.as_slice()))
        .ok_or(AuthError::SignedOut)?;
    let dpop_origin = crate::secrets::get(store.connection(), DPOP_ORIGIN)?
        .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
        .unwrap_or_else(|| server.origin());
    let refresh = RefreshToken::new(Some(&refresh_token));
    let latest = refresh.clone();
    let credentials = Arc::new(Credentials::new(
        server.clone(),
        options.client,
        Tokens::from_stored(&refresh_token, dpop_key, dpop_origin),
        move |token| match token {
            Some(token) => latest.rotated(token),
            None => latest.clear(),
        },
    ));
    Session::start(
        options,
        server,
        profile.account,
        store,
        credentials,
        refresh,
    )
}

/// The open session of one account on one server.
pub struct Session {
    engine: Arc<Mutex<Engine>>,
    server: Server,
    account: Id,
    credentials: Arc<Credentials>,
    options: SessionOptions,
    wake: Arc<Notify>,
    stop: Arc<Notify>,
    events: Option<mpsc::UnboundedReceiver<SessionEvent>>,
    presence: Arc<crate::presence::PresenceHub>,
    /// Documents opened before the catch-up reached them, to fetch.
    fetch: Arc<Mutex<std::collections::BTreeSet<(Id, Id)>>>,
    refresh: Arc<RefreshToken>,
    thread: Option<JoinHandle<()>>,
    /// The welcome tutorial document created with a brand-new account, if any.
    welcome_document: Option<Id>,
}

impl Session {
    fn start(
        options: SessionOptions,
        server: Server,
        account: Id,
        store: Store,
        credentials: Arc<Credentials>,
        refresh: Arc<RefreshToken>,
    ) -> Result<Self, SessionError> {
        let engine = Arc::new(Mutex::new(Engine::open(store)?));
        {
            let guard = engine.lock().map_err(|_| Error::Internal("engine lock"))?;
            let conn = guard.store().connection();
            let encoded_key = credentials.dpop_key().encode_secret();
            crate::secrets::put(conn, DPOP_KEY, encoded_key.as_slice())?;
            if credentials.dpop_origin() != server.origin() {
                crate::secrets::put(conn, DPOP_ORIGIN, credentials.dpop_origin().as_bytes())?;
            }
        }
        options.paths.remember(&Profile {
            server: server.origin(),
            account,
        })?;
        let wake = Arc::new(Notify::new());
        let stop = Arc::new(Notify::new());
        let (sender, events) = mpsc::unbounded_channel();
        let presence = Arc::new(crate::presence::PresenceHub::default());
        let fetch = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        // From now on each rotated refresh token is stored as it arrives.
        refresh.attach(engine.clone());
        let context = sync::Context {
            // How this device describes itself if it asks to join the
            // account (sync, section 11.2).
            description: device_description(options.client),
            fetch: fetch.clone(),
            presence: presence.clone(),
            engine: engine.clone(),
            server: server.clone(),
            account,
            credentials: credentials.clone(),
            refresh: refresh.clone(),
            wake: wake.clone(),
            stop: stop.clone(),
            events: sender,
        };
        let thread = std::thread::Builder::new()
            .name("refmd-sync".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(sync::run(context));
            })?;
        Ok(Self {
            engine,
            server,
            account,
            credentials,
            options,
            wake,
            stop,
            events: Some(events),
            presence,
            fetch,
            refresh,
            thread: Some(thread),
            welcome_document: None,
        })
    }

    /// Returns the welcome tutorial document created when this session opened
    /// a newly created account, if any.
    pub fn welcome_document(&self) -> Option<Id> {
        self.welcome_document
    }

    /// Starts over with a new account for the same sign-in, when the user
    /// lost every device and the recovery key (key hierarchy, section 2.7):
    /// only from a device waiting to be added, which holds nothing of the
    /// previous account. Deletes what this device prepared for it, creates
    /// the new account here, and opens its session, which asks the server to
    /// bind the user to it. Returns the new recovery key, shown once.
    pub fn reset_account(
        self,
        display_name: &str,
        default_workspace: &str,
        language: Option<&str>,
        created: Timestamp,
    ) -> Result<(Session, Zeroizing<String>), SessionError> {
        if self.is_full_device() || self.is_restricted_device() {
            return Err(SessionError::Engine(Error::Refused(
                "this device holds the account",
            )));
        }
        self.reset_account_inner(display_name, default_workspace, language, created)
    }

    /// Starts over with a new cryptographic identity from an enrolled full
    /// device (e.g. when the recovery key was lost or compromised). Replaces
    /// the local encrypted database and rebinds the server user.
    pub fn reset_enrolled_account(
        self,
        display_name: &str,
        default_workspace: &str,
        language: Option<&str>,
        created: Timestamp,
    ) -> Result<(Session, Zeroizing<String>), SessionError> {
        self.reset_account_inner(display_name, default_workspace, language, created)
    }

    fn reset_account_inner(
        mut self,
        display_name: &str,
        default_workspace: &str,
        language: Option<&str>,
        created: Timestamp,
    ) -> Result<(Session, Zeroizing<String>), SessionError> {
        let display_name = display_name.trim();
        if display_name.is_empty() {
            return Err(SessionError::Engine(Error::Refused(
                "display name is required",
            )));
        }
        self.stop_thread();
        let mut engine = Engine::open(Store::open_in_memory(&DatabaseKey::generate()?)?)?;
        let account =
            engine.create_account_named(&device_description(self.options.client), created)?;
        let workspace_name = default_workspace.trim();
        let workspace_name = if workspace_name.is_empty() {
            "Personal"
        } else {
            workspace_name
        };
        let workspace = engine.create_workspace(workspace_name, created)?;
        let welcome =
            crate::starter::seed_starter_documents(&mut engine, workspace, language, created)?;
        engine.set_display_name(display_name, created)?;
        engine.set_account_reset(true)?;
        let path = self.options.paths.database(&self.server, &account.account);
        std::fs::create_dir_all(path.parent().expect("server directory"))?;
        let name = Paths::key_name(&self.server, &account.account);
        let key = load_or_create(&*self.options.keys, &name)?;
        engine.store().export(&path, &key)?;
        drop(engine);
        let store = Store::open(&path, &key)?;
        // What this device prepared for the previous account goes.
        let options = self.options.clone();
        let (server, credentials, refresh) = (
            self.server.clone(),
            self.credentials.clone(),
            self.refresh.clone(),
        );
        self.sign_out()?;
        let mut session = Session::start(
            options,
            server,
            account.account,
            store,
            credentials,
            refresh,
        )?;
        session.welcome_document = Some(welcome);
        Ok((session, account.recovery_key))
    }

    /// Tells the synchronization loop that a document is open. If this device
    /// does not hold it yet because the catch-up has not reached it, the
    /// loop fetches it, and reports it as changed when it arrives.
    pub fn open_document(&self, workspace: Id, resource: Id) {
        let held = self
            .engine
            .lock()
            .ok()
            .and_then(|engine| engine.holds_document(workspace, resource).ok())
            .unwrap_or(true);
        if held {
            return;
        }
        if let Ok(mut fetch) = self.fetch.lock() {
            fetch.insert((workspace, resource));
        }
        self.wake.notify_one();
    }

    /// Whether a document opened before the catch-up reached it is still
    /// being fetched.
    pub fn document_pending(&self, workspace: Id, resource: Id) -> bool {
        self.fetch
            .lock()
            .is_ok_and(|fetch| fetch.contains(&(workspace, resource)))
    }

    /// The presence of the documents open on this device (sync, section 10).
    pub fn presence(&self) -> &Arc<crate::presence::PresenceHub> {
        &self.presence
    }

    /// The engine, shared with the synchronization loop.
    pub fn engine(&self) -> &Arc<Mutex<Engine>> {
        &self.engine
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    pub fn account(&self) -> Id {
        self.account
    }

    /// A handle for the server's HTTP API that can move to another thread.
    pub fn api(&self) -> api::Api {
        api::Api::new(
            self.server.clone(),
            self.credentials.clone(),
            self.engine.clone(),
        )
    }

    /// The signed-in credentials, for requests to the server's HTTP API.
    pub fn credentials(&self) -> &Arc<Credentials> {
        &self.credentials
    }

    /// The session's events. They can be taken once.
    pub fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<SessionEvent>> {
        self.events.take()
    }

    /// Whether this device holds the account secrets; until then it waits to
    /// be added to the account.
    /// Whether this device is a restricted device, such as an automation
    /// client, which works only within the scope its certificate grants.
    pub fn is_restricted_device(&self) -> bool {
        self.engine
            .lock()
            .ok()
            .and_then(|engine| engine.is_restricted_device().ok())
            .unwrap_or(false)
    }

    pub fn is_full_device(&self) -> bool {
        self.engine
            .lock()
            .ok()
            .and_then(|engine| engine.is_full_device().ok())
            .unwrap_or(false)
    }

    /// Adds this device to the account with the recovery key.
    pub fn restore_with_recovery_key(&self, recovery_key: &str) -> Result<(), SessionError> {
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0);
        self.engine
            .lock()
            .map_err(|_| Error::Internal("engine lock"))?
            .restore_with_recovery_key_named(
                recovery_key,
                &device_description(self.options.client),
                created,
            )?;
        self.changed();
        Ok(())
    }

    /// Tells the synchronization loop that local changes are waiting to be
    /// sent.
    pub fn changed(&self) {
        self.wake.notify_one();
    }

    /// What tells the synchronization loop of local changes, for callers that
    /// change the engine later, on another task.
    pub fn waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let wake = self.wake.clone();
        Arc::new(move || wake.notify_one())
    }

    /// Stops synchronizing, deletes this device's data and database key, and
    /// forgets the profile (docs/storage.md, section 7).
    pub fn sign_out(mut self) -> Result<(), SessionError> {
        self.stop_thread();
        let path = self.options.paths.database(&self.server, &self.account);
        drop(std::mem::replace(
            &mut self.engine,
            Arc::new(Mutex::new(Engine::open(Store::open_in_memory(
                &DatabaseKey::generate()?,
            )?)?)),
        ));
        debug_assert_eq!(
            path,
            self.options.paths.database(&self.server, &self.account)
        );
        remove_local_data(
            &self.options,
            &Profile {
                server: self.server.origin(),
                account: self.account,
            },
        )
    }

    fn stop_thread(&mut self) {
        self.stop.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_thread();
    }
}

/// Runs `future` on a runtime of its own; for callers outside any runtime.
pub fn run_blocking<T>(future: impl std::future::Future<Output = T>) -> Result<T, SessionError> {
    block_on(future)
}

#[cfg(test)]
mod tests;
