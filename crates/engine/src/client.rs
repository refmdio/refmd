//! The connection to the server on native targets (sync, sections 2 to 6).
//!
//! The client joins the channel of each scope with the engine's cursor,
//! ingests the objects the server pushes, and sends the outbox of the scope
//! in order, removing each submission once the server has replied to it.

use std::sync::{Arc, Mutex};

use futures::FutureExt;
use phoenix_channel_client::{ConnectionConfig, SubscriptionEvent};
use phoenix_channel_runtime::{Payload, ReplyStatus};
use phoenix_channel_runtime_native::{
    NativeChannel, NativeJoinPayloadLoader, NativeRuntimeError, NativeSocket,
};
use refmd_protocol::sync::ObjectBatch;
use refmd_protocol::wire::{decode, encode};
use serde_json::json;
use tokio::sync::watch;

use crate::{Engine, Error, Scope, outbox};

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

impl From<NativeRuntimeError> for ClientError {
    fn from(error: NativeRuntimeError) -> Self {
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
    /// Rejected with the server's reason; the submission stays in the outbox
    /// for the engine to evaluate again.
    Rejected(String),
}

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

    /// Joins the channel of `scope`, catching up from the engine's cursor on
    /// every join, and ingests the objects it receives.
    pub async fn join(&self, scope: Scope) -> Result<JoinedScope, ClientError> {
        let engine = self.engine.clone();
        let loader: NativeJoinPayloadLoader = Arc::new(move |_| {
            let cursor = engine
                .lock()
                .map(|engine| engine.cursor(scope).unwrap_or(0))
                .unwrap_or(0);
            async move { Ok(json!({ "after": cursor })) }.boxed()
        });
        let channel = self
            .socket
            .channel_with_loader(topic(scope), loader)
            .await?;
        let mut objects = channel.subscribe("objects");
        channel.join().await.map_err(|_| ClientError::Forbidden)?;

        let (caught_up_sender, caught_up) = watch::channel(false);
        let engine = self.engine.clone();
        tokio::spawn(async move {
            while let Ok(event) = objects.next().await {
                let SubscriptionEvent::Message(payload) = event else {
                    continue;
                };
                let Some(bytes) = binary(&payload) else {
                    continue;
                };
                let Ok(batch) = decode::<ObjectBatch>(bytes) else {
                    continue;
                };
                let ingested = engine
                    .lock()
                    .map(|mut engine| engine.ingest(scope, &batch).is_ok())
                    .unwrap_or(false);
                if ingested && batch.caught_up {
                    let _ = caught_up_sender.send(true);
                }
            }
        });
        Ok(JoinedScope {
            scope,
            channel,
            caught_up,
        })
    }

    /// Sends the queued submissions of a joined scope in order.
    pub async fn flush(&self, joined: &JoinedScope) -> Result<Vec<Sent>, ClientError> {
        let queued = {
            let engine = self
                .engine
                .lock()
                .map_err(|_| Error::Internal("engine lock"))?;
            outbox::pending(engine.store().connection(), joined.scope).map_err(Error::from)?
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
                    let engine = self
                        .engine
                        .lock()
                        .map_err(|_| Error::Internal("engine lock"))?;
                    outbox::remove(engine.store().connection(), item.id).map_err(Error::from)?;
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

    /// Disconnects and stops the connection's worker.
    pub async fn shutdown(self) -> Result<(), ClientError> {
        self.socket.shutdown().await?;
        Ok(())
    }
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
}

/// The channel topic of a scope.
pub fn topic(scope: Scope) -> String {
    let (prefix, id) = match scope {
        Scope::Account(id) => ("account", id),
        Scope::Workspace(id) => ("workspace", id),
    };
    format!("{prefix}:{}", base64url(&id.0))
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 2);
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, byte)| {
            acc | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..=chunk.len() {
            out.push(char::from(
                ALPHABET[(value >> (18 - 6 * index) & 0x3f) as usize],
            ));
        }
    }
    out
}

fn binary(payload: &Payload) -> Option<&[u8]> {
    match payload {
        Payload::Binary(bytes) => Some(bytes),
        _ => None,
    }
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
}
