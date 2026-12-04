//! The web client's answers to the shared interface: each request goes to
//! the engine worker as a message, and the worker's reports become the
//! interface's events.
//!
//! The transport is a trait so that the shared interface can be tested
//! against this backend on native targets, with a worker held in memory.

use std::cell::RefCell;
use std::rc::Rc;

use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use futures::stream::{LocalBoxStream, StreamExt as _};
use gpui_kit::SharedString;
use refmd_web_api::{Call, Reply as Answer, WorkerMessage};

use crate::shared::workbench::{Hooks, Workbench};
use crate::shared::{
    Backend, BackendEvent, DocumentItem, Features, ItemId, Reply, SearchItem, Status, WorkspaceItem,
};

/// Delivers requests to the engine worker and returns its answers.
pub trait Transport: 'static {
    fn call(&self, call: Call) -> LocalBoxFuture<'static, Result<Answer, String>>;
}

/// The backend of the web client's shared interface.
pub struct WebBackend<T: Transport> {
    transport: Rc<T>,
    label: SharedString,
    sender: mpsc::UnboundedSender<BackendEvent>,
    events: RefCell<Option<mpsc::UnboundedReceiver<BackendEvent>>>,
}

impl<T: Transport> WebBackend<T> {
    /// A backend that sends requests over `transport`, labelled with the
    /// server's origin, which starts in the connection state `status`.
    pub fn new(transport: Rc<T>, label: impl Into<SharedString>, status: Status) -> Self {
        let (sender, events) = mpsc::unbounded();
        let _ = sender.unbounded_send(BackendEvent::Status(status));
        Self {
            transport,
            label: label.into(),
            sender,
            events: RefCell::new(Some(events)),
        }
    }

    /// Passes on a report of the worker that the interface shows.
    pub fn report(&self, message: WorkerMessage) {
        if let Some(event) = event(message) {
            let _ = self.sender.unbounded_send(event);
        }
    }

    /// Sends a request and turns its answer into a value with `take`, which
    /// returns `None` for an answer of another kind.
    fn ask<V: 'static>(&self, call: Call, take: fn(Answer) -> Option<V>) -> Reply<V> {
        let answer = self.transport.call(call);
        Box::pin(async move {
            take(answer.await?).ok_or_else(|| "The engine answered unexpectedly.".to_owned())
        })
    }

    fn done(&self, call: Call) -> Reply<()> {
        self.ask(call, |answer| matches!(answer, Answer::Done).then_some(()))
    }
}

/// The connection state of a worker report.
pub fn status(status: refmd_web_api::Status) -> Status {
    match status {
        refmd_web_api::Status::Connecting => Status::Connecting,
        refmd_web_api::Status::Online => Status::Online,
        refmd_web_api::Status::Offline { reason } => Status::Offline(reason),
        refmd_web_api::Status::SignedOut => Status::SignedOut,
    }
}

fn ids(texts: Vec<String>) -> Vec<ItemId> {
    texts
        .iter()
        .filter_map(|text| ItemId::decode(text))
        .collect()
}

/// The interface's event for a worker report, if the interface shows it.
pub fn event(message: WorkerMessage) -> Option<BackendEvent> {
    Some(match message {
        WorkerMessage::Status { status: reported } => BackendEvent::Status(status(reported)),
        WorkerMessage::Changed {
            workspaces,
            documents,
            accounts,
        } => BackendEvent::Changed {
            workspaces: ids(workspaces),
            documents: documents
                .iter()
                .filter_map(|(workspace, resource)| {
                    Some((ItemId::decode(workspace)?, ItemId::decode(resource)?))
                })
                .collect(),
            account: !accounts.is_empty(),
        },
        WorkerMessage::Rejected { reason } => BackendEvent::Rejected(reason),
        WorkerMessage::Warning { message } => BackendEvent::Warning(message),
        WorkerMessage::InvitationAccepted { invitation } => BackendEvent::InvitationAccepted {
            email: invitation.email,
            account: ItemId::decode(&invitation.account)?,
            workspace: ItemId::decode(&invitation.workspace)?,
        },
        WorkerMessage::Ready
        | WorkerMessage::Response { .. }
        | WorkerMessage::Released
        | WorkerMessage::Enrollment { .. }
        | WorkerMessage::CaughtUp => return None,
    })
}

fn created(answer: Answer) -> Option<ItemId> {
    match answer {
        Answer::Created { id } => ItemId::decode(&id),
        _ => None,
    }
}

impl<T: Transport> Backend for WebBackend<T> {
    fn label(&self) -> SharedString {
        self.label.clone()
    }

    fn features(&self) -> Features {
        Features {
            tree_operations: true,
            ..Features::default()
        }
    }

    fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
        self.ask(Call::Workspaces, |answer| match answer {
            Answer::Workspaces { workspaces } => Some(
                workspaces
                    .into_iter()
                    .filter_map(|workspace| {
                        Some(WorkspaceItem {
                            workspace: ItemId::decode(&workspace.id)?,
                            name: workspace.name,
                            pending: workspace.pending,
                        })
                    })
                    .collect(),
            ),
            _ => None,
        })
    }

    fn documents(&self, workspace: ItemId) -> Reply<Vec<DocumentItem>> {
        let call = Call::Documents {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Documents { documents } => Some(
                documents
                    .into_iter()
                    .filter_map(|document| {
                        Some(DocumentItem {
                            resource: ItemId::decode(&document.id)?,
                            title: document.title,
                            kind: document.kind,
                            parent: document.parent.as_deref().and_then(ItemId::decode),
                            trashed: document.trashed,
                        })
                    })
                    .collect(),
            ),
            _ => None,
        })
    }

    fn document_text(&self, workspace: ItemId, resource: ItemId) -> Reply<String> {
        let call = Call::DocumentText {
            workspace: workspace.encode(),
            resource: resource.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Text { text } => Some(text),
            _ => None,
        })
    }

    fn search(&self, query: String) -> Reply<Vec<SearchItem>> {
        self.ask(Call::Search { query }, |answer| match answer {
            Answer::Hits { hits } => Some(
                hits.into_iter()
                    .filter_map(|hit| {
                        Some(SearchItem {
                            workspace: ItemId::decode(&hit.workspace)?,
                            resource: ItemId::decode(&hit.resource)?,
                            title: hit.title,
                        })
                    })
                    .collect(),
            ),
            _ => None,
        })
    }

    fn create_workspace(&self, name: String) -> Reply<ItemId> {
        self.ask(Call::CreateWorkspace { name }, created)
    }

    fn create_document(
        &self,
        workspace: ItemId,
        title: String,
        kind: String,
        parent: Option<ItemId>,
    ) -> Reply<ItemId> {
        let call = Call::CreateDocument {
            workspace: workspace.encode(),
            title,
            kind,
            parent: parent.map(|parent| parent.encode()),
        };
        self.ask(call, created)
    }

    fn set_text(&self, workspace: ItemId, resource: ItemId, text: String) -> Reply<()> {
        self.done(Call::SetText {
            workspace: workspace.encode(),
            resource: resource.encode(),
            text,
        })
    }

    fn rename(&self, workspace: ItemId, resource: ItemId, title: String) -> Reply<()> {
        self.done(Call::Rename {
            workspace: workspace.encode(),
            resource: resource.encode(),
            title,
        })
    }

    fn move_item(&self, workspace: ItemId, resource: ItemId, parent: Option<ItemId>) -> Reply<()> {
        self.done(Call::MoveDocument {
            workspace: workspace.encode(),
            resource: resource.encode(),
            parent: parent.map(|parent| parent.encode()),
        })
    }

    fn trash(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
        self.done(Call::TrashDocument {
            workspace: workspace.encode(),
            resource: resource.encode(),
        })
    }

    fn restore(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
        self.done(Call::RestoreDocument {
            workspace: workspace.encode(),
            resource: resource.encode(),
        })
    }

    fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
        self.events
            .borrow_mut()
            .take()
            .map(|events| events.boxed_local())
    }
}

impl<T: Transport> Hooks for WebBackend<T> {
    type Extra = ();

    fn extra(_: &mut gpui_kit::Window, _: &mut gpui_kit::Context<Workbench<Self>>) {}

    fn invitation_accepted(
        _: &mut Workbench<Self>,
        email: String,
        _: ItemId,
        _: ItemId,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        use gpui_kit::component::WindowExt as _;
        window.push_notification(
            format!(
                "{email} created an account. Compare the safety number with them before adding them to the workspace."
            ),
            cx,
        );
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
