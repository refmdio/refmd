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
use phoenix_channel_runtime::{Payload, ReplyStatus};
use phoenix_channel_runtime_web::{WebConnector, WebTimer};
use refmd_protocol::sync::{AnyObject, ObjectBatch};
use refmd_protocol::wire::{Id, decode, encode};
use serde_json::json;
use wasm_bindgen_futures::spawn_local;

use super::messages::{decode_id, encode_id};
use crate::{Changes, Engine, Error, Scope};

/// A failure of the connection.
#[derive(Debug)]
pub enum ClientError {
    Connection(String),
    Engine(Error),
    /// The server refused to let this account join the scope.
    Forbidden,
}

impl core::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Connection(error) => write!(formatter, "connection: {error}"),
            Self::Engine(error) => write!(formatter, "{error}"),
            Self::Forbidden => formatter.write_str("forbidden"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<phoenix_channel_client::ClientError> for ClientError {
    fn from(error: phoenix_channel_client::ClientError) -> Self {
        Self::Connection(error.to_string())
    }
}

impl From<Error> for ClientError {
    fn from(error: Error) -> Self {
        Self::Engine(error)
    }
}

/// The outcome of sending one queued submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    /// Stored at these positions.
    Stored(Vec<u64>),
    /// Rejected with the server's reason; the submission stays queued.
    Rejected(String),
}

/// Something that happened in a joined scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeEvent {
    /// Objects were stored and evaluated.
    Ingested(Changes),
    /// The scope has caught up with the server.
    CaughtUp,
    /// The account's workspaces, from the account channel.
    Workspaces(Vec<Id>),
    /// Account log records of a workspace's principals were added.
    AccountRecords(Changes),
    /// The server closed the channel, for example after a removal.
    Closed,
    /// The resources the server holds as trashed, and who marked each.
    TrashState(Vec<(Id, Id)>),
    /// An invited address belongs to an account now (sync, section 11.3),
    /// with the signed invitation, which the client checks.
    InvitationAccepted {
        email: String,
        account: Id,
        workspace: Id,
        invitation: Option<refmd_protocol::sync::Invitation>,
    },
    /// A request to join the account expired.
    EnrollmentExpired,
    /// How many full devices of the account are connected.
    DevicesOnline(u32),
    /// How many invitations wait for this account to be added (sync, section
    /// 11.3).
    InvitationsWaiting(u32),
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
                Scope::Workspace(_) => json!({ "after": cursor }),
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
                    && let Ok(changes) = self.engine.borrow_mut().take_in_refusal(
                        workspace,
                        &refusal,
                        js_sys::Date::now() as u64,
                    )
                    && !changes.is_empty()
                {
                    let _ = events.unbounded_send((scope, ScopeEvent::Ingested(changes)));
                }
                return Err(ClientError::Forbidden);
            }
        };

        let engine = self.engine.clone();
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = objects.next().await {
                let payload = match event {
                    SubscriptionEvent::Message(payload) => payload,
                    SubscriptionEvent::ChannelClosed(_) => {
                        let _ = sender.unbounded_send((scope, ScopeEvent::Closed));
                        continue;
                    }
                    _ => continue,
                };
                // Objects of types this client does not know are skipped,
                // counted, and do not fail the batch.
                let Some(bytes) = binary(&payload) else {
                    continue;
                };
                let Ok((batch, _)) = crate::engine::decode_batch(bytes) else {
                    continue;
                };
                let ingested = engine
                    .borrow_mut()
                    .ingest_bytes(scope, bytes)
                    .map(|(changes, _)| changes);
                match ingested {
                    Ok(changes) => {
                        let _ = sender.unbounded_send((scope, ScopeEvent::Ingested(changes)));
                        if batch.caught_up {
                            let _ = sender.unbounded_send((scope, ScopeEvent::CaughtUp));
                        }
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
                    && let Some(value) = json_payload(&payload)
                {
                    let marks = value["trashed"]
                        .as_array()
                        .map(|marks| {
                            marks
                                .iter()
                                .filter_map(|mark| {
                                    Some((
                                        decode_id(mark["resource"].as_str()?)?,
                                        decode_id(mark["by"].as_str()?)?,
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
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
                    && let Some(full) =
                        json_payload(&payload).and_then(|value| value["full"].as_u64())
                {
                    let full = u32::try_from(full).unwrap_or(u32::MAX);
                    let _ = sender.unbounded_send((scope, ScopeEvent::DevicesOnline(full)));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = invitations.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(value) = json_payload(&payload)
                    && let (Some(email), Some(account), Some(workspace)) = (
                        value["email"].as_str(),
                        value["account"].as_str().and_then(decode_id),
                        value["workspace"].as_str().and_then(decode_id),
                    )
                {
                    let invitation = value["invitation"].as_str().and_then(|text| {
                        use base64ct::{Base64UrlUnpadded, Encoding};
                        decode(&Base64UrlUnpadded::decode_vec(text).ok()?).ok()
                    });
                    let _ = sender.unbounded_send((
                        scope,
                        ScopeEvent::InvitationAccepted {
                            email: email.to_owned(),
                            account,
                            workspace,
                            invitation,
                        },
                    ));
                }
            }
        });
        let sender = events.clone();
        spawn_local(async move {
            while let Some(event) = waiting.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(count) = json_payload(&payload)
                        .and_then(|value| value["count"].as_u64())
                        .and_then(|count| u32::try_from(count).ok())
                {
                    let _ = sender.unbounded_send((scope, ScopeEvent::InvitationsWaiting(count)));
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
        // Nothing waits that a fork holds back (forks.rs).
        let queued = self.engine.borrow().sendable(joined.scope)?;
        let mut results = Vec::new();
        for item in queued {
            let reply = joined
                .channel
                .call("submit", Payload::Binary(encode(&item.submission)))
                .await?;
            match reply.status {
                ReplyStatus::Ok => {
                    let positions = reply
                        .deserialize::<serde_json::Value>()
                        .ok()
                        .and_then(|value| value.get("positions").cloned())
                        .and_then(|value| serde_json::from_value::<Vec<u64>>(value).ok())
                        .unwrap_or_default();
                    self.engine.borrow_mut().acknowledge(&item, &positions)?;
                    results.push(Sent::Stored(positions));
                }
                ReplyStatus::Error => {
                    let reason = reply
                        .deserialize::<serde_json::Value>()
                        .ok()
                        .and_then(|value| {
                            value
                                .get("reason")
                                .and_then(|reason| reason.as_str().map(str::to_owned))
                        })
                        .unwrap_or_else(|| "invalid".to_owned());
                    results.push(Sent::Rejected(reason));
                    // Later submissions may depend on this one.
                    break;
                }
            }
        }
        Ok(results)
    }

    /// Requests the records of `account` from sequence number `from` on, on a
    /// joined workspace, and adds them to the engine (sync, section 4.2).
    pub async fn request_account_records(
        &self,
        joined: &JoinedScope,
        account: Id,
        from: u64,
    ) -> Result<Changes, ClientError> {
        let mut request = account.0.to_vec();
        request.extend_from_slice(&from.to_be_bytes());
        let reply = joined
            .channel
            .call("account_records", Payload::Binary(request))
            .await?;
        if reply.status != ReplyStatus::Ok {
            return Err(ClientError::Forbidden);
        }
        let Some(batch) =
            reply_binary(&reply.response).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
        else {
            return Ok(Changes::default());
        };
        Ok(add_records(&self.engine, &batch)?)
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
        let Scope::Workspace(workspace) = joined.scope else {
            return Ok(Changes::default());
        };
        let mut changes = Changes::default();
        let mut after = 0;
        loop {
            let request = refmd_protocol::sync::ResourceObjectsRequest { resource, after };
            let reply = joined
                .channel
                .call("resource", Payload::Binary(encode(&request)))
                .await?;
            if reply.status != ReplyStatus::Ok {
                return Err(ClientError::Forbidden);
            }
            let Some(batch) =
                reply_binary(&reply.response).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
            else {
                return Err(ClientError::Forbidden);
            };
            let last = batch.objects.iter().map(|stored| stored.position).max();
            changes.extend(
                self.engine
                    .borrow_mut()
                    .take_in_resource(workspace, &batch.objects)?,
            );
            match last {
                Some(last) if !batch.caught_up && last > after => after = last,
                _ => return Ok(changes),
            }
        }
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
        let reply = joined
            .channel
            .call(event.to_owned(), Payload::Binary(encode(request)))
            .await?;
        if reply.status == ReplyStatus::Ok {
            return Ok(Ok(()));
        }
        let reason = reply
            .deserialize::<serde_json::Value>()
            .ok()
            .and_then(|value| {
                value
                    .get("reason")
                    .and_then(|reason| reason.as_str().map(str::to_owned))
            })
            .unwrap_or_else(|| "invalid".to_owned());
        Ok(Err(reason))
    }

    /// Tells the server, on the joined account channel, that an accepted
    /// invitation is settled.
    pub async fn dismiss_invitation(
        &self,
        joined: &JoinedScope,
        email: &str,
        workspace: Id,
    ) -> Result<(), ClientError> {
        joined
            .channel
            .call(
                "dismiss_invitation",
                Payload::Json(json!({ "email": email, "workspace": encode_id(&workspace) })),
            )
            .await?;
        Ok(())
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
    let mut changes = Changes::default();
    for stored in &batch.objects {
        if let Ok(AnyObject::AccountRecord(record)) = stored.object.parse() {
            let account = record.tbs.account;
            let before = engine.account_log(&account).map(|log| log.sequence());
            engine.add_account_record(account, &record)?;
            if engine.account_log(&account).map(|log| log.sequence()) != before {
                changes.accounts.insert(account);
            }
        }
    }
    Ok(changes)
}

impl JoinedScope {
    /// The workspaces listed in the reply to joining an account channel.
    pub fn workspaces(&self) -> Vec<Id> {
        workspace_list(&self.reply)
    }
}

/// The workspaces of a `{"workspaces": [...]}` object.
fn workspace_list(value: &serde_json::Value) -> Vec<Id> {
    value["workspaces"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|item| item.as_str().and_then(decode_id))
                .collect()
        })
        .unwrap_or_default()
}

/// The channel topic of a scope.
pub fn topic(scope: Scope) -> String {
    match scope {
        Scope::Account(id) => format!("account:{}", encode_id(&id)),
        Scope::Workspace(id) => format!("workspace:{}", encode_id(&id)),
    }
}

fn binary(payload: &Payload) -> Option<&[u8]> {
    match payload {
        Payload::Binary(bytes) => Some(bytes),
        _ => None,
    }
}

fn reply_binary(payload: &Payload) -> Option<&[u8]> {
    match payload {
        Payload::Binary(bytes) => Some(bytes),
        Payload::Reply { response, .. } => reply_binary(response),
        Payload::Json(_) => None,
    }
}

fn json_payload(payload: &Payload) -> Option<serde_json::Value> {
    match payload {
        Payload::Json(value) => Some(value.clone()),
        Payload::Reply { response, .. } => json_payload(response),
        Payload::Binary(_) => None,
    }
}
