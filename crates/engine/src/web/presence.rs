//! Presence in the web client's worker (sync, section 10): the documents the
//! page has open, this browser's selections in them, and the others', relayed
//! through the `resource` topics of the session's socket. Members and guests
//! seal and open messages with their own engines.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use futures::StreamExt;
use futures::channel::mpsc;
use futures::lock::Mutex;
use phoenix_channel_client::{Channel, Socket, SubscriptionEvent, static_join_payload};
use phoenix_channel_runtime::Payload;
use refmd_protocol::wire::Id;
use serde_json::json;
use wasm_bindgen_futures::spawn_local;

use super::messages::encode_id;
use crate::Error;
pub use crate::presence::PresenceEvent;
use crate::presence::{Generations, Peer};

type Document = (Id, Id);

/// Seals and opens presence messages.
pub trait PresenceEngine: Clone + 'static {
    fn seal(
        &self,
        document: Document,
        anchor: usize,
        head: usize,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error>;
    #[allow(clippy::too_many_arguments)]
    fn seal_view(
        &self,
        document: Document,
        plugin: &str,
        view: &str,
        state: Option<&str>,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error>;
    fn open(&self, document: Document, bytes: &[u8]) -> Result<Peer, Error>;
}

impl PresenceEngine for super::channel::SharedEngine {
    fn seal(
        &self,
        (workspace, resource): Document,
        anchor: usize,
        head: usize,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error> {
        self.borrow()
            .seal_presence(workspace, resource, anchor, head, sent, generations)
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_view(
        &self,
        (workspace, resource): Document,
        plugin: &str,
        view: &str,
        state: Option<&str>,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error> {
        self.borrow().seal_view_presence(
            workspace,
            resource,
            plugin,
            view,
            state,
            sent,
            generations,
        )
    }

    fn open(&self, (workspace, resource): Document, bytes: &[u8]) -> Result<Peer, Error> {
        self.borrow().open_presence(workspace, resource, bytes)
    }
}

impl PresenceEngine for super::guest::SharedGuest {
    fn seal(
        &self,
        (_, resource): Document,
        anchor: usize,
        head: usize,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error> {
        self.borrow()
            .seal_presence(resource, anchor, head, sent, generations)
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_view(
        &self,
        (_, resource): Document,
        plugin: &str,
        view: &str,
        state: Option<&str>,
        sent: u64,
        generations: &mut Generations,
    ) -> Result<Vec<u8>, Error> {
        self.borrow()
            .seal_view_presence(resource, plugin, view, state, sent, generations)
    }

    fn open(&self, (_, resource): Document, bytes: &[u8]) -> Result<Peer, Error> {
        self.borrow().open_presence(resource, bytes)
    }
}

enum Command {
    Open(Document),
    Update(Document, usize, usize),
    ViewPresence {
        document: Document,
        plugin: String,
        view: String,
        state: Option<String>,
    },
    Close(Document),
}

/// The presence of the documents the page has open.
pub struct WebPresence {
    commands: mpsc::UnboundedSender<Command>,
    receiver: Mutex<mpsc::UnboundedReceiver<Command>>,
    /// The open documents and the last selection sent for each, sent again
    /// after a reconnection.
    open: RefCell<BTreeMap<Document, Option<(usize, usize)>>>,
}

impl Default for WebPresence {
    fn default() -> Self {
        let (commands, receiver) = mpsc::unbounded();
        Self {
            commands,
            receiver: Mutex::new(receiver),
            open: RefCell::default(),
        }
    }
}

impl WebPresence {
    pub fn open(&self, workspace: Id, resource: Id) {
        self.open
            .borrow_mut()
            .entry((workspace, resource))
            .or_insert(None);
        let _ = self
            .commands
            .unbounded_send(Command::Open((workspace, resource)));
    }

    pub fn update(&self, workspace: Id, resource: Id, anchor: usize, head: usize) {
        self.open
            .borrow_mut()
            .insert((workspace, resource), Some((anchor, head)));
        let _ = self
            .commands
            .unbounded_send(Command::Update((workspace, resource), anchor, head));
    }

    pub fn send_view_presence(
        &self,
        workspace: Id,
        resource: Id,
        plugin: String,
        view: String,
        state: Option<String>,
    ) {
        self.open
            .borrow_mut()
            .entry((workspace, resource))
            .or_insert(None);
        let _ = self.commands.unbounded_send(Command::ViewPresence {
            document: (workspace, resource),
            plugin,
            view,
            state,
        });
    }

    pub fn close(&self, workspace: Id, resource: Id) {
        self.open.borrow_mut().remove(&(workspace, resource));
        let _ = self
            .commands
            .unbounded_send(Command::Close((workspace, resource)));
    }

    /// Serves presence on a connection until it ends: joins the open
    /// documents' topics, sends this browser's selections, and reports the
    /// others' with `report`.
    pub async fn serve<E: PresenceEngine>(
        &self,
        engine: E,
        socket: &Socket,
        report: Rc<dyn Fn(PresenceEvent)>,
    ) {
        let mut commands = self.receiver.lock().await;
        // Commands queued while disconnected are covered by the open set.
        while commands.try_recv().is_ok() {}
        let mut joined: BTreeMap<Document, Channel> = BTreeMap::new();
        let mut generations = Generations::default();
        let open: Vec<(Document, Option<(usize, usize)>)> = self
            .open
            .borrow()
            .iter()
            .map(|(document, at)| (*document, *at))
            .collect();
        for (document, at) in open {
            join(&engine, socket, &mut joined, document, &report).await;
            if let Some((anchor, head)) = at {
                send(&engine, &joined, &mut generations, document, anchor, head).await;
            }
        }
        while let Some(command) = commands.next().await {
            match command {
                Command::Open(document) => {
                    join(&engine, socket, &mut joined, document, &report).await;
                }
                Command::Update(document, anchor, head) => {
                    join(&engine, socket, &mut joined, document, &report).await;
                    send(&engine, &joined, &mut generations, document, anchor, head).await;
                }
                Command::ViewPresence {
                    document,
                    plugin,
                    view,
                    state,
                } => {
                    join(&engine, socket, &mut joined, document, &report).await;
                    send_view(
                        &engine,
                        &joined,
                        &mut generations,
                        document,
                        &plugin,
                        &view,
                        state.as_deref(),
                    )
                    .await;
                }
                Command::Close(document) => {
                    if let Some(channel) = joined.remove(&document) {
                        let _ = channel.leave().await;
                    }
                }
            }
        }
    }
}

/// The page's report of another device's selection.
pub fn message(event: PresenceEvent) -> super::messages::WorkerMessage {
    super::messages::WorkerMessage::Presence {
        workspace: encode_id(&event.workspace),
        resource: encode_id(&event.resource),
        device: event
            .peer
            .device
            .0
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        sender: match event.peer.sender {
            crate::presence::Sender::OwnDevice => super::messages::PresenceSender::OwnDevice,
            crate::presence::Sender::Member { account, email } => {
                super::messages::PresenceSender::Member {
                    account: encode_id(&account),
                    email,
                }
            }
            crate::presence::Sender::StatedMember { account, name } => {
                super::messages::PresenceSender::StatedMember {
                    account: encode_id(&account),
                    name,
                }
            }
            crate::presence::Sender::Guest { name } => {
                super::messages::PresenceSender::Guest { name }
            }
        },
        anchor: event.peer.anchor as u64,
        head: event.peer.head as u64,
        view_presence: event
            .peer
            .view_presence
            .map(|vp| refmd_model::ViewPresenceWire {
                plugin: vp.plugin,
                view: vp.view,
                peer_name: vp.peer_name,
                state: vp.state,
            }),
    }
}

async fn join<E: PresenceEngine>(
    engine: &E,
    socket: &Socket,
    joined: &mut BTreeMap<Document, Channel>,
    document: Document,
    report: &Rc<dyn Fn(PresenceEvent)>,
) {
    if joined.contains_key(&document) {
        return;
    }
    let topic = crate::channel_wire::resource_topic(document.0, document.1);
    let Ok(channel) = socket.channel(topic, static_join_payload(json!({}))) else {
        return;
    };
    let Ok(mut messages) = channel.subscribe("presence") else {
        return;
    };
    if channel.join().await.is_err() {
        return;
    }
    let engine = engine.clone();
    let report = report.clone();
    spawn_local(async move {
        while let Some(event) = messages.next().await {
            let SubscriptionEvent::Message(Payload::Binary(bytes)) = event else {
                continue;
            };
            if let Ok(peer) = engine.open(document, &bytes) {
                report(PresenceEvent {
                    workspace: document.0,
                    resource: document.1,
                    peer,
                });
            }
        }
    });
    joined.insert(document, channel);
}

async fn send<E: PresenceEngine>(
    engine: &E,
    joined: &BTreeMap<Document, Channel>,
    generations: &mut Generations,
    document: Document,
    anchor: usize,
    head: usize,
) {
    let Some(channel) = joined.get(&document) else {
        return;
    };
    let sent = super::session::now();
    if let Ok(bytes) = engine.seal(document, anchor, head, sent, generations) {
        let _ = channel.cast("presence", Payload::Binary(bytes)).await;
    }
}

async fn send_view<E: PresenceEngine>(
    engine: &E,
    joined: &BTreeMap<Document, Channel>,
    generations: &mut Generations,
    document: Document,
    plugin: &str,
    view: &str,
    state: Option<&str>,
) {
    let Some(channel) = joined.get(&document) else {
        return;
    };
    let sent = super::session::now();
    if let Ok(bytes) = engine.seal_view(document, plugin, view, state, sent, generations) {
        let _ = channel.cast("presence", Payload::Binary(bytes)).await;
    }
}
