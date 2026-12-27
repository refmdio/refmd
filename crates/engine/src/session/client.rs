//! The connection to the server on native targets (sync, sections 2 to 6).
//!
//! The client joins the channel of each scope with the engine's cursor,
//! ingests the objects the server pushes, and sends the outbox of the scope
//! in order, removing each submission once the server has replied to it.

use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use phoenix_channel_client::{ConnectionConfig, SocketStatus, SubscriptionEvent};
use phoenix_channel_runtime_native::{
    NativeChannel, NativeConnectionConfigLoader, NativeJoinPayloadLoader, NativeOptions,
    NativeSocket, NativeSocketStatusChanges, NativeTransportOptions,
};
use refmd_protocol::sync::ObjectBatch;
use refmd_protocol::wire::Id;
use serde_json::json;
use tokio::sync::{mpsc, watch};

pub use crate::channel_wire::{ClientError, ScopeEvent, Sent, topic, workspace_list};
use crate::channel_wire::{
    SCOPE_PUSH_EVENTS, binary, decode_scope_push, dismiss_invitation_on, fetch_resource_on,
    flush_channel, handle_join_rejection, json_payload, request_account_records_on,
    resource_request_on, scope_join_payload,
};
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
            let payload = scope_join_payload(scope, cursor, full, reset);
            async move { Ok(payload) }.boxed()
        });
        let channel = self
            .socket
            .channel_with_loader(topic(scope), loader)
            .await?;
        let mut objects = channel.subscribe("objects");
        let push_subs: Vec<(&'static str, _)> = SCOPE_PUSH_EVENTS
            .into_iter()
            .map(|name| (name, channel.subscribe(name)))
            .collect();
        let reply = match channel.join().await {
            Ok(reply) => reply,
            Err(error) => {
                if let phoenix_channel_runtime_native::NativeRuntimeError::Client(
                    phoenix_channel_client::ClientError::JoinRejected { response, .. },
                ) = &error
                {
                    let (event, err) = handle_join_rejection(scope, response, |ws, refusal| {
                        self.engine
                            .lock()
                            .ok()?
                            .take_in_refusal(ws, refusal, now_ms())
                            .ok()
                    });
                    if let Some(ev) = event {
                        let _ = events.send((scope, ev));
                    }
                    return Err(err);
                }
                return Err(ClientError::Forbidden);
            }
        };

        let (caught_up_sender, caught_up) = watch::channel(false);
        let engine = self.engine.clone();
        let sender = events.clone();
        tokio::spawn(async move {
            let mut caught_up_emitted = false;
            loop {
                let payload = match objects.next().await {
                    Ok(SubscriptionEvent::Message(payload)) => payload,
                    Ok(SubscriptionEvent::Disconnected | SubscriptionEvent::ChannelError(_)) => {
                        caught_up_emitted = false;
                        let _ = caught_up_sender.send(false);
                        let _ = sender.send((scope, ScopeEvent::Reconnecting));
                        continue;
                    }
                    Ok(SubscriptionEvent::ChannelClosed(_) | SubscriptionEvent::Lagged { .. })
                    | Err(phoenix_channel_runtime_native::NativeEventError::Lagged(_)) => {
                        let _ = caught_up_sender.send(false);
                        let _ = sender.send((scope, ScopeEvent::Closed));
                        break;
                    }
                    Err(phoenix_channel_runtime_native::NativeEventError::Closed) => break,
                };
                let Some(bytes) = binary(&payload) else {
                    continue;
                };
                // Objects of types this client does not know are skipped,
                // counted, and do not fail the batch.
                let Ok((batch, skipped)) = crate::engine::decode_batch(bytes) else {
                    continue;
                };
                let is_live_after_catchup = caught_up_emitted;
                let ingested = engine.lock().map_err(|_| ()).and_then(|mut engine| {
                    engine
                        .ingest_channel_batch(scope, &batch, &skipped, is_live_after_catchup)
                        .map(|(changes, _)| changes)
                        .map_err(|_| ())
                });
                match ingested {
                    Ok(changes) => {
                        let _ = sender.send((scope, ScopeEvent::Ingested(changes)));
                        if batch.caught_up && !caught_up_emitted {
                            caught_up_emitted = true;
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
        for (event_name, mut sub) in push_subs {
            let engine = self.engine.clone();
            let sender = events.clone();
            tokio::spawn(async move {
                while let Ok(event) = sub.next().await {
                    if let SubscriptionEvent::Message(payload) = event
                        && let Some(ev) = decode_scope_push(event_name, &payload, |batch| {
                            add_records(&engine, batch)
                        })
                    {
                        let _ = sender.send((scope, ev));
                    }
                }
            });
        }
        Ok(JoinedScope {
            scope,
            channel,
            caught_up,
            reply: json_payload(&reply).unwrap_or(serde_json::Value::Null),
        })
    }

    /// Sends the queued submissions of a joined scope in order.
    pub async fn flush(&self, joined: &JoinedScope) -> Result<Vec<Sent>, ClientError> {
        flush_channel(&joined.channel, joined.scope, |op| {
            let mut engine = self
                .engine
                .lock()
                .map_err(|_| Error::Internal("engine lock"))?;
            Ok(op(&mut engine)?)
        })
        .await
    }

    /// Requests the records of `account` from sequence number `from` on, on a
    /// joined workspace, and adds them to the engine (sync, section 4.3).
    pub async fn request_account_records(
        &self,
        joined: &JoinedScope,
        account: Id,
        from: u64,
    ) -> Result<Changes, ClientError> {
        request_account_records_on(&joined.channel, account, from, |op| {
            let mut engine = self
                .engine
                .lock()
                .map_err(|_| Error::Internal("engine lock"))?;
            Ok(op(&mut engine)?)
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
            let mut engine = self.engine.lock().map_err(|_| ClientError::Forbidden)?;
            Ok(op(&mut engine)?)
        })
        .await
    }

    /// Sends a request about a resource on a joined workspace, such as
    /// `trash` (sync, section 8.4); returns whether the server accepted it.
    pub async fn resource_request(
        &self,
        joined: &JoinedScope,
        event: &str,
        request: &refmd_protocol::sync::ServerRequest,
    ) -> Result<Result<(), String>, ClientError> {
        resource_request_on(&joined.channel, event, request).await
    }

    /// Stops the server from repeating an accepted invitation, on the account
    /// channel.
    pub async fn dismiss_invitation(
        &self,
        joined: &JoinedScope,
        email: &str,
        workspace: Id,
    ) -> Result<(), ClientError> {
        dismiss_invitation_on(&joined.channel, email, workspace).await
    }

    /// The presence topic of a document (sync, section 10), not yet joined.
    pub async fn presence_channel(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<NativeChannel, ClientError> {
        let topic = crate::channel_wire::resource_topic(workspace, resource);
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
