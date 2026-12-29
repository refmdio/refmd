//! The shared interface over the web backend, with an engine worker held in
//! memory that answers each request later, through its JSON messages.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use futures::future::LocalBoxFuture;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext as _, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};
use refmd_model::{
    Call, Document, Hit, Invitation, Reply as Answer, Request, WorkerMessage, Workspace, decode_id,
    encode_id,
};

use super::{Transport, WebBackend, event};
use crate::shared::workbench::Workbench;
use crate::shared::{BackendEvent, ItemId, Status};

/// Pending once before it is ready, like a message to a worker and back.
struct Later(bool);

impl Future for Later {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[derive(Default)]
struct Worker {
    workspaces: Vec<Workspace>,
    documents: BTreeMap<String, Vec<Document>>,
    texts: BTreeMap<(String, String), String>,
    requests: Vec<Call>,
    settings: BTreeMap<String, String>,
    waiting_invitations: u32,
    notifications: Vec<refmd_model::NotificationItem>,
    federated_invites: Vec<refmd_model::FederatedInviteItem>,
    received_invitations: Vec<refmd_model::ReceivedInvitationItem>,
    next: u8,
}

impl Worker {
    fn id(&mut self) -> String {
        self.next += 1;
        encode_id(&[self.next; 16])
    }

    fn answer(&mut self, call: Call) -> Result<Answer, String> {
        self.requests.push(call.clone());
        Ok(match call {
            Call::Workspaces => Answer::Workspaces {
                workspaces: self.workspaces.clone(),
            },
            Call::Documents { workspace } => Answer::Documents {
                documents: self.documents.get(&workspace).cloned().unwrap_or_default(),
            },
            Call::DocumentText {
                workspace,
                resource,
            } => Answer::Text {
                pending: false,
                text: self
                    .texts
                    .get(&(workspace, resource))
                    .cloned()
                    .unwrap_or_default(),
            },
            Call::Search { query } => Answer::Hits {
                unindexed: 0,
                hits: self
                    .texts
                    .iter()
                    .filter(|(_, text)| text.contains(&query))
                    .filter_map(|((workspace, resource), _)| {
                        let title = self.documents[workspace]
                            .iter()
                            .find(|document| &document.id == resource)?
                            .title
                            .clone();
                        Some(Hit {
                            workspace: workspace.clone(),
                            resource: resource.clone(),
                            title,
                            snippet: None,
                            line: None,
                        })
                    })
                    .collect(),
            },
            Call::CreateWorkspace { name } => {
                let id = self.id();
                self.workspaces.push(Workspace {
                    id: id.clone(),
                    name: Some(name),
                    pending: true,
                    can_edit: true,
                    personal: true,
                    permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
                    owned_by_other: false,
                    owner_name: None,
                });
                Answer::Created { id }
            }
            Call::CreateDocument {
                workspace,
                title,
                kind,
                parent,
            } => {
                let id = self.id();
                self.documents.entry(workspace).or_default().push(Document {
                    id: id.clone(),
                    title,
                    kind,
                    parent,
                    trashed: None,
                });
                Answer::Created { id }
            }
            Call::SetText {
                workspace,
                resource,
                text,
            } => {
                self.texts.insert((workspace, resource), text);
                Answer::Done
            }
            Call::Rename {
                workspace,
                resource,
                title,
            } => {
                let document = self
                    .documents
                    .get_mut(&workspace)
                    .and_then(|documents| documents.iter_mut().find(|d| d.id == resource))
                    .ok_or("No such document.")?;
                document.title = title;
                Answer::Done
            }
            Call::TrashDocument { .. }
            | Call::OpenPresence { .. }
            | Call::SendPresence { .. }
            | Call::SendViewPresence { .. }
            | Call::ClosePresence { .. } => Answer::Done,
            Call::Members { .. } => Answer::Members {
                members: vec![
                    refmd_model::Member {
                        account: encode_id(&[9; 16]),
                        role: encode_id(&[0; 16]),
                        role_name: "Owner".into(),
                        owner: true,
                        you: true,
                        email: None,
                        name: None,
                        added_by: None,
                        safety_number: None,
                        verified: false,
                        home_server: None,
                    },
                    refmd_model::Member {
                        account: encode_id(&[5; 16]),
                        role: encode_id(&[8; 16]),
                        role_name: "Editor".into(),
                        owner: false,
                        you: false,
                        email: Some("ada@example.com".into()),
                        name: Some("Ada Lovelace".into()),
                        added_by: Some("Alice".into()),
                        safety_number: Some("12345 67890".into()),
                        // As the worker stores it: the last mark sent.
                        verified: self.requests.iter().rev().find_map(|call| match call {
                            Call::SetIdentityVerified { verified, .. } => Some(*verified),
                            _ => None,
                        }) == Some(true),
                        home_server: None,
                    },
                ],
                roles: vec![
                    refmd_model::Role {
                        id: encode_id(&[7; 16]),
                        name: "Viewer".into(),
                        permissions: 0,
                    },
                    refmd_model::Role {
                        id: encode_id(&[8; 16]),
                        name: "Editor".into(),
                        permissions: 0x3b,
                    },
                ],
                can_manage: true,
                can_manage_roles: true,
                can_configure: true,
                is_owner: true,
                can_delete_workspace: true,
                is_last_owner: true,
            },
            Call::DeleteWorkspace { .. }
            | Call::PromoteToOwner { .. }
            | Call::TransferOwnership { .. } => Answer::Done,
            Call::WorkspaceSettings { .. } => Answer::WorkspaceSettings {
                settings: Some(refmd_model::WorkspaceSettings {
                    name: "Team".into(),
                    trash_days: 30,
                    history_days: 90,
                }),
            },
            Call::SaveWorkspaceSettings { .. } => Answer::Done,
            Call::Invite { email, .. } => Answer::Invited {
                invited: if email == "ada@example.com" {
                    refmd_model::Invited::Added {
                        account: encode_id(&[5; 16]),
                        identity_changed: false,
                    }
                } else {
                    refmd_model::Invited::Pending
                },
            },
            Call::PublicationDraft { .. } => Answer::PublicationDraft {
                title: "Plan".to_owned(),
                markdown: "# Plan".to_owned(),
            },
            Call::Publish { .. } => Answer::Url {
                url: Some("https://refmd.example/p/plan".to_owned()),
            },
            Call::PublicationStatus { .. } => Answer::Publication {
                url: Some("https://refmd.example/p/plan".to_owned()),
                listed: true,
            },
            Call::SetIdentityVerified { .. }
            | Call::CancelInvitation { .. }
            | Call::RestoreDocument { .. }
            | Call::ChangeDeviceWorkspaces { .. } => Answer::Done,
            Call::PendingInvitations { .. } => Answer::PendingInvitations {
                invitations: vec![refmd_model::PendingInvitation {
                    email: "new@example.com".into(),
                    role: encode_id(&[8; 16]),
                    role_name: "Editor".into(),
                    inviter: Some(encode_id(&[9; 16])),
                    inviter_email: None,
                    created: 1_700_000_000_000,
                    lapsed: false,
                    accepted: false,
                }],
            },
            Call::RemoveDevice { recovery_key, .. } => {
                if recovery_key.as_deref() == Some("wrong") {
                    return Err(refmd_model::WRONG_RECOVERY_KEY.to_owned());
                }
                Answer::Done
            }
            Call::TrashedDocuments { workspace } => Answer::Documents {
                documents: self
                    .documents
                    .get(&workspace)
                    .into_iter()
                    .flatten()
                    .filter(|document| document.trashed.is_some())
                    .cloned()
                    .collect(),
            },
            Call::CanPurge { .. } => Answer::Allowed { allowed: true },
            Call::Setting { name } => Answer::Setting {
                value: self.settings.get(&name).cloned(),
            },
            Call::SetSetting { name, value } => {
                self.settings.insert(name, value);
                Answer::Done
            }
            Call::Attach { name, .. } => Answer::Attached {
                id: encode_id(&[9; 16]),
                path: format!("./attachments/{name}"),
            },
            Call::DocumentAttachments { .. } => Answer::DocumentAttachments {
                entries: Vec::new(),
            },
            Call::AttachmentStatus { .. } => Answer::AttachmentStatus {
                status: Some(refmd_model::AttachmentStatus {
                    chunks: 1,
                    held: 0,
                    size: None,
                }),
            },
            Call::Attachment { .. } => Answer::Attachment {
                data: Some(refmd_model::encode_bytes(b"hello")),
            },
            Call::MemberDisplayName => Answer::MemberDisplayName {
                name: self.requests.iter().rev().find_map(|call| match call {
                    Call::SetMemberDisplayName { name } => Some(name.clone()),
                    _ => None,
                }),
            },
            Call::SetMemberDisplayName { .. } => Answer::Done,
            Call::GuestInfo => Answer::Guest {
                guest: refmd_model::Guest {
                    workspace: self
                        .workspaces
                        .first()
                        .map(|w| w.id.clone())
                        .unwrap_or_else(|| encode_id(&[1; 16])),
                    resource: self
                        .documents
                        .values()
                        .next()
                        .and_then(|docs| docs.first())
                        .map(|doc| doc.id.clone()),
                    level: refmd_model::ShareLevel::Edit,
                    link: encode_id(&[3; 16]),
                    display_name: None,
                    names: Vec::new(),
                    revoked: false,
                    can_comment: true,
                },
            },
            Call::SetDisplayName { .. } => Answer::Done,
            Call::GuestComments { .. } => Answer::Comments {
                threads: Vec::new(),
            },
            Call::PostComment { .. } => Answer::Done,
            Call::Versions { .. } => Answer::Versions {
                versions: Vec::new(),
                can_edit: true,
            },
            Call::CreateShareLink { .. } => Answer::LinkCreated {
                id: self.id(),
                url: Some("https://refmd.example/s/link".into()),
            },
            Call::SkippedObjects => Answer::SkippedObjects { count: 2 },
            Call::WaitingInvitations => Answer::WaitingInvitations {
                count: self.waiting_invitations,
            },
            Call::Notifications => Answer::Notifications {
                items: self.notifications.clone(),
            },
            Call::MarkNotificationsRead { ids } => {
                for item in &mut self.notifications {
                    if ids.contains(&item.id) {
                        item.read = true;
                    }
                }
                Answer::Done
            }
            Call::FederatedInvites => Answer::FederatedInvites {
                invites: self.federated_invites.clone(),
            },
            Call::AcceptFederatedInvite { id, .. } => {
                let Some(pos) = self.federated_invites.iter().position(|inv| inv.id == id) else {
                    return Err("invitation_not_found".to_owned());
                };
                let inv = self.federated_invites.remove(pos);
                let ws_id = inv.workspace.clone();
                if !self.workspaces.iter().any(|w| w.id == ws_id) {
                    self.workspaces.push(Workspace {
                        id: ws_id.clone(),
                        name: inv.preview_name.or_else(|| Some("Federated Team".into())),
                        pending: false,
                        can_edit: true,
                        personal: false,
                        permissions: refmd_model::Permission::bits_of(
                            &refmd_model::Permission::ALL,
                        ),
                        owned_by_other: true,
                        owner_name: Some("Alice".into()),
                    });
                }
                Answer::FederatedInviteAccepted { workspace: ws_id }
            }
            Call::DeclineFederatedInvite { id } => {
                self.federated_invites.retain(|inv| inv.id != id);
                Answer::Done
            }
            Call::ReceivedInvitations => Answer::ReceivedInvitations {
                invitations: self.received_invitations.clone(),
            },
            Call::DeclineInvitation { id } => {
                self.received_invitations.retain(|inv| inv.id != id);
                self.waiting_invitations = self.waiting_invitations.saturating_sub(1);
                Answer::Done
            }
            other => return Err(format!("unsupported request: {other:?}")),
        })
    }
}

/// Sends each request through its JSON form, as the page does.
struct Memory(RefCell<Worker>);

impl Transport for Memory {
    fn call(&self, call: Call) -> LocalBoxFuture<'static, Result<Answer, String>> {
        let text = serde_json::to_string(&Request { id: 1, call }).unwrap();
        let request: Request = serde_json::from_str(&text).unwrap();
        let answer = self.0.borrow_mut().answer(request.call);
        let text = serde_json::to_string(&WorkerMessage::Response {
            id: 1,
            result: answer,
        })
        .unwrap();
        Box::pin(async move {
            Later(false).await;
            match serde_json::from_str(&text).unwrap() {
                WorkerMessage::Response { result, .. } => result,
                _ => unreachable!(),
            }
        })
    }
}

fn window_options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(1100.), px(760.)),
        ))),
        ..Default::default()
    }
}

#[gpui_kit::test]
fn the_shared_workbench_runs_on_the_engine_worker(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Connecting,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // A workspace created through the dialog, with Enter, is listed once the
    // worker answers, marked as waiting for the server, and created once:
    // Enter both submits the field and confirms the dialog.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("empty-action", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("name-input", cx);
        window.input("Team notes", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let created = worker
        .0
        .borrow()
        .requests
        .iter()
        .filter(|call| matches!(call, Call::CreateWorkspace { .. }))
        .count();
    assert_eq!(created, 1);
    let workspace = cx.read(|cx| {
        let workbench = workbench.read(cx);
        assert_eq!(workbench.workspaces().len(), 1);
        assert!(workbench.workspaces()[0].pending);
        workbench.selected_workspace().unwrap()
    });

    // A new document is titled and written, and the edits reach the worker
    // after a pause in typing.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-document", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Plan", cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("Hello", cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let document = cx.read(|cx| workbench.read(cx).editor().unwrap().read(cx).resource());
    let key = (workspace.encode(), document.encode());
    {
        let worker = worker.0.borrow();
        assert_eq!(worker.texts[&key], "Hello");
        assert_eq!(worker.documents[&key.0][0].title, "Plan");
    }

    // The worker's reports of a change from another member and of the
    // connection reach the editor and the status bar.
    worker
        .0
        .borrow_mut()
        .texts
        .insert(key.clone(), "Remote: Hello".to_owned());
    backend.report(WorkerMessage::Changed {
        workspaces: vec![key.0.clone()],
        documents: vec![key.clone()],
        accounts: Vec::new(),
        account_messages: false,
    });
    backend.report(WorkerMessage::Status {
        status: refmd_model::Status::Online,
    });
    cx.run_until_parked();
    let shown = cx.read(|cx| {
        workbench
            .read(cx)
            .editor()
            .unwrap()
            .read(cx)
            .body()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(shown, "Remote: Hello");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("sync-status").label(), Some("Syncing…"));
    })
    .unwrap();
    backend.report(WorkerMessage::CaughtUp);
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("sync-status").label(), Some("Synced"));
    })
    .unwrap();

    // Search goes to the worker.
    cx.update_window(handle, |_, window, cx| {
        window.click("view-search", cx);
        window.render_frame(cx);
        window.click("search", cx);
        window.input("Remote", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workbench.read(cx).result_titles()),
        vec!["Plan".to_owned()]
    );
}

#[test]
fn worker_reports_become_interface_events() {
    let account = encode_id(&[3; 16]);
    let workspace = encode_id(&[4; 16]);
    assert_eq!(
        event(WorkerMessage::InvitationAccepted {
            invitation: Invitation {
                email: "ada@example.com".into(),
                account: account.clone(),
                workspace: workspace.clone(),
                safety_number: None,
            },
        }),
        Some(BackendEvent::InvitationAccepted {
            email: "ada@example.com".into(),
            account: ItemId(decode_id(&account).unwrap()),
            workspace: ItemId([4; 16]),
        })
    );
    assert_eq!(
        event(WorkerMessage::Changed {
            workspaces: vec![workspace.clone(), "not an id".into()],
            documents: Vec::new(),
            accounts: vec![account],
            account_messages: false,
        }),
        Some(BackendEvent::Changed {
            workspaces: vec![ItemId([4; 16])],
            documents: Vec::new(),
            account: true,
        })
    );
    assert_eq!(
        event(WorkerMessage::Changed {
            workspaces: Vec::new(),
            documents: Vec::new(),
            accounts: Vec::new(),
            account_messages: true,
        }),
        Some(BackendEvent::Changed {
            workspaces: Vec::new(),
            documents: Vec::new(),
            account: true,
        })
    );
    assert_eq!(
        event(WorkerMessage::Status {
            status: refmd_model::Status::Offline {
                reason: "no network".into()
            },
        }),
        Some(BackendEvent::Status(Status::Offline("no network".into())))
    );
    assert_eq!(event(WorkerMessage::CaughtUp), Some(BackendEvent::CaughtUp));
    assert_eq!(event(WorkerMessage::Ready), None);
    assert_eq!(
        event(WorkerMessage::OpeningProgress {
            step: refmd_model::OpeningStep::LoadingWorkspaces,
            percent: Some(50),
        }),
        None
    );
}

#[test]
fn unexpected_and_failed_answers_are_errors() {
    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker.clone(), "https://refmd.example", Status::Online);
    let renamed = futures::executor::block_on(crate::shared::Backend::rename(
        &backend,
        ItemId([1; 16]),
        ItemId([2; 16]),
        "Title".into(),
    ));
    assert_eq!(renamed, Err("No such document.".to_owned()));
    let trashed = futures::executor::block_on(crate::shared::Backend::trash(
        &backend,
        ItemId([1; 16]),
        ItemId([2; 16]),
    ));
    assert_eq!(trashed, Ok(()));
    assert!(matches!(
        worker.0.borrow().requests.last(),
        Some(Call::TrashDocument { .. })
    ));
}

#[test]
fn settings_and_presence_go_through_the_worker() {
    use crate::shared::Backend as _;
    use futures::StreamExt as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker.clone(), "https://refmd.example", Status::Online);
    futures::executor::block_on(backend.set_setting("layout", "split".into())).unwrap();
    assert_eq!(
        futures::executor::block_on(backend.setting("layout")).unwrap(),
        Some("split".to_owned())
    );
    assert_eq!(
        futures::executor::block_on(backend.setting("keymap")).unwrap(),
        None
    );

    let (workspace, resource) = (ItemId([1; 16]), ItemId([2; 16]));
    backend.open_presence(workspace, resource);
    backend.send_presence(workspace, resource, 3, 7);
    backend.close_presence(workspace, resource);
    let sent: Vec<Call> = worker
        .0
        .borrow()
        .requests
        .iter()
        .rev()
        .take(3)
        .cloned()
        .collect();
    assert!(matches!(
        sent[1],
        Call::SendPresence {
            anchor: 3,
            head: 7,
            ..
        }
    ));

    // Others' selections arrive apart from the interface's events.
    let mut updates = backend.take_presence().unwrap();
    let report = |sender: refmd_model::PresenceSender| WorkerMessage::Presence {
        workspace: workspace.encode(),
        resource: resource.encode(),
        device: "ab".into(),
        sender,
        anchor: 1,
        head: 4,
        view_presence: None,
    };
    let member = ItemId([5; 16]);
    backend.report(report(refmd_model::PresenceSender::Member {
        account: member.encode(),
        email: Some("ada@example.com".into()),
    }));
    let update = futures::executor::block_on(updates.next()).unwrap();
    assert_eq!(
        (update.person.name().as_str(), update.anchor, update.head),
        ("ada@example.com", 1, 4)
    );
    // The worker says who sent it; the page names the person.
    for (sender, person) in [
        (
            refmd_model::PresenceSender::OwnDevice,
            crate::shared::model::Person::OwnDevice,
        ),
        (
            refmd_model::PresenceSender::Guest {
                name: Some("Ada".into()),
            },
            crate::shared::model::Person::Guest {
                name: Some("Ada".into()),
            },
        ),
        (
            refmd_model::PresenceSender::Member {
                account: member.encode(),
                email: None,
            },
            crate::shared::model::Person::Member {
                account: member,
                email: None,
            },
        ),
    ] {
        backend.report(report(sender));
        let update = futures::executor::block_on(updates.next()).unwrap();
        assert_eq!(update.person, person);
    }
    assert!(backend.take_presence().is_none(), "taken once");
}

/// A preview chosen before the document's text arrives from the worker, as
/// for a tab restored when the page opens, shows the text once it does, and
/// follows later changes from others.
#[gpui_kit::test]
fn a_preview_shows_text_that_arrives_after_it_opens(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let (workspace, document) = (encode_id(&[1; 16]), encode_id(&[2; 16]));
    {
        let mut state = worker.0.borrow_mut();
        state.workspaces.push(Workspace {
            id: workspace.clone(),
            name: Some("Notes".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        });
        state.documents.insert(
            workspace.clone(),
            vec![Document {
                id: document.clone(),
                title: "Plan".into(),
                kind: refmd_model::KIND_MARKDOWN.into(),
                parent: None,
                trashed: None,
            }],
        );
        state
            .texts
            .insert((workspace.clone(), document.clone()), "# Plan\n".into());
    }
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let resource = ItemId::decode(&document).unwrap();
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(resource, window, cx)
        });
        window.render_frame(cx);
        window.click(("toggle-reading", 1u64), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let shown = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let preview = workbench.read(cx).active_tab()?.rendered.clone()?;
            Some(preview.read(cx).text().to_owned())
        })
    };
    assert_eq!(shown(cx).as_deref(), Some("# Plan\n"));

    let key = (workspace.clone(), document.clone());
    worker
        .0
        .borrow_mut()
        .texts
        .insert(key.clone(), "# Plan\n\nShip it.\n".into());
    backend.report(WorkerMessage::Changed {
        workspaces: vec![workspace],
        documents: vec![key],
        accounts: Vec::new(),
        account_messages: false,
    });
    cx.run_until_parked();
    assert_eq!(shown(cx).as_deref(), Some("# Plan\n\nShip it.\n"));
}

/// An editor opened with an older title than the document's, as a tab
/// restored when the page opens, shows the document's title once the
/// worker answers.
#[gpui_kit::test]
fn an_editor_shows_the_document_s_current_title(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let worker = Rc::new(Memory(RefCell::default()));
    let (workspace, document) = (encode_id(&[1; 16]), encode_id(&[2; 16]));
    worker.0.borrow_mut().documents.insert(
        workspace.clone(),
        vec![Document {
            id: document.clone(),
            title: "Release plan".into(),
            kind: refmd_model::KIND_MARKDOWN.into(),
            parent: None,
            trashed: None,
        }],
    );
    let backend = Rc::new(WebBackend::new(
        worker,
        "https://refmd.example",
        Status::Online,
    ));
    let (workspace, document) = (
        ItemId::decode(&workspace).unwrap(),
        ItemId::decode(&document).unwrap(),
    );
    let (_, editor) = {
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| {
                crate::shared::editor::DocumentEditor::new(
                    backend, workspace, document, "", window, cx,
                )
            })
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let title = cx.read(|cx| editor.read(cx).title_input().read(cx).value().to_string());
    assert_eq!(title, "Release plan");
}

#[gpui_kit::test]
fn members_and_the_trash_open_from_the_workbench(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let workspace = encode_id(&[1; 16]);
    {
        let mut state = worker.0.borrow_mut();
        state.workspaces.push(Workspace {
            id: workspace.clone(),
            name: Some("Team".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        });
        state.documents.insert(
            workspace.clone(),
            vec![Document {
                id: encode_id(&[2; 16]),
                title: "Old plan".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: Some(5),
            }],
        );
    }
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    // The choice is recorded without changing the language of the tests.
    thread_local! {
        static CHOSEN: std::cell::Cell<Option<crate::i18n::Language>> =
            const { std::cell::Cell::new(None) };
    }
    backend.set_language_store(super::LanguageStore {
        chosen: || CHOSEN.with(std::cell::Cell::get),
        choose: |choice, _| CHOSEN.with(|chosen| chosen.set(choice)),
        apply_synced: |choice, _| CHOSEN.with(|chosen| chosen.set(choice)),
    });
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // The members sheet invites several addresses at once with the default
    // Editor role: an account is added, an address without one is invited.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("members.page"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("invite-email", cx);
        window.input("ada@example.com\nnew@example.com", cx);
        window.click("invite-member", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let invited: Vec<(String, String)> = worker
        .0
        .borrow()
        .requests
        .iter()
        .filter_map(|call| match call {
            Call::Invite { email, role, .. } => Some((email.clone(), role.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        invited,
        vec![
            ("ada@example.com".to_owned(), encode_id(&[8; 16])),
            ("new@example.com".to_owned(), encode_id(&[8; 16])),
        ]
    );

    // Members who may configure the workspace change its settings on the
    // General page.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::choose_page(window, &crate::i18n::tr("workspace_general.page"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        worker
            .0
            .borrow()
            .requests
            .iter()
            .any(|call| matches!(call, Call::SaveWorkspaceSettings { settings, .. } if settings.trash_days == 30))
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::choose_page(window, &crate::i18n::tr("members.page"), cx);
    })
    .unwrap();
    cx.run_until_parked();

    // The invitation the server holds is listed, and is cancelled from there.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, ("pending-invitation", 0usize), cx);
        assert!(window.find(("pending-invitation", 0usize)).visible());
        window.click(("cancel-invitation", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(worker.0.borrow().requests.iter().any(|call| matches!(
        call,
        Call::CancelInvitation { email, .. } if email == "new@example.com"
    )));

    // Ada's identity is verified from her row: the sheet shows the safety
    // number and marks her as verified.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, ("member", 1usize), cx);
        window.click(("member", 1usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::reveal(window, "verify-identity", cx);
        window.click("verify-identity", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("safety-number").label(), Some("12345 67890"));
        window.click("toggle-verified", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(worker.0.borrow().requests.iter().any(|call| matches!(
        call,
        Call::SetIdentityVerified { account, verified: true } if *account == encode_id(&[5; 16])
    )));
    // Her row and her details say so at once, without selecting her again.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let row = window.find(("member", 1usize)).label().map(str::to_owned);
        assert!(
            row.as_deref().is_some_and(|row| row.contains("verified")),
            "{row:?}"
        );
        assert!(
            window.find("verify-identity").visible(),
            "the details stay open"
        );
    })
    .unwrap();

    // The settings offer the choice of language.
    cx.update_window(handle, |_, window, cx| {
        window.close_dialog(cx);
        window.render_frame(cx);
        crate::shared::open_settings_page(window, &crate::i18n::tr("settings.appearance"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::choose_menu_item(window, "language-choice", "日本語", cx);
    })
    .unwrap();
    assert_eq!(
        CHOSEN.with(std::cell::Cell::get),
        crate::i18n::Language::from_tag("ja")
    );

    // The trash lists what is in it, and restores.
    cx.update_window(handle, |_, window, cx| {
        window.close_dialog(cx);
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("tree.trash"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let trashed = cx.read(|cx| {
        workbench
            .read(cx)
            .panels
            .trash
            .as_ref()
            .unwrap()
            .read(cx)
            .items()
            .len()
    });
    assert_eq!(trashed, 1);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("restore-document", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        worker
            .0
            .borrow()
            .requests
            .iter()
            .any(|call| matches!(call, Call::RestoreDocument { .. }))
    );
}

#[test]
fn membership_sharing_and_devices_wait_for_a_connection() {
    use crate::shared::Backend as _;
    use crate::shared::manage::Manage as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Offline(String::new()),
    );
    assert!(!backend.connected());
    let (workspace, role) = (ItemId([1; 16]), ItemId([8; 16]));
    let refused =
        futures::executor::block_on(backend.invite(workspace, "ada@example.com".into(), role));
    assert_eq!(
        refused.unwrap_err(),
        crate::i18n::tr("offline.needs_connection").to_string()
    );
    assert!(futures::executor::block_on(backend.deny_enrollment("AAAA".into())).is_err());
    assert!(worker.0.borrow().requests.is_empty(), "nothing was sent");
    // Documents still work offline.
    assert!(futures::executor::block_on(backend.workspaces()).is_ok());

    backend.report(WorkerMessage::Status {
        status: refmd_model::Status::Online,
    });
    assert!(backend.connected());
    assert!(
        futures::executor::block_on(backend.invite(workspace, "ada@example.com".into(), role))
            .is_ok()
    );
}

#[test]
fn passkeys_are_added_where_the_client_can() {
    use crate::shared::manage::Manage as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker, "https://refmd.example", Status::Online);
    assert!(!backend.can_add_passkey());
    assert!(futures::executor::block_on(backend.add_passkey()).is_err());
    backend.set_passkeys(|| Box::pin(futures::future::ready(Ok(()))));
    assert!(backend.can_add_passkey());
    assert!(futures::executor::block_on(backend.add_passkey()).is_ok());
    // Adding a passkey needs the server.
    backend.report(WorkerMessage::Status {
        status: refmd_model::Status::Offline {
            reason: String::new(),
        },
    });
    assert!(futures::executor::block_on(backend.add_passkey()).is_err());
}

#[test]
fn plugins_render_the_blocks_of_their_languages() {
    use crate::shared::Backend as _;
    use crate::shared::workbench::Hooks as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker, "https://refmd.example", Status::Online);
    assert!(backend.plugin_host().is_none());
    assert!(!WebBackend::<Memory>::renders_block("```mermaid\ngraph TD"));
    backend.set_plugins(
        crate::testing::TestPluginHost::empty(),
        std::sync::Arc::new(crate::shared::preview::NoRenderer),
        vec!["mermaid".to_owned()],
    );
    assert!(backend.plugin_host().is_some());
    assert!(WebBackend::<Memory>::renders_block("```mermaid\ngraph TD"));
    assert!(!WebBackend::<Memory>::renders_block(
        "```rust\nfn main() {}"
    ));
}

#[test]
fn comments_and_history_go_through_the_worker() {
    use crate::shared::comments::Comments as _;
    use crate::shared::history::History as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker.clone(), "https://refmd.example", Status::Online);
    let (workspace, resource) = (ItemId([1; 16]), ItemId([2; 16]));
    futures::executor::block_on(backend.post_comment(
        workspace,
        resource,
        None,
        Some(3..5),
        "Hi".into(),
    ))
    .unwrap();
    let versions = futures::executor::block_on(backend.versions(workspace, resource)).unwrap();
    assert!(versions.can_edit);
    let worker = worker.0.borrow();
    let calls = &worker.requests;
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::PostComment { range: Some(range), text, .. } if text == "Hi" && *range == (3..5)
    )));
    assert!(
        calls
            .iter()
            .any(|call| matches!(call, Call::Versions { .. }))
    );
}

#[test]
fn share_links_carry_their_guest_limit_and_invitee() {
    use crate::shared::manage::{LinkSettings, Manage as _};

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker.clone(), "https://refmd.example", Status::Online);
    let (_link_id, url) = futures::executor::block_on(backend.create_share_link_with(
        ItemId([1; 16]),
        ItemId([2; 16]),
        refmd_model::ShareLevel::Edit,
        LinkSettings {
            expires: None,
            guest_limit: Some(1),
            invitee_name: Some("Ada".into()),
            password: None,
        },
    ))
    .unwrap();
    assert_eq!(url.as_deref(), Some("https://refmd.example/s/link"));
    let worker = worker.0.borrow();
    assert!(worker.requests.iter().any(|call| matches!(
        call,
        Call::CreateShareLink { guest_limit: Some(1), invitee_name: Some(name), .. } if name == "Ada"
    )));
}

#[test]
fn the_plugins_sheet_and_renderers_follow_the_client() {
    use crate::shared::plugins::manager::Registry;
    use crate::shared::plugins::panel::PluginAdmin;
    use crate::shared::workbench::Hooks as _;

    use crate::testing::NoopPluginStore as NoStore;
    struct Admin(Registry);
    impl PluginAdmin for Admin {
        fn registry(&self) -> &Registry {
            &self.0
        }
        fn workspaces(&self) -> crate::shared::Reply<Vec<(String, String)>> {
            Box::pin(futures::future::ready(Ok(Vec::new())))
        }
        fn download(&self, _: url::Url, _: &mut gpui_kit::App) -> crate::shared::Reply<Vec<u8>> {
            Box::pin(futures::future::ready(Err("offline".into())))
        }
        fn pick_module(
            &self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::App,
        ) -> crate::shared::Reply<Option<Vec<u8>>> {
            Box::pin(futures::future::ready(Ok(None)))
        }
        fn enabled_changed(
            &self,
            _: &crate::shared::plugins::manager::Installed,
            _: bool,
            _: &mut gpui_kit::App,
        ) {
        }
    }

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker, "https://refmd.example", Status::Online);
    assert!(backend.plugin_admin().is_none());
    backend.set_plugin_admin(Rc::new(Admin(Registry::load(
        Box::new(NoStore),
        Vec::new(),
        Default::default(),
        |_| None,
    ))));
    assert!(backend.plugin_admin().is_some());
    super::set_rendered_languages(vec!["math".into()]);
    assert!(WebBackend::<Memory>::renders_block("```math\nx"));
    super::set_rendered_languages(Vec::new());
    assert!(!WebBackend::<Memory>::renders_block("```math\nx"));
}

#[test]
fn sign_in_returns_only_to_this_origin() {
    use super::same_origin_url;

    let origin = "https://refmd.example";
    assert_eq!(
        same_origin_url("/oauth/authorize?client_id=x#top", origin).as_deref(),
        Some("https://refmd.example/oauth/authorize?client_id=x#top")
    );
    assert_eq!(
        same_origin_url("/", origin).as_deref(),
        Some("https://refmd.example/")
    );
    for hostile in [
        "//evil.example",
        "/\\evil.example",
        "\\\\evil.example",
        "/\t/evil.example",
        "/\n/evil.example",
        "https://evil.example/",
        "http://refmd.example/",
        "javascript:alert(1)",
        "https://refmd.example.evil.example/",
    ] {
        assert_eq!(same_origin_url(hostile, origin), None, "{hostile:?}");
    }
    // A path the browser reads as starting with `//` stays on this origin,
    // as the whole address is returned.
    let dotted = same_origin_url("/.//evil.example", origin).unwrap();
    assert!(dotted.starts_with("https://refmd.example/"), "{dotted}");
}

#[gpui_kit::test]
fn the_palette_lists_and_runs_the_web_clients_commands(cx: &mut TestAppContext) {
    use crate::shared::workbench::Hooks as _;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let workspace = encode_id(&[1; 16]);
    let plan = encode_id(&[2; 16]);
    {
        let mut state = worker.0.borrow_mut();
        state.workspaces.push(Workspace {
            id: workspace.clone(),
            name: Some("Team".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        });
        state.documents.insert(
            workspace.clone(),
            vec![Document {
                id: plan.clone(),
                title: "Plan".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            }],
        );
    }
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let titles = |cx: &mut TestAppContext| -> Vec<String> {
        cx.read(|cx| {
            WebBackend::palette_commands(workbench.read(cx), cx)
                .into_iter()
                .map(|cmd| cmd.title.to_string())
                .collect()
        })
    };
    // Without an open document, only the workspace's and the account's.
    let before = titles(cx);
    assert!(
        before.contains(&crate::i18n::tr("members.menu").to_string()),
        "{before:?}"
    );
    assert!(!before.contains(&crate::i18n::tr("tree.move_to_trash").to_string()));

    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| {
            workbench.open_document(ItemId([2; 16]), window, cx)
        })
    })
    .unwrap();
    cx.run_until_parked();
    let after = titles(cx);
    for key in [
        "tree.share",
        "tags.menu",
        "tree.attach_menu",
        "history.menu",
        "tree.move_menu",
        "tree.move_to_trash",
        "members.menu",
        "audit.menu",
        "transfer.import_menu",
        "transfer.export_menu",
        "tree.trash",
        "account.menu",
    ] {
        let title = crate::i18n::tr(key).to_string();
        assert!(after.contains(&title), "{title}: {after:?}");
    }
    // The plugins sheet only where the client has plugins.
    assert!(!after.contains(&crate::i18n::tr("plugins.menu").to_string()));

    // Typing a command's title in the palette and pressing Enter runs it.
    let members = crate::i18n::tr("members.menu").to_string();
    cx.update_window(handle, |_, window, cx| window.press("ctrl-p", cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.input(&members, cx))
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.press("enter", cx))
        .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workbench.read(cx).members_panel().is_some()));
}

#[test]
fn a_limited_device_s_workspaces_change_through_the_worker() {
    use crate::shared::manage::Manage as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Offline(String::new()),
    );
    let (device, notes, ops) = (ItemId([4; 16]), ItemId([5; 16]), ItemId([6; 16]));
    assert!(
        futures::executor::block_on(backend.change_device_workspaces(device, vec![notes], false))
            .is_err()
    );
    assert!(worker.0.borrow().requests.is_empty(), "nothing was sent");
    backend.report(WorkerMessage::Status {
        status: refmd_model::Status::Online,
    });
    futures::executor::block_on(backend.change_device_workspaces(device, vec![notes, ops], true))
        .unwrap();
    assert_eq!(
        worker.0.borrow().requests.last(),
        Some(&Call::ChangeDeviceWorkspaces {
            device: device.encode(),
            workspaces: vec![notes.encode(), ops.encode()],
            edit: true,
        })
    );
}

#[test]
fn devices_are_removed_through_the_worker() {
    use crate::shared::manage::{Manage as _, WRONG_RECOVERY_KEY};

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker.clone(), "https://refmd.example", Status::Online);
    let device = ItemId([7; 16]);
    futures::executor::block_on(backend.remove_device(device, None)).unwrap();
    assert!(worker.0.borrow().requests.iter().any(|call| matches!(
        call,
        Call::RemoveDevice {
            recovery_key: None,
            ..
        }
    )));
    // A wrong recovery key is named as such, for the panel to say so.
    let refused = futures::executor::block_on(backend.remove_device(device, Some("wrong".into())));
    assert_eq!(refused.unwrap_err(), WRONG_RECOVERY_KEY);
}

/// Attachments come from the worker, which downloads what the browser lacks,
/// and leave the page as downloads or in a new tab.
#[test]
fn attachments_come_from_the_worker_and_leave_as_downloads_or_tabs() {
    use crate::shared::attachments::AttachmentSource as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let source = super::attachments::WebAttachments::new(&backend);
    let (workspace, attachment) = (ItemId([1; 16]), ItemId([2; 16]));
    let status = futures::executor::block_on(source.status(workspace, attachment))
        .unwrap()
        .unwrap();
    assert_eq!((status.chunks, status.held, status.size), (1, 0, None));
    let data = futures::executor::block_on(source.data(workspace, attachment)).unwrap();
    assert_eq!(data.as_deref(), Some(&b"hello"[..]));
    let requests = worker.0.borrow().requests.clone();
    assert!(requests.iter().any(|call| matches!(
        call,
        Call::AttachmentStatus { attachment: asked, .. } if *asked == attachment.encode()
    )));
    assert!(
        requests
            .iter()
            .any(|call| matches!(call, Call::Attachment { .. }))
    );

    super::attachments::save("report.pdf", b"pdf").unwrap();
    super::attachments::open("report.pdf", b"pdf").unwrap();
    let offered = super::attachments::OFFERED.with(|offered| offered.borrow().clone());
    assert_eq!(
        offered,
        vec![
            ("save", "report.pdf".to_owned(), 3),
            ("open", "report.pdf".to_owned(), 3)
        ]
    );
}

/// Publishing sends the finished text with the choice about search engines
/// and the interface language; the publication's state comes back from the
/// worker as the server reports it.
#[test]
fn publications_carry_their_text_listing_and_language() {
    use crate::shared::manage::{Manage as _, PublicationState, Publish};

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker.clone(), "https://refmd.example", Status::Online);
    let (workspace, document) = (ItemId([1; 16]), ItemId([2; 16]));
    let draft =
        futures::executor::block_on(backend.publication_draft(workspace, document)).unwrap();
    assert_eq!(draft.markdown, "# Plan");
    let url = futures::executor::block_on(backend.publish(
        workspace,
        document,
        Publish {
            title: draft.title,
            markdown: "# Plan\n\n![mermaid: graph TD](data:image/png;base64,AAAA)".to_owned(),
            listed: true,
            language: "ja".to_owned(),
            theme: Some(serde_json::json!({"mode": "dark"})),
        },
    ))
    .unwrap();
    assert_eq!(url, "https://refmd.example/p/plan");
    assert!(worker.0.borrow().requests.iter().any(|call| matches!(
        call,
        Call::Publish {
            title: Some(title),
            markdown: Some(markdown),
            listed: true,
            language: Some(language),
            theme: Some(theme),
            ..
        } if title == "Plan"
            && markdown.ends_with("base64,AAAA)")
            && language == "ja"
            && theme.contains("\"dark\"")
    )));
    assert_eq!(
        futures::executor::block_on(backend.publication(workspace, document)).unwrap(),
        Some(PublicationState {
            url: "https://refmd.example/p/plan".to_owned(),
            listed: true,
        })
    );
}

/// The web client's dialogs are named by their titles, and take
/// focus when they open and give it back when they close (WCAG 4.1.2,
/// 2.4.3), as the desktop's are.
#[gpui_kit::test]
fn dialogs_are_named_and_take_focus(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    worker.0.borrow_mut().workspaces.push(Workspace {
        id: encode_id(&[1; 16]),
        name: Some("Team".into()),
        pending: false,
        can_edit: true,
        personal: true,
        permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
        owned_by_other: false,
        owner_name: None,
    });
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    let before = cx
        .update_window(handle, |_, window, cx| window.focused(cx))
        .unwrap();

    // The workspace's dialog, named by the workspace, at its members; the
    // list of its pages has focus.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("members.page"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            gpui_kit::test::TestQueryExt::find_all_by_role(window, gpui_kit::Role::Dialog)
                .iter()
                .any(|dialog| dialog.label() == Some("Team"))
        );
        assert_eq!(window.find("settings-pages").focused(), Some(true));
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("settings-pages").is_none());
        assert_eq!(window.focused(cx), before, "focus came back");
    })
    .unwrap();

    // The settings, at the account, where they say the server; the list
    // of pages has focus, and Down shows the next page.
    cx.update_window(handle, |_, window, cx| {
        workbench.update(cx, |workbench, cx| workbench.open_account(window, cx))
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        let pages = window.find("settings-pages");
        assert_eq!(pages.role(), Some(gpui_kit::Role::TabList));
        assert_eq!(pages.focused(), Some(true));
        let content = window.find("settings-content");
        assert_eq!(content.label(), Some(&*crate::i18n::tr("account.title")));
        assert_eq!(
            window.find("signed-in-to").label(),
            Some("Signed in to refmd.example")
        );
        window.press("down", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("settings-content").label(),
            Some(&*crate::i18n::tr("settings.appearance"))
        );
    })
    .unwrap();
}

#[test]
fn skipped_objects_are_asked_of_the_worker() {
    use crate::shared::manage::Manage as _;

    let worker = Rc::new(Memory(RefCell::default()));
    let backend = WebBackend::new(worker.clone(), "https://refmd.example", Status::Online);
    assert_eq!(
        futures::executor::block_on(backend.skipped_objects()).unwrap(),
        2
    );
    assert_eq!(
        worker.0.borrow().requests.last(),
        Some(&Call::SkippedObjects)
    );
}

/// A member is listed by the name it published, with the address and who
/// added it as detail; the user's own name is saved from the Account sheet
/// (key hierarchy, section 6.9).
#[gpui_kit::test]
fn members_are_named_and_the_own_name_is_saved(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let workspace = encode_id(&[1; 16]);
    worker.0.borrow_mut().workspaces.push(Workspace {
        id: workspace.clone(),
        name: Some("Team".into()),
        pending: false,
        can_edit: true,
        personal: true,
        permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
        owned_by_other: false,
        owner_name: None,
    });
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, _workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        crate::shared::open_workspace_page(window, &crate::i18n::tr("members.page"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let row = window.find(("member", 1usize)).label().map(str::to_owned);
        assert_eq!(
            row.as_deref(),
            Some("Ada Lovelace, ada@example.com · added by Alice · Editor")
        );
        window.close_dialog(cx);
        window.render_frame(cx);
        crate::shared::open_settings_page(window, &crate::i18n::tr("account.title"), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("display-name", cx);
        window.input("Grace Hopper", cx);
        window.click("save-display-name", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(worker.0.borrow().requests.iter().any(|call| matches!(
        call,
        Call::SetMemberDisplayName { name } if name == "Grace Hopper"
    )));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("display-name-status").label(),
            Some(crate::i18n::tr("account.name_saved").as_ref())
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn guest_workbench_opens_shared_document_and_navigates_with_arrows(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let workspace = encode_id(&[1; 16]);
    let resource = encode_id(&[2; 16]);
    {
        let mut w = worker.0.borrow_mut();
        w.workspaces.push(Workspace {
            id: workspace.clone(),
            name: Some("Shared".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        });
        w.documents.insert(
            workspace.clone(),
            vec![Document {
                id: resource.clone(),
                title: "Shared note".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            }],
        );
        w.texts.insert(
            (workspace.clone(), resource.clone()),
            "First line\nSecond line".into(),
        );
    }
    let guest = refmd_model::Guest {
        workspace: workspace.clone(),
        resource: Some(resource.clone()),
        level: refmd_model::ShareLevel::Edit,
        link: encode_id(&[3; 16]),
        display_name: None,
        names: Vec::new(),
        revoked: false,
        can_comment: true,
    };
    let backend = Rc::new(WebBackend::new_guest(
        worker.clone(),
        guest,
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| {
                let mut wb = Workbench::new(backend, window, cx);
                wb.extra.init_guest_name(String::new(), window, cx);
                wb
            })
        })
        .expect("open guest test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let wb = workbench.read(cx);
        assert!(wb.is_guest());
        assert!(
            wb.editor().is_some(),
            "shared document should open automatically"
        );
        let rendered = wb
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .expect("edit link should open in Rendered mode");
        rendered.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("down", cx);
        window.render_frame(cx);
        let rendered = workbench
            .read(cx)
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .unwrap();
        let active = rendered.read(cx).active_range();
        assert_eq!(
            active,
            Some("First line\n".len().."First line\nSecond line".len()),
            "Down arrow in guest Workbench must move cursor to the next line"
        );
    })
    .unwrap();
    // Guest display name update goes through the worker.
    futures::executor::block_on(backend.set_guest_display_name("Guest Alice".into())).unwrap();
    assert_eq!(
        backend.guest().and_then(|g| g.display_name).as_deref(),
        Some("Guest Alice")
    );
}

#[gpui_kit::test]
fn live_remote_document_change_updates_rendered_and_preview_workbench(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let workspace = encode_id(&[1; 16]);
    let resource = encode_id(&[2; 16]);
    {
        let mut w = worker.0.borrow_mut();
        w.workspaces.push(Workspace {
            id: workspace.clone(),
            name: Some("Team".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        });
        w.documents.insert(
            workspace.clone(),
            vec![Document {
                id: resource.clone(),
                title: "Doc".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            }],
        );
        w.texts.insert(
            (workspace.clone(), resource.clone()),
            "First\nSecond".into(),
        );
    }
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| {
                let mut wb = Workbench::new(backend, window, cx);
                wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
                wb.open_initial_document(ItemId([2; 16]), window, cx);
                wb
            })
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let rendered = workbench
            .read(cx)
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .expect("opened in Rendered mode");
        assert_eq!(rendered.read(cx).text(), "First\nSecond");
        // Focus first line as if member is editing line 0.
        rendered.update(cx, |r, cx| r.edit_unit(0, false, window, cx));
    })
    .unwrap();

    // Remote (guest) edits the document and worker emits Changed.
    worker.0.borrow_mut().texts.insert(
        (workspace.clone(), resource.clone()),
        "First edited\nSecond edited".into(),
    );
    backend.report(WorkerMessage::Changed {
        workspaces: Vec::new(),
        documents: vec![(workspace.clone(), resource.clone())],
        accounts: Vec::new(),
        account_messages: false,
    });
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let rendered = workbench
            .read(cx)
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .unwrap();
        assert_eq!(
            rendered.read(cx).text(),
            "First edited\nSecond edited",
            "RenderedEditor must reflect live remote edits"
        );
        assert_eq!(
            rendered.read(cx).input().read(cx).value().as_ref(),
            "First edited",
            "Active line input must also reflect live remote edits"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pasting_clipboard_image_attaches_and_inserts_link_in_rendered_editor(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let workspace = encode_id(&[1; 16]);
    let resource = encode_id(&[2; 16]);
    {
        let mut w = worker.0.borrow_mut();
        w.workspaces.push(Workspace {
            id: workspace.clone(),
            name: Some("Team".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        });
        w.documents.insert(
            workspace.clone(),
            vec![Document {
                id: resource.clone(),
                title: "Doc".into(),
                kind: "markdown".into(),
                parent: None,
                trashed: None,
            }],
        );
        w.texts
            .insert((workspace.clone(), resource.clone()), "Hello".into());
    }
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| {
                let mut wb = Workbench::new(backend, window, cx);
                wb.set_open_mode(crate::shared::layout::OpenMode::Rendered, cx);
                wb.open_initial_document(ItemId([2; 16]), window, cx);
                wb
            })
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let rendered = workbench
            .read(cx)
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .expect("opened in Rendered mode");
        rendered.update(cx, |r, cx| r.edit_unit(0, true, window, cx));
        window.render_frame(cx);
        let image = gpui_kit::Image::from_bytes(
            gpui_kit::ImageFormat::Png,
            vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
        );
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_image(&image));
        window.dispatch_action(Box::new(gpui_kit::component::input::Paste), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let rendered = workbench
            .read(cx)
            .active_tab()
            .and_then(|open| open.rendered.clone())
            .unwrap();
        let text = rendered.read(cx).text().to_owned();
        assert!(
            text.contains("![pasted-image.png](./attachments/pasted-image.png)"),
            "pasting an image from clipboard must attach it and insert its Markdown link: {text:?}"
        );
    })
    .unwrap();
    assert!(
        worker
            .0
            .borrow()
            .requests
            .iter()
            .any(|call| matches!(call, Call::Attach { .. })),
        "clipboard image paste must call Call::Attach"
    );
}

#[gpui_kit::test]
fn account_messages_syncs_appearance_open_mode_keymap_language_and_nvim_live(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::shared::appearance::Appearance::init(
            Rc::new(crate::shared::appearance::NoStorage),
            false,
            cx,
        );
    });
    let worker = Rc::new(Memory(RefCell::default()));
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    thread_local! {
        static SYNCED_LANG: std::cell::Cell<Option<Option<crate::i18n::Language>>> =
            const { std::cell::Cell::new(None) };
    }
    SYNCED_LANG.with(|slot| slot.set(None));
    backend.set_language_store(super::LanguageStore {
        chosen: || SYNCED_LANG.with(std::cell::Cell::get).flatten(),
        choose: |choice, _| SYNCED_LANG.with(|slot| slot.set(Some(choice))),
        apply_synced: |choice, _| SYNCED_LANG.with(|slot| slot.set(Some(choice))),
    });
    let (_handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();
    worker.0.borrow_mut().requests.clear();

    // Simulate incoming AccountPreferences from another device:
    // engine sets `account_messages = true` with an empty `accounts` list.
    let mut custom_keymap = crate::shared::commands::Keymap::default();
    let shortcut = crate::shared::commands::parse("alt-shift-w").unwrap();
    custom_keymap.assign(
        crate::shared::commands::Command::ClosePane,
        Some(shortcut.clone()),
    );
    {
        let mut state = worker.0.borrow_mut();
        state.settings.insert(
            "appearance".into(),
            serde_json::json!({
                "mode": "dark",
                "theme": "high-contrast",
                "enforce_contrast": true,
                "show_ribbon": false
            })
            .to_string(),
        );
        state.settings.insert("open_mode".into(), "plain".into());
        state
            .settings
            .insert("keymap".into(), custom_keymap.to_json());
        state.settings.insert("language".into(), "ja".into());
        state
            .settings
            .insert("nvim_relative_line_numbers".into(), "true".into());
    }
    backend.report(WorkerMessage::Changed {
        workspaces: Vec::new(),
        documents: Vec::new(),
        accounts: Vec::new(),
        account_messages: true,
    });
    cx.run_until_parked();

    cx.read(|cx| {
        assert_eq!(
            crate::shared::appearance::Appearance::mode(cx),
            crate::shared::appearance::Mode::Dark
        );
        assert_eq!(
            crate::shared::appearance::Appearance::theme(cx),
            crate::shared::appearance::ThemeChoice::HighContrast
        );
        assert!(crate::shared::appearance::Appearance::enforce_contrast(cx));
        assert!(!crate::shared::appearance::Appearance::show_ribbon(cx));
        let wb = workbench.read(cx);
        assert_eq!(wb.editing.open_mode, crate::shared::layout::OpenMode::Plain);
        assert_eq!(
            wb.editing.keymap.command_for(&shortcut),
            Some(crate::shared::commands::Command::ClosePane)
        );
        assert!(wb.nvim.relative_line_numbers);
    });
    assert_eq!(
        SYNCED_LANG.with(std::cell::Cell::get),
        Some(Some(crate::i18n::Language::from_tag("ja").unwrap()))
    );
    assert!(
        !worker
            .0
            .borrow()
            .requests
            .iter()
            .any(|call| matches!(call, Call::SetSetting { .. })),
        "applying synced settings must not echo back Call::SetSetting"
    );

    // Switching language back to "auto" and nvim_relative_line_numbers to "false"
    // must also apply live without echoing back.
    {
        let mut state = worker.0.borrow_mut();
        state.settings.insert("language".into(), "auto".into());
        state
            .settings
            .insert("nvim_relative_line_numbers".into(), "false".into());
    }
    backend.report(WorkerMessage::Changed {
        workspaces: Vec::new(),
        documents: Vec::new(),
        accounts: Vec::new(),
        account_messages: true,
    });
    cx.run_until_parked();

    assert_eq!(SYNCED_LANG.with(std::cell::Cell::get), Some(None));
    assert!(!cx.read(|cx| workbench.read(cx).nvim.relative_line_numbers));
    assert!(
        !worker
            .0
            .borrow()
            .requests
            .iter()
            .any(|call| matches!(call, Call::SetSetting { .. })),
        "disabling synced settings must not echo back Call::SetSetting"
    );
}

#[gpui_kit::test]
fn deferred_plugin_state_hides_grants_prompt_until_restored(cx: &mut gpui_kit::TestAppContext) {
    use crate::shared::plugins::manager::{Official, Record, Registry};
    use crate::shared::preview::NoRenderer;
    use crate::shared::workbench::Workbench;
    use crate::testing::{NoopPluginStore as NoStore, TestPluginHost};
    use refmd_plugins::capability::{Capability, Grants};
    use refmd_plugins::manifest::Manifest;
    use std::collections::HashMap;
    use std::sync::Arc;

    let deferred_host = |registry: Rc<Registry>| -> Rc<TestPluginHost> {
        let host = TestPluginHost::empty();
        let r_installed = Rc::clone(&registry);
        host.on_installed(move || r_installed.infos());
        let r_loaded = Rc::clone(&registry);
        host.on_is_loaded(move || r_loaded.is_loaded());
        let r_ws = Rc::clone(&registry);
        host.on_active_workspace(move |ws, plugins, _| r_ws.set_active_workspace(ws, plugins));
        let r_grant = registry;
        host.on_grant(move |plugin, ws, caps| r_grant.grant_capabilities(plugin, ws, caps));
        host
    };

    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::shared::appearance::Appearance::init(
            Rc::new(crate::shared::appearance::NoStorage),
            false,
            cx,
        );
    });
    let ws = ItemId([7; 16]);
    let ws_id = ws.encode();
    let worker = Rc::new(Memory(RefCell::new(Worker {
        workspaces: vec![Workspace {
            id: ws_id.clone(),
            name: Some("Notes".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        }],
        ..Worker::default()
    })));
    let backend = Rc::new(WebBackend::new(
        worker,
        "https://refmd.example",
        Status::Online,
    ));
    let bases = Manifest::from_json(
        br#"{
            "id": "org.refmd.bases",
            "name": "Bases",
            "version": "1.0.0",
            "publisher": "RefMD",
            "format": 1,
            "scope": "both",
            "capabilities": ["documents:read", "documents:write"]
        }"#,
    )
    .unwrap();
    let canvas = Manifest::from_json(
        br#"{
            "id": "org.refmd.canvas",
            "name": "Canvas",
            "version": "1.0.0",
            "publisher": "RefMD",
            "format": 1,
            "scope": "both",
            "capabilities": ["documents:read"]
        }"#,
    )
    .unwrap();
    let journal = Manifest::from_json(
        br#"{
            "id": "org.refmd.journal",
            "name": "Journal",
            "version": "1.0.0",
            "publisher": "RefMD",
            "format": 1,
            "scope": "both",
            "capabilities": []
        }"#,
    )
    .unwrap();
    let slides = Manifest::from_json(
        br#"{
            "id": "org.refmd.slides",
            "name": "Slides",
            "version": "1.0.0",
            "publisher": "RefMD",
            "format": 1,
            "scope": "both",
            "capabilities": []
        }"#,
    )
    .unwrap();
    let registry = Rc::new(Registry::load_deferred(
        Box::new(NoStore),
        vec![
            Official {
                manifest: bases,
                hash: "aa".into(),
                module: None,
                enabled: false,
            },
            Official {
                manifest: canvas,
                hash: "bb".into(),
                module: None,
                enabled: false,
            },
            Official {
                manifest: journal,
                hash: "cc".into(),
                module: None,
                enabled: false,
            },
            Official {
                manifest: slides,
                hash: "dd".into(),
                module: None,
                enabled: false,
            },
        ],
    ));
    let host = deferred_host(Rc::clone(&registry));
    backend.set_plugins(host.clone(), Arc::new(NoRenderer), Vec::new());

    let (handle, workbench) = {
        let backend = Rc::clone(&backend);
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // While `PluginState` has not restored yet, no permission banner or inline
    // grant prompt is shown.
    cx.read(|cx| {
        let wb = workbench.read(cx);
        assert!(wb.pending_workspace_plugin_grants().is_empty());
        assert!(wb.pending_grants_for("org.refmd.bases").is_none());
        assert!(wb.pending_grants_for("org.refmd.canvas").is_none());
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("banner-review-plugin-grants").is_none());
    })
    .unwrap();

    // Once persisted grants restore (Bases already granted, Canvas not), only
    // Canvas appears as pending and Bases stays silent.
    let mut bases_record = Record::default();
    bases_record.workspace_grants.insert(
        ws_id,
        Grants([Capability::ReadDocuments, Capability::WriteDocuments].into()),
    );
    registry.restore(
        HashMap::from([("org.refmd.bases".to_owned(), bases_record)]),
        |_| None,
    );
    cx.update_window(handle, |_, _, cx| {
        workbench.update(cx, |wb, cx| wb.plugin_state_restored(cx));
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let wb = workbench.read(cx);
        let pending: Vec<String> = wb
            .pending_workspace_plugin_grants()
            .into_iter()
            .map(|info| info.id)
            .collect();
        assert_eq!(pending, vec!["org.refmd.canvas".to_owned()]);
        assert!(wb.pending_grants_for("org.refmd.bases").is_none());
        assert!(wb.pending_grants_for("org.refmd.canvas").is_some());
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("banner-review-plugin-grants").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn web_images_retries_in_flight_missing_attachment_when_sync_arrives(cx: &mut TestAppContext) {
    use crate::shared::preview::{AttachedImages as _, Rendered};
    use futures::channel::oneshot;
    use futures::future::LocalBoxFuture;

    struct StagedTransport {
        first_tx: RefCell<Option<oneshot::Sender<Result<Answer, String>>>>,
        calls: RefCell<usize>,
    }

    impl Transport for StagedTransport {
        fn call(&self, call: Call) -> LocalBoxFuture<'static, Result<Answer, String>> {
            match call {
                Call::Attachment { .. } => {
                    let mut n = self.calls.borrow_mut();
                    *n += 1;
                    if *n == 1 {
                        let (tx, rx) = oneshot::channel();
                        *self.first_tx.borrow_mut() = Some(tx);
                        Box::pin(async move { rx.await.map_err(|_| "canceled".to_owned())? })
                    } else {
                        let svg =
                            br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"></svg>"#;
                        Box::pin(futures::future::ready(Ok(Answer::Attachment {
                            data: Some(refmd_model::encode_bytes(svg)),
                        })))
                    }
                }
                _ => Box::pin(futures::future::ready(Ok(Answer::Done))),
            }
        }
    }

    let transport = Rc::new(StagedTransport {
        first_tx: RefCell::new(None),
        calls: RefCell::new(0),
    });
    let backend = Rc::new(WebBackend::new(transport.clone(), "test", Status::Online));
    let workspace = ItemId([3; 16]);
    let attachment = ItemId([7; 16]);
    let images = cx.update(|cx| backend.images_of(workspace, cx));

    // 1) Initial fetch starts while AttachmentManifestV2 has not arrived yet.
    assert!(matches!(images.get(attachment), Rendered::Pending));
    cx.run_until_parked();
    assert_eq!(*transport.calls.borrow(), 1);

    // 2) AttachmentManifestV2 arrives WHILE the first Call::Attachment is still in flight.
    backend.invalidate_failed_images(workspace);

    // 3) Stale first Call::Attachment resolves with None; WebImages must NOT
    //    cache Failed and must automatically retry and load the SVG.
    transport
        .first_tx
        .borrow_mut()
        .take()
        .unwrap()
        .send(Ok(Answer::Attachment { data: None }))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(*transport.calls.borrow(), 2);
    assert!(
        images.ready(attachment),
        "in-flight missing attachment must retry and render once sync invalidation arrived"
    );
}

#[gpui_kit::test]
fn incoming_workspace_invitations_surface_in_notifications_badge_sidebar_and_workspace_switcher(
    cx: &mut TestAppContext,
) {
    use gpui_kit::ElementId;

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        crate::bind_keys(cx);
    });

    let personal_ws = encode_id(&[0x11; 16]);
    let fed_ws_1 = encode_id(&[0x22; 16]);
    let fed_ws_2 = encode_id(&[0x33; 16]);
    let email_ws = encode_id(&[0x44; 16]);

    let worker = Rc::new(Memory(RefCell::new(Worker {
        workspaces: vec![Workspace {
            id: personal_ws.clone(),
            name: Some("Personal".into()),
            pending: false,
            can_edit: true,
            personal: true,
            permissions: refmd_model::Permission::bits_of(&refmd_model::Permission::ALL),
            owned_by_other: false,
            owner_name: None,
        }],
        // Pre-existing invitation at launch must populate unread count without
        // firing a spurious OS/browser startup notification.
        federated_invites: vec![refmd_model::FederatedInviteItem {
            id: "fed-1".into(),
            invite_hash: "hash-1".into(),
            workspace: fed_ws_1.clone(),
            inviter_account: encode_id(&[0xaa; 16]),
            inviter_server: "alpha.example".into(),
            role: encode_id(&[0x08; 16]),
            invite: "invite-b64-1".into(),
            preview_name: Some("Alpha Engineering".into()),
            expires_at: "2027-01-01T00:00:00Z".into(),
            received_at: "2026-12-27T00:00:00Z".into(),
        }],
        ..Worker::default()
    })));
    let backend = Rc::new(WebBackend::new(
        worker.clone(),
        "https://refmd.example",
        Status::Online,
    ));
    let (handle, workbench) = {
        let backend = backend.clone();
        crate::shared::open_test_window(window_options(), cx, |window, cx| {
            cx.new(|cx| Workbench::new(backend, window, cx))
        })
        .expect("open test window")
    };
    cx.run_until_parked();

    // 1. Pre-existing federated invitation increments unread count, shows sidebar
    //    strip + workspace switcher badge, and fires zero startup OS notifications.
    assert_eq!(cx.read(|cx| workbench.read(cx).unread_notifications()), 1);
    assert!(
        backend.take_platform_notifications().is_empty(),
        "pre-existing invitations at startup must not spam platform notifications"
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sidebar-invitations").is_some());
        assert_eq!(
            window.find("open-notifications").label(),
            Some("Notifications (1)")
        );
    })
    .unwrap();

    // 2. Real-time arrival of a new federated invitation AND an email invitation
    //    via WorkerMessage::Changed { account_messages: true } fires platform
    //    notifications and increments unread count to 3.
    {
        let mut w = worker.0.borrow_mut();
        w.federated_invites.push(refmd_model::FederatedInviteItem {
            id: "fed-2".into(),
            invite_hash: "hash-2".into(),
            workspace: fed_ws_2.clone(),
            inviter_account: encode_id(&[0xbb; 16]),
            inviter_server: "beta.example".into(),
            role: encode_id(&[0x08; 16]),
            invite: "invite-b64-2".into(),
            preview_name: Some("Beta Design".into()),
            expires_at: "2027-01-01T00:00:00Z".into(),
            received_at: "2026-12-27T01:00:00Z".into(),
        });
        w.waiting_invitations = 1;
        w.received_invitations
            .push(refmd_model::ReceivedInvitationItem {
                id: "email-1".into(),
                workspace: email_ws.clone(),
                accepted: false,
                inserted_at: "2026-12-27T01:05:00Z".into(),
            });
    }
    backend.report(WorkerMessage::Changed {
        workspaces: vec![fed_ws_2.clone()],
        documents: Vec::new(),
        accounts: Vec::new(),
        account_messages: true,
    });
    cx.run_until_parked();

    assert_eq!(cx.read(|cx| workbench.read(cx).unread_notifications()), 3);
    let delivered = backend.take_platform_notifications();
    assert_eq!(delivered.len(), 2, "got: {delivered:?}");
    assert!(
        delivered
            .iter()
            .any(|(t, b)| t == "RefMD" && b.contains("Beta Design") && b.contains("beta.example")),
        "expected federated invite platform notification, got: {delivered:?}"
    );
    assert!(
        delivered
            .iter()
            .any(|(t, b)| t == "RefMD" && b.contains("Invited to")),
        "expected email invite platform notification, got: {delivered:?}"
    );

    // 3. Accept `fed-1` directly from the sidebar invitation strip: the invite
    //    is accepted, the newly joined workspace is selected, and unread drops to 2.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(ElementId::Name("sidebar-accept-invite-fed-1".into()), cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| workbench.read(cx).selected_workspace()),
        ItemId::decode(&fed_ws_1)
    );
    assert_eq!(cx.read(|cx| workbench.read(cx).unread_notifications()), 2);

    // 4. Open NotificationsPanel: both remaining invitations (`fed-2` and `email-1`)
    //    are listed with inline Accept / Decline actions. Decline `email-1` and
    //    accept `fed-2` directly from NotificationsPanel!
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("open-notifications", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(
            ElementId::Name("notification-decline-email-invite-email-1".into()),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workbench.read(cx).unread_notifications()), 1);

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(
            ElementId::Name("notification-accept-invite-fed-2".into()),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| workbench.read(cx).selected_workspace()),
        ItemId::decode(&fed_ws_2)
    );
    assert_eq!(cx.read(|cx| workbench.read(cx).unread_notifications()), 0);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("sidebar-invitations").is_none(),
            "sidebar invitations strip disappears once all invitations are resolved"
        );
        assert_eq!(
            window.find("open-notifications").label(),
            Some("Notifications")
        );
    })
    .unwrap();
}
