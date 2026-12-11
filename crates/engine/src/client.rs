//! The connection to the server on native targets (sync, sections 2 to 6).
//!
//! The client joins the channel of each scope with the engine's cursor,
//! ingests the objects the server pushes, and sends the outbox of the scope
//! in order, removing each submission once the server has replied to it.

use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use phoenix_channel_client::{ConnectionConfig, SocketStatus, SubscriptionEvent};
use phoenix_channel_runtime::{Payload, ReplyStatus};
use phoenix_channel_runtime_native::{
    NativeChannel, NativeConnectionConfigLoader, NativeJoinPayloadLoader, NativeOptions,
    NativeSocket, NativeSocketStatusChanges, NativeTransportOptions,
};
use refmd_protocol::sync::ObjectBatch;
use refmd_protocol::wire::{Id, decode, encode};
use serde_json::json;
use tokio::sync::{mpsc, watch};

pub use crate::channel_wire::{ClientError, ScopeEvent, Sent, topic, workspace_list};
use crate::channel_wire::{base64url, binary, decode_id, json_payload, reply_binary};
use crate::{Changes, Engine, Error, Scope};

/// Obtains a fresh socket token for each connection attempt.
pub type TokenLoader = Arc<dyn Fn() -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// A connection to one server for one account.
pub struct Client {
    socket: NativeSocket,
    engine: Arc<Mutex<Engine>>,
}

/// A joined scope.
pub struct JoinedScope {
    pub scope: Scope,
    channel: NativeChannel,
    caught_up: watch::Receiver<bool>,
    reply: serde_json::Value,
}

impl Client {
    /// Connects to the socket at `url` (for example `wss://host/socket`) with
    /// a socket token.
    pub async fn connect(
        url: &str,
        token: &str,
        engine: Arc<Mutex<Engine>>,
    ) -> Result<Self, ClientError> {
        let socket = NativeSocket::spawn(url, ConnectionConfig::default().auth_token(token))?;
        socket.connect().await?;
        Ok(Self { socket, engine })
    }

    /// Connects to the socket at `url`, obtaining a socket token from
    /// `tokens` for every connection attempt, so that reconnections after the
    /// token expires succeed.
    pub async fn connect_with(
        url: &str,
        tokens: TokenLoader,
        tls: Option<Arc<rustls::ClientConfig>>,
        engine: Arc<Mutex<Engine>>,
    ) -> Result<Self, ClientError> {
        let loader: NativeConnectionConfigLoader = Arc::new(move |_| {
            let tokens = tokens.clone();
            async move {
                let token = tokens().await?;
                Ok(ConnectionConfig::default().auth_token(token))
            }
            .boxed()
        });
        let mut options = NativeOptions::default();
        if let Some(tls) = tls {
            options = options.transport(NativeTransportOptions::default().tls_config(tls));
        }
        let socket = NativeSocket::spawn_with_loader(url, loader, options)?;
        socket.connect().await?;
        Ok(Self { socket, engine })
    }

    /// The socket's status, which changes as it disconnects and reconnects.
    pub fn status_changes(&self) -> NativeSocketStatusChanges {
        self.socket.status_changes()
    }

    /// Whether the socket is connected now.
    pub fn connected(&self) -> bool {
        self.socket.status() == SocketStatus::Connected
    }

    /// Joins the channel of `scope`, catching up from the engine's cursor on
    /// every join, and ingests the objects it receives.
    pub async fn join(&self, scope: Scope) -> Result<JoinedScope, ClientError> {
        let (events, _) = mpsc::unbounded_channel();
        self.join_with_events(scope, events).await
    }

    /// Joins the channel of `scope` like [`Client::join`], and reports what
    /// happens in it on `events`.
    pub async fn join_with_events(
        &self,
        scope: Scope,
        events: mpsc::UnboundedSender<(Scope, ScopeEvent)>,
    ) -> Result<JoinedScope, ClientError> {
        let engine = self.engine.clone();
        let loader: NativeJoinPayloadLoader = Arc::new(move |_| {
            let (cursor, full, reset) = engine
                .lock()
                .map(|engine| {
                    (
                        engine.cursor(scope).unwrap_or(0),
                        engine.is_full_device().unwrap_or(false),
                        engine.account_reset(),
                    )
                })
                .unwrap_or((0, false, false));
            // The account channel counts the full devices connected, for a
            // device waiting to be added (sync, section 11.2); an account
            // that replaces the user's previous one says so until the user is
            // bound to it (section 11.1).
            let payload = match scope {
                Scope::Account(_) if reset => {
                    json!({ "after": cursor, "full": full, "reset": true })
                }
                Scope::Account(_) => json!({ "after": cursor, "full": full }),
                Scope::Workspace(_) => json!({ "after": cursor }),
            };
            async move { Ok(payload) }.boxed()
        });
        let channel = self
            .socket
            .channel_with_loader(topic(scope), loader)
            .await?;
        let mut objects = channel.subscribe("objects");
        let mut workspaces = channel.subscribe("workspaces");
        let mut records = channel.subscribe("account_records");
        let mut removed = channel.subscribe("removed");
        let mut invitations = channel.subscribe("invitation_accepted");
        let mut expired = channel.subscribe("enrollment_expired");
        let mut online = channel.subscribe("devices_online");
        let mut waiting = channel.subscribe("invitations_waiting");
        let mut trash = channel.subscribe("trash_state");
        let reply = match channel.join().await {
            Ok(reply) => reply,
            Err(error) => {
                // A former member's device is told of its removal, and
                // deletes the workspace once it verified it (sync, 4.1).
                if let (
                    Scope::Workspace(workspace),
                    phoenix_channel_runtime_native::NativeRuntimeError::Client(
                        phoenix_channel_client::ClientError::JoinRejected { response, .. },
                    ),
                ) = (scope, &error)
                    && let Some(refusal) = json_payload(response)
                    && let Ok(mut engine) = self.engine.lock()
                    && let Ok(changes) = engine.take_in_refusal(workspace, &refusal, now_ms())
                    && !changes.is_empty()
                {
                    let _ = events.send((scope, ScopeEvent::Ingested(changes)));
                }
                return Err(ClientError::Forbidden);
            }
        };

        let (caught_up_sender, caught_up) = watch::channel(false);
        let engine = self.engine.clone();
        let sender = events.clone();
        tokio::spawn(async move {
            while let Ok(event) = objects.next().await {
                let payload = match event {
                    SubscriptionEvent::Message(payload) => payload,
                    SubscriptionEvent::ChannelClosed(_) => {
                        let _ = sender.send((scope, ScopeEvent::Closed));
                        continue;
                    }
                    _ => continue,
                };
                let Some(bytes) = binary(&payload) else {
                    continue;
                };
                // Objects of types this client does not know are skipped,
                // counted, and do not fail the batch.
                let Ok((batch, _)) = crate::engine::decode_batch(bytes) else {
                    continue;
                };
                let ingested = engine.lock().map_err(|_| ()).and_then(|mut engine| {
                    engine
                        .ingest_bytes(scope, bytes)
                        .map(|(changes, _)| changes)
                        .map_err(|_| ())
                });
                match ingested {
                    Ok(changes) => {
                        let _ = sender.send((scope, ScopeEvent::Ingested(changes)));
                        if batch.caught_up {
                            let _ = caught_up_sender.send(true);
                            let _ = sender.send((scope, ScopeEvent::CaughtUp));
                        }
                    }
                    // The local store failed and kept nothing of the batch;
                    // later batches would leave a gap, so the scope is
                    // joined again from its cursor.
                    Err(()) => {
                        let _ = sender.send((scope, ScopeEvent::Closed));
                        break;
                    }
                }
            }
        });
        let sender = events.clone();
        tokio::spawn(async move {
            while let Ok(event) = workspaces.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(list) = json_payload(&payload).map(|value| workspace_list(&value))
                {
                    let _ = sender.send((scope, ScopeEvent::Workspaces(list)));
                }
            }
        });
        let engine = self.engine.clone();
        let sender = events.clone();
        tokio::spawn(async move {
            while let Ok(event) = records.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(batch) =
                        binary(&payload).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
                    && let Ok(changes) = add_records(&engine, &batch)
                {
                    let _ = sender.send((scope, ScopeEvent::AccountRecords(changes)));
                }
            }
        });
        let sender = events.clone();
        tokio::spawn(async move {
            while let Ok(event) = trash.next().await {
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
                    let _ = sender.send((scope, ScopeEvent::TrashState(marks)));
                }
            }
        });
        let sender = events.clone();
        tokio::spawn(async move {
            while let Ok(event) = expired.next().await {
                if let SubscriptionEvent::Message(_) = event {
                    let _ = sender.send((scope, ScopeEvent::EnrollmentExpired));
                }
            }
        });
        let sender = events.clone();
        tokio::spawn(async move {
            while let Ok(event) = online.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(full) =
                        json_payload(&payload).and_then(|value| value["full"].as_u64())
                {
                    let _ = sender.send((
                        scope,
                        ScopeEvent::DevicesOnline(u32::try_from(full).unwrap_or(u32::MAX)),
                    ));
                }
            }
        });
        let sender = events.clone();
        tokio::spawn(async move {
            while let Ok(event) = invitations.next().await {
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
                    let _ = sender.send((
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
        tokio::spawn(async move {
            while let Ok(event) = waiting.next().await {
                if let SubscriptionEvent::Message(payload) = event
                    && let Some(count) = json_payload(&payload)
                        .and_then(|value| value["count"].as_u64())
                        .and_then(|count| u32::try_from(count).ok())
                {
                    let _ = sender.send((scope, ScopeEvent::InvitationsWaiting(count)));
                }
            }
        });
        tokio::spawn(async move {
            while let Ok(event) = removed.next().await {
                if matches!(event, SubscriptionEvent::Message(_)) {
                    let _ = events.send((scope, ScopeEvent::Closed));
                }
            }
        });
        Ok(JoinedScope {
            scope,
            channel,
            caught_up,
            reply: json_payload(&reply).unwrap_or(serde_json::Value::Null),
        })
    }

    /// Sends the queued submissions of a joined scope in order.
    pub async fn flush(&self, joined: &JoinedScope) -> Result<Vec<Sent>, ClientError> {
        let queued = {
            let engine = self
                .engine
                .lock()
                .map_err(|_| Error::Internal("engine lock"))?;
            // Nothing waits that a fork holds back (forks.rs).
            engine.sendable(joined.scope)?
        };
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
                    let mut engine = self
                        .engine
                        .lock()
                        .map_err(|_| Error::Internal("engine lock"))?;
                    engine.acknowledge(&item, &positions)?;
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
    /// joined workspace, and adds them to the engine (sync, section 4.3).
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
                    .lock()
                    .map_err(|_| ClientError::Forbidden)?
                    .take_in_resource(workspace, &batch.objects)?,
            );
            match last {
                Some(last) if !batch.caught_up && last > after => after = last,
                _ => return Ok(changes),
            }
        }
    }

    /// Sends a request about a resource on a joined workspace, such as
    /// `trash` (sync, section 8.4); returns whether the server accepted it.
    pub async fn resource_request(
        &self,
        joined: &JoinedScope,
        event: &str,
        request: &refmd_protocol::sync::ServerRequest,
    ) -> Result<Result<(), String>, ClientError> {
        let reply = joined
            .channel
            .call(event, Payload::Binary(encode(request)))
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

    /// Stops the server from repeating an accepted invitation, on the account
    /// channel.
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
                Payload::Json(json!({ "email": email, "workspace": base64url(&workspace.0) })),
            )
            .await?;
        Ok(())
    }

    /// The presence topic of a document (sync, section 10), not yet joined.
    pub async fn presence_channel(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<NativeChannel, ClientError> {
        let topic = format!(
            "resource:{}:{}",
            base64url(&workspace.0),
            base64url(&resource.0)
        );
        Ok(self.socket.channel(topic, json!({})).await?)
    }

    /// Leaves the channel of a joined scope.
    pub async fn leave(&self, joined: JoinedScope) -> Result<(), ClientError> {
        joined.channel.leave().await?;
        Ok(())
    }

    /// Disconnects and stops the connection's worker.
    pub async fn shutdown(self) -> Result<(), ClientError> {
        self.socket.shutdown().await?;
        Ok(())
    }
}

/// Adds the account records of a batch to the engine.
fn add_records(engine: &Arc<Mutex<Engine>>, batch: &ObjectBatch) -> Result<Changes, Error> {
    let mut engine = engine.lock().map_err(|_| Error::Internal("engine lock"))?;
    crate::channel_wire::add_records(&mut engine, batch)
}

impl JoinedScope {
    /// Waits until the scope has caught up with the server.
    pub async fn caught_up(&mut self) {
        while !*self.caught_up.borrow() {
            if self.caught_up.changed().await.is_err() {
                return;
            }
        }
    }

    /// The server's reply to joining the scope.
    pub fn reply(&self) -> &serde_json::Value {
        &self.reply
    }

    /// The workspaces listed in the reply to joining an account channel.
    pub fn workspaces(&self) -> Vec<Id> {
        workspace_list(&self.reply)
    }
}

/// The time now, in milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use refmd_protocol::wire::Id;

    #[test]
    fn topics_use_unpadded_base64url() {
        let id = Id([0xfb; 16]);
        assert_eq!(topic(Scope::Account(id)), "account:-_v7-_v7-_v7-_v7-_v7-w");
        assert_eq!(
            topic(Scope::Workspace(Id([0; 16]))),
            "workspace:AAAAAAAAAAAAAAAAAAAAAA"
        );
    }

    #[test]
    fn reads_workspace_lists() {
        let value = json!({"workspaces": ["AAAAAAAAAAAAAAAAAAAAAA", "bad", 3]});
        assert_eq!(workspace_list(&value), vec![Id([0; 16])]);
        assert!(workspace_list(&serde_json::Value::Null).is_empty());
    }
}
