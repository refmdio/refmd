//! [`Backend`] implementation for [`WebBackend`].

use futures::stream::{LocalBoxStream, StreamExt as _};
use gpui_kit::SharedString;
use refmd_model::{Call, Reply as Answer};

use super::{Transport, WebBackend, item};
use crate::shared::{
    Backend, BackendEvent, DocumentItem, Features, ItemId, PresenceUpdate, Reply, SearchItem,
    WorkspaceItem,
};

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
                let editable = info.level == refmd_model::ShareLevel::Edit && !info.revoked;
                Ok(vec![WorkspaceItem {
                    workspace,
                    name: Some(crate::i18n::tr("guest.shared_with_you").to_string()),
                    pending: false,
                    can_edit: editable,
                    personal: false,
                    permissions: if editable {
                        refmd_model::Permission::Edit.bit()
                    } else {
                        0
                    },
                    owned_by_other: true,
                    owner_name: None,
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
                            personal: workspace.personal,
                            permissions: workspace.permissions,
                            owned_by_other: workspace.owned_by_other,
                            owner_name: workspace.owner_name,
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
                                snippet: hit.snippet,
                                line: hit.line,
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
            Answer::Forks { forks } => Some(forks.iter().filter_map(fork_from_web).collect()),
            _ => None,
        })
    }

    fn dismiss_fork(&self, scope: crate::shared::forks::ForkScope) -> Reply<()> {
        self.done(Call::DismissFork {
            scope: fork_scope_to_web(scope),
        })
    }

    fn federation_warnings(&self) -> Reply<Vec<crate::shared::forks::FederationWarningItem>> {
        if self.is_guest() {
            return Box::pin(futures::future::ready(Ok(Vec::new())));
        }
        self.ask(Call::FederationWarnings, |answer| match answer {
            Answer::FederationWarnings { warnings } => Some(
                warnings
                    .iter()
                    .filter_map(federation_warning_from_web)
                    .collect(),
            ),
            _ => None,
        })
    }

    fn dismiss_federation_warning(&self, workspace: ItemId, warning_kind: &str) -> Reply<()> {
        self.done(Call::DismissFederationWarning {
            workspace: workspace.encode(),
            warning_kind: warning_kind.to_owned(),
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
                    data: refmd_model::encode_bytes(&data),
                })
                .await?
            {
                refmd_model::Reply::Attached { id, path } => {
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

    fn send_view_presence(
        &self,
        workspace: ItemId,
        resource: ItemId,
        plugin: String,
        view: String,
        state: Option<String>,
    ) {
        self.notify(Call::SendViewPresence {
            workspace: workspace.encode(),
            resource: resource.encode(),
            plugin,
            view,
            state,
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

pub(super) fn document_items(documents: Vec<refmd_model::Document>) -> Vec<DocumentItem> {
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

fn federation_warning_from_web(
    warning: &refmd_model::FederationWarning,
) -> Option<crate::shared::forks::FederationWarningItem> {
    Some(crate::shared::forks::FederationWarningItem {
        workspace: ItemId::decode(&warning.workspace)?,
        warning_kind: warning.warning_kind.clone(),
        detail: warning.detail.clone(),
        recorded_at: warning.recorded_at,
    })
}

fn fork_from_web(fork: &refmd_model::Fork) -> Option<crate::shared::forks::ForkItem> {
    use crate::shared::forks::{ForkEvidence, ForkItem, ForkScope};
    let scope = match &fork.scope {
        refmd_model::ForkScope::Workspace { id } => ForkScope::Workspace(ItemId::decode(id)?),
        refmd_model::ForkScope::Account { id, own } => ForkScope::Account {
            account: ItemId::decode(id)?,
            own: *own,
        },
    };
    let evidence = match fork.evidence {
        refmd_model::ForkEvidence::SecondEntry => ForkEvidence::SecondEntry(fork.sequence),
        refmd_model::ForkEvidence::OtherHistory => ForkEvidence::OtherHistory(fork.sequence),
        refmd_model::ForkEvidence::ConflictingObject => ForkEvidence::ConflictingObject,
        refmd_model::ForkEvidence::SecondRecord => ForkEvidence::SecondRecord(fork.sequence),
    };
    Some(ForkItem { scope, evidence })
}

fn fork_scope_to_web(scope: crate::shared::forks::ForkScope) -> refmd_model::ForkScope {
    use crate::shared::forks::ForkScope;
    match scope {
        ForkScope::Workspace(workspace) => refmd_model::ForkScope::Workspace {
            id: workspace.encode(),
        },
        ForkScope::Account { account, own } => refmd_model::ForkScope::Account {
            id: account.encode(),
            own,
        },
    }
}
