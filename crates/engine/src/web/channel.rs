//! The connection to the server from the web client's worker (sync, sections
//! 2 to 6). It behaves like the native client: it joins the channel of each
//! scope with the engine's cursor, ingests the objects the server pushes, and
//! sends the outbox of a scope in order.

use std::cell::RefCell;
use std::rc::Rc;

use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use phoenix_channel_client::{
    Channel, ConnectionConfig, Endpoint, Options, Socket, SocketStatus, SocketStatusChanges,
    SubscriptionEvent,
};
use phoenix_channel_runtime_web::{WebConnector, WebTimer};
use refmd_protocol::sync::ObjectBatch;
use refmd_protocol::wire::{Id, decode};
use serde_json::json;
use wasm_bindgen_futures::spawn_local;

pub use crate::channel_wire::{ClientError, ScopeEvent, Sent, topic};
use crate::channel_wire::{
    binary, dismiss_invitation_on, fetch_resource_on, flush_channel, json_payload,
    parse_devices_online, parse_federated_invite_received, parse_invitation_accepted,
    parse_invitations_waiting, parse_trash_state, request_account_records_on, resource_request_on,
    workspace_list,
};
use crate::{Changes, Engine, Error, Scope};

/// Yields to the browser worker macrotask queue once the current slice has run
/// for at least [`MACROTASK_BUDGET_MS`], avoiding Chromium's 4 ms clamp on
/// nested `setTimeout(0)` timers during burst WebSocket ingestion while keeping
/// BroadcastChannel handshakes, `"shutdown"`, and UI RPCs responsive.
pub(super) struct MacrotaskYielder {
    last_yield_ms: f64,
}

const MACROTASK_BUDGET_MS: f64 = 8.0;

impl MacrotaskYielder {
    pub(super) fn new() -> Self {
        Self {
            last_yield_ms: js_sys::Date::now(),
        }
    }

    pub(super) async fn maybe_yield(&mut self) {
        let now = js_sys::Date::now();
        if now < self.last_yield_ms {
            self.last_yield_ms = now;
        }
        if now - self.last_yield_ms >= MACROTASK_BUDGET_MS {
            gloo_timers::future::TimeoutFuture::new(0).await;
            self.last_yield_ms = js_sys::Date::now();
        }
    }
}

/// Obtains a fresh socket token for each connection attempt.
pub type TokenLoader = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String, String>>>;

/// The engine shared by the worker's tasks.
pub type SharedEngine = Rc<RefCell<Engine>>;

/// A connection to the server for one account.
pub struct Client {
    socket: Socket,
    engine: SharedEngine,
}

/// A joined scope.
pub struct JoinedScope {
    pub scope: Scope,
    channel: Channel,
    reply: serde_json::Value,
}

impl Client {
    /// Connects to the socket at `url`, obtaining a socket token from
    /// `tokens` for every connection attempt.
    pub async fn connect(
        url: &str,
        tokens: TokenLoader,
        engine: SharedEngine,
    ) -> Result<Self, ClientError> {
        let endpoint = Endpoint::new(url)
            .map_err(|error| ClientError::Connection(error.to_string()))?
            .connection_config_loader(Rc::new(move |_| {
                let tokens = tokens.clone();
                Box::pin(async move { Ok(ConnectionConfig::default().auth_token(tokens().await?)) })
            }));
        // The server accepts only WebSocket connections, which carry binary
        // frames.
        let connector = WebConnector::from_endpoint(endpoint);
        let (socket, driver) = Socket::new(connector, WebTimer, Options::default());
        spawn_local(driver);
        socket.connect().await?;
        Ok(Self { socket, engine })
    }

    /// The socket, for the topics the client does not manage itself.
    pub fn socket(&self) -> &Socket {
        &self.socket
    }

    /// The socket's status, which changes as it disconnects and reconnects.
    pub fn status_changes(&self) -> SocketStatusChanges {
        self.socket.status_changes()
    }

    /// Whether the socket is connected now.
    pub fn connected(&self) -> bool {
        self.socket.status() == SocketStatus::Connected
    }

    /// Joins the channel of `scope`, catching up from the engine's cursor on
    /// every join, ingests the objects it receives, and reports what happens
    /// on `events`.
    pub async fn join(
        &self,
        scope: Scope,
        events: mpsc::UnboundedSender<(Scope, ScopeEvent)>,
    ) -> Result<JoinedScope, ClientError> {
        let engine = self.engine.clone();
        let loader: phoenix_channel_client::JoinPayloadLoader = Rc::new(move |_| {
            let engine = engine.borrow();
            let cursor = engine.cursor(scope).unwrap_or(0);
            // The account channel counts the full devices connected, for a
            // device waiting to be added (sync, section 11.2).
            // An account that replaces the user's previous one says so until
            // the user is bound to it (section 11.1).
            let payload = match scope {
                Scope::Account(_) if engine.account_reset() => json!({
                    "after": cursor,
                    "full": engine.is_full_device().unwrap_or(false),
                    "reset": true,
                }),
                Scope::Account(_) => json!({
                    "after": cursor,
                    "full": engine.is_full_device().unwrap_or(false),
                }),
                Scope::Workspace(_) => json!({
                    "after": cursor,
                    "capabilities": crate::channel_wire::CLIENT_CAPABILITIES,
                }),
            };
            Box::pin(async move { Ok(payload) })
        });
        let channel = self.socket.channel(topic(scope), loader)?;
        let mut objects = channel.subscribe("objects")?;
        let mut workspaces = channel.subscribe("workspaces")?;
        let mut records = channel.subscribe("account_records")?;
        let mut removed = channel.subscribe("removed")?;
        let mut invitations = channel.subscribe("invitation_accepted")?;
        let mut expired = channel.subscribe("enrollment_expired")?;
        let mut online = channel.subscribe("devices_online")?;
        let mut waiting = channel.subscribe("invitations_waiting")?;
        let mut federated_invites = channel.subscribe("federated_invite_received")?;
        let mut trash = channel.subscribe("trash_state")?;
        let reply = match channel.join().await {
            Ok(reply) => reply,
            Err(error) => {
                // A former member's browser is told of its removal, and
                // deletes the workspace once it verified it (sync, 4.1).
                if let (
                    Scope::Workspace(workspace),
                    phoenix_channel_client::ClientError::JoinRejected { response, .. },
                ) = (scope, &error)
                    && let Some(refusal) = json_payload(response)
                {
                    if refusal["reason"].as_str() == Some("upgrade_required") {
                        return Err(ClientError::UpgradeRequired);
                    }
                    if let Ok(changes) = self.engine.borrow_mut().take_in_refusal(
                        workspace,
                        &refusal,
                        js_sys::Date::now() as u64,
                    ) && !changes.is_empty()
                    {
                        let _ = events.unbounded_send((scope, ScopeEvent::Ingested(changes)));
                    }
                }
                return Err(ClientError::Forbidden);
            }
        };

        let engine = self.engine.clone();
        let sender = events.clone();
        spawn_local(async move {
            let mut caught_up_emitted = false;
            let mut yielder = MacrotaskYielder::new();
            while let Some(event) = objects.next().await {
                let payload = match event {
                    SubscriptionEvent::Message(payload) => payload,
                    SubscriptionEvent::Disconnected | SubscriptionEvent::ChannelError(_) => {
                        caught_up_emitted = false;
                        let _ = sender.unbounded_send((scope, ScopeEvent::Reconnecting));
                        continue;
                    }
                    SubscriptionEvent::ChannelClosed(_) | SubscriptionEvent::Lagged { .. } => {
                        let _ = sender.unbounded_send((scope, ScopeEvent::Closed));
                        break;
                    }
                };
                // Objects of types this client does not know are skipped,
                // counted, and do not fail the batch.
                let Some(bytes) = binary(&payload) else {
                    continue;
                };
                let Ok((batch, skipped)) = crate::engine::decode_batch(bytes) else {
                    continue;
                };
                let is_live_after_catchup = caught_up_emitted;
                let ingested = engine
                    .borrow_mut()
                    .ingest_channel_batch(scope, &batch, &skipped, is_live_after_catchup)
                    .map(|(changes, _)| changes);
                match ingested {
                    Ok(changes) => {
                        let _ = sender.unbounded_send((scope, ScopeEvent::Ingested(changes)));
                        if batch.caught_up && !caught_up_emitted {
                            caught_up_emitted = true;
                            let _ = sender.unbounded_send((scope, ScopeEvent::CaughtUp));
                        }
                        // Yield to the worker macrotask queue once the time budget
                        // is spent so back-to-back catch-up or live WebSocket frames
                        // never starve BroadcastChannel handshakes, `"shutdown"`, or
                        // UI RPCs.
                        yielder.maybe_yield().await;
                    }
                    // The local store failed and kept nothing of the batch;
                    // later batches would leave a gap, so the scope is
                    // joined again from its cursor.
                    Err(_) => {
                        let _ = sender.unbounded_send((scope, ScopeEvent::Closed));
                        break;
                    }
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = workspaces.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(list) = json_payload(&payload).map(|value| workspace_list(&value))
                {
                    let _ = sender.unbounded_send((scope, ScopeEvent::Workspaces(list)));
                }
            }
        });
        let engine = self.engine.clone();
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = records.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(batch) =
                        binary(&payload).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
                    && let Ok(changes) = add_records(&engine, &batch)
                {
                    let _ = sender.unbounded_send((scope, ScopeEvent::AccountRecords(changes)));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = trash.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(marks) = parse_trash_state(&payload)
                {
                    let _ = sender.unbounded_send((scope, ScopeEvent::TrashState(marks)));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = expired.next().await {
                if let SubscriptionEvent::Message(_) = event {
                    let _ = sender.unbounded_send((scope, ScopeEvent::EnrollmentExpired));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = online.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(full) = parse_devices_online(&payload)
                {
                    let _ = sender.unbounded_send((scope, ScopeEvent::DevicesOnline(full)));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = invitations.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(accepted) = parse_invitation_accepted(&payload)
                {
                    let _ = sender.unbounded_send((scope, accepted));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = waiting.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(count) = parse_invitations_waiting(&payload)
                {
                    let _ = sender.unbounded_send((scope, ScopeEvent::InvitationsWaiting(count)));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = federated_invites.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(workspace) = parse_federated_invite_received(&payload)
                {
                    let _ = sender
                        .unbounded_send((scope, ScopeEvent::FederatedInviteReceived(workspace)));
                }
            }
        });
        spawn_local(async move {
            while let Some(event) = removed.next().await {
                if matches!(event, SubscriptionEvent::Message(_)) {
                    let _ = events.unbounded_send((scope, ScopeEvent::Closed));
                }
            }
        });
        Ok(JoinedScope {
            scope,
            channel,
            reply: json_payload(&reply).unwrap_or(serde_json::Value::Null),
        })
    }

    /// Sends the queued submissions of a joined scope in order.
    pub async fn flush(&self, joined: &JoinedScope) -> Result<Vec<Sent>, ClientError> {
        flush_channel(&joined.channel, joined.scope, |op| {
            Ok(op(&mut self.engine.borrow_mut())?)
        })
        .await
    }

    /// Requests the records of `account` from sequence number `from` on, on a
    /// joined workspace, and adds them to the engine (sync, section 4.2).
    pub async fn request_account_records(
        &self,
        joined: &JoinedScope,
        account: Id,
        from: u64,
    ) -> Result<Changes, ClientError> {
        request_account_records_on(&joined.channel, account, from, |op| {
            Ok(op(&mut self.engine.borrow_mut())?)
        })
        .await
    }

    /// Fetches the stored objects of one resource of a joined workspace, a
    /// page at a time (sync, section 4.3), and takes them in without moving
    /// the scope's cursor, so that a document opens before the catch-up
    /// reaches it.
    pub async fn fetch_resource(
        &self,
        joined: &JoinedScope,
        resource: Id,
    ) -> Result<Changes, ClientError> {
        fetch_resource_on(&joined.channel, joined.scope, resource, |op| {
            Ok(op(&mut self.engine.borrow_mut())?)
        })
        .await
    }

    /// Sends a signed request about a resource, such as `trash`, `restore`,
    /// or `purge`, on a joined workspace. Returns the server's reason if it
    /// refused.
    pub async fn resource_request(
        &self,
        joined: &JoinedScope,
        event: &str,
        request: &refmd_protocol::sync::ServerRequest,
    ) -> Result<Result<(), String>, ClientError> {
        resource_request_on(&joined.channel, event, request).await
    }

    /// Tells the server, on the joined account channel, that an accepted
    /// invitation is settled.
    pub async fn dismiss_invitation(
        &self,
        joined: &JoinedScope,
        email: &str,
        workspace: Id,
    ) -> Result<(), ClientError> {
        dismiss_invitation_on(&joined.channel, email, workspace).await
    }

    /// Leaves the channel of a joined scope.
    pub async fn leave(&self, joined: JoinedScope) -> Result<(), ClientError> {
        joined.channel.leave().await?;
        Ok(())
    }

    /// Disconnects and stops the connection's driver.
    pub async fn shutdown(self) -> Result<(), ClientError> {
        self.socket.shutdown().await?;
        Ok(())
    }
}

/// Adds the account records of a batch to the engine.
fn add_records(engine: &SharedEngine, batch: &ObjectBatch) -> Result<Changes, Error> {
    let mut engine = engine.borrow_mut();
    crate::channel_wire::add_records(&mut engine, batch)
}

impl JoinedScope {
    /// The workspaces listed in the reply to joining an account channel.
    pub fn workspaces(&self) -> Vec<Id> {
        workspace_list(&self.reply)
    }
}
