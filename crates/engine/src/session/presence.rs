//! Live document presence driver for native sessions: joins open documents'
//! Phoenix presence topics, broadcasts local cursor/selection changes, and
//! decrypts incoming peer selections.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use phoenix_channel_client::SubscriptionEvent;
use phoenix_channel_runtime::Payload;
use phoenix_channel_runtime_native::NativeChannel;
use refmd_protocol::wire::Id;
use tokio::sync::mpsc;

use crate::Engine;
use crate::client::Client;
use crate::presence::{Generations, PresenceEvent};

type Document = (Id, Id);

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

/// The presence of the documents this device has open: what it sends,
/// and what other devices send, through the session's connection.
pub struct PresenceHub {
    commands: mpsc::UnboundedSender<Command>,
    receiver: tokio::sync::Mutex<mpsc::UnboundedReceiver<Command>>,
    events: mpsc::UnboundedSender<PresenceEvent>,
    taken: Mutex<Option<mpsc::UnboundedReceiver<PresenceEvent>>>,
    /// The open documents and the last selection sent for each, sent
    /// again after a reconnection.
    open: Mutex<BTreeMap<Document, Option<(usize, usize)>>>,
    /// Optional device-local display name for presence cursors (e.g. an AI
    /// tool or CLI session), leaving the account's own display name intact.
    display_name: Mutex<Option<String>>,
}

impl Default for PresenceHub {
    fn default() -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (events, taken) = mpsc::unbounded_channel();
        Self {
            commands,
            receiver: tokio::sync::Mutex::new(receiver),
            events,
            taken: Mutex::new(Some(taken)),
            open: Mutex::default(),
            display_name: Mutex::default(),
        }
    }
}

impl PresenceHub {
    /// Overrides the display name reported in presence updates sent by this
    /// session without altering the account's profile.
    pub fn set_display_name(&self, name: Option<String>) {
        if let Ok(mut slot) = self.display_name.lock() {
            *slot = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        }
    }

    /// Joins the presence of a document that this device opened.
    pub fn open(&self, workspace: Id, resource: Id) {
        if let Ok(mut open) = self.open.lock() {
            open.entry((workspace, resource)).or_insert(None);
        }
        let _ = self.commands.send(Command::Open((workspace, resource)));
    }

    /// Sends this device's selection in an open document, as character
    /// offsets of its text.
    pub fn update(&self, workspace: Id, resource: Id, anchor: usize, head: usize) {
        if let Ok(mut open) = self.open.lock() {
            open.insert((workspace, resource), Some((anchor, head)));
        }
        let _ = self
            .commands
            .send(Command::Update((workspace, resource), anchor, head));
    }

    /// Sends ephemeral plugin `view.presence` (`state == None` on departure)
    /// over the document's `PresenceV2` channel.
    pub fn send_view_presence(
        &self,
        workspace: Id,
        resource: Id,
        plugin: String,
        view: String,
        state: Option<String>,
    ) {
        if let Ok(mut open) = self.open.lock() {
            open.entry((workspace, resource)).or_insert(None);
        }
        let _ = self.commands.send(Command::ViewPresence {
            document: (workspace, resource),
            plugin,
            view,
            state,
        });
    }

    /// Leaves the presence of a document that this device closed.
    pub fn close(&self, workspace: Id, resource: Id) {
        if let Ok(mut open) = self.open.lock() {
            open.remove(&(workspace, resource));
        }
        let _ = self.commands.send(Command::Close((workspace, resource)));
    }

    /// What other devices send; taken once.
    pub fn take_events(&self) -> Option<mpsc::UnboundedReceiver<PresenceEvent>> {
        self.taken.lock().ok()?.take()
    }

    /// Serves presence on a connection until it ends: joins the open
    /// documents' topics, sends this device's selections, and reports
    /// the others'.
    pub(crate) async fn serve(&self, engine: Arc<Mutex<Engine>>, client: &Client) {
        let mut commands = self.receiver.lock().await;
        let mut joined: BTreeMap<Document, NativeChannel> = BTreeMap::new();
        let mut generations = Generations::default();
        let open: Vec<(Document, Option<(usize, usize)>)> = self
            .open
            .lock()
            .map(|open| open.iter().map(|(document, at)| (*document, *at)).collect())
            .unwrap_or_default();
        for (document, at) in open {
            self.join(&engine, client, &mut joined, document).await;
            if let Some((anchor, head)) = at {
                self.send(&engine, &joined, &mut generations, document, anchor, head)
                    .await;
            }
        }
        // Commands queued while disconnected are covered by the above.
        let mut seen = BTreeSet::new();
        while let Ok(command) = commands.try_recv() {
            if let Command::Close(document) = command {
                seen.insert(document);
            }
        }
        for document in seen {
            if let Some(channel) = joined.remove(&document) {
                let _ = channel.leave().await;
            }
        }
        while let Some(command) = commands.recv().await {
            match command {
                Command::Open(document) => {
                    self.join(&engine, client, &mut joined, document).await;
                }
                Command::Update(document, anchor, head) => {
                    if !joined.contains_key(&document) {
                        self.join(&engine, client, &mut joined, document).await;
                    }
                    self.send(&engine, &joined, &mut generations, document, anchor, head)
                        .await;
                }
                Command::ViewPresence {
                    document,
                    plugin,
                    view,
                    state,
                } => {
                    if !joined.contains_key(&document) {
                        self.join(&engine, client, &mut joined, document).await;
                    }
                    self.send_view(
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

    async fn join(
        &self,
        engine: &Arc<Mutex<Engine>>,
        client: &Client,
        joined: &mut BTreeMap<Document, NativeChannel>,
        document: Document,
    ) {
        if joined.contains_key(&document) {
            return;
        }
        let Ok(channel) = client.presence_channel(document.0, document.1).await else {
            return;
        };
        let mut messages = channel.subscribe("presence");
        if channel.join().await.is_err() {
            return;
        }
        let engine = engine.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            while let Ok(event) = messages.next().await {
                let SubscriptionEvent::Message(Payload::Binary(bytes)) = event else {
                    continue;
                };
                let peer = engine
                    .lock()
                    .ok()
                    .and_then(|engine| engine.open_presence(document.0, document.1, &bytes).ok());
                if let Some(peer) = peer
                    && events
                        .send(PresenceEvent {
                            workspace: document.0,
                            resource: document.1,
                            peer,
                        })
                        .is_err()
                {
                    break;
                }
            }
        });
        joined.insert(document, channel);
    }

    async fn send(
        &self,
        engine: &Arc<Mutex<Engine>>,
        joined: &BTreeMap<Document, NativeChannel>,
        generations: &mut Generations,
        document: Document,
        anchor: usize,
        head: usize,
    ) {
        let Some(channel) = joined.get(&document) else {
            return;
        };
        let sent = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0);
        let override_name = self.display_name.lock().ok().and_then(|n| n.clone());
        let sealed = engine.lock().ok().and_then(|engine| {
            engine
                .seal_presence_with_name(
                    document.0,
                    document.1,
                    (anchor, head),
                    sent,
                    override_name.as_deref(),
                    generations,
                )
                .ok()
        });
        if let Some(bytes) = sealed {
            let _ = channel.cast("presence", Payload::Binary(bytes)).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_view(
        &self,
        engine: &Arc<Mutex<Engine>>,
        joined: &BTreeMap<Document, NativeChannel>,
        generations: &mut Generations,
        document: Document,
        plugin: &str,
        view: &str,
        state: Option<&str>,
    ) {
        let Some(channel) = joined.get(&document) else {
            return;
        };
        let sent = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0);
        let sealed = engine.lock().ok().and_then(|engine| {
            engine
                .seal_view_presence(
                    document.0,
                    document.1,
                    plugin,
                    view,
                    state,
                    sent,
                    generations,
                )
                .ok()
        });
        if let Some(bytes) = sealed {
            let _ = channel.cast("presence", Payload::Binary(bytes)).await;
        }
    }
}
