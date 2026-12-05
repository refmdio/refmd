//! The engine worker's answers about the document tree and the trash,
//! members and invitations, devices, and share links. Each mirrors an engine
//! operation; changes wake the session so that it sends them.

use refmd_protocol::authorization::Permission;

use super::http;
use super::messages::{
    AddingDevice, Call, Device, Document, Enrolling, Invitation, Invited, Link, Member, Reply,
    Role, ShareLevel, decode_id, encode_id,
};
use super::session::{now, verified_account};
use super::worker::{changed, shared_engine, with_engine};
use crate::{AcceptedInvitation, Error, Id, Intent};

fn id(text: &str) -> Result<Id, String> {
    decode_id(text).ok_or_else(|| "invalid identifier".to_owned())
}

/// Runs a change and wakes the session to send it.
fn change(body: impl FnOnce(&mut crate::Engine) -> Result<(), Error>) -> Result<Reply, String> {
    with_engine(body)?;
    changed();
    Ok(Reply::Done)
}

pub(super) fn enrolling(progress: crate::Enrolling) -> Enrolling {
    match progress {
        crate::Enrolling::WaitingForOtherDevice => Enrolling::WaitingForOtherDevice,
        crate::Enrolling::WaitingForCode => Enrolling::WaitingForCode,
        crate::Enrolling::Compare { code } => Enrolling::Compare { code },
        crate::Enrolling::Enrolled => Enrolling::Enrolled,
    }
}

fn adding(progress: crate::AddingDevice) -> AddingDevice {
    match progress {
        crate::AddingDevice::Idle => AddingDevice::Idle,
        crate::AddingDevice::Waiting => AddingDevice::Waiting,
        crate::AddingDevice::Confirm { device, code } => AddingDevice::Confirm {
            device: encode_id(&device),
            code,
        },
    }
}

fn level(level: ShareLevel) -> crate::ShareLevel {
    match level {
        ShareLevel::View => crate::ShareLevel::View,
        ShareLevel::Comment => crate::ShareLevel::Comment,
        ShareLevel::Edit => crate::ShareLevel::Edit,
    }
}

fn level_of(level: crate::ShareLevel) -> ShareLevel {
    match level {
        crate::ShareLevel::View => ShareLevel::View,
        crate::ShareLevel::Comment => ShareLevel::Comment,
        crate::ShareLevel::Edit => ShareLevel::Edit,
    }
}

/// An accepted invitation for display, with the safety number the user
/// compares before adding the account.
pub(super) fn invitation(engine: &crate::Engine, invitation: &AcceptedInvitation) -> Invitation {
    Invitation {
        email: invitation.email.clone(),
        account: encode_id(&invitation.account),
        workspace: encode_id(&invitation.workspace),
        safety_number: engine.safety_number(invitation.account),
    }
}

/// The server's origin, such as `https://refmd.example`, which share link
/// URLs name.
fn host() -> Result<String, String> {
    http::origin()
}

fn documents(list: Vec<crate::DocumentSummary>) -> Reply {
    Reply::Documents {
        documents: list
            .into_iter()
            .map(|document| Document {
                id: encode_id(&document.resource),
                title: document.title,
                kind: document.kind,
                parent: document.parent.as_ref().map(encode_id),
                trashed: document.trashed,
            })
            .collect(),
    }
}

/// Answers a request about the tree, members, devices, or share links.
pub(super) async fn answer(call: Call) -> Result<Reply, String> {
    match call {
        Call::MoveDocument {
            workspace,
            resource,
            parent,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let parent = parent.as_deref().map(id).transpose()?;
            change(|engine| engine.move_document(workspace, resource, parent, now()))
        }
        Call::TrashDocument {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            change(|engine| engine.trash_document(workspace, resource, now()))
        }
        Call::RestoreDocument {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            change(|engine| engine.restore_document(workspace, resource, now()))
        }
        Call::PurgeDocument {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            change(|engine| engine.purge_document(workspace, resource))
        }
        Call::ImportFiles {
            workspace,
            parent,
            files,
        } => {
            let workspace = id(&workspace)?;
            let parent = parent.as_deref().map(id).transpose()?;
            let mut tree = crate::transfer::MemoryTree {
                files: files
                    .into_iter()
                    .filter_map(|file| {
                        Some(crate::transfer::TreeFile {
                            bytes: file.bytes()?,
                            path: file.path,
                        })
                    })
                    .collect(),
            };
            let summary = with_engine(|engine| {
                engine.import_tree(workspace, parent, &mut tree, false, now())
            })?;
            changed();
            Ok(Reply::Imported {
                documents: summary.documents.len() as u32,
                folders: summary.folders as u32,
                attachments: summary.attachments as u32,
                skipped: summary.skipped,
            })
        }
        Call::ExportTree { workspace, root } => {
            let workspace = id(&workspace)?;
            let root = root.as_deref().map(id).transpose()?;
            let export = with_engine(|engine| engine.export_tree(workspace, root))?;
            Ok(Reply::Exported {
                files: export
                    .files
                    .into_iter()
                    .map(|file| refmd_web_api::TransferFile::new(file.path, &file.bytes))
                    .collect(),
                skipped: export.skipped.len() as u32,
                missing_attachments: export.missing_attachments as u32,
            })
        }
        Call::DocumentTags {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| engine.document_tags(workspace, resource))
                .map(|tags| Reply::Tags { tags })
        }
        Call::SetDocumentTags {
            workspace,
            resource,
            tags,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            change(|engine| engine.set_document_tags(workspace, resource, &tags, now()))
        }
        Call::WorkspaceTags { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| engine.workspace_tags(workspace)).map(|tags| Reply::Tags {
                tags: tags.into_iter().map(|(tag, _)| tag).collect(),
            })
        }
        Call::Backlinks {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| engine.backlinks(workspace, resource)).map(documents)
        }
        Call::AuditLog { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| engine.audit_rows(workspace)).map(|log| Reply::AuditLog { log })
        }
        Call::TrashedDocuments { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| engine.trashed_documents(workspace)).map(documents)
        }
        Call::Members { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                let members = engine
                    .members(workspace)?
                    .into_iter()
                    .map(|member| Member {
                        account: encode_id(&member.account),
                        role: encode_id(&member.role),
                        role_name: member.role_name,
                        owner: member.owner,
                        you: member.you,
                        email: engine.member_email(member.account),
                    })
                    .collect();
                let roles = engine
                    .roles(workspace)?
                    .into_iter()
                    .map(|(role, name, _)| Role {
                        id: encode_id(&role),
                        name,
                    })
                    .collect();
                let can_manage = engine
                    .permissions(workspace)
                    .is_some_and(|permissions| permissions.contains(Permission::ManageMembers));
                Ok(Reply::Members {
                    members,
                    roles,
                    can_manage,
                })
            })
        }
        Call::Invite {
            workspace,
            email,
            role,
        } => {
            let (workspace, role) = (id(&workspace)?, id(&role)?);
            invite(workspace, &email, role).await
        }
        Call::AddMember {
            workspace,
            account,
            role,
            email,
        } => {
            let (workspace, account, role) = (id(&workspace)?, id(&account)?, id(&role)?);
            change(|engine| {
                engine.remember_member_email(account, &email)?;
                engine.change_members(workspace, Intent::AddMember { account, role }, now())
            })
        }
        Call::ChangeMemberRole {
            workspace,
            account,
            role,
        } => {
            let (workspace, account, role) = (id(&workspace)?, id(&account)?, id(&role)?);
            change(|engine| {
                engine.change_members(workspace, Intent::ChangeMemberRole { account, role }, now())
            })
        }
        Call::RemoveMember { workspace, account } => {
            let (workspace, account) = (id(&workspace)?, id(&account)?);
            change(|engine| {
                engine.change_members(workspace, Intent::RemoveMember { account }, now())
            })
        }
        Call::AcceptedInvitations => with_engine(|engine| {
            let invitations = engine
                .accepted_invitations()?
                .iter()
                .map(|accepted| invitation(engine, accepted))
                .collect();
            Ok(Reply::Invitations { invitations })
        }),
        Call::SettleInvitation { invitation, add } => {
            let accepted = AcceptedInvitation {
                email: invitation.email.trim().to_lowercase(),
                account: id(&invitation.account)?,
                workspace: id(&invitation.workspace)?,
            };
            change(|engine| engine.settle_invitation(&accepted, add, now()))
        }
        Call::RestoreWithRecoveryKey { key } => {
            change(|engine| engine.restore_with_recovery_key(&key, now()))
        }
        Call::Devices => with_engine(|engine| {
            Ok(Reply::Devices {
                devices: engine
                    .devices()?
                    .into_iter()
                    .map(|device| Device {
                        id: encode_id(&device.device),
                        full: device.full,
                        revoked: device.revoked,
                        this_device: device.this_device,
                    })
                    .collect(),
            })
        }),
        Call::StartAddingDevice => change(|engine| engine.start_adding_device(now())),
        Call::CancelAddingDevice => change(|engine| engine.cancel_adding_device()),
        Call::AddingDeviceProgress => {
            let progress = with_engine(|engine| engine.adding_device_progress(now()))?;
            // Revealing the nonce is a submission.
            changed();
            Ok(Reply::AddingDevice {
                progress: adding(progress),
            })
        }
        Call::ApproveDevice { code } => change(|engine| engine.approve_device(&code, now())),
        Call::ShareLinks { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                Ok(Reply::Links {
                    links: engine
                        .share_links(workspace)?
                        .into_iter()
                        .map(|link| Link {
                            id: encode_id(&link.link),
                            resource: encode_id(&link.resource),
                            level: level_of(link.level),
                            expires: link.expires,
                            creator: encode_id(&link.creator),
                            has_secret: link.has_secret,
                        })
                        .collect(),
                    can_share: engine.can_share(workspace),
                })
            })
        }
        Call::CreateShareLink {
            workspace,
            resource,
            level: share_level,
            expires,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let host = host()?;
            let reply = with_engine(|engine| {
                let link = engine.create_share_link(
                    workspace,
                    resource,
                    level(share_level),
                    expires,
                    now(),
                )?;
                let url = engine.share_link_url(workspace, link, &host)?;
                Ok(Reply::LinkCreated {
                    id: encode_id(&link),
                    url: url.map(|url| url.to_string()),
                })
            })?;
            changed();
            Ok(reply)
        }
        Call::ShareLinkUrl { workspace, link } => {
            let (workspace, link) = (id(&workspace)?, id(&link)?);
            let host = host()?;
            with_engine(|engine| {
                Ok(Reply::Url {
                    url: engine
                        .share_link_url(workspace, link, &host)?
                        .map(|url| url.to_string()),
                })
            })
        }
        Call::RevokeShareLink { workspace, link } => {
            let (workspace, link) = (id(&workspace)?, id(&link)?);
            change(|engine| engine.revoke_share_link(workspace, link, now()))
        }
        other => Err(format!("unsupported request: {other:?}")),
    }
}

/// Looks up or invites `email`: an existing account is offered for adding
/// after the user compares its safety number; an address without one is
/// emailed an invitation, and its account is offered when it is created.
async fn invite(workspace: Id, email: &str, role: Id) -> Result<Reply, String> {
    let engine = shared_engine()?;
    let invited = match verified_account(&engine, email, workspace).await? {
        Some(account) => {
            let engine = engine.borrow();
            let member = engine
                .members(workspace)
                .map_err(|error| error.to_string())?
                .iter()
                .any(|member| member.account == account);
            if member {
                Invited::AlreadyMember
            } else {
                Invited::Account {
                    account: encode_id(&account),
                    safety_number: engine.safety_number(account),
                }
            }
        }
        None => {
            http::invite(email, workspace)
                .await
                .map_err(|error| error.to_string())?;
            with_engine(|engine| engine.remember_invitation(workspace, email.trim(), role))?;
            Invited::Pending
        }
    };
    Ok(Reply::Invited { invited })
}
