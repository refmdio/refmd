//! The web client's session: the synchronization loop of one account, which
//! behaves like the native session's (docs/sync.md, sections 4 to 6), driven
//! by the browser's event loop in the engine's worker.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::{FutureExt, StreamExt};
use phoenix_channel_client::SocketStatus;
use refmd_protocol::wire::Id;
use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::spawn_local;

use super::channel::{
    Client, ClientError, JoinedScope, MacrotaskYielder, ScopeEvent, Sent, SharedEngine, TokenLoader,
};
use super::http::{self, SocketToken, TokenError, WebTransport, map_web_ui_error};
use super::messages::Status;
use super::presence::WebPresence;
use crate::api_client::{self, EngineAccess, WorkflowError};
use crate::sync_driver::{self, SyncHost};
use crate::{AcceptedInvitation, Changes, Enrolling, EnrollmentPrompt, Error, Scope};

use super::offline::{NetworkChange, network_change, retry_delay};

thread_local! {
    /// What the page last said of the network, which it hears of even where
    /// the worker does not.
    static PAGE_ONLINE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Records what the page says of the network. Returns whether it changed.
pub fn set_page_online(online: bool) -> bool {
    PAGE_ONLINE.with(|page| page.replace(Some(online)) != Some(online))
}

/// Whether the browser says it is online, as the worker or the page hears
/// it. Browsers that cannot tell say they are.
pub fn browser_online() -> bool {
    let worker = js_sys::global()
        .dyn_into::<web_sys::WorkerGlobalScope>()
        .map(|scope| scope.navigator().on_line())
        .unwrap_or(true);
    worker && PAGE_ONLINE.with(std::cell::Cell::get) != Some(false)
}

/// What the session says when the browser is offline.
const OFFLINE: &str = "This device is offline";

/// The current time in milliseconds since the Unix epoch.
pub fn now() -> u64 {
    js_sys::Date::now() as u64
}

/// Something the user interface may need to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Status(Status),
    /// The local state changed.
    Changed(Changes),
    /// The server rejected a local change with this reason.
    Rejected(String),
    /// The progress of adding this browser to the account.
    Enrollment(Enrolling),
    /// On a full device: the requests to join the account that the user may
    /// approve now; empty when none is open.
    EnrollmentPrompts(Vec<crate::EnrollmentPrompt>),
    /// How many full devices of the account are connected.
    DevicesOnline(u32),
    /// An invited address created an account, which a member must confirm
    /// before it is added.
    InvitationAccepted(AcceptedInvitation),
    /// Something the user should know, such as a server change that this
    /// browser undid.
    Warning(String),
    /// Every joined scope has caught up since the connection (re)started,
    /// and the outbox was sent.
    CaughtUp,
    /// Another device's selection in an open document.
    Presence(super::presence::PresenceEvent),
}

/// A failure of the synchronization loop.
#[derive(Debug)]
enum SyncError {
    SignedOut,
    /// The server binds the user to another account.
    OtherDevice,
    Engine(Error),
    Connection(String),
}

impl core::fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::SignedOut => formatter.write_str("the sign-in has expired"),
            Self::OtherDevice => formatter.write_str("the user is bound to another account"),
            Self::Engine(error) => write!(formatter, "{error}"),
            Self::Connection(error) => write!(formatter, "{error}"),
        }
    }
}

impl From<Error> for SyncError {
    fn from(error: Error) -> Self {
        Self::Engine(error)
    }
}

impl From<rusqlite::Error> for SyncError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Engine(Error::from(error))
    }
}

impl From<ClientError> for SyncError {
    fn from(error: ClientError) -> Self {
        Self::Connection(error.to_string())
    }
}

impl From<TokenError> for SyncError {
    fn from(error: TokenError) -> Self {
        match error {
            TokenError::SignedOut => Self::SignedOut,
            other => Self::Connection(other.to_string()),
        }
    }
}

/// The open session of one account in the browser.
pub struct WebSession {
    engine: SharedEngine,
    account: Id,
    presence: Rc<WebPresence>,
    fetch: Fetch,
    wake: mpsc::UnboundedSender<()>,
    stop: mpsc::UnboundedSender<()>,
    network: mpsc::UnboundedSender<bool>,
}

/// Documents opened before the catch-up reached them, to fetch.
type Fetch = Rc<std::cell::RefCell<BTreeSet<(Id, Id)>>>;

/// The loop's view of the session.
struct Context {
    engine: SharedEngine,
    account: Id,
    events: Rc<dyn Fn(SessionEvent)>,
    presence: Rc<WebPresence>,
    fetch: Fetch,
}

/// Signals from the user interface.
struct Signals {
    wake: mpsc::UnboundedReceiver<()>,
    stop: mpsc::UnboundedReceiver<()>,
    /// The browser went online (`true`) or offline.
    network: mpsc::UnboundedReceiver<bool>,
}

/// Why a connection ended.
enum Exit {
    Stopped,
    /// The account was bound to the user, or this browser was added to it; a
    /// new connection joins what it now may.
    Reconnect,
    /// This device was revoked in the account log.
    Revoked,
}

type Events = mpsc::UnboundedSender<(Scope, ScopeEvent)>;
type Joined = BTreeMap<Scope, JoinedScope>;

impl WebSession {
    /// Starts synchronizing the account of `engine`, reporting what happens
    /// with `events`. If `initial_token` was already obtained during session
    /// startup, the initial socket handshake uses it immediately without a
    /// duplicate round-trip; subsequent reconnects fetch a fresh token.
    pub fn start(
        engine: SharedEngine,
        account: Id,
        initial_token: Option<SocketToken>,
        events: Rc<dyn Fn(SessionEvent)>,
    ) -> Self {
        let (wake, wake_receiver) = mpsc::unbounded();
        let (stop, stop_receiver) = mpsc::unbounded();
        let (network, network_receiver) = mpsc::unbounded();
        let presence = Rc::new(WebPresence::default());
        let fetch = Fetch::default();
        let context = Context {
            engine: engine.clone(),
            account,
            events,
            presence: presence.clone(),
            fetch: fetch.clone(),
        };
        spawn_local(run(
            context,
            Signals {
                wake: wake_receiver,
                stop: stop_receiver,
                network: network_receiver,
            },
            initial_token,
        ));
        Self {
            engine,
            account,
            presence,
            fetch,
            wake,
            stop,
            network,
        }
    }

    /// The browser went online or offline: an open connection is dropped at
    /// once when it goes offline, and a waiting session connects again at
    /// once when it comes back.
    pub fn network_changed(&self, online: bool) {
        let _ = self.network.unbounded_send(online);
    }

    /// Tells the synchronization loop that a document is open. If this
    /// browser does not hold it yet because the catch-up has not reached it,
    /// the loop fetches it, and reports it as changed when it arrives.
    pub fn open_document(&self, workspace: Id, resource: Id) {
        let held = self
            .engine
            .borrow()
            .holds_document(workspace, resource)
            .unwrap_or(true);
        if !held {
            self.fetch.borrow_mut().insert((workspace, resource));
            let _ = self.wake.unbounded_send(());
        }
    }

    /// Whether a document opened before the catch-up reached it is still
    /// being fetched.
    pub fn document_pending(&self, workspace: Id, resource: Id) -> bool {
        self.fetch.borrow().contains(&(workspace, resource))
    }

    /// The presence of the documents the page has open.
    pub fn presence(&self) -> &WebPresence {
        &self.presence
    }

    /// The engine, shared with the synchronization loop.
    pub fn engine(&self) -> &SharedEngine {
        &self.engine
    }

    pub fn account(&self) -> Id {
        self.account
    }

    /// Tells the synchronization loop that local changes are waiting to be
    /// sent.
    pub fn changed(&self) {
        let _ = self.wake.unbounded_send(());
    }

    /// Stops synchronizing.
    pub fn stop(&self) {
        let _ = self.stop.unbounded_send(());
    }
}

impl Drop for WebSession {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Context {
    fn emit(&self, event: SessionEvent) {
        (self.events)(event);
    }

    fn status(&self, status: Status) {
        self.emit(SessionEvent::Status(status));
    }

    fn changed(&self, changes: Changes) {
        for scope in &changes.forks {
            let warning = self.engine.borrow().fork_warning(*scope);
            self.emit(SessionEvent::Warning(warning));
        }
        if !changes.is_empty() {
            self.emit(SessionEvent::Changed(changes));
        }
    }

    /// Runs `body` with the engine. The borrow never spans an await.
    fn with<T>(
        &self,
        body: impl FnOnce(&mut crate::Engine) -> Result<T, Error>,
    ) -> Result<T, Error> {
        body(&mut self.engine.borrow_mut())
    }
}

/// Coalesces any duplicate queued `wake` tokens so a burst of local mutations
/// triggers one `flush_all` sweep instead of hundreds of empty sweeps.
fn drain_wake(signals: &mut Signals) {
    while signals.wake.try_recv().is_ok() {}
}

async fn run(context: Context, mut signals: Signals, mut initial_token: Option<SocketToken>) {
    if context.with(|engine| engine.is_this_device_revoked()).ok() == Some(true) {
        context.status(Status::Revoked);
        let _ = signals.stop.next().await;
        return;
    }
    let mut attempt = 0usize;
    loop {
        context.status(Status::Connecting);
        match connection(&context, &mut signals, initial_token.take()).await {
            Ok(Exit::Stopped) => return,
            Ok(Exit::Reconnect) => {
                attempt = 0;
            }
            Ok(Exit::Revoked) => {
                context.status(Status::Revoked);
                let _ = signals.stop.next().await;
                return;
            }
            Err(SyncError::SignedOut) => {
                context.status(Status::SignedOut);
                let _ = signals.stop.next().await;
                return;
            }
            Err(error) => {
                let online = browser_online();
                context.status(Status::Offline {
                    reason: if online {
                        error.to_string()
                    } else {
                        OFFLINE.to_owned()
                    },
                });
                // While the browser is offline, its coming back online wakes
                // the session rather than a timer.
                let delay = retry_delay(attempt, online);
                attempt += 1;
                futures::select! {
                    _ = signals.stop.next() => return,
                    _ = signals.wake.next() => drain_wake(&mut signals),
                    online = signals.network.next() => {
                        if online == Some(true) {
                            attempt = 0;
                        }
                    }
                    () = gloo_timers::future::sleep(delay).fuse() => {}
                }
            }
        }
    }
}

/// One connection: joins the account and its workspaces, then sends local
/// changes and processes what the server pushes until the session stops.
async fn connection(
    context: &Context,
    signals: &mut Signals,
    initial_token: Option<SocketToken>,
) -> Result<Exit, SyncError> {
    if !browser_online() {
        return Err(SyncError::Connection(OFFLINE.into()));
    }
    // The server's retention bounds, for new workspaces and settings; refresh
    // them concurrently in the background so they never block opening the
    // WebSocket, while previously stored bounds serve in the meantime.
    let engine_for_info = Rc::downgrade(&context.engine);
    spawn_local(async move {
        if let Ok(info) = http::server_info().await
            && let Some(engine) = engine_for_info.upgrade()
            && let Ok(engine) = engine.try_borrow_mut()
        {
            let _ = engine.set_retention(&info.retention);
            if let Some(bytes) = info.attachment_bytes {
                let _ = engine.set_max_attachment_bytes(bytes);
            }
        }
    });
    let first = match initial_token {
        Some(token) => token,
        None => http::socket_token().await?,
    };
    let bound = first.account;
    // An account that replaces the user's previous one claims the binding;
    // once the user is bound to it, it is an account like any other.
    let resetting = context.with(|engine| Ok(engine.account_reset()))?;
    if resetting && bound == Some(context.account) {
        context.with(|engine| engine.set_account_reset(false))?;
    }
    if !resetting && bound.is_some_and(|account| account != context.account) {
        return Err(SyncError::OtherDevice);
    }
    let pending_first = Rc::new(std::cell::RefCell::new(Some(first.token.to_string())));
    let signed_out = Rc::new(std::cell::Cell::new(false));
    let (signed_out_tx, mut signed_out_rx) = mpsc::unbounded::<()>();
    let loader_signed_out = signed_out.clone();
    let tokens: TokenLoader = Rc::new(move || {
        let first = pending_first.borrow_mut().take();
        let signed_out = loader_signed_out.clone();
        let signed_out_tx = signed_out_tx.clone();
        Box::pin(async move {
            if signed_out.get() {
                return Err(TokenError::SignedOut.to_string());
            }
            match first {
                Some(token) => Ok(token),
                None => match http::socket_token().await {
                    Ok(token) => Ok(token.token.to_string()),
                    Err(TokenError::SignedOut) => {
                        signed_out.set(true);
                        let _ = signed_out_tx.unbounded_send(());
                        Err(TokenError::SignedOut.to_string())
                    }
                    Err(error) => Err(error.to_string()),
                },
            }
        })
    });
    let url = http::socket_url().map_err(SyncError::Connection)?;
    let client = match Client::connect(&url, tokens, context.engine.clone()).await {
        Ok(client) => client,
        Err(error) => {
            if signed_out.get() {
                return Err(SyncError::SignedOut);
            }
            return Err(error.into());
        }
    };
    if signed_out.get() {
        let _ = client.shutdown().await;
        return Err(SyncError::SignedOut);
    }
    let result = futures::select! {
        result = joined_loop(context, signals, &client, bound != Some(context.account)).fuse() => result,
        _ = signed_out_rx.next() => Err(SyncError::SignedOut),
    };
    let _ = client.shutdown().await;
    if signed_out.get() {
        return Err(SyncError::SignedOut);
    }
    result
}

async fn joined_loop(
    context: &Context,
    signals: &mut Signals,
    client: &Client,
    claiming: bool,
) -> Result<Exit, SyncError> {
    let (sender, mut events) = mpsc::unbounded();
    let host = WebHost {
        context,
        client,
        sender: &sender,
    };
    let mut joined: Joined = BTreeMap::new();
    let account = Scope::Account(context.account);
    let account_channel = client.join(account, sender.clone()).await?;
    let listed = account_channel.workspaces();
    joined.insert(account, account_channel);
    sync_driver::flush_scope(&host, &joined, account).await?;
    if claiming {
        // The first stored submission binds the account to the user; only a
        // socket token issued after that carries it.
        let sent = !context.with(|engine| engine.has_outbox(account))?;
        return if sent {
            Ok(Exit::Reconnect)
        } else {
            Err(SyncError::Connection(
                "the server did not accept the new account".into(),
            ))
        };
    }
    context.status(Status::Online);
    if context.with(|engine| engine.is_this_device_revoked())? {
        return Ok(Exit::Revoked);
    }
    // A device with limited access is enrolled too, in the workspaces of its
    // scope; waiting for enrollment would find it enrolled and reconnect
    // without end.
    if !context.with(|engine| Ok(engine.is_full_device()? || engine.is_restricted_device()?))? {
        return enroll(&host, signals, &joined, &mut events).await;
    }

    let scope = context.with(|engine| Ok(engine.scope_workspaces()))?;
    let mut workspaces: BTreeSet<Id> = listed.into_iter().collect();
    workspaces.extend(context.with(|engine| engine.known_workspaces())?);
    if let Some(scope) = scope {
        workspaces.retain(|workspace| scope.contains(workspace));
    }
    let to_join: Vec<Id> = workspaces
        .into_iter()
        .filter(|workspace| {
            let scope = Scope::Workspace(*workspace);
            !joined.contains_key(&scope)
                && context
                    .with(|engine| Ok(engine.works_in(*workspace)))
                    .unwrap_or(false)
        })
        .collect();
    let join_results = futures::future::join_all(to_join.into_iter().map(|workspace| {
        let sender = sender.clone();
        async move {
            (
                workspace,
                client.join(Scope::Workspace(workspace), sender).await,
            )
        }
    }))
    .await;
    for (workspace, result) in join_results {
        match result {
            Ok(channel) => {
                joined.insert(Scope::Workspace(workspace), channel);
            }
            Err(_) => {
                // The account is not a member, or the workspace was deleted.
                context.changed(Changes {
                    workspaces: BTreeSet::from([workspace]),
                    ..Changes::default()
                });
            }
        }
    }
    sync_driver::flush_all(&host, &mut joined).await?;

    let mut status = client.status_changes();
    let mut was_connected = true;
    let events_for_presence = context.events.clone();
    let presence = context
        .presence
        .serve(
            context.engine.clone(),
            client.socket(),
            Rc::new(move |event| events_for_presence(SessionEvent::Presence(event))),
        )
        .fuse();
    futures::pin_mut!(presence);
    // The scopes that have not caught up since the connection (re)started.
    let mut catching_up: Option<BTreeSet<Scope>> = Some(joined.keys().copied().collect());
    // Documents changed since they were indexed for search are indexed a few
    // at a time once nothing happened for a second.
    let mut index_after = INDEX_IDLE;
    let mut yielder = MacrotaskYielder::new();
    loop {
        if catching_up.as_ref().is_some_and(BTreeSet::is_empty) {
            catching_up = None;
            sync_driver::flush_all(&host, &mut joined).await?;
            context.emit(SessionEvent::CaughtUp);
        }
        futures::select! {
            () = presence => {}
            _ = signals.stop.next() => return Ok(Exit::Stopped),
            online = signals.network.next() => {
                // The socket would notice the network only when it times out.
                match network_change(online.unwrap_or(true), client.connected()) {
                    NetworkChange::Drop => return Err(SyncError::Connection(OFFLINE.into())),
                    NetworkChange::Reconnect => {
                        return Err(SyncError::Connection("Reconnecting".into()));
                    }
                    NetworkChange::Ignore => {}
                }
            }
            _ = signals.wake.next() => {
                drain_wake(signals);
                sync_driver::flush_all(&host, &mut joined).await?;
                sync_driver::fetch_opened(&host, &joined).await?;
                index_after = INDEX_IDLE;
            }
            () = gloo_timers::future::sleep(index_after).fuse() => {
                let more = context.with(|engine| {
                    let more = engine.index_in_background()?;
                    if !more {
                        let _ = engine.save_all_workspace_checkpoints();
                    }
                    Ok(more)
                })?;
                index_after = if more {
                    // Yields to the page between batches.
                    Duration::from_millis(1)
                } else {
                    Duration::from_secs(3600)
                };
            }
            event = events.next() => {
                let Some((scope, event)) = event else {
                    return Err(SyncError::Connection("the connection closed".into()));
                };
                if matches!(scope, Scope::Account(_)) && event == ScopeEvent::Closed {
                    return Err(SyncError::Connection("the connection closed".into()));
                }
                let yield_macrotask =
                    matches!(event, ScopeEvent::Ingested(_) | ScopeEvent::CaughtUp);
                if event == ScopeEvent::Reconnecting {
                    if joined.contains_key(&scope) {
                        catching_up.get_or_insert_with(BTreeSet::new).insert(scope);
                    }
                } else if matches!(event, ScopeEvent::CaughtUp | ScopeEvent::Closed)
                    && let Some(waiting) = catching_up.as_mut()
                {
                    waiting.remove(&scope);
                }
                sync_driver::handle(&host, &mut joined, scope, event).await?;
                if matches!(scope, Scope::Account(_))
                    && context.with(|engine| engine.is_this_device_revoked())?
                {
                    return Ok(Exit::Revoked);
                }
                index_after = INDEX_IDLE;
                if yield_macrotask {
                    yielder.maybe_yield().await;
                }
            }
            now = status.changed().fuse() => {
                // A socket that will not reconnect by itself, as after the
                // server ended the sign-in, is connected again from the
                // start, which finds out whether the user was signed out.
                if super::offline::socket_gave_up(now.as_ref()) {
                    return Err(SyncError::Connection("the connection closed".into()));
                }
                match now {
                    Some(SocketStatus::Connected) if !was_connected => {
                        was_connected = true;
                        context.status(Status::Online);
                        sync_driver::flush_all(&host, &mut joined).await?;
                    }
                    Some(SocketStatus::Connected) => {}
                    _ => {
                        if was_connected {
                            context.status(Status::Offline { reason: "Reconnecting".into() });
                        }
                        was_connected = false;
                    }
                }
            }
        }
    }
}

/// How long nothing happens before documents are indexed for search.
const INDEX_IDLE: Duration = Duration::from_secs(1);

/// Waits on the account channel until another device adds this browser, or
/// the recovery key does, then reconnects to join the account's workspaces.
async fn enroll(
    host: &WebHost<'_>,
    signals: &mut Signals,
    joined: &Joined,
    events: &mut mpsc::UnboundedReceiver<(Scope, ScopeEvent)>,
) -> Result<Exit, SyncError> {
    let context = host.context;
    let client = host.client;
    let account = Scope::Account(context.account);
    let mut shown = None;
    let mut status = client.status_changes();
    loop {
        let progress = context.with(|engine| match engine.enrollment_progress(now())? {
            // The browser asks to be added as soon as it is connected.
            Enrolling::NotRequested => {
                engine.request_enrollment(&browser_description(), now())?;
                engine.enrollment_progress(now())
            }
            progress => Ok(progress),
        })?;
        sync_driver::flush_scope(host, joined, account).await?;
        if shown.as_ref() != Some(&progress) {
            context.emit(SessionEvent::Enrollment(progress.clone()));
            shown = Some(progress.clone());
        }
        if progress == Enrolling::Enrolled {
            return Ok(Exit::Reconnect);
        }
        futures::select! {
            _ = signals.stop.next() => return Ok(Exit::Stopped),
            _ = signals.wake.next() => drain_wake(signals),
            online = signals.network.next() => {
                if network_change(online.unwrap_or(true), client.connected()) != NetworkChange::Ignore {
                    return Err(SyncError::Connection(OFFLINE.into()));
                }
            }
            changed = status.changed().fuse() => {
                if super::offline::socket_gave_up(changed.as_ref()) {
                    return Err(SyncError::Connection("the connection closed".into()));
                }
                match changed {
                    Some(SocketStatus::Connected) => context.status(Status::Online),
                    _ => context.status(Status::Offline { reason: "Reconnecting".into() }),
                }
            }
            event = events.next() => {
                match event {
                    Some((_, ScopeEvent::Ingested(changes))) => context.changed(changes),
                    Some((_, ScopeEvent::DevicesOnline(full))) => {
                        context.emit(SessionEvent::DevicesOnline(full));
                    }
                    Some((_, ScopeEvent::Closed)) | None => {
                        return Err(SyncError::Connection("the connection closed".into()));
                    }
                    Some(_) => {}
                }
            }
            // Requests expire; look again from time to time.
            () = gloo_timers::future::sleep(Duration::from_secs(30)).fuse() => {}
        }
    }
}

/// How this browser describes itself in a request to join the account.
pub fn browser_description() -> String {
    let agent = js_sys::global()
        .dyn_into::<web_sys::WorkerGlobalScope>()
        .ok()
        .and_then(|scope| scope.navigator().user_agent().ok())
        .unwrap_or_default();
    crate::browser_description(&agent)
}

impl EngineAccess for SharedEngine {
    fn with_engine<R>(
        &self,
        body: impl FnOnce(&mut crate::Engine) -> Result<R, Error>,
    ) -> Result<R, Error> {
        body(&mut self.borrow_mut())
    }
}

/// Looks up the account of an email address for adding it to `workspace`,
/// and adds its log to the engine, which verifies it. Returns `None` if no
/// account has the address.
pub async fn verified_account(
    engine: &SharedEngine,
    email: &str,
    workspace: Id,
) -> Result<Option<Id>, String> {
    api_client::lookup_verified_account(&WebTransport, engine, email, workspace)
        .await
        .map_err(|error| match error {
            WorkflowError::Api(err) => map_web_ui_error(err),
            WorkflowError::Engine(err) => err.to_string(),
            WorkflowError::Invalid(msg) => msg.to_owned(),
        })
}

struct WebHost<'a> {
    context: &'a Context,
    client: &'a Client,
    sender: &'a Events,
}

impl SyncHost for WebHost<'_> {
    type Channel = JoinedScope;
    type Error = SyncError;

    fn account(&self) -> Id {
        self.context.account
    }

    fn now(&self) -> u64 {
        now()
    }

    fn device_noun(&self) -> &'static str {
        "browser"
    }

    fn with_engine<R>(
        &self,
        body: impl FnOnce(&mut crate::Engine) -> Result<R, Error>,
    ) -> Result<R, SyncError> {
        Ok(self.context.with(body)?)
    }

    fn pending_fetches(&self) -> Result<Vec<(Id, Id)>, SyncError> {
        Ok(self.context.fetch.borrow().iter().copied().collect())
    }

    fn finish_fetch(&self, workspace: Id, resource: Id) -> Result<(), SyncError> {
        self.context
            .fetch
            .borrow_mut()
            .remove(&(workspace, resource));
        Ok(())
    }

    fn emit_changed(&self, changes: Changes) {
        self.context.changed(changes);
    }

    fn emit_rejected(&self, reason: String) {
        self.context.emit(SessionEvent::Rejected(reason));
    }

    fn emit_warning(&self, warning: String) {
        self.context.emit(SessionEvent::Warning(warning));
    }

    fn emit_enrollment_prompts(&self, prompts: Vec<EnrollmentPrompt>) {
        self.context.emit(SessionEvent::EnrollmentPrompts(prompts));
    }

    fn emit_devices_online(&self, full: u32) {
        self.context.emit(SessionEvent::DevicesOnline(full));
    }

    fn emit_invitation_accepted(&self, invitation: AcceptedInvitation) {
        self.context
            .emit(SessionEvent::InvitationAccepted(invitation));
    }

    async fn join_scope(&self, scope: Scope) -> Result<JoinedScope, ()> {
        self.client
            .join(scope, self.sender.clone())
            .await
            .map_err(|_| ())
    }

    async fn leave_scope(&self, channel: JoinedScope) {
        let _ = self.client.leave(channel).await;
    }

    async fn flush_channel(&self, channel: &JoinedScope) -> Result<Vec<Sent>, SyncError> {
        Ok(self.client.flush(channel).await?)
    }

    async fn fetch_resource(&self, channel: &JoinedScope, resource: Id) -> Result<Changes, ()> {
        self.client
            .fetch_resource(channel, resource)
            .await
            .map_err(|_| ())
    }

    async fn resource_request(
        &self,
        channel: &JoinedScope,
        event: &str,
        signed: &refmd_protocol::sync::ServerRequest,
    ) -> Result<Result<(), String>, SyncError> {
        Ok(self.client.resource_request(channel, event, signed).await?)
    }

    async fn dismiss_invitation(
        &self,
        channel: &JoinedScope,
        email: &str,
        workspace: Id,
    ) -> Result<(), ()> {
        self.client
            .dismiss_invitation(channel, email, workspace)
            .await
            .map_err(|_| ())
    }

    async fn request_account_records(
        &self,
        channel: &JoinedScope,
        account: Id,
        from: u64,
    ) -> Result<Changes, ()> {
        self.client
            .request_account_records(channel, account, from)
            .await
            .map_err(|_| ())
    }

    async fn lookup_account(&self, email: &str, workspace: Id) -> Result<Option<Id>, SyncError> {
        verified_account(&self.context.engine, email, workspace)
            .await
            .map_err(SyncError::Connection)
    }

    async fn upload_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
        bytes: &[u8],
    ) -> Result<(), SyncError> {
        http::upload_chunk(workspace, attachment, index, bytes).await?;
        Ok(())
    }

    async fn download_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
    ) -> Result<Vec<u8>, SyncError> {
        Ok(http::download_chunk(workspace, attachment, index).await?)
    }
}
