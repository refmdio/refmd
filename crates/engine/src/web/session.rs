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
    Client, ClientError, JoinedScope, ScopeEvent, Sent, SharedEngine, TokenLoader,
};
use super::http::{self, TokenError};
use super::messages::{Status, encode_id};
use super::presence::WebPresence;
use crate::{AcceptedInvitation, Changes, Enrolling, Error, Scope, outbox};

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

/// Rejection reasons after which the same submission may be accepted later
/// (sync, section 6).
const RETRYABLE: [&str; 3] = ["pending", "quota", "rate_limited"];

/// The rejection of an authorization entry that no longer follows the last
/// entry: the change is built again once the engine has caught up.
const CONFLICT: &str = "conflict";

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
    /// with `events`.
    pub fn start(engine: SharedEngine, account: Id, events: Rc<dyn Fn(SessionEvent)>) -> Self {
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

async fn run(context: Context, mut signals: Signals) {
    if context.with(|engine| engine.is_this_device_revoked()).ok() == Some(true) {
        context.status(Status::Revoked);
        let _ = signals.stop.next().await;
        return;
    }
    let mut attempt = 0usize;
    loop {
        context.status(Status::Connecting);
        match connection(&context, &mut signals).await {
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
                    _ = signals.wake.next() => {}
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
async fn connection(context: &Context, signals: &mut Signals) -> Result<Exit, SyncError> {
    if !browser_online() {
        return Err(SyncError::Connection(OFFLINE.into()));
    }
    // The server's retention bounds, for new workspaces and settings; the
    // last known ones serve while the server cannot be reached.
    if let Ok((retention, attachment_bytes)) = http::server_info().await {
        context.with(|engine| {
            engine.set_retention(&retention)?;
            if let Some(bytes) = attachment_bytes {
                engine.set_max_attachment_bytes(bytes)?;
            }
            Ok(())
        })?;
    }
    let first = http::socket_token().await?;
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
    let tokens: TokenLoader = Rc::new(move || {
        let first = pending_first.borrow_mut().take();
        Box::pin(async move {
            match first {
                Some(token) => Ok(token),
                None => http::socket_token()
                    .await
                    .map(|token| token.token.to_string())
                    .map_err(|error| error.to_string()),
            }
        })
    });
    let url = http::socket_url().map_err(SyncError::Connection)?;
    let client = Client::connect(&url, tokens, context.engine.clone()).await?;
    let result = joined_loop(context, signals, &client, bound != Some(context.account)).await;
    let _ = client.shutdown().await;
    result
}

async fn joined_loop(
    context: &Context,
    signals: &mut Signals,
    client: &Client,
    claiming: bool,
) -> Result<Exit, SyncError> {
    let (sender, mut events) = mpsc::unbounded();
    let mut joined: Joined = BTreeMap::new();
    let account = Scope::Account(context.account);
    let account_channel = client.join(account, sender.clone()).await?;
    let listed = account_channel.workspaces();
    joined.insert(account, account_channel);
    flush_scope(context, client, &joined, account).await?;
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
        return enroll(context, signals, client, &joined, &mut events).await;
    }

    let scope = context.with(|engine| Ok(engine.scope_workspaces()))?;
    let mut workspaces: BTreeSet<Id> = listed.into_iter().collect();
    workspaces.extend(context.with(|engine| engine.known_workspaces())?);
    if let Some(scope) = scope {
        workspaces.retain(|workspace| scope.contains(workspace));
    }
    for workspace in workspaces {
        join_workspace(context, client, &mut joined, &sender, workspace).await;
    }
    flush_all(context, client, &mut joined, &sender).await?;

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
    loop {
        if catching_up.as_ref().is_some_and(BTreeSet::is_empty) {
            catching_up = None;
            flush_all(context, client, &mut joined, &sender).await?;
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
                flush_all(context, client, &mut joined, &sender).await?;
                fetch_opened(context, client, &joined).await?;
                index_after = INDEX_IDLE;
            }
            () = gloo_timers::future::sleep(index_after).fuse() => {
                let more = context.with(|engine| engine.index_in_background())?;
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
                if event == ScopeEvent::CaughtUp
                    && let Some(waiting) = catching_up.as_mut()
                {
                    waiting.remove(&scope);
                }
                handle(context, client, &mut joined, &sender, scope, event).await?;
                if matches!(scope, Scope::Account(_))
                    && context.with(|engine| engine.is_this_device_revoked())?
                {
                    return Ok(Exit::Revoked);
                }
                index_after = INDEX_IDLE;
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
                        catching_up = Some(joined.keys().copied().collect());
                        context.status(Status::Online);
                        flush_all(context, client, &mut joined, &sender).await?;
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

/// Fetches the documents opened before the catch-up reached them, one
/// resource request at a time (sync, section 4.3).
async fn fetch_opened(
    context: &Context,
    client: &Client,
    joined: &Joined,
) -> Result<(), SyncError> {
    // Each stays requested, and shown as loading, until its fetch ends.
    let requested: Vec<(Id, Id)> = context.fetch.borrow().iter().copied().collect();
    for (workspace, resource) in requested {
        let mut changes = Changes::default();
        if let Some(channel) = joined.get(&Scope::Workspace(workspace))
            && !context.with(|engine| engine.holds_document(workspace, resource))?
        {
            // A failed request is made again when the document is opened
            // again.
            if let Ok(fetched) = client.fetch_resource(channel, resource).await {
                changes = fetched;
            }
        }
        context.fetch.borrow_mut().remove(&(workspace, resource));
        changes.documents.insert((workspace, resource));
        context.changed(changes);
    }
    Ok(())
}

/// How long nothing happens before documents are indexed for search.
const INDEX_IDLE: Duration = Duration::from_secs(1);

/// Waits on the account channel until another device adds this browser, or
/// the recovery key does, then reconnects to join the account's workspaces.
async fn enroll(
    context: &Context,
    signals: &mut Signals,
    client: &Client,
    joined: &Joined,
    events: &mut mpsc::UnboundedReceiver<(Scope, ScopeEvent)>,
) -> Result<Exit, SyncError> {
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
        flush_scope(context, client, joined, account).await?;
        if shown.as_ref() != Some(&progress) {
            context.emit(SessionEvent::Enrollment(progress.clone()));
            shown = Some(progress.clone());
        }
        if progress == Enrolling::Enrolled {
            return Ok(Exit::Reconnect);
        }
        futures::select! {
            _ = signals.stop.next() => return Ok(Exit::Stopped),
            _ = signals.wake.next() => {}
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

/// On a full device: answers new requests to join the account at once, and
/// shows the requests the user may approve (sync, section 11.2).
async fn enrollment_prompts(
    context: &Context,
    client: &Client,
    joined: &Joined,
) -> Result<(), SyncError> {
    if !context.with(|engine| engine.is_full_device())? {
        return Ok(());
    }
    if context.with(|engine| engine.answer_enrollment_requests(now()))? {
        flush_scope(context, client, joined, Scope::Account(context.account)).await?;
    }
    let prompts = context.with(|engine| engine.enrollment_prompts(now()))?;
    context.emit(SessionEvent::EnrollmentPrompts(prompts));
    Ok(())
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

async fn join_workspace(
    context: &Context,
    client: &Client,
    joined: &mut Joined,
    sender: &Events,
    workspace: Id,
) {
    let scope = Scope::Workspace(workspace);
    if joined.contains_key(&scope) {
        return;
    }
    // A restricted device works only in the workspaces of its scope.
    if !context.engine.borrow().works_in(workspace) {
        return;
    }
    match client.join(scope, sender.clone()).await {
        Ok(channel) => {
            joined.insert(scope, channel);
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

/// Sends the outbox of every scope that has one, joining scopes first, then
/// settled invitations, attachment chunks, and requests about resources.
async fn flush_all(
    context: &Context,
    client: &Client,
    joined: &mut Joined,
    sender: &Events,
) -> Result<(), SyncError> {
    let scopes = context.with(|engine| engine.scopes_with_outbox())?;
    for scope in scopes {
        if let Scope::Workspace(workspace) = scope {
            join_workspace(context, client, joined, sender, workspace).await;
        }
        flush_scope(context, client, joined, scope).await?;
    }
    flush_dismissals(context, client, joined).await?;
    upload_chunks(context, client, joined).await?;
    // Requests about resources follow the changes they describe.
    let requests = context.with(|engine| engine.pending_requests())?;
    for request in requests {
        let scope = Scope::Workspace(request.workspace);
        if context.with(|engine| engine.has_outbox(scope))? {
            continue;
        }
        let Some(channel) = joined.get(&scope) else {
            continue;
        };
        let Some(operation) = request.operation() else {
            context.with(|engine| engine.remove_request(request.id))?;
            continue;
        };
        // A fresh signature for every attempt: the server accepts each
        // request once, within minutes of its time (wire format, 8.8).
        let signed = context.with(|engine| {
            engine.sign_server_request(request.workspace, request.resource, operation, None, now())
        })?;
        match client
            .resource_request(channel, &request.event, &signed)
            .await?
        {
            // The state the request refers to is not stored yet; sent again
            // later.
            Err(reason) if reason == "pending" => continue,
            Err(reason) => {
                context.with(|engine| engine.remove_request(request.id))?;
                context.emit(SessionEvent::Rejected(format!(
                    "the server refused to {} a document ({reason})",
                    request.event
                )));
            }
            Ok(()) => {
                context.with(|engine| {
                    engine.remove_request(request.id)?;
                    if request.event == "purge" {
                        engine.record_audit(
                            request.workspace,
                            refmd_protocol::content::AuditOperation::Purge,
                            request.resource,
                            now(),
                        )?;
                        engine.forget_document(request.workspace, request.resource)?;
                    }
                    Ok(())
                })?;
                if request.event == "purge" {
                    context.changed(Changes {
                        workspaces: BTreeSet::from([request.workspace]),
                        ..Changes::default()
                    });
                }
            }
        }
    }
    Ok(())
}

async fn flush_scope(
    context: &Context,
    client: &Client,
    joined: &Joined,
    scope: Scope,
) -> Result<(), SyncError> {
    let Some(channel) = joined.get(&scope) else {
        return Ok(());
    };
    if let Scope::Workspace(workspace) = scope {
        let rebuilt = context.with(|engine| engine.rebuild_stale(workspace, now()))?;
        for result in rebuilt {
            if let crate::Rebuilt::Dropped(reason) = result {
                context.emit(SessionEvent::Rejected(reason));
            }
        }
    }
    let sent = client.flush(channel).await?;
    if let Some(Sent::Rejected(reason)) = sent.last() {
        if reason == CONFLICT {
            // Kept; built again after the entries that took its place arrive.
            return Ok(());
        }
        if !RETRYABLE.contains(&reason.as_str()) {
            // A change the server will never accept would block every later
            // one; it is dropped and reported.
            let engine = context.engine.borrow();
            if let Some(first) = outbox::pending(engine.store().connection(), scope)?.first() {
                outbox::remove(engine.store().connection(), first.id)?;
            }
        }
        context.emit(SessionEvent::Rejected(reason.clone()));
    }
    Ok(())
}

async fn handle(
    context: &Context,
    client: &Client,
    joined: &mut Joined,
    sender: &Events,
    scope: Scope,
    event: ScopeEvent,
) -> Result<(), SyncError> {
    match event {
        ScopeEvent::Ingested(mut changes) => {
            // Workspaces this browser lost are deleted; their channels are
            // left (storage, section 7).
            for workspace in &changes.removed {
                if let Some(channel) = joined.remove(&Scope::Workspace(*workspace)) {
                    let _ = client.leave(channel).await;
                }
            }
            let lost = matches!(scope, Scope::Workspace(workspace) if changes.removed.contains(&workspace));
            // Another device removed a device and sent this one new keys.
            if matches!(scope, Scope::Account(_))
                && (changes.account_messages || !changes.accounts.is_empty())
                && context.with(|engine| engine.receive_rotated_secrets())?
            {
                changes.accounts.insert(context.account);
            }
            // Keys for this account's devices with limited access, delivered
            // by a full device and taken by the limited one; it can check
            // them only once it has the workspace's records.
            if context.with(|engine| engine.receive_scoped_keys(&mut changes))? {
                changes.accounts.insert(context.account);
            }
            // A device with limited access given more workspaces joins them.
            if matches!(scope, Scope::Account(_)) && !changes.accounts.is_empty() {
                let scope_workspaces =
                    context.with(|engine| Ok(engine.scope_workspaces().unwrap_or_default()))?;
                for workspace in scope_workspaces {
                    join_workspace(context, client, joined, sender, workspace).await;
                }
            }
            let live_doc_only = matches!(scope, Scope::Workspace(_))
                && !lost
                && !changes.documents.is_empty()
                && changes.workspaces.is_empty()
                && changes.accounts.is_empty()
                && !changes.account_messages
                && changes.forks.is_empty();
            if live_doc_only {
                // Deliver live document edits to the UI immediately before
                // running background workspace maintenance.
                context.changed(changes.clone());
                if let Scope::Workspace(workspace) = scope {
                    context.with(|engine| engine.wrap_uncovered(workspace, now()))?;
                    if context.with(|engine| engine.has_outbox(scope))? {
                        flush_scope(context, client, joined, scope).await?;
                    }
                }
                return Ok(());
            }
            if let Scope::Workspace(workspace) = scope
                && !lost
            {
                changes.extend(fetch_missing_accounts(context, client, joined, workspace).await?);
                // A member's departure leaves a key replacement to the
                // remaining members.
                context.with(|engine| engine.replace_pending_keys(workspace, now()))?;
                // Members this browser added are told once they are members.
                context.with(|engine| engine.send_share_notifications(workspace, now()))?;
                // This account's name reaches a workspace it joined.
                context.with(|engine| engine.publish_display_name(workspace, now()))?;
                // Documents that others added to a folder this browser shared
                // are wrapped for its links.
                context.with(|engine| engine.wrap_uncovered(workspace, now()))?;
                // The audit key is recorded, replaced, and delivered.
                context.with(|engine| engine.maintain_audit(workspace, now()))?;
                // A change refused for a conflict can be built again now.
                if context.with(|engine| engine.has_outbox(scope))? {
                    flush_scope(context, client, joined, scope).await?;
                }
            }
            // New keys, or a device with limited access that another device
            // certified: this full device delivers their keys.
            if context.with(|engine| engine.deliver_scoped_keys(now()))? {
                flush_scope(context, client, joined, Scope::Account(context.account)).await?;
            }
            if matches!(scope, Scope::Account(_)) {
                enrollment_prompts(context, client, joined).await?;
            }
            context.changed(changes);
        }
        ScopeEvent::CaughtUp => {
            if let Scope::Workspace(workspace) = scope {
                let changes = refresh_principals(context, client, joined, workspace).await?;
                context.changed(changes);
            } else {
                enrollment_prompts(context, client, joined).await?;
            }
        }
        ScopeEvent::EnrollmentExpired => enrollment_prompts(context, client, joined).await?,
        ScopeEvent::DevicesOnline(full) => context.emit(SessionEvent::DevicesOnline(full)),
        ScopeEvent::Workspaces(list) => {
            for workspace in list {
                join_workspace(context, client, joined, sender, workspace).await;
            }
        }
        ScopeEvent::AccountRecords(mut changes) => {
            let workspaces: Vec<Id> = joined
                .keys()
                .filter_map(|scope| match scope {
                    Scope::Workspace(workspace) => Some(*workspace),
                    Scope::Account(_) => None,
                })
                .collect();
            for workspace in workspaces {
                changes.extend(context.with(|engine| engine.retry_pending(workspace))?);
            }
            context.changed(changes);
        }
        ScopeEvent::InvitationAccepted {
            email,
            account,
            workspace,
            invitation,
        } => {
            if let Some(invitation) =
                accepted_invitation(context, &email, account, workspace, invitation).await?
            {
                context.emit(SessionEvent::InvitationAccepted(invitation));
                flush_all(context, client, joined, sender).await?;
            }
            flush_dismissals(context, client, joined).await?;
        }
        ScopeEvent::InvitationsWaiting(count) => {
            if context.with(|engine| engine.set_waiting_invitations(count))? {
                context.changed(Changes {
                    account_messages: true,
                    ..Changes::default()
                });
            }
        }
        ScopeEvent::TrashState(marks) => {
            if let Scope::Workspace(workspace) = scope {
                let restored = context.with(|engine| engine.reconcile_trash(workspace, &marks))?;
                for (resource, by) in restored {
                    let (title, name) = context.with(|engine| {
                        let title = engine
                            .all_documents(workspace)?
                            .into_iter()
                            .find(|document| document.resource == resource)
                            .map(|document| document.title)
                            .unwrap_or_default();
                        let name = engine
                            .person_name(by)
                            .unwrap_or_else(|| format!("the account {}", encode_id(&by)));
                        Ok((title, name))
                    })?;
                    context.emit(SessionEvent::Warning(format!(
                        "The server marked “{title}” as in the trash without a signed change; \
                         this browser restored it. The server names {name} as having done it."
                    )));
                }
                flush_all(context, client, joined, sender).await?;
            }
        }
        ScopeEvent::Closed => {
            if let Scope::Workspace(workspace) = scope {
                if let Some(channel) = joined.remove(&scope) {
                    let _ = client.leave(channel).await;
                }
                context.changed(Changes {
                    workspaces: BTreeSet::from([workspace]),
                    ..Changes::default()
                });
            }
        }
    }
    Ok(())
}

/// Looks up the account of an email address for adding it to `workspace`,
/// and adds its log to the engine, which verifies it. Returns `None` if no
/// account has the address.
pub async fn verified_account(
    engine: &SharedEngine,
    email: &str,
    workspace: Id,
) -> Result<Option<Id>, String> {
    let Some((account, batch)) = http::lookup_account(email, workspace)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let mut engine = engine.borrow_mut();
    for stored in &batch.objects {
        if let Ok(refmd_protocol::sync::AnyObject::AccountRecord(record)) = stored.object.parse() {
            engine
                .add_account_record(account, &record)
                .map_err(|error| error.to_string())?;
        }
    }
    if engine.account_log(&account).is_none() {
        return Err(Error::Refused("account log").to_string());
    }
    Ok(Some(account))
}

/// Acts on an invitation whose address belongs to an account now: adds the
/// account with the signed role if this device may add members, or tells the
/// server the invitation is done (sync, section 11.3). Returns the added
/// invitation. The account the server names is trusted on first use (threat
/// model, N8); the invitation and its role are checked.
async fn accepted_invitation(
    context: &Context,
    email: &str,
    account: Id,
    workspace: Id,
    invitation: Option<refmd_protocol::sync::Invitation>,
) -> Result<Option<AcceptedInvitation>, SyncError> {
    use crate::invitations::InvitationAction;
    let Some(invitation) = invitation else {
        return Ok(None);
    };
    let action = context.with(|engine| {
        Ok(engine.invitation_action(workspace, email, account, &invitation, now()))
    })?;
    let role = match action {
        InvitationAction::Add { role } => role,
        InvitationAction::Done | InvitationAction::Drop => {
            context.with(|engine| engine.queue_dismissal(workspace, email))?;
            return Ok(None);
        }
        InvitationAction::Leave => return Ok(None),
    };
    let found = verified_account(&context.engine, email, workspace)
        .await
        .map_err(SyncError::Connection)?;
    if found != Some(account) {
        return Ok(None);
    }
    let invitation = AcceptedInvitation {
        email: email.trim().to_lowercase(),
        account,
        workspace,
    };
    // If another device added it first, or the state changed, the next report
    // of the invitation settles it.
    let added = context.with(|engine| engine.add_invited(&invitation, role, now()));
    Ok(added.ok().map(|()| invitation))
}

/// Uploads the chunks of new attachments, then sends their manifests.
async fn upload_chunks(
    context: &Context,
    client: &Client,
    joined: &Joined,
) -> Result<(), SyncError> {
    let chunks = context.with(|engine| engine.pending_chunks())?;
    if chunks.is_empty() {
        return Ok(());
    }
    let mut manifests = BTreeSet::new();
    for chunk in chunks {
        http::upload_chunk(chunk.workspace, chunk.attachment, chunk.index, &chunk.bytes).await?;
        context.with(|engine| {
            engine.chunk_uploaded(chunk.workspace, chunk.attachment, chunk.index, now())
        })?;
        manifests.insert(chunk.workspace);
    }
    for workspace in manifests {
        flush_scope(context, client, joined, Scope::Workspace(workspace)).await?;
    }
    Ok(())
}

/// Sends the dismissals of settled invitations on the account channel.
async fn flush_dismissals(
    context: &Context,
    client: &Client,
    joined: &Joined,
) -> Result<(), SyncError> {
    let Some(channel) = joined.get(&Scope::Account(context.account)) else {
        return Ok(());
    };
    let dismissals = context.with(|engine| engine.pending_dismissals())?;
    for (workspace, email) in dismissals {
        if client
            .dismiss_invitation(channel, &email, workspace)
            .await
            .is_ok()
        {
            context.with(|engine| engine.dismissed(workspace, &email))?;
        }
    }
    Ok(())
}

/// Requests the logs of accounts that a workspace's entries name and this
/// browser does not hold, then evaluates waiting objects again.
async fn fetch_missing_accounts(
    context: &Context,
    client: &Client,
    joined: &Joined,
    workspace: Id,
) -> Result<Changes, SyncError> {
    let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
        return Ok(Changes::default());
    };
    let missing = context.with(|engine| engine.missing_accounts(workspace))?;
    let mut changes = Changes::default();
    for account in missing {
        if let Ok(fetched) = client.request_account_records(channel, account, 0).await {
            changes.extend(fetched);
        }
    }
    changes.extend(context.with(|engine| engine.retry_pending(workspace))?);
    Ok(changes)
}

/// Brings the logs of a workspace's principals up to date after catching up,
/// since records added while this browser was away are not pushed again.
async fn refresh_principals(
    context: &Context,
    client: &Client,
    joined: &Joined,
    workspace: Id,
) -> Result<Changes, SyncError> {
    let mut changes = fetch_missing_accounts(context, client, joined, workspace).await?;
    let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
        return Ok(changes);
    };
    let counts = context.engine.borrow().principal_record_counts(workspace);
    for (account, count) in counts {
        if account == context.account {
            continue;
        }
        if let Ok(fetched) = client
            .request_account_records(channel, account, count)
            .await
        {
            changes.extend(fetched);
        }
    }
    changes.extend(context.with(|engine| engine.retry_pending(workspace))?);
    Ok(changes)
}
