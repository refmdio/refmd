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

use crate::shared::manage::{
    DayRange, DeviceItem, EnrollmentAccess, Invited, LinkItem, Links, Manage, MemberItem, Members,
    PendingInvitationItem, Retention, RoleItem, ShareLevel, WorkspaceSettings,
};
use crate::shared::workbench::{Hooks, Workbench};
use crate::shared::{
    Backend, BackendEvent, DocumentItem, Features, ItemId, PresenceUpdate, Reply, SearchItem,
    Status, WorkspaceItem,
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
    presence_sender: mpsc::UnboundedSender<PresenceUpdate>,
    presence: RefCell<Option<mpsc::UnboundedReceiver<PresenceUpdate>>>,
    language: std::cell::Cell<Option<LanguageStore>>,
    /// Whether the worker last reported that it is online.
    connected: std::cell::Cell<bool>,
    /// The client's plugins, and the renderings of its renderer plugins.
    plugins: RefCell<Option<crate::shared::plugins::Host>>,
    renderer: RefCell<Option<std::sync::Arc<dyn crate::shared::preview::BlockRenderer>>>,
    /// How the client adds a passkey to the account, if it can.
    passkeys: std::cell::Cell<Option<AddPasskey>>,
    /// Documents the worker last said it was still fetching.
    pending: Rc<RefCell<std::collections::BTreeSet<(ItemId, ItemId)>>>,
    /// How many documents the worker last said wait to be indexed.
    unindexed: Rc<std::cell::Cell<u64>>,
    /// The attached images of each workspace the preview has drawn.
    images: RefCell<std::collections::HashMap<ItemId, std::sync::Arc<WebImages>>>,
    /// The plugins sheet's view of the client's plugins.
    plugin_admin: RefCell<Option<Rc<dyn crate::shared::plugins::panel::PluginAdmin>>>,
    /// When opened from a share link, the guest's state; `None` for an account.
    guest: Rc<RefCell<Option<refmd_web_api::Guest>>>,
    /// Progress channel for the active import, if any.
    import_progress: RefCell<Option<crate::shared::transfer::ImportProgressSink>>,
}

/// How a client adds a passkey to the account.
pub type AddPasskey = fn() -> Reply<()>;

thread_local! {
    /// The languages of fenced blocks the renderer plugins draw.
    static RENDERED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// How the client keeps the user's choice of the interface's language.
#[derive(Clone, Copy)]
pub struct LanguageStore {
    /// The language the user chose, if any.
    pub chosen: fn() -> Option<crate::i18n::Language>,
    /// Records and applies a choice made locally, `None` following the browser.
    pub choose: fn(Option<crate::i18n::Language>, &mut gpui_kit::App),
    /// Records and applies a choice synchronized from another device without
    /// re-triggering outbound sync.
    pub apply_synced: fn(Option<crate::i18n::Language>, &mut gpui_kit::App),
}

#[cfg(target_arch = "wasm32")]
pub use panels::language_choice;

impl<T: Transport> WebBackend<T> {
    /// A backend that sends requests over `transport`, labelled with the
    /// server's origin, which starts in the connection state `status`.
    pub fn new(transport: Rc<T>, label: impl Into<SharedString>, status: Status) -> Self {
        let connected = matches!(status, Status::Online);
        let (sender, events) = mpsc::unbounded();
        let _ = sender.unbounded_send(BackendEvent::Status(status));
        let (presence_sender, presence) = mpsc::unbounded();
        Self {
            transport,
            label: label.into(),
            sender,
            events: RefCell::new(Some(events)),
            presence_sender,
            presence: RefCell::new(Some(presence)),
            language: std::cell::Cell::new(None),
            connected: std::cell::Cell::new(connected),
            plugins: RefCell::new(None),
            renderer: RefCell::new(None),
            passkeys: std::cell::Cell::new(None),
            pending: Rc::default(),
            unindexed: Rc::default(),
            images: RefCell::default(),
            plugin_admin: RefCell::new(None),
            guest: Rc::new(RefCell::new(None)),
            import_progress: RefCell::new(None),
        }
    }

    /// A backend for a guest opening a share link, sharing the same workbench
    /// UI and renderer pipeline as an account.
    pub fn new_guest(
        transport: Rc<T>,
        guest: refmd_web_api::Guest,
        label: impl Into<SharedString>,
        status: Status,
    ) -> Self {
        let backend = Self::new(transport, label, status);
        *backend.guest.borrow_mut() = Some(guest);
        backend
    }

    /// Whether this backend is opened from a share link as a guest.
    pub fn is_guest(&self) -> bool {
        self.guest.borrow().is_some()
    }

    /// The guest's current share-link state, if opened as a guest.
    pub fn guest(&self) -> Option<refmd_web_api::Guest> {
        self.guest.borrow().clone()
    }

    /// Updates the guest's display name for presence and comments.
    pub fn set_guest_display_name(&self, name: String) -> Reply<()> {
        let answer = self
            .transport
            .call(Call::SetDisplayName { name: name.clone() });
        let guest = self.guest.clone();
        Box::pin(async move {
            match answer.await? {
                Answer::Done => {
                    if let Some(slot) = guest.borrow_mut().as_mut() {
                        slot.display_name = (!name.is_empty()).then_some(name);
                    }
                    Ok(())
                }
                _ => Err(crate::i18n::tr("web.unexpected").to_string()),
            }
        })
    }

    /// Lets the account menu open the plugins sheet.
    pub fn set_plugin_admin(&self, admin: Rc<dyn crate::shared::plugins::panel::PluginAdmin>) {
        *self.plugin_admin.borrow_mut() = Some(admin);
    }

    /// The plugins sheet's view of the client's plugins, if it has any.
    pub fn plugin_admin(&self) -> Option<Rc<dyn crate::shared::plugins::panel::PluginAdmin>> {
        self.plugin_admin.borrow().clone()
    }

    /// Lets the account sheet add passkeys with `add`.
    pub fn set_passkeys(&self, add: AddPasskey) {
        self.passkeys.set(Some(add));
    }

    /// Lets the interface use the client's plugins, and draw previews with
    /// its renderers, which render the blocks of `languages`.
    pub fn set_plugins(
        &self,
        host: crate::shared::plugins::Host,
        renderer: std::sync::Arc<dyn crate::shared::preview::BlockRenderer>,
        languages: Vec<String>,
    ) {
        *self.plugins.borrow_mut() = Some(host);
        *self.renderer.borrow_mut() = Some(renderer);
        RENDERED.with(|rendered| *rendered.borrow_mut() = languages);
    }

    /// Refuses a change that needs the server while it can't be reached:
    /// membership, roles, share links, and devices (requirement 2.4).
    fn offline<R: 'static>(&self) -> Option<Reply<R>> {
        (!self.connected.get()).then(|| {
            Box::pin(futures::future::ready(Err(crate::i18n::tr(
                "offline.needs_connection",
            )
            .to_string()))) as Reply<R>
        })
    }

    /// Lets the workbench offer the choice of language.
    pub fn set_language_store(&self, store: LanguageStore) {
        self.language.set(Some(store));
    }

    /// Passes on a report of the worker that the interface shows.
    pub fn report(&self, message: WorkerMessage) {
        if let WorkerMessage::Status { status } = &message {
            self.connected
                .set(matches!(status, refmd_web_api::Status::Online));
        }
        if let Some(update) = presence(&message) {
            let _ = self.presence_sender.unbounded_send(update);
        } else if let Some(event) = event(message) {
            let _ = self.sender.unbounded_send(event);
        }
    }

    /// Sends a request whose answer the interface does not wait for.
    fn notify(&self, call: Call) {
        drop(self.transport.call(call));
    }

    /// Sends a request and turns its answer into a value with `take`, which
    /// returns `None` for an answer of another kind.
    fn ask<V: 'static>(&self, call: Call, take: fn(Answer) -> Option<V>) -> Reply<V> {
        let answer = self.transport.call(call);
        Box::pin(async move {
            take(answer.await?).ok_or_else(|| crate::i18n::tr("web.unexpected").to_string())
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
        refmd_web_api::Status::Revoked => Status::Revoked,
    }
}

fn ids(texts: Vec<String>) -> Vec<ItemId> {
    texts
        .iter()
        .filter_map(|text| ItemId::decode(text))
        .collect()
}

/// Another person's selection, from a worker report.
pub fn presence(message: &WorkerMessage) -> Option<PresenceUpdate> {
    let WorkerMessage::Presence {
        workspace,
        resource,
        device,
        sender,
        anchor,
        head,
    } = message
    else {
        return None;
    };
    let person = match sender {
        refmd_web_api::PresenceSender::OwnDevice => crate::shared::model::Person::OwnDevice,
        refmd_web_api::PresenceSender::Member { account, email } => {
            crate::shared::model::Person::Member {
                account: ItemId::decode(account)?,
                email: email.clone(),
            }
        }
        refmd_web_api::PresenceSender::Guest { name } => {
            crate::shared::model::Person::Guest { name: name.clone() }
        }
        refmd_web_api::PresenceSender::StatedMember { account, name } => {
            crate::shared::model::Person::StatedMember {
                account: ItemId::decode(account)?,
                name: name.clone(),
            }
        }
    };
    Some(PresenceUpdate {
        workspace: ItemId::decode(workspace)?,
        resource: ItemId::decode(resource)?,
        device: device.clone(),
        person,
        anchor: *anchor as usize,
        head: *head as usize,
    })
}

/// The interface's event for a worker report, if the interface shows it.
pub fn event(message: WorkerMessage) -> Option<BackendEvent> {
    Some(match message {
        WorkerMessage::Status { status: reported } => BackendEvent::Status(status(reported)),
        WorkerMessage::Changed {
            workspaces,
            documents,
            accounts,
            account_messages,
        } => BackendEvent::Changed {
            workspaces: ids(workspaces),
            documents: documents
                .iter()
                .filter_map(|(workspace, resource)| {
                    Some((ItemId::decode(workspace)?, ItemId::decode(resource)?))
                })
                .collect(),
            account: account_messages || !accounts.is_empty(),
        },
        WorkerMessage::Rejected { reason } => BackendEvent::Rejected(reason),
        WorkerMessage::EnrollmentPrompts { prompts } => BackendEvent::EnrollmentPrompts(
            prompts
                .into_iter()
                .filter_map(|prompt| {
                    Some(crate::shared::model::EnrollmentPromptItem {
                        emoji: prompt.emoji.as_slice().try_into().ok()?,
                        request: prompt.request,
                        description: prompt.description,
                        stored: prompt.stored,
                    })
                })
                .collect(),
        ),
        WorkerMessage::Warning { message } => BackendEvent::Warning(message),
        WorkerMessage::InvitationAccepted { invitation } => BackendEvent::InvitationAccepted {
            email: invitation.email,
            account: ItemId::decode(&invitation.account)?,
            workspace: ItemId::decode(&invitation.workspace)?,
        },
        WorkerMessage::Ready
        | WorkerMessage::Response { .. }
        | WorkerMessage::Enrollment { .. }
        | WorkerMessage::DevicesOnline { .. }
        | WorkerMessage::CaughtUp
        | WorkerMessage::Presence { .. } => return None,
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
            guest: self.is_guest(),
        }
    }

    fn waiting_invitations(&self) -> Reply<u32> {
        if self.is_guest() {
            return Box::pin(futures::future::ready(Ok(0)));
        }
        self.ask(Call::WaitingInvitations, |answer| match answer {
            Answer::WaitingInvitations { count } => Some(count),
            _ => None,
        })
    }

    fn workspaces(&self) -> Reply<Vec<WorkspaceItem>> {
        if self.is_guest() {
            let answer = self.transport.call(Call::GuestInfo);
            let slot = self.guest.clone();
            return Box::pin(async move {
                let info = match answer.await? {
                    Answer::Guest { guest } => {
                        *slot.borrow_mut() = Some(guest.clone());
                        guest
                    }
                    _ => return Err(crate::i18n::tr("web.unexpected").to_string()),
                };
                let Some(workspace) = ItemId::decode(&info.workspace) else {
                    return Ok(Vec::new());
                };
                Ok(vec![WorkspaceItem {
                    workspace,
                    name: Some(crate::i18n::tr("guest.shared_with_you").to_string()),
                    pending: false,
                    can_edit: info.level == refmd_web_api::ShareLevel::Edit && !info.revoked,
                }])
            });
        }
        self.ask(Call::Workspaces, |answer| match answer {
            Answer::Workspaces { workspaces } => Some(
                workspaces
                    .into_iter()
                    .filter_map(|workspace| {
                        Some(WorkspaceItem {
                            workspace: ItemId::decode(&workspace.id)?,
                            name: workspace.name,
                            pending: workspace.pending,
                            can_edit: workspace.can_edit,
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
        let answer = self.transport.call(Call::DocumentText {
            workspace: workspace.encode(),
            resource: resource.encode(),
        });
        let pending = self.pending.clone();
        Box::pin(async move {
            match answer.await? {
                Answer::Text {
                    text,
                    pending: fetching,
                } => {
                    if fetching {
                        pending.borrow_mut().insert((workspace, resource));
                    } else {
                        pending.borrow_mut().remove(&(workspace, resource));
                    }
                    Ok(text)
                }
                _ => Err(crate::i18n::tr("web.unexpected").to_string()),
            }
        })
    }

    fn document_pending(&self, workspace: ItemId, resource: ItemId) -> bool {
        self.pending.borrow().contains(&(workspace, resource))
    }

    fn search(&self, query: String) -> Reply<Vec<SearchItem>> {
        let answer = self.transport.call(Call::Search { query });
        let unindexed = self.unindexed.clone();
        Box::pin(async move {
            match answer.await? {
                Answer::Hits {
                    hits,
                    unindexed: waiting,
                } => {
                    unindexed.set(waiting);
                    Ok(hits
                        .into_iter()
                        .filter_map(|hit| {
                            Some(SearchItem {
                                workspace: ItemId::decode(&hit.workspace)?,
                                resource: ItemId::decode(&hit.resource)?,
                                title: hit.title,
                            })
                        })
                        .collect())
                }
                _ => Err(crate::i18n::tr("web.unexpected").to_string()),
            }
        })
    }

    fn unindexed_documents(&self) -> u64 {
        self.unindexed.get()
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

    fn forks(&self) -> Reply<Vec<crate::shared::forks::ForkItem>> {
        if self.is_guest() {
            return Box::pin(futures::future::ready(Ok(Vec::new())));
        }
        self.ask(Call::Forks, |answer| match answer {
            Answer::Forks { forks } => Some(
                forks
                    .iter()
                    .filter_map(crate::shared::forks::ForkItem::from_web)
                    .collect(),
            ),
            _ => None,
        })
    }

    fn dismiss_fork(&self, scope: crate::shared::forks::ForkScope) -> Reply<()> {
        self.done(Call::DismissFork {
            scope: scope.to_web(),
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

    fn connected(&self) -> bool {
        self.connected.get()
    }

    fn attach_bytes(
        &self,
        workspace: ItemId,
        resource: ItemId,
        name: String,
        data: Vec<u8>,
    ) -> Reply<(ItemId, String)> {
        let transport = self.transport.clone();
        Box::pin(async move {
            match transport
                .call(Call::Attach {
                    workspace: workspace.encode(),
                    resource: resource.encode(),
                    name,
                    data: refmd_web_api::encode_bytes(&data),
                })
                .await?
            {
                refmd_web_api::Reply::Attached { id, path } => {
                    let id =
                        ItemId::decode(&id).ok_or_else(|| "invalid attachment id".to_owned())?;
                    Ok((id, path))
                }
                _ => Err("unexpected reply".to_owned()),
            }
        })
    }

    fn document_attachments(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<std::collections::BTreeMap<String, ItemId>> {
        self.ask(
            Call::DocumentAttachments {
                workspace: workspace.encode(),
                resource: resource.encode(),
            },
            |answer| match answer {
                Answer::DocumentAttachments { entries } => Some(
                    entries
                        .into_iter()
                        .filter_map(|(path, id)| Some((path, ItemId::decode(&id)?)))
                        .collect(),
                ),
                _ => None,
            },
        )
    }

    fn own_display_name(&self) -> Reply<Option<String>> {
        self.ask(Call::MemberDisplayName, |answer| match answer {
            Answer::MemberDisplayName { name } => Some(name),
            _ => None,
        })
    }

    fn plugin_host(&self) -> Option<crate::shared::plugins::Host> {
        self.plugins.borrow().clone()
    }

    fn take_events(&self) -> Option<LocalBoxStream<'static, BackendEvent>> {
        self.events
            .borrow_mut()
            .take()
            .map(|events| events.boxed_local())
    }

    fn setting(&self, name: &str) -> Reply<Option<String>> {
        let call = Call::Setting {
            name: name.to_owned(),
        };
        self.ask(call, |answer| match answer {
            Answer::Setting { value } => Some(value),
            _ => None,
        })
    }

    fn set_setting(&self, name: &str, value: String) -> Reply<()> {
        self.done(Call::SetSetting {
            name: name.to_owned(),
            value,
        })
    }

    fn workspace_plugins(&self, workspace: ItemId) -> Reply<Option<String>> {
        let call = Call::WorkspacePlugins {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Setting { value } => Some(value),
            _ => None,
        })
    }

    fn set_workspace_plugins(&self, workspace: ItemId, value: String) -> Reply<()> {
        self.done(Call::SetWorkspacePlugins {
            workspace: workspace.encode(),
            value,
        })
    }

    fn open_presence(&self, workspace: ItemId, resource: ItemId) {
        self.notify(Call::OpenPresence {
            workspace: workspace.encode(),
            resource: resource.encode(),
        });
    }

    fn send_presence(&self, workspace: ItemId, resource: ItemId, anchor: usize, head: usize) {
        self.notify(Call::SendPresence {
            workspace: workspace.encode(),
            resource: resource.encode(),
            anchor: anchor as u64,
            head: head as u64,
        });
    }

    fn close_presence(&self, workspace: ItemId, resource: ItemId) {
        self.notify(Call::ClosePresence {
            workspace: workspace.encode(),
            resource: resource.encode(),
        });
    }

    fn take_presence(&self) -> Option<LocalBoxStream<'static, PresenceUpdate>> {
        self.presence
            .borrow_mut()
            .take()
            .map(|updates| updates.boxed_local())
    }
}

fn item(text: &str) -> Option<ItemId> {
    ItemId::decode(text)
}

fn document_items(documents: Vec<refmd_web_api::Document>) -> Vec<DocumentItem> {
    documents
        .into_iter()
        .filter_map(|document| {
            Some(DocumentItem {
                resource: item(&document.id)?,
                title: document.title,
                kind: document.kind,
                parent: document.parent.as_deref().and_then(item),
                trashed: document.trashed,
            })
        })
        .collect()
}

impl<T: Transport> Manage for WebBackend<T> {
    fn members(&self, workspace: ItemId) -> Reply<Members> {
        let call = Call::Members {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Members {
                members,
                roles,
                can_manage,
                can_manage_roles,
                can_configure,
                is_owner,
                can_delete_workspace,
                is_last_owner,
            } => Some(Members {
                members: members
                    .into_iter()
                    .filter_map(|member| {
                        Some(MemberItem {
                            account: item(&member.account)?,
                            role: item(&member.role)?,
                            role_name: member.role_name,
                            owner: member.owner,
                            you: member.you,
                            email: member.email,
                            name: member.name,
                            added_by: member.added_by,
                            safety_number: member.safety_number,
                            verified: member.verified,
                        })
                    })
                    .collect(),
                roles: roles
                    .into_iter()
                    .filter_map(|role| {
                        Some(RoleItem {
                            role: item(&role.id)?,
                            name: role.name,
                            permissions: role.permissions,
                        })
                    })
                    .collect(),
                can_manage,
                can_manage_roles,
                can_configure,
                is_owner,
                can_delete_workspace,
                is_last_owner,
            }),
            _ => None,
        })
    }

    fn invite(&self, workspace: ItemId, email: String, role: ItemId) -> Reply<Invited> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        let call = Call::Invite {
            workspace: workspace.encode(),
            email,
            role: role.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Invited { invited } => Some(match invited {
                refmd_web_api::Invited::Added {
                    account,
                    identity_changed,
                } => Invited::Added {
                    account: item(&account)?,
                    identity_changed,
                },
                refmd_web_api::Invited::AlreadyMember => Invited::AlreadyMember,
                refmd_web_api::Invited::Pending => Invited::Pending,
            }),
            _ => None,
        })
    }

    fn pending_invitations(&self, workspace: ItemId) -> Reply<Vec<PendingInvitationItem>> {
        let call = Call::PendingInvitations {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::PendingInvitations { invitations } => Some(
                invitations
                    .into_iter()
                    .map(|pending| PendingInvitationItem {
                        email: pending.email,
                        role_name: pending.role_name,
                        inviter: pending.inviter_email,
                        created: pending.created,
                        lapsed: pending.lapsed,
                        accepted: pending.accepted,
                    })
                    .collect(),
            ),
            _ => None,
        })
    }

    fn cancel_invitation(&self, workspace: ItemId, email: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::CancelInvitation {
            workspace: workspace.encode(),
            email,
        })
    }

    fn set_identity_verified(&self, account: ItemId, verified: bool) -> Reply<()> {
        self.done(Call::SetIdentityVerified {
            account: account.encode(),
            verified,
        })
    }

    fn change_member_role(&self, workspace: ItemId, account: ItemId, role: ItemId) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::ChangeMemberRole {
            workspace: workspace.encode(),
            account: account.encode(),
            role: role.encode(),
        })
    }

    fn remove_member(&self, workspace: ItemId, account: ItemId) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::RemoveMember {
            workspace: workspace.encode(),
            account: account.encode(),
        })
    }

    fn delete_workspace(&self, workspace: ItemId) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::DeleteWorkspace {
            workspace: workspace.encode(),
        })
    }

    fn promote_to_owner(&self, workspace: ItemId, account: ItemId) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::PromoteToOwner {
            workspace: workspace.encode(),
            account: account.encode(),
        })
    }

    fn transfer_ownership(
        &self,
        workspace: ItemId,
        account: ItemId,
        demote_to: ItemId,
    ) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::TransferOwnership {
            workspace: workspace.encode(),
            account: account.encode(),
            demote_to: demote_to.encode(),
        })
    }

    fn define_role(&self, workspace: ItemId, name: String, permissions: u16) -> Reply<ItemId> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        let call = Call::DefineRole {
            workspace: workspace.encode(),
            name,
            permissions,
        };
        self.ask(call, |answer| match answer {
            Answer::RoleCreated { role } => item(&role),
            _ => None,
        })
    }

    fn change_role(
        &self,
        workspace: ItemId,
        role: ItemId,
        name: String,
        permissions: u16,
    ) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::ChangeRole {
            workspace: workspace.encode(),
            role: role.encode(),
            name,
            permissions,
        })
    }

    fn delete_role(&self, workspace: ItemId, role: ItemId) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::DeleteRole {
            workspace: workspace.encode(),
            role: role.encode(),
        })
    }

    fn workspace_settings(&self, workspace: ItemId) -> Reply<Option<WorkspaceSettings>> {
        let call = Call::WorkspaceSettings {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::WorkspaceSettings { settings } => {
                Some(settings.map(|settings| WorkspaceSettings {
                    name: settings.name,
                    trash_days: settings.trash_days,
                    history_days: settings.history_days,
                }))
            }
            _ => None,
        })
    }

    fn retention(&self) -> Reply<Retention> {
        self.ask(Call::Retention, |answer| match answer {
            Answer::Retention { retention } => {
                let range = |range: refmd_web_api::DayRange| DayRange {
                    min: range.min,
                    max: range.max,
                };
                Some(Retention {
                    trash_days: range(retention.trash_days),
                    history_days: range(retention.history_days),
                })
            }
            _ => None,
        })
    }

    fn save_workspace_settings(&self, workspace: ItemId, settings: WorkspaceSettings) -> Reply<()> {
        self.done(Call::SaveWorkspaceSettings {
            workspace: workspace.encode(),
            settings: refmd_web_api::WorkspaceSettings {
                name: settings.name,
                trash_days: settings.trash_days,
                history_days: settings.history_days,
            },
        })
    }

    fn can_publish(&self, workspace: ItemId, resource: ItemId) -> Reply<bool> {
        let call = Call::CanPublish {
            workspace: workspace.encode(),
            resource: resource.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Allowed { allowed } => Some(allowed),
            _ => None,
        })
    }

    fn publication_draft(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<crate::shared::manage::PublicationDraft> {
        let call = Call::PublicationDraft {
            workspace: workspace.encode(),
            resource: resource.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::PublicationDraft { title, markdown } => {
                Some(crate::shared::manage::PublicationDraft { title, markdown })
            }
            _ => None,
        })
    }

    fn publish(
        &self,
        workspace: ItemId,
        resource: ItemId,
        publish: crate::shared::manage::Publish,
    ) -> Reply<String> {
        let call = Call::Publish {
            workspace: workspace.encode(),
            resource: resource.encode(),
            title: Some(publish.title),
            markdown: Some(publish.markdown),
            listed: publish.listed,
            language: Some(publish.language).filter(|tag| !tag.is_empty()),
            theme: publish.theme.map(|value| value.to_string()),
        };
        self.ask(call, |answer| match answer {
            Answer::Url { url } => url,
            _ => None,
        })
    }

    fn publication(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<Option<crate::shared::manage::PublicationState>> {
        let call = Call::PublicationStatus {
            workspace: workspace.encode(),
            resource: resource.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Publication { url, listed } => {
                Some(url.map(|url| crate::shared::manage::PublicationState { url, listed }))
            }
            _ => None,
        })
    }

    fn withdraw_publication(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
        self.done(Call::WithdrawPublication {
            workspace: workspace.encode(),
            resource: resource.encode(),
        })
    }

    fn change_device_workspaces(
        &self,
        device: ItemId,
        workspaces: Vec<ItemId>,
        edit: bool,
    ) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::ChangeDeviceWorkspaces {
            device: device.encode(),
            workspaces: workspaces.iter().map(ItemId::encode).collect(),
            edit,
        })
    }

    fn remove_device(&self, device: ItemId, recovery_key: Option<String>) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        let done = self.done(Call::RemoveDevice {
            device: device.encode(),
            recovery_key,
        });
        Box::pin(async move {
            done.await.map_err(|error| {
                if error == refmd_web_api::WRONG_RECOVERY_KEY {
                    crate::shared::manage::WRONG_RECOVERY_KEY.to_owned()
                } else {
                    error
                }
            })
        })
    }

    fn can_add_passkey(&self) -> bool {
        self.passkeys.get().is_some()
    }

    fn add_passkey(&self) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        match self.passkeys.get() {
            Some(add) => add(),
            None => Box::pin(futures::future::ready(Err(
                "This client can't add passkeys.".to_owned(),
            ))),
        }
    }

    fn display_name(&self) -> Reply<Option<String>> {
        self.ask(Call::MemberDisplayName, |answer| match answer {
            Answer::MemberDisplayName { name } => Some(name),
            _ => None,
        })
    }

    fn skipped_objects(&self) -> Reply<u64> {
        self.ask(Call::SkippedObjects, |answer| match answer {
            Answer::SkippedObjects { count } => Some(count),
            _ => None,
        })
    }

    fn set_display_name(&self, name: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::SetMemberDisplayName { name })
    }

    fn can_sign_out_everywhere(&self) -> bool {
        true
    }

    fn sign_out_everywhere(&self) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::SignOutEverywhere)
    }

    fn auth_methods(&self) -> Reply<Option<crate::shared::manage::AuthMethods>> {
        if !self.connected() {
            return Box::pin(futures::future::ready(Ok(None)));
        }
        self.ask(Call::AuthMethods, |answer| match answer {
            Answer::AuthMethods { methods } => Some(Some(methods)),
            _ => None,
        })
    }

    fn set_password(
        &self,
        current_password: Option<String>,
        reset_code: Option<String>,
        password: String,
        password_confirmation: String,
    ) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::SetPassword {
            current_password,
            reset_code,
            password,
            password_confirmation,
        })
    }

    fn request_password_reset_code(&self) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::RequestPasswordResetCode)
    }

    fn remove_password(&self) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::RemovePassword)
    }

    fn rename_passkey(&self, id: String, label: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::RenamePasskey { id, label })
    }

    fn delete_passkey(&self, id: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::DeletePasskey { id })
    }

    fn unlink_provider(&self, provider: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::UnlinkProvider { provider })
    }

    fn link_provider_url(&self, provider: &str) -> Option<String> {
        let origin = self.label.as_ref().trim_end_matches('/');
        if origin.starts_with("http://") || origin.starts_with("https://") {
            Some(format!("{origin}/account/link/{provider}"))
        } else {
            Some(format!("/account/link/{provider}"))
        }
    }

    fn request_email_change(&self, email: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::RequestEmailChange { email })
    }

    fn confirm_email_change(
        &self,
        email: String,
        code: String,
        current_password: Option<String>,
    ) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::ConfirmEmailChange {
            email,
            code,
            current_password,
        })
    }

    fn account_deletion_preview(&self) -> Reply<crate::shared::manage::AccountDeletionPreview> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.ask(Call::AccountDeletionPreview, |answer| match answer {
            Answer::AccountDeletionPreview { preview } => Some(preview),
            _ => None,
        })
    }

    fn send_delete_account_code(&self) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::SendDeleteAccountCode)
    }

    fn delete_account(&self, password: Option<String>, code: Option<String>) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::DeleteAccount { password, code })
    }

    fn account_usage(&self) -> Reply<Option<crate::shared::manage::AccountUsage>> {
        if !self.connected() {
            return Box::pin(futures::future::ready(Ok(None)));
        }
        self.ask(Call::AccountUsage, |answer| match answer {
            Answer::AccountUsage { usage } => Some(Some(usage)),
            _ => None,
        })
    }

    fn sessions(&self) -> Reply<Vec<crate::shared::manage::SessionItem>> {
        if !self.connected() {
            return Box::pin(futures::future::ready(Ok(Vec::new())));
        }
        self.ask(Call::Sessions, |answer| match answer {
            Answer::Sessions { sessions } => Some(sessions),
            _ => None,
        })
    }

    fn revoke_session(&self, kind: String, id: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::RevokeSession { kind, id })
    }

    fn received_invitations(&self) -> Reply<Vec<crate::shared::manage::ReceivedInvitationItem>> {
        if !self.connected() {
            return Box::pin(futures::future::ready(Ok(Vec::new())));
        }
        self.ask(Call::ReceivedInvitations, |answer| match answer {
            Answer::ReceivedInvitations { invitations } => Some(invitations),
            _ => None,
        })
    }

    fn decline_invitation(&self, id: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::DeclineInvitation { id })
    }

    fn resend_invitation(&self, workspace: ItemId, email: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::ResendInvitation {
            workspace: workspace.encode(),
            email,
        })
    }

    fn workspace_publications(
        &self,
        workspace: ItemId,
    ) -> Reply<Vec<crate::shared::manage::WorkspacePublicationItem>> {
        if !self.connected() {
            return Box::pin(futures::future::ready(Ok(Vec::new())));
        }
        self.ask(
            Call::WorkspacePublications {
                workspace: workspace.encode(),
            },
            |answer| match answer {
                Answer::WorkspacePublications { publications } => Some(publications),
                _ => None,
            },
        )
    }

    fn workspace_attachments(
        &self,
        workspace: ItemId,
    ) -> Reply<Vec<crate::shared::manage::WorkspaceAttachmentItem>> {
        self.ask(
            Call::WorkspaceAttachments {
                workspace: workspace.encode(),
            },
            |answer| match answer {
                Answer::WorkspaceAttachments { attachments } => Some(attachments),
                _ => None,
            },
        )
    }

    fn share_links(&self, workspace: ItemId) -> Reply<Links> {
        let call = Call::ShareLinks {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Links { links, can_share } => Some(Links {
                links: links
                    .into_iter()
                    .filter_map(|link| {
                        Some(LinkItem {
                            link: item(&link.id)?,
                            resource: item(&link.resource)?,
                            level: link.level,
                            expires: link.expires,
                            guest_limit: link.guest_limit,
                            invitee_name: link.invitee_name,
                            has_secret: link.has_secret,
                        })
                    })
                    .collect(),
                can_share,
            }),
            _ => None,
        })
    }

    fn create_share_link(
        &self,
        workspace: ItemId,
        resource: ItemId,
        level: ShareLevel,
        expires: Option<u64>,
    ) -> Reply<(ItemId, Option<String>)> {
        self.create_share_link_with(
            workspace,
            resource,
            level,
            crate::shared::manage::LinkSettings {
                expires,
                ..Default::default()
            },
        )
    }

    fn create_share_link_with(
        &self,
        workspace: ItemId,
        resource: ItemId,
        level: ShareLevel,
        settings: crate::shared::manage::LinkSettings,
    ) -> Reply<(ItemId, Option<String>)> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        let call = Call::CreateShareLink {
            workspace: workspace.encode(),
            resource: resource.encode(),
            level,
            expires: settings.expires,
            guest_limit: settings.guest_limit,
            invitee_name: settings.invitee_name,
            password: settings.password,
        };
        self.ask(call, |answer| match answer {
            Answer::LinkCreated { id, url } => Some((item(&id)?, url)),
            _ => None,
        })
    }

    fn share_link_url(&self, workspace: ItemId, link: ItemId) -> Reply<Option<String>> {
        let call = Call::ShareLinkUrl {
            workspace: workspace.encode(),
            link: link.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Url { url } => Some(url),
            _ => None,
        })
    }

    fn revoke_share_link(&self, workspace: ItemId, link: ItemId) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::RevokeShareLink {
            workspace: workspace.encode(),
            link: link.encode(),
        })
    }

    fn change_share_link(
        &self,
        workspace: ItemId,
        link: ItemId,
        expires: Option<u64>,
        guest_limit: Option<u32>,
    ) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::ChangeShareLink {
            workspace: workspace.encode(),
            link: link.encode(),
            expires,
            guest_limit,
        })
    }

    fn devices(&self) -> Reply<Vec<DeviceItem>> {
        self.ask(Call::Devices, |answer| match answer {
            Answer::Devices { devices } => Some(
                devices
                    .into_iter()
                    .filter_map(|device| {
                        Some(DeviceItem {
                            device: item(&device.id)?,
                            full: device.full,
                            revoked: device.revoked,
                            this_device: device.this_device,
                            scope: device.scope.iter().filter_map(|id| item(id)).collect(),
                            edit: device.edit,
                            name: device.name.clone(),
                        })
                    })
                    .collect(),
            ),
            _ => None,
        })
    }

    fn approve_enrollment(
        &self,
        request: String,
        emoji: [u8; 7],
        access: EnrollmentAccess,
    ) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        let (workspaces, edit) = match access {
            EnrollmentAccess::Full => (None, false),
            EnrollmentAccess::Limited { workspaces, edit } => {
                (Some(workspaces.iter().map(ItemId::encode).collect()), edit)
            }
        };
        self.done(Call::ApproveEnrollment {
            request,
            emoji: emoji.to_vec(),
            workspaces,
            edit,
        })
    }

    fn deny_enrollment(&self, request: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::DenyEnrollment { request })
    }

    fn trashed(&self, workspace: ItemId) -> Reply<Vec<DocumentItem>> {
        let call = Call::TrashedDocuments {
            workspace: workspace.encode(),
        };
        self.ask(call, |answer| match answer {
            Answer::Documents { documents } => Some(document_items(documents)),
            _ => None,
        })
    }

    fn can_purge(&self, workspace: ItemId) -> Reply<bool> {
        self.ask(
            Call::CanPurge {
                workspace: workspace.encode(),
            },
            |answer| match answer {
                Answer::Allowed { allowed } => Some(allowed),
                _ => None,
            },
        )
    }

    fn purge(&self, workspace: ItemId, resource: ItemId) -> Reply<()> {
        self.done(Call::PurgeDocument {
            workspace: workspace.encode(),
            resource: resource.encode(),
        })
    }

    fn notifications(&self) -> Reply<Vec<refmd_web_api::NotificationItem>> {
        self.ask(Call::Notifications, |answer| match answer {
            Answer::Notifications { items } => Some(items),
            _ => None,
        })
    }

    fn mark_notifications_read(&self, ids: Vec<String>) -> Reply<()> {
        self.done(Call::MarkNotificationsRead { ids })
    }
}

impl<T: Transport> Hooks for WebBackend<T> {
    fn apply_synced_language(&self, choice: Option<crate::i18n::Language>, cx: &mut gpui_kit::App) {
        if let Some(store) = self.language.get() {
            (store.apply_synced)(choice, cx);
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            let system = crate::i18n::system_language();
            #[cfg(target_arch = "wasm32")]
            let system: Option<String> = None;
            crate::i18n::apply(choice, system.as_deref());
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn start_nvim(
        &self,
        config: crate::shared::nvim::NvimConfig,
    ) -> Reply<Rc<dyn crate::shared::nvim::NvimRuntime>> {
        let result = crate::web::nvim::WebNvim::start(config)
            .map(|nvim| Rc::new(nvim) as Rc<dyn crate::shared::nvim::NvimRuntime>);
        Box::pin(futures::future::ready(result))
    }

    /// Offers a file a plugin exported as a download.
    fn save_file(
        _: &mut Workbench<Self>,
        name: String,
        content: Vec<u8>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        let message = match attachments::save(&name, &content) {
            Ok(()) => crate::i18n::tr_with("plugins.exported", &[("name", &name)]),
            Err(error) => crate::i18n::tr_with("plugins.save_failed", &[("error", &error)]),
        };
        crate::shared::workbench::notify(window, message, cx);
    }

    fn open_file(
        _: &mut Workbench<Self>,
        extensions: Vec<String>,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> crate::shared::plugins::ui::FileReply {
        transfer::picker::start_pick_file(&extensions)
    }

    /// The preview, with the blocks the renderer plugins draw.
    fn markdown_view(
        backend: &Rc<Self>,
        text: SharedString,
        workspace: ItemId,
        _window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> Option<gpui_kit::AnyView> {
        use gpui_kit::AppContext as _;
        let renderer = backend
            .renderer
            .borrow()
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(crate::shared::preview::NoRenderer));
        let images = backend.images_of(workspace, cx);
        let files = crate::shared::attachments::AttachedFiles::new(
            Rc::new(attachments::WebAttachments::new(backend)),
            workspace,
            cx,
        );
        let host = backend.plugin_host();
        Some(
            cx.new(|cx| {
                crate::shared::preview::Preview::new(text, renderer, cx)
                    .with_images(images)
                    .with_files(files, cx)
                    .with_plugin_host(host)
            })
            .into(),
        )
    }

    fn attachment_source(
        backend: &Rc<Self>,
    ) -> Option<Rc<dyn crate::shared::attachments::AttachmentSource>> {
        Some(Rc::new(attachments::WebAttachments::new(backend)))
    }

    fn block_renderer(
        backend: &Rc<Self>,
        _cx: &mut gpui_kit::App,
    ) -> Option<std::sync::Arc<dyn crate::shared::preview::BlockRenderer>> {
        backend.renderer.borrow().clone()
    }

    /// Offers an attachment as a download.
    fn save_attachment(
        _: &mut Workbench<Self>,
        name: String,
        content: Vec<u8>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        let message = match attachments::save(&name, &content) {
            Ok(()) => crate::i18n::tr_with("attachments.downloaded", &[("name", &name)]),
            Err(error) => crate::i18n::tr_with("plugins.save_failed", &[("error", &error)]),
        };
        crate::shared::workbench::notify(window, message, cx);
    }

    /// Opens an attachment in a new tab, or downloads it if the browser
    /// can't show it.
    fn open_attachment(
        _: &mut Workbench<Self>,
        name: String,
        content: Vec<u8>,
        _: &mut gpui_kit::Window,
        _: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Result<(), String> {
        attachments::open(&name, &content)
    }

    fn set_markdown_attachments(
        view: &gpui_kit::AnyView,
        attachments: std::collections::BTreeMap<String, ItemId>,
        cx: &mut gpui_kit::App,
    ) {
        if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>() {
            preview.update(cx, |preview, cx| preview.set_attachments(attachments, cx));
        }
    }

    fn set_markdown_document(view: &gpui_kit::AnyView, document: ItemId, cx: &mut gpui_kit::App) {
        if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>() {
            preview.update(cx, |preview, cx| preview.set_document(document, cx));
        }
    }

    /// Rendered editing draws the blocks the renderer plugins draw, and
    /// attached images, as the preview does.
    fn renders_block(source: &str) -> bool {
        crate::shared::preview::fenced_language(source)
            .is_some_and(|language| RENDERED.with(|rendered| rendered.borrow().contains(&language)))
            || crate::shared::preview::embeds_attachment(source)
    }

    fn pdf_fallback_fonts(
        text: &str,
        cx: &mut gpui_kit::App,
    ) -> futures::future::LocalBoxFuture<'static, Vec<serde_json::Value>> {
        #[cfg(target_arch = "wasm32")]
        {
            use base64ct::{Base64, Encoding as _};
            let subsets_fut = crate::web::fonts::subset_faces_for_text(text, cx);
            Box::pin(async move {
                subsets_fut
                    .await
                    .into_iter()
                    .map(|(name, bytes)| {
                        serde_json::json!({
                            "name": name,
                            "content": Base64::encode_string(&bytes),
                        })
                    })
                    .collect()
            })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (text, cx);
            Box::pin(futures::future::ready(Vec::new()))
        }
    }

    type Extra = panels::WebPanels<T>;

    fn extra(
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Self::Extra {
        panels::extra(window, cx)
    }

    /// The web client's own commands, which the command palette lists.
    fn palette_commands(
        workbench: &Workbench<Self>,
        cx: &gpui_kit::App,
    ) -> Vec<crate::shared::workbench::ClientCommand<Self>> {
        if workbench.is_guest() {
            return Vec::new();
        }
        palette::commands(workbench, cx)
    }

    fn status_actions(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return Vec::new();
        }
        panels::status_actions(workbench, cx)
    }

    fn ribbon_actions(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return Vec::new();
        }
        vec![
            crate::shared::shell::ribbon_button(
                "ribbon-members",
                gpui_kit::assets::IconName::Users,
                crate::i18n::tr("members.menu"),
                cx.listener(|this, _, window, cx| panels::open_members(this, window, cx)),
            ),
            crate::shared::shell::ribbon_button(
                "ribbon-trash",
                gpui_kit::assets::IconName::Trash,
                crate::i18n::tr("tree.trash"),
                cx.listener(|this, _, window, cx| panels::show_trash(this, window, cx)),
            ),
        ]
    }

    fn document_commands(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return panels::guest_document_commands(workbench, cx);
        }
        panels::document_commands(workbench, cx)
    }

    fn install_shared_plugin(
        workbench: &mut Workbench<Self>,
        url: String,
        hash: String,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        panels::install_shared_plugin(workbench, url, hash, window, cx);
    }

    fn document_menu(
        this: &gpui_kit::WeakEntity<Workbench<Self>>,
        menu: gpui_kit::component::menu::PopupMenu,
        _: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<gpui_kit::component::menu::PopupMenu>,
    ) -> gpui_kit::component::menu::PopupMenu {
        if this
            .upgrade()
            .is_some_and(|workbench| workbench.read(cx).is_guest())
        {
            return menu;
        }
        let editable = this
            .upgrade()
            .is_none_or(|workbench| workbench.read(cx).can_edit_open(cx));
        panels::document_menu(this, menu, editable)
    }

    fn prepare_side_views(
        workbench: &mut Workbench<Self>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        if workbench.is_guest() {
            return;
        }
        crate::shared::tags::side_details(workbench, window, cx);
    }

    fn folder_selected(
        workbench: &mut Workbench<Self>,
        folder: ItemId,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        if workbench.is_guest() {
            return;
        }
        panels::show_folder(workbench, folder, window, cx);
    }

    fn place_view(
        workbench: &Workbench<Self>,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Option<gpui_kit::AnyElement> {
        if workbench.is_guest() {
            return None;
        }
        match workbench.place {
            crate::shared::workbench::Place::Folder(folder)
                if workbench.documents.iter().any(|d| d.resource == folder) =>
            {
                Some(panels::render_folder(workbench, folder, cx))
            }
            _ => None,
        }
    }

    fn workspace_pages(
        workbench: &mut Workbench<Self>,
        workspace: ItemId,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        if workbench.is_guest() {
            return Vec::new();
        }
        panels::workspace_pages(workbench, workspace, window, cx)
    }

    fn sharing_view(
        workbench: &mut Workbench<Self>,
        document: (ItemId, ItemId),
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Option<gpui_kit::AnyView> {
        if workbench.is_guest() {
            return None;
        }
        Some(panels::sharing_entity(workbench, document, cx).into())
    }

    fn settings_pages(
        workbench: &mut Workbench<Self>,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) -> Vec<crate::shared::settings_view::SettingsPage> {
        if workbench.is_guest() {
            return Vec::new();
        }
        panels::settings_pages(workbench, window, cx)
    }

    fn changed(
        workbench: &mut Workbench<Self>,
        event: &BackendEvent,
        _: &mut gpui_kit::Window,
        cx: &mut gpui_kit::Context<Workbench<Self>>,
    ) {
        if workbench.is_guest() {
            return;
        }
        panels::changed(workbench, event, cx);
    }
}

mod attachments;
mod audit;
#[cfg(target_arch = "wasm32")]
pub(crate) mod browser_io;
mod palette;
mod panels;
mod references;
pub(crate) mod transfer;

#[cfg(target_arch = "wasm32")]
pub(crate) use transfer::picker::pick_file;

/// Where to go after signing in, as the server names it: an address of this
/// origin, resolved as the browser would resolve it and returned whole, or
/// `None` for anything else. Control characters, which browsers drop from
/// addresses, are refused rather than dropped, so that `/\t/other.example`
/// is not taken for a path.
pub fn same_origin_url(redirect: &str, origin: &str) -> Option<String> {
    if redirect.chars().any(char::is_control) {
        return None;
    }
    let base = url::Url::parse(origin).ok()?;
    let target = base.join(redirect).ok()?;
    (target.origin() == base.origin()).then(|| target.to_string())
}

/// Renders the blocks of `languages` in rendered editing, as the renderer
/// plugins turned on now draw them.
pub fn set_rendered_languages(languages: Vec<String>) {
    RENDERED.with(|rendered| *rendered.borrow_mut() = languages);
}

impl<T: Transport> WebBackend<T> {
    /// Lets the user pick a file and attaches it to a document; answers the
    /// Markdown link to insert, or `None` when the user cancels.
    pub fn attach_file(
        self: &Rc<Self>,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<Option<String>> {
        let this = self.clone();
        Box::pin(async move {
            let Some((name, bytes)) = transfer::picker::pick_file().await? else {
                return Ok(None);
            };
            let (_, path) = this
                .attach_bytes(workspace, resource, name.clone(), bytes)
                .await?;
            Ok(Some(crate::shared::preview::attachment_link(&name, &path)))
        })
    }

    /// The attached images of a workspace, which load through the worker.
    fn images_of(
        self: &Rc<Self>,
        workspace: ItemId,
        cx: &mut gpui_kit::App,
    ) -> std::sync::Arc<WebImages> {
        if let Some(images) = self.images.borrow().get(&workspace) {
            return images.clone();
        }
        let (jobs, mut queued) = mpsc::unbounded::<ItemId>();
        let images = std::sync::Arc::new(WebImages {
            cache: std::sync::Mutex::default(),
            generation: std::sync::atomic::AtomicU64::new(0),
            loading: std::sync::atomic::AtomicUsize::new(0),
            jobs,
        });
        let (this, loaded) = (Rc::downgrade(self), images.clone());
        cx.spawn(async move |_| {
            while let Some(attachment) = queued.next().await {
                let Some(backend) = this.upgrade() else {
                    break;
                };
                let call = Call::Attachment {
                    workspace: workspace.encode(),
                    attachment: attachment.encode(),
                };
                let data = backend.ask(call, |answer| match answer {
                    Answer::Attachment { data } => Some(data),
                    _ => None,
                });
                drop(backend);
                let rendered = match data.await {
                    Ok(Some(data)) => match refmd_web_api::decode_bytes(&data) {
                        Some(bytes) => crate::shared::preview::attached_image(bytes),
                        None => Rendered::Failed(
                            crate::i18n::tr("preview.attachment_unreadable").to_string(),
                        ),
                    },
                    Ok(None) => {
                        Rendered::Failed(crate::i18n::tr("preview.attachment_missing").to_string())
                    }
                    Err(error) => Rendered::Failed(error),
                };
                loaded.finished(attachment, rendered);
            }
        })
        .detach();
        self.images.borrow_mut().insert(workspace, images.clone());
        images
    }
}

use crate::shared::preview::Rendered;

/// The attached images of a workspace as the web preview draws them. The
/// preview reads them on any thread; the page loads them from the worker.
pub struct WebImages {
    cache: std::sync::Mutex<std::collections::HashMap<ItemId, Rendered>>,
    generation: std::sync::atomic::AtomicU64,
    loading: std::sync::atomic::AtomicUsize,
    jobs: mpsc::UnboundedSender<ItemId>,
}

impl WebImages {
    fn finished(&self, attachment: ItemId, rendered: Rendered) {
        use std::sync::atomic::Ordering;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(attachment, rendered);
        }
        self.loading.fetch_sub(1, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

impl crate::shared::preview::AttachedImages for WebImages {
    fn get(&self, attachment: ItemId) -> Rendered {
        use std::sync::atomic::Ordering;
        let Ok(mut cache) = self.cache.lock() else {
            return Rendered::Pending;
        };
        if let Some(rendered) = cache.get(&attachment) {
            return rendered.clone();
        }
        cache.insert(attachment, Rendered::Pending);
        self.loading.fetch_add(1, Ordering::Relaxed);
        let _ = self.jobs.unbounded_send(attachment);
        Rendered::Pending
    }

    #[cfg(test)]
    fn ready(&self, attachment: ItemId) -> bool {
        self.cache
            .lock()
            .is_ok_and(|cache| matches!(cache.get(&attachment), Some(Rendered::Image(..))))
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn busy(&self) -> bool {
        self.loading.load(std::sync::atomic::Ordering::Relaxed) > 0
    }
}

fn comment_thread(
    thread: refmd_web_api::MemberThread,
) -> Option<crate::shared::comments::CommentThread> {
    Some(crate::shared::comments::CommentThread {
        thread: item(&thread.id)?,
        resolved: thread.resolved,
        range: thread
            .range
            .map(|range| range.start as usize..range.end as usize),
        comments: thread
            .comments
            .into_iter()
            .filter_map(|comment| {
                Some(crate::shared::comments::Comment {
                    comment: item(&comment.id)?,
                    author: match comment.author.as_deref().and_then(item) {
                        Some(account) => crate::shared::comments::Author::Account {
                            account,
                            name: comment.author_email,
                        },
                        None => crate::shared::comments::Author::Guest { name: None },
                    },
                    text: comment.text,
                    created: comment.created,
                    edited: comment.edited,
                    deleted: comment.deleted,
                    mine: comment.mine,
                    pending: comment.pending,
                })
            })
            .collect(),
    })
}

fn guest_comment_thread(
    thread: refmd_web_api::GuestThread,
) -> Option<crate::shared::comments::CommentThread> {
    Some(crate::shared::comments::CommentThread {
        thread: ItemId::decode(&thread.id)?,
        resolved: thread.resolved,
        range: thread
            .range
            .map(|range| range.start as usize..range.end as usize),
        comments: thread
            .comments
            .into_iter()
            .filter_map(|comment| {
                Some(crate::shared::comments::Comment {
                    comment: ItemId::decode(&comment.id)?,
                    author: if comment.member {
                        crate::shared::comments::Author::Member
                    } else {
                        crate::shared::comments::Author::Guest {
                            name: comment.guest_name,
                        }
                    },
                    text: comment.text,
                    created: comment.created,
                    edited: comment.edited,
                    deleted: comment.deleted,
                    mine: comment.mine,
                    pending: comment.pending,
                })
            })
            .collect(),
    })
}

impl<T: Transport> crate::shared::comments::Comments for WebBackend<T> {
    fn comments(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<Vec<crate::shared::comments::CommentThread>> {
        if self.is_guest() {
            return self.ask(
                Call::GuestComments {
                    resource: resource.encode(),
                },
                |answer| match answer {
                    Answer::Comments { threads } => Some(
                        threads
                            .into_iter()
                            .filter_map(guest_comment_thread)
                            .collect(),
                    ),
                    _ => None,
                },
            );
        }
        self.ask(
            Call::DocumentComments {
                workspace: workspace.encode(),
                resource: resource.encode(),
            },
            |answer| match answer {
                Answer::MemberComments { threads } => {
                    Some(threads.into_iter().filter_map(comment_thread).collect())
                }
                _ => None,
            },
        )
    }

    fn post_comment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        thread: Option<ItemId>,
        range: Option<std::ops::Range<usize>>,
        text: String,
    ) -> Reply<()> {
        if self.is_guest() {
            let answer = self.transport.call(Call::GuestComment {
                resource: resource.encode(),
                thread: thread.map(|thread| thread.encode()),
                range: range.map(|range| range.start as u64..range.end as u64),
                text,
            });
            return Box::pin(async move { answer.await.map(|_| ()) });
        }
        self.done(Call::PostComment {
            workspace: workspace.encode(),
            resource: resource.encode(),
            thread: thread.map(|thread| thread.encode()),
            range: range.map(|range| range.start as u64..range.end as u64),
            text,
        })
    }

    fn edit_comment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        comment: ItemId,
        text: String,
    ) -> Reply<()> {
        if self.is_guest() {
            return self.done(Call::GuestEditComment {
                resource: resource.encode(),
                comment: comment.encode(),
                text,
            });
        }
        self.done(Call::EditComment {
            workspace: workspace.encode(),
            resource: resource.encode(),
            comment: comment.encode(),
            text,
        })
    }

    fn delete_comment(&self, workspace: ItemId, resource: ItemId, comment: ItemId) -> Reply<()> {
        if self.is_guest() {
            return self.done(Call::GuestDeleteComment {
                resource: resource.encode(),
                comment: comment.encode(),
            });
        }
        self.done(Call::DeleteComment {
            workspace: workspace.encode(),
            resource: resource.encode(),
            comment: comment.encode(),
        })
    }

    fn resolve_thread(
        &self,
        workspace: ItemId,
        resource: ItemId,
        thread: ItemId,
        resolved: bool,
    ) -> Reply<()> {
        if self.is_guest() {
            return self.done(Call::GuestResolveThread {
                resource: resource.encode(),
                thread: thread.encode(),
                resolved,
            });
        }
        self.done(Call::ResolveThread {
            workspace: workspace.encode(),
            resource: resource.encode(),
            thread: thread.encode(),
            resolved,
        })
    }

    fn comment_abilities(&self) -> crate::shared::comments::Abilities {
        let comment = self
            .guest
            .borrow()
            .as_ref()
            .is_none_or(|guest| guest.can_comment);
        crate::shared::comments::Abilities {
            comment,
            edit_own: comment,
            delete_own: comment,
            resolve: comment,
        }
    }

    fn comment_mentions(&self) -> bool {
        !self.is_guest()
    }
}

fn web_version(version: crate::shared::history::DocumentVersion) -> refmd_web_api::Version {
    refmd_web_api::Version {
        peer: version.peer,
        counter: version.counter,
        at: version.at,
        author: version.author.map(|author| author.encode()),
        author_email: None,
        mine: version.mine,
        own_account: version.own_account,
    }
}

impl<T: Transport> crate::shared::history::History for WebBackend<T> {
    fn versions(
        &self,
        workspace: ItemId,
        resource: ItemId,
    ) -> Reply<crate::shared::history::Versions> {
        self.ask(
            Call::Versions {
                workspace: workspace.encode(),
                resource: resource.encode(),
            },
            |answer| match answer {
                Answer::Versions { versions, can_edit } => Some(crate::shared::history::Versions {
                    versions: versions
                        .into_iter()
                        .map(|version| {
                            (
                                crate::shared::history::DocumentVersion {
                                    peer: version.peer,
                                    counter: version.counter,
                                    at: version.at,
                                    author: version.author.as_deref().and_then(item),
                                    mine: version.mine,
                                    own_account: version.own_account,
                                },
                                version.author_email,
                            )
                        })
                        .collect(),
                    can_edit,
                }),
                _ => None,
            },
        )
    }

    fn version_text(
        &self,
        workspace: ItemId,
        resource: ItemId,
        version: crate::shared::history::DocumentVersion,
    ) -> Reply<Option<String>> {
        self.ask(
            Call::VersionText {
                workspace: workspace.encode(),
                resource: resource.encode(),
                version: web_version(version),
            },
            |answer| match answer {
                Answer::VersionText { text } => Some(text),
                _ => None,
            },
        )
    }

    fn restore_version(
        &self,
        workspace: ItemId,
        resource: ItemId,
        version: crate::shared::history::DocumentVersion,
    ) -> Reply<()> {
        self.done(Call::RestoreVersion {
            workspace: workspace.encode(),
            resource: resource.encode(),
            version: web_version(version),
        })
    }
}
mod zip;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod fork_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
