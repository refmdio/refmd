//! The web client's session as the guest of a share link (sync, section 9):
//! it connects to the guest socket with the guest token, joins the link's
//! channel from the stored cursor, verifies and stores what it delivers,
//! fetches the account logs of the workspace's principals, and sends the
//! guest's queued changes.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::{FutureExt, StreamExt};
use phoenix_channel_client::{
    Channel, ConnectionConfig, Endpoint, Options, Socket, SocketStatus, SubscriptionEvent,
    static_connection_config,
};
use phoenix_channel_runtime::{Payload, ReplyStatus};
use phoenix_channel_runtime_web::{WebConnector, WebTimer};
use refmd_protocol::sync::{AnyObject, ObjectBatch};
use refmd_protocol::wire::{Id, decode, encode};
use serde_json::json;
use wasm_bindgen_futures::spawn_local;

use super::http;
use super::messages::{Status, encode_id};
use super::presence::WebPresence;
use super::session::SessionEvent;
use crate::guest::GuestEngine;
use crate::{Changes, Error, Scope, outbox};

/// The guest engine shared by the worker's tasks.
pub type SharedGuest = Rc<RefCell<GuestEngine>>;

const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// Rejection reasons after which the same submission may be accepted later.
const RETRYABLE: [&str; 3] = ["pending", "quota", "rate_limited"];

/// The open session of a guest.
pub struct GuestSession {
    engine: SharedGuest,
    presence: Rc<WebPresence>,
    wake: mpsc::UnboundedSender<()>,
    stop: mpsc::UnboundedSender<()>,
}

struct Context {
    engine: SharedGuest,
    events: Rc<dyn Fn(SessionEvent)>,
    presence: Rc<WebPresence>,
}

struct Signals {
    wake: mpsc::UnboundedReceiver<()>,
    stop: mpsc::UnboundedReceiver<()>,
}

enum Exit {
    Stopped,
    /// The link was revoked; nothing more arrives.
    Revoked,
}

/// What arrives on the link channel.
enum Event {
    Objects(ObjectBatch),
    Removed,
}

impl GuestSession {
    pub fn start(engine: SharedGuest, events: Rc<dyn Fn(SessionEvent)>) -> Self {
        let (wake, wake_receiver) = mpsc::unbounded();
        let (stop, stop_receiver) = mpsc::unbounded();
        let presence = Rc::new(WebPresence::default());
        spawn_local(run(
            Context {
                engine: engine.clone(),
                events,
                presence: presence.clone(),
            },
            Signals {
                wake: wake_receiver,
                stop: stop_receiver,
            },
        ));
        Self {
            engine,
            presence,
            wake,
            stop,
        }
    }

    /// The presence of the documents the page has open.
    pub fn presence(&self) -> &WebPresence {
        &self.presence
    }

    pub fn engine(&self) -> &SharedGuest {
        &self.engine
    }

    /// Tells the session that changes wait to be sent.
    pub fn changed(&self) {
        let _ = self.wake.unbounded_send(());
    }

    pub fn stop(&self) {
        let _ = self.stop.unbounded_send(());
    }
}

impl Drop for GuestSession {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Context {
    fn emit(&self, event: SessionEvent) {
        (self.events)(event);
    }

    fn changed(&self, changes: Changes) {
        if !changes.is_empty() {
            self.emit(SessionEvent::Changed(changes));
        }
    }

    fn with<T>(
        &self,
        body: impl FnOnce(&mut GuestEngine) -> Result<T, Error>,
    ) -> Result<T, String> {
        body(&mut self.engine.borrow_mut()).map_err(|error| error.to_string())
    }
}

/// Registers the guest's certificate, or registers it again for a new guest
/// token with a renewal signed by the guest's key. A first registration
/// ignores the renewal.
pub async fn register(engine: &SharedGuest) -> Result<(), String> {
    let (workspace, link, token, certificate, renewal) = {
        let engine = engine.borrow();
        (
            engine.workspace(),
            engine.link(),
            *engine.access_token(),
            engine.certificate_bytes(),
            engine
                .renewal(super::session::now())
                .map_err(|error| error.to_string())?,
        )
    };
    let token = http::register_guest(workspace, link, &token, &certificate, &renewal).await?;
    engine
        .borrow()
        .set_token(&token)
        .map_err(|error| error.to_string())
}

async fn run(context: Context, mut signals: Signals) {
    let mut attempt = 0usize;
    loop {
        context.emit(SessionEvent::Status(Status::Connecting));
        // A failed connection may be due to an expired token; the next
        // attempt registers again first.
        match connection(&context, &mut signals, attempt > 0).await {
            Ok(Exit::Stopped) => return,
            Ok(Exit::Revoked) => {
                context.emit(SessionEvent::Status(Status::Offline {
                    reason: "This link was turned off.".into(),
                }));
                let _ = signals.stop.next().await;
                return;
            }
            Err(reason) => {
                context.emit(SessionEvent::Status(Status::Offline { reason }));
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

async fn connection(
    context: &Context,
    signals: &mut Signals,
    refresh: bool,
) -> Result<Exit, String> {
    if context.engine.borrow().revoked() {
        return Ok(Exit::Revoked);
    }
    if refresh || context.with(|engine| engine.token())?.is_none() {
        register(&context.engine).await?;
    }
    let token = context
        .with(|engine| engine.token())?
        .ok_or("the guest has no token")?;
    let endpoint = Endpoint::new(http::guest_socket_url()?)
        .map_err(|error| error.to_string())?
        .connection_config_loader(static_connection_config(
            ConnectionConfig::default().auth_token(token.as_str()),
        ));
    let (socket, driver) = Socket::new(
        WebConnector::from_endpoint(endpoint),
        WebTimer,
        Options::default(),
    );
    spawn_local(driver);
    socket.connect().await.map_err(|error| error.to_string())?;
    let result = joined(context, signals, &socket).await;
    let _ = socket.shutdown().await;
    result
}

async fn joined(context: &Context, signals: &mut Signals, socket: &Socket) -> Result<Exit, String> {
    let (workspace, link) = {
        let engine = context.engine.borrow();
        (engine.workspace(), engine.link())
    };
    let engine = context.engine.clone();
    let loader: phoenix_channel_client::JoinPayloadLoader = Rc::new(move |_| {
        let cursor = engine.borrow().cursor().unwrap_or(0);
        Box::pin(async move {
            Ok(json!({
                "after": cursor,
                "capabilities": crate::channel_wire::CLIENT_CAPABILITIES,
            }))
        })
    });
    let topic = format!("link:{}:{}", encode_id(&workspace), encode_id(&link));
    let channel = socket
        .channel(topic, loader)
        .map_err(|error| error.to_string())?;
    let mut objects = channel
        .subscribe("objects")
        .map_err(|error| error.to_string())?;
    let mut removed = channel
        .subscribe("removed")
        .map_err(|error| error.to_string())?;
    channel
        .join()
        .await
        .map_err(|_| "This link can't be opened now.".to_owned())?;
    let (sender, mut events) = mpsc::unbounded();
    let objects_sender = sender.clone();
    spawn_local(async move {
        while let Some(event) = objects.next().await {
            match event {
                SubscriptionEvent::Message(Payload::Binary(bytes)) => {
                    if let Ok(batch) = decode::<ObjectBatch>(&bytes) {
                        let _ = objects_sender.unbounded_send(Event::Objects(batch));
                    }
                }
                SubscriptionEvent::ChannelClosed(_) => {
                    let _ = objects_sender.unbounded_send(Event::Removed);
                }
                _ => {}
            }
        }
    });
    spawn_local(async move {
        while let Some(event) = removed.next().await {
            if matches!(event, SubscriptionEvent::Message(_)) {
                let _ = sender.unbounded_send(Event::Removed);
            }
        }
    });
    context.emit(SessionEvent::Status(Status::Online));
    flush(context, &channel).await?;

    let mut status = socket.status_changes();
    let mut was_connected = true;
    let events_for_presence = context.events.clone();
    let presence = context
        .presence
        .serve(
            context.engine.clone(),
            socket,
            Rc::new(move |event| events_for_presence(SessionEvent::Presence(event))),
        )
        .fuse();
    futures::pin_mut!(presence);
    loop {
        futures::select! {
            () = presence => {}
            _ = signals.stop.next() => return Ok(Exit::Stopped),
            _ = signals.wake.next() => flush(context, &channel).await?,
            event = events.next() => match event {
                Some(Event::Objects(batch)) => {
                    let caught_up = batch.caught_up;
                    let mut changes = context.with(|engine| engine.ingest(&batch))?;
                    changes.extend(fetch_accounts(context, &channel, caught_up).await?);
                    context.changed(changes);
                    if caught_up && context.engine.borrow().revoked() {
                        return Ok(Exit::Revoked);
                    }
                }
                Some(Event::Removed) => {
                    context.changed(Changes {
                        workspaces: [workspace].into(),
                        ..Changes::default()
                    });
                    return Ok(Exit::Revoked);
                }
                None => return Err("the connection closed".into()),
            },
            now = status.changed().fuse() => match now {
                None | Some(SocketStatus::Closed) => return Err("the connection closed".into()),
                Some(SocketStatus::Connected) if !was_connected => {
                    was_connected = true;
                    context.emit(SessionEvent::Status(Status::Online));
                    flush(context, &channel).await?;
                }
                Some(SocketStatus::Connected) => {}
                Some(_) => {
                    if was_connected {
                        context.emit(SessionEvent::Status(Status::Offline {
                            reason: "Reconnecting".into(),
                        }));
                    }
                    was_connected = false;
                }
            },
        }
    }
}

/// Requests the logs of accounts that the workspace's entries name and the
/// guest lacks, and after catching up the records added to the logs it
/// holds, then evaluates waiting objects again.
async fn fetch_accounts(
    context: &Context,
    channel: &Channel,
    caught_up: bool,
) -> Result<Changes, String> {
    let mut requests: Vec<(Id, u64)> = context
        .with(|engine| engine.missing_accounts())?
        .into_iter()
        .map(|account| (account, 0))
        .collect();
    if caught_up {
        requests.extend(context.engine.borrow().principal_record_counts());
    }
    for (account, from) in requests {
        let mut request = account.0.to_vec();
        request.extend_from_slice(&from.to_be_bytes());
        let Ok(reply) = channel
            .call("account_records", Payload::Binary(request))
            .await
        else {
            continue;
        };
        if reply.status != ReplyStatus::Ok {
            continue;
        }
        let Some(batch) =
            binary(&reply.response).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
        else {
            continue;
        };
        for stored in &batch.objects {
            if let Ok(AnyObject::AccountRecord(record)) = stored.object.parse() {
                context.with(|engine| engine.add_account_record(&record))?;
            }
        }
    }
    context.with(|engine| engine.retry_pending())
}

/// Sends the guest's queued changes in order, uploading any pending
/// attachment chunks first so their manifests are accepted by the server.
async fn flush(context: &Context, channel: &Channel) -> Result<(), String> {
    upload_chunks(context).await?;
    let scope = Scope::Workspace(context.engine.borrow().workspace());
    let queued = {
        let engine = context.engine.borrow();
        outbox::pending(engine.store().connection(), scope).map_err(|error| error.to_string())?
    };
    for item in queued {
        let reply = channel
            .call("submit", Payload::Binary(encode(&item.submission)))
            .await
            .map_err(|error| error.to_string())?;
        if reply.status == ReplyStatus::Ok {
            let engine = context.engine.borrow();
            outbox::remove(engine.store().connection(), item.id)
                .map_err(|error| error.to_string())?;
            continue;
        }
        let reason = reply
            .deserialize::<serde_json::Value>()
            .ok()
            .and_then(|value| value["reason"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "invalid".to_owned());
        if !RETRYABLE.contains(&reason.as_str()) {
            // A change the server will never accept would block every later
            // one; it is dropped and reported.
            let engine = context.engine.borrow();
            outbox::remove(engine.store().connection(), item.id)
                .map_err(|error| error.to_string())?;
        }
        context.emit(SessionEvent::Rejected(reason));
        break;
    }
    Ok(())
}

async fn upload_chunks(context: &Context) -> Result<(), String> {
    let chunks = context.with(|engine| engine.pending_chunks())?;
    if chunks.is_empty() {
        return Ok(());
    }
    let Some(token) = context.with(|engine| engine.token())? else {
        return Ok(());
    };
    for chunk in chunks {
        http::upload_guest_chunk(
            &token,
            chunk.workspace,
            chunk.attachment,
            chunk.index,
            &chunk.bytes,
        )
        .await
        .map_err(|error| error.to_string())?;
        context.with(|engine| {
            engine.chunk_uploaded(chunk.attachment, chunk.index, super::session::now())
        })?;
    }
    Ok(())
}

fn binary(payload: &Payload) -> Option<&[u8]> {
    match payload {
        Payload::Binary(bytes) => Some(bytes),
        Payload::Reply { response, .. } => binary(response),
        Payload::Json(_) => None,
    }
}
