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
use wasm_bindgen_futures::spawn_local;

use super::channel::{
    Client, ClientError, JoinedScope, ScopeEvent, Sent, SharedEngine, TokenLoader,
};
use super::http::{self, TokenError};
use super::messages::Status;
use crate::{Changes, Error, Scope, outbox};

/// Delays between attempts to connect.
const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Rejection reasons after which the same submission may be accepted later
/// (sync, section 6).
const RETRYABLE: [&str; 2] = ["pending", "quota"];

/// Something the user interface may need to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Status(Status),
    /// The local state changed.
    Changed(Changes),
    /// The server rejected a local change with this reason.
    Rejected(String),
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
    wake: mpsc::UnboundedSender<()>,
    stop: mpsc::UnboundedSender<()>,
}

/// The loop's view of the session.
struct Context {
    engine: SharedEngine,
    account: Id,
    events: Rc<dyn Fn(SessionEvent)>,
}

/// Signals from the user interface.
struct Signals {
    wake: mpsc::UnboundedReceiver<()>,
    stop: mpsc::UnboundedReceiver<()>,
}

/// Why a connection ended.
enum Exit {
    Stopped,
    /// The account was bound to the user; a new socket token carries it.
    Reconnect,
}

impl WebSession {
    /// Starts synchronizing the account of `engine`, reporting what happens
    /// with `events`.
    pub fn start(engine: SharedEngine, account: Id, events: Rc<dyn Fn(SessionEvent)>) -> Self {
        let (wake, wake_receiver) = mpsc::unbounded();
        let (stop, stop_receiver) = mpsc::unbounded();
        let context = Context {
            engine: engine.clone(),
            account,
            events,
        };
        spawn_local(run(
            context,
            Signals {
                wake: wake_receiver,
                stop: stop_receiver,
            },
        ));
        Self {
            engine,
            account,
            wake,
            stop,
        }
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
        if !changes.is_empty() {
            self.emit(SessionEvent::Changed(changes));
        }
    }
}

async fn run(context: Context, mut signals: Signals) {
    let mut attempt = 0usize;
    loop {
        context.status(Status::Connecting);
        match connection(&context, &mut signals).await {
            Ok(Exit::Stopped) => return,
            Ok(Exit::Reconnect) => {
                attempt = 0;
            }
            Err(SyncError::SignedOut) => {
                context.status(Status::SignedOut);
                let _ = signals.stop.next().await;
                return;
            }
            Err(error) => {
                context.status(Status::Offline {
                    reason: error.to_string(),
                });
                let delay = RETRY_DELAYS[attempt.min(RETRY_DELAYS.len() - 1)];
                attempt += 1;
                futures::select! {
                    _ = signals.stop.next() => return,
                    _ = signals.wake.next() => {}
                    () = gloo_timers::future::sleep(delay).fuse() => {}
                }
            }
        }
    }
}

/// One connection: joins the account and its workspaces, then sends local
/// changes and processes what the server pushes until the session stops.
async fn connection(context: &Context, signals: &mut Signals) -> Result<Exit, SyncError> {
    let first = http::socket_token().await?;
    let bound = first.account;
    if bound.is_some_and(|account| account != context.account) {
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
    let result = joined_loop(context, signals, &client, bound.is_none()).await;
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
    let mut joined: BTreeMap<Scope, JoinedScope> = BTreeMap::new();
    let account = Scope::Account(context.account);
    let account_channel = client.join(account, sender.clone()).await?;
    let listed = account_channel.workspaces();
    joined.insert(account, account_channel);
    flush_scope(context, client, &joined, account).await?;
    if claiming {
        // The first stored submission binds the account to the user; only a
        // socket token issued after that carries it.
        let sent = !context.engine.borrow().has_outbox(account)?;
        return if sent {
            Ok(Exit::Reconnect)
        } else {
            Err(SyncError::Connection(
                "the server did not accept the new account".into(),
            ))
        };
    }
    context.status(Status::Online);

    let mut workspaces: BTreeSet<Id> = listed.into_iter().collect();
    workspaces.extend(context.engine.borrow().known_workspaces()?);
    for workspace in workspaces {
        join_workspace(context, client, &mut joined, &sender, workspace).await;
    }
    flush_all(context, client, &mut joined, &sender).await?;

    let mut status = client.status_changes();
    let mut was_connected = true;
    loop {
        futures::select! {
            _ = signals.stop.next() => return Ok(Exit::Stopped),
            _ = signals.wake.next() => {
                flush_all(context, client, &mut joined, &sender).await?;
            }
            event = events.next() => {
                let Some((scope, event)) = event else {
                    return Err(SyncError::Connection("the connection closed".into()));
                };
                handle(context, client, &mut joined, &sender, scope, event).await?;
            }
            now = status.changed().fuse() => {
                match now {
                    None | Some(SocketStatus::Closed) => {
                        return Err(SyncError::Connection("the connection closed".into()));
                    }
                    Some(SocketStatus::Connected) if !was_connected => {
                        was_connected = true;
                        context.status(Status::Online);
                        flush_all(context, client, &mut joined, &sender).await?;
                    }
                    Some(SocketStatus::Connected) => {}
                    Some(_) => {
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

async fn join_workspace(
    context: &Context,
    client: &Client,
    joined: &mut BTreeMap<Scope, JoinedScope>,
    sender: &mpsc::UnboundedSender<(Scope, ScopeEvent)>,
    workspace: Id,
) {
    let scope = Scope::Workspace(workspace);
    if joined.contains_key(&scope) {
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

/// Sends the outbox of every scope that has one, joining scopes first.
async fn flush_all(
    context: &Context,
    client: &Client,
    joined: &mut BTreeMap<Scope, JoinedScope>,
    sender: &mpsc::UnboundedSender<(Scope, ScopeEvent)>,
) -> Result<(), SyncError> {
    let scopes = context.engine.borrow().scopes_with_outbox()?;
    for scope in scopes {
        if let Scope::Workspace(workspace) = scope {
            join_workspace(context, client, joined, sender, workspace).await;
        }
        flush_scope(context, client, joined, scope).await?;
    }
    Ok(())
}

async fn flush_scope(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
    scope: Scope,
) -> Result<(), SyncError> {
    let Some(channel) = joined.get(&scope) else {
        return Ok(());
    };
    let sent = client.flush(channel).await?;
    if let Some(Sent::Rejected(reason)) = sent.last() {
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
    joined: &mut BTreeMap<Scope, JoinedScope>,
    sender: &mpsc::UnboundedSender<(Scope, ScopeEvent)>,
    scope: Scope,
    event: ScopeEvent,
) -> Result<(), SyncError> {
    match event {
        ScopeEvent::Ingested(mut changes) => {
            if let Scope::Workspace(workspace) = scope {
                changes.extend(fetch_missing_accounts(context, client, joined, workspace).await?);
            }
            context.changed(changes);
        }
        ScopeEvent::CaughtUp => {
            if let Scope::Workspace(workspace) = scope {
                let changes = refresh_principals(context, client, joined, workspace).await?;
                context.changed(changes);
            }
        }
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
                changes.extend(context.engine.borrow_mut().retry_pending(workspace)?);
            }
            context.changed(changes);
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

/// Requests the logs of accounts that a workspace's entries name and this
/// browser does not hold, then evaluates waiting objects again.
async fn fetch_missing_accounts(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
    workspace: Id,
) -> Result<Changes, SyncError> {
    let Some(channel) = joined.get(&Scope::Workspace(workspace)) else {
        return Ok(Changes::default());
    };
    let missing = context.engine.borrow().missing_accounts(workspace)?;
    let mut changes = Changes::default();
    for account in missing {
        if let Ok(fetched) = client.request_account_records(channel, account, 0).await {
            changes.extend(fetched);
        }
    }
    changes.extend(context.engine.borrow_mut().retry_pending(workspace)?);
    Ok(changes)
}

/// Brings the logs of a workspace's principals up to date after catching up.
async fn refresh_principals(
    context: &Context,
    client: &Client,
    joined: &BTreeMap<Scope, JoinedScope>,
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
    changes.extend(context.engine.borrow_mut().retry_pending(workspace)?);
    Ok(changes)
}
