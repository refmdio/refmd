//! The engine worker's answers about the document tree and the trash,
//! members and invitations, devices, and share links. Each mirrors an engine
//! operation; changes wake the session so that it sends them.

use refmd_protocol::authorization::Permission;

use super::http::{self, WebTransport, map_web_ui_error};
use super::messages::{
    Call, Device, Document, Enrolling, EnrollmentPrompt, Invitation, Invited, Link, Member,
    MemberComment, MemberThread, Reply, Role, ShareLevel, Version, decode_id, encode_id,
};
use super::session::{now, verified_account};
use super::worker::{TabChanges, changed, shared_engine, with_engine};
use crate::api_client;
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
        crate::Enrolling::NotRequested => Enrolling::NotRequested,
        crate::Enrolling::Waiting => Enrolling::Waiting,
        crate::Enrolling::Compare { emoji } => Enrolling::Compare {
            emoji: emoji.to_vec(),
        },
        crate::Enrolling::Declined => Enrolling::Declined,
        crate::Enrolling::Expired => Enrolling::Expired,
        crate::Enrolling::Enrolled => Enrolling::Enrolled,
    }
}

pub(super) fn prompts(prompts: Vec<crate::EnrollmentPrompt>) -> Vec<EnrollmentPrompt> {
    prompts
        .into_iter()
        .map(|prompt| EnrollmentPrompt {
            request: encode_hash(&prompt.request),
            device: encode_id(&prompt.device),
            description: prompt.description,
            stored: prompt.stored,
            emoji: prompt.emoji.to_vec(),
        })
        .collect()
}

fn encode_hash(hash: &refmd_protocol::wire::Hash) -> String {
    use base64ct::{Base64UrlUnpadded, Encoding};
    Base64UrlUnpadded::encode_string(&hash.0)
}

fn decode_hash(text: &str) -> Result<refmd_protocol::wire::Hash, String> {
    use base64ct::{Base64UrlUnpadded, Encoding};
    Base64UrlUnpadded::decode_vec(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .map(refmd_protocol::wire::Hash)
        .ok_or_else(|| "invalid request".to_owned())
}

/// The scope of a device with limited access to these workspaces: to
/// comment and, if `edit`, to change documents.
fn limited_scope(
    workspaces: &[String],
    edit: bool,
) -> Result<Vec<refmd_protocol::account::ScopeEntry>, String> {
    let mut permissions = vec![Permission::Comment];
    if edit {
        permissions.push(Permission::Edit);
    }
    let permissions = refmd_protocol::authorization::Permissions::of(&permissions);
    workspaces
        .iter()
        .map(|workspace| {
            Ok(refmd_protocol::account::ScopeEntry {
                workspace: id(workspace)?,
                resource: None,
                permissions,
            })
        })
        .collect()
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

/// An added invitation for display, with the safety number the user may
/// compare with the added person.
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
pub(super) async fn answer(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::MoveDocument {
            workspace,
            resource,
            parent,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let parent = parent.as_deref().map(id).transpose()?;
            let reply = change(|engine| engine.move_document(workspace, resource, parent, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::TrashDocument {
            workspace,
            resource,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply = change(|engine| engine.trash_document(workspace, resource, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::RestoreDocument {
            workspace,
            resource,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply = change(|engine| engine.restore_document(workspace, resource, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::PurgeDocument {
            workspace,
            resource,
        } => {
            let ws_key = workspace.clone();
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply = change(|engine| engine.purge_document(workspace, resource))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::ImportFiles {
            workspace,
            parent,
            files,
        } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let parent = parent.as_deref().map(id).transpose()?;
            let is_single_zip = files.len() == 1
                && files[0]
                    .path
                    .last()
                    .is_some_and(|name| crate::transfer::is_zip(name));
            let summary = if is_single_zip {
                let bytes = files[0]
                    .bytes()
                    .ok_or_else(|| "invalid ZIP data".to_owned())?;
                let mut zip = crate::transfer::zip::ZipSource::from_bytes(bytes)?;
                with_engine(|engine| engine.import_tree(workspace, parent, &mut zip, false, now()))?
            } else {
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
                with_engine(|engine| {
                    engine.import_tree(workspace, parent, &mut tree, false, now())
                })?
            };
            changed();
            tab_changes.workspace(ws_key);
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
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let reply =
                change(|engine| engine.set_document_tags(workspace, resource, &tags, now()))?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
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
        Call::Forks => with_engine(|engine| {
            let own = engine.account()?;
            Ok(engine
                .forks()?
                .iter()
                .map(|fork| web_fork(fork, own))
                .collect())
        })
        .map(|forks| Reply::Forks { forks }),
        Call::DismissFork { scope } => {
            let ws_key = match &scope {
                refmd_web_api::ForkScope::Workspace { id } => Some(id.clone()),
                refmd_web_api::ForkScope::Account { .. } => None,
            };
            let scope = match scope {
                refmd_web_api::ForkScope::Workspace { id: workspace } => {
                    crate::Scope::Workspace(id(&workspace)?)
                }
                refmd_web_api::ForkScope::Account { id: account, .. } => {
                    crate::Scope::Account(id(&account)?)
                }
            };
            let reply = change(|engine| engine.dismiss_fork(scope))?;
            if let Some(ws_key) = ws_key {
                tab_changes.workspace(ws_key);
            }
            tab_changes.account();
            Ok(reply)
        }
        Call::FederationWarnings => with_engine(|engine| {
            Ok(engine
                .all_eclipse_warnings()?
                .into_iter()
                .map(|w| refmd_web_api::FederationWarning {
                    workspace: encode_id(&w.workspace),
                    warning_kind: w.warning_kind,
                    detail: w.detail,
                    recorded_at: w.recorded_at,
                })
                .collect())
        })
        .map(|warnings| Reply::FederationWarnings { warnings }),
        Call::DismissFederationWarning {
            workspace,
            warning_kind,
        } => {
            let ws_key = workspace.clone();
            let ws_id = id(&workspace)?;
            let reply = change(|engine| engine.clear_eclipse_warning(ws_id, &warning_kind))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::TrashedDocuments { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| engine.trashed_documents(workspace)).map(documents)
        }
        Call::CanPurge { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                let allowed = engine
                    .permissions(workspace)
                    .is_some_and(|p| p.contains(Permission::Purge));
                Ok(Reply::Allowed { allowed })
            })
        }
        Call::Members { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                // Who added a member is shown unless it was this account.
                let own = engine.account()?;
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
                        name: engine.member_display_name(member.account),
                        added_by: engine
                            .attested_address(member.account)
                            .filter(|attested| Some(attested.added_by) != own)
                            .and_then(|attested| engine.person_name(attested.added_by)),
                        safety_number: (!member.you)
                            .then(|| engine.safety_number(member.account))
                            .flatten(),
                        verified: engine.identity_verified(member.account),
                    })
                    .collect();
                let roles = engine
                    .roles(workspace)?
                    .into_iter()
                    .map(|(role, name, permissions)| Role {
                        id: encode_id(&role),
                        name,
                        permissions: permissions.bits(),
                    })
                    .collect();
                let permissions = engine.permissions(workspace);
                let has = |permission| {
                    permissions.is_some_and(|permissions| permissions.contains(permission))
                };
                Ok(Reply::Members {
                    members,
                    roles,
                    can_manage: has(Permission::ManageMembers),
                    can_manage_roles: has(Permission::ManageRoles),
                    can_configure: has(Permission::ManageWorkspace),
                    is_owner: engine.is_owner(workspace),
                    can_delete_workspace: engine.can_delete_workspace(workspace),
                    is_last_owner: engine.is_last_owner(workspace),
                })
            })
        }
        Call::Invite {
            workspace,
            email,
            role,
        } => {
            let ws_key = workspace.clone();
            let (workspace, role) = (id(&workspace)?, id(&role)?);
            let reply = invite(workspace, &email, role).await?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::ChangeMemberRole {
            workspace,
            account,
            role,
        } => {
            let ws_key = workspace.clone();
            let (workspace, account, role) = (id(&workspace)?, id(&account)?, id(&role)?);
            let reply = change(|engine| {
                engine.change_members(workspace, Intent::ChangeMemberRole { account, role }, now())
            })?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::RemoveMember { workspace, account } => {
            let ws_key = workspace.clone();
            let (workspace, account) = (id(&workspace)?, id(&account)?);
            let reply = change(|engine| {
                engine.change_members(workspace, Intent::RemoveMember { account }, now())
            })?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::DeleteWorkspace { workspace } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let reply = change(|engine| engine.delete_workspace(workspace, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::PromoteToOwner { workspace, account } => {
            let ws_key = workspace.clone();
            let (workspace, account) = (id(&workspace)?, id(&account)?);
            let reply = change(|engine| engine.promote_to_owner(workspace, account, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::TransferOwnership {
            workspace,
            account,
            demote_to,
        } => {
            let ws_key = workspace.clone();
            let (workspace, account, demote_to) = (id(&workspace)?, id(&account)?, id(&demote_to)?);
            let reply =
                change(|engine| engine.transfer_ownership(workspace, account, demote_to, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::DefineRole {
            workspace,
            name,
            permissions,
        } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let perms = refmd_protocol::authorization::Permissions::from_bits(permissions)
                .map_err(|_| "invalid permissions".to_owned())?;
            let role = with_engine(|engine| engine.define_role(workspace, &name, perms, now()))?;
            changed();
            tab_changes.workspace(ws_key);
            Ok(Reply::RoleCreated {
                role: encode_id(&role),
            })
        }
        Call::ChangeRole {
            workspace,
            role,
            name,
            permissions,
        } => {
            let ws_key = workspace.clone();
            let (workspace, role) = (id(&workspace)?, id(&role)?);
            let perms = refmd_protocol::authorization::Permissions::from_bits(permissions)
                .map_err(|_| "invalid permissions".to_owned())?;
            let reply = change(|engine| engine.change_role(workspace, role, &name, perms, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::DeleteRole { workspace, role } => {
            let ws_key = workspace.clone();
            let (workspace, role) = (id(&workspace)?, id(&role)?);
            let reply = change(|engine| engine.delete_role(workspace, role, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::WaitingInvitations => with_engine(|engine| {
            Ok(Reply::WaitingInvitations {
                count: engine.waiting_invitations(),
            })
        }),
        Call::PendingInvitations { workspace } => {
            let workspace = id(&workspace)?;
            let held = http::held_invitations(workspace)
                .await
                .map_err(|error| error.to_string())?;
            with_engine(|engine| {
                let invitations = engine
                    .pending_invitations(workspace, &held, now())
                    .into_iter()
                    .map(|pending| refmd_web_api::PendingInvitation {
                        inviter_email: pending
                            .inviter
                            .and_then(|account| engine.person_name(account)),
                        inviter: pending.inviter.as_ref().map(encode_id),
                        email: pending.email,
                        role: encode_id(&pending.role),
                        role_name: pending.role_name,
                        created: pending.created,
                        lapsed: pending.lapsed,
                        accepted: pending.accepted,
                    })
                    .collect();
                Ok(Reply::PendingInvitations { invitations })
            })
        }
        Call::CancelInvitation { workspace, email } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let reply = change(|engine| engine.queue_dismissal(workspace, &email))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::SetIdentityVerified { account, verified } => {
            let account = id(&account)?;
            let reply = change(|engine| engine.set_identity_verified(account, verified))?;
            tab_changes.account();
            Ok(reply)
        }
        Call::RestoreWithRecoveryKey { key } => {
            let restored = with_engine(|engine| {
                match engine.restore_with_recovery_key_named(
                    &key,
                    &super::session::browser_description(),
                    now(),
                ) {
                    Err(crate::Error::Refused("recovery key")) => Ok(false),
                    other => other.map(|()| true),
                }
            })?;
            if !restored {
                return Err(super::messages::WRONG_RECOVERY_KEY.to_owned());
            }
            changed();
            tab_changes.account();
            Ok(Reply::Done)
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
                        scope: device.scope.iter().map(encode_id).collect(),
                        edit: device.edit,
                        name: device.name,
                    })
                    .collect(),
            })
        }),
        Call::RequestEnrollment => {
            let reply = change(|engine| {
                engine.request_enrollment(&super::session::browser_description(), now())
            })?;
            tab_changes.account();
            Ok(reply)
        }
        Call::ApproveEnrollment {
            request,
            emoji,
            workspaces,
            edit,
        } => {
            let request = decode_hash(&request)?;
            let emoji: crate::EnrollmentEmoji =
                emoji.try_into().map_err(|_| "invalid emoji".to_owned())?;
            let access = match workspaces {
                None => crate::DeviceAccess::Full,
                Some(workspaces) => crate::DeviceAccess::Limited(limited_scope(&workspaces, edit)?),
            };
            let reply = change(|engine| engine.approve_enrollment(request, &emoji, access, now()))?;
            tab_changes.account();
            Ok(reply)
        }
        Call::DenyEnrollment { request } => {
            let request = decode_hash(&request)?;
            let reply = change(|engine| engine.deny_enrollment(request, now()))?;
            tab_changes.account();
            Ok(reply)
        }
        Call::ChangeDeviceWorkspaces {
            device,
            workspaces,
            edit,
        } => {
            let device = id(&device)?;
            let scope = limited_scope(&workspaces, edit)?;
            let reply = change(|engine| engine.change_restricted_scope(device, scope, now()))?;
            tab_changes.account();
            Ok(reply)
        }
        Call::RemoveDevice {
            device,
            recovery_key,
        } => {
            let device = id(&device)?;
            let removed = with_engine(|engine| {
                match engine.revoke_device(device, recovery_key.as_deref(), now()) {
                    Err(crate::Error::Refused("recovery key")) => Ok(false),
                    other => other.map(|()| true),
                }
            })?;
            if !removed {
                return Err(super::messages::WRONG_RECOVERY_KEY.to_owned());
            }
            changed();
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::SignOutEverywhere => {
            api_client::sign_out_everywhere(&WebTransport)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::AuthMethods => {
            let methods = api_client::auth_methods(&WebTransport)
                .await
                .map_err(map_web_ui_error)?;
            Ok(Reply::AuthMethods { methods })
        }
        Call::SetPassword {
            current_password,
            reset_code,
            password,
            password_confirmation,
        } => {
            api_client::set_password(
                &WebTransport,
                current_password.as_deref(),
                reset_code.as_deref(),
                &password,
                &password_confirmation,
            )
            .await
            .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::RequestPasswordResetCode => api_client::request_password_reset_code(&WebTransport)
            .await
            .map(|()| Reply::Done)
            .map_err(map_web_ui_error),
        Call::RemovePassword => {
            api_client::remove_password(&WebTransport)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::RenamePasskey { id, label } => {
            api_client::rename_passkey(&WebTransport, &id, &label)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::DeletePasskey { id } => {
            api_client::delete_passkey(&WebTransport, &id)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::UnlinkProvider { provider } => {
            api_client::unlink_provider(&WebTransport, &provider)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::RequestEmailChange { email } => {
            api_client::request_email_change(&WebTransport, &email)
                .await
                .map(|()| Reply::Done)
                .map_err(map_web_ui_error)
        }
        Call::ConfirmEmailChange {
            email,
            code,
            current_password,
        } => {
            api_client::confirm_email_change(
                &WebTransport,
                &email,
                &code,
                current_password.as_deref(),
            )
            .await
            .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::AccountUsage => api_client::account_usage(&WebTransport)
            .await
            .map(|usage| Reply::AccountUsage { usage })
            .map_err(map_web_ui_error),
        Call::Sessions => api_client::sessions(&WebTransport)
            .await
            .map(|sessions| Reply::Sessions { sessions })
            .map_err(map_web_ui_error),
        Call::RevokeSession { kind, id } => {
            api_client::revoke_session(&WebTransport, &kind, &id)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::ReceivedInvitations => api_client::received_invitations(&WebTransport)
            .await
            .map(|invitations| Reply::ReceivedInvitations { invitations })
            .map_err(map_web_ui_error),
        Call::DeclineInvitation { id } => {
            api_client::decline_invitation(&WebTransport, &id)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::AccountHandle => api_client::account_handle(&WebTransport)
            .await
            .map(|info| Reply::AccountHandle { info })
            .map_err(map_web_ui_error),
        Call::ClaimHandle { localpart } => {
            let full_handle = api_client::claim_handle(&WebTransport, &localpart)
                .await
                .map_err(map_web_ui_error)?;
            if let Some(parsed) = refmd_protocol::federation::FederatedHandle::parse(&full_handle) {
                with_engine(|engine| {
                    if engine.is_full_device()?
                        && engine.home_server()?.as_deref() != Some(parsed.server_name.as_str())
                    {
                        engine.set_home_server(&parsed.server_name, now())?;
                    }
                    Ok(())
                })?;
                changed();
            }
            tab_changes.account();
            Ok(Reply::HandleClaimed { full_handle })
        }
        Call::FederatedInvites => {
            use base64ct::Encoding as _;
            let mut invites = api_client::list_federated_invites(&WebTransport)
                .await
                .map_err(map_web_ui_error)?;
            let _ = with_engine(|engine| {
                for item in &mut invites {
                    if let Ok(raw) = base64ct::Base64::decode_vec(&item.invite)
                        && let Ok(parsed) = refmd_protocol::wire::decode::<
                            refmd_protocol::federation::FederatedInvite,
                        >(&raw)
                    {
                        item.preview_name = engine.open_federated_invite_preview(&parsed);
                    }
                }
                Ok(())
            });
            Ok(Reply::FederatedInvites { invites })
        }
        Call::AcceptFederatedInvite {
            id: invite_id,
            invite,
        } => {
            use base64ct::Encoding as _;
            let raw = base64ct::Base64::decode_vec(&invite)
                .map_err(|_| "invalid invite encoding".to_owned())?;
            let parsed: refmd_protocol::federation::FederatedInvite =
                refmd_protocol::wire::decode(&raw)
                    .map_err(|_| "invalid invite payload".to_owned())?;
            let entry_bytes = with_engine(|engine| {
                let parents = parsed.tbs.signer.authorization.heads.clone();
                let entry = engine.accept_federated_invite_entry(
                    &parsed,
                    parents.clone(),
                    parents,
                    now(),
                )?;
                Ok(refmd_protocol::wire::encode(&entry))
            })?;
            let workspace =
                api_client::accept_federated_invite(&WebTransport, &invite_id, &entry_bytes)
                    .await
                    .map_err(map_web_ui_error)?;
            changed();
            tab_changes.account();
            Ok(Reply::FederatedInviteAccepted {
                workspace: encode_id(&workspace),
            })
        }
        Call::DeclineFederatedInvite { id: invite_id } => {
            api_client::decline_federated_invite(&WebTransport, &invite_id)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::ResendInvitation { workspace, email } => {
            let ws_id = id(&workspace)?;
            api_client::resend_invitation(&WebTransport, ws_id, &email)
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.workspace(workspace);
            Ok(Reply::Done)
        }
        Call::WorkspacePublications { workspace } => {
            let ws_id = id(&workspace)?;
            api_client::workspace_publications(&WebTransport, ws_id)
                .await
                .map(|publications| Reply::WorkspacePublications { publications })
                .map_err(map_web_ui_error)
        }
        Call::Notifications => with_engine(|engine| {
            let own = engine.account().ok().flatten();
            let items = engine
                .notifications()?
                .into_iter()
                .map(|item| {
                    let kind = match item.kind {
                        crate::NotificationKind::Mention => "mention",
                        crate::NotificationKind::Reply => "reply",
                        crate::NotificationKind::Share => "share",
                        crate::NotificationKind::DeviceAdded => "device_added",
                        crate::NotificationKind::DeviceRemoved => "device_removed",
                        crate::NotificationKind::KeysReplaced => "keys_replaced",
                        crate::NotificationKind::RemovedFromWorkspace => "removed_from_workspace",
                        crate::NotificationKind::WorkspaceDeleted => "workspace_deleted",
                    }
                    .to_owned();
                    let is_own = item.account.is_some() && item.account == own;
                    let who = item.account.and_then(|acc| engine.person_name(acc));
                    let subject = match (item.workspace, item.resource) {
                        (Some(ws), Some(res)) if res == ws => engine
                            .workspace_name(ws)
                            .unwrap_or_else(|| item.excerpt.clone()),
                        (Some(ws), Some(res)) => engine
                            .documents(ws)
                            .ok()
                            .and_then(|docs| docs.into_iter().find(|d| d.resource == res))
                            .map(|d| d.title)
                            .unwrap_or_default(),
                        _ => String::new(),
                    };
                    refmd_web_api::NotificationItem {
                        id: item.id,
                        kind,
                        workspace: item.workspace.map(|w| encode_id(&w)),
                        resource: item.resource.map(|r| encode_id(&r)),
                        has_comment: item.comment.is_some(),
                        who,
                        is_own,
                        subject,
                        excerpt: item.excerpt,
                        at: item.at,
                        read: item.read,
                    }
                })
                .collect();
            Ok(Reply::Notifications { items })
        }),
        Call::MarkNotificationsRead { ids } => {
            with_engine(|engine| engine.mark_notifications_read(&ids))?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::WorkspaceAttachments { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                let attachments = engine
                    .workspace_attachments(workspace)?
                    .into_iter()
                    .map(|item| refmd_web_api::WorkspaceAttachmentItem {
                        resource: encode_id(&item.resource),
                        document_title: item.document_title,
                        attachment: encode_id(&item.attachment),
                        path: item.path,
                        chunks: item.chunks,
                        size: item.size,
                    })
                    .collect();
                Ok(Reply::WorkspaceAttachments { attachments })
            })
        }
        Call::AccountDeletionPreview => api_client::deletion_preview(&WebTransport)
            .await
            .map(|preview| Reply::AccountDeletionPreview { preview })
            .map_err(map_web_ui_error),
        Call::SendDeleteAccountCode => api_client::send_delete_account_code(&WebTransport)
            .await
            .map(|()| Reply::Done)
            .map_err(map_web_ui_error),
        Call::DeleteAccount { password, code } => {
            api_client::delete_account(&WebTransport, password.as_deref(), code.as_deref())
                .await
                .map_err(map_web_ui_error)?;
            tab_changes.account();
            Ok(Reply::Done)
        }
        Call::SkippedObjects => with_engine(|engine| {
            Ok(Reply::SkippedObjects {
                count: engine.skipped_objects()?,
            })
        }),
        Call::MemberDisplayName => Ok(Reply::MemberDisplayName {
            name: with_engine(|engine| engine.own_display_name())?,
        }),
        Call::SetMemberDisplayName { name } => {
            let reply = change(|engine| engine.set_display_name(&name, now()))?;
            tab_changes.account();
            Ok(reply)
        }
        Call::DocumentComments {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let threads = engine.comments(workspace, resource)?;
                Ok(Reply::MemberComments {
                    threads: threads
                        .into_iter()
                        .map(|thread| MemberThread {
                            id: encode_id(&thread.thread),
                            resolved: thread.resolved,
                            range: thread
                                .range
                                .map(|range| range.start as u64..range.end as u64),
                            comments: thread
                                .comments
                                .into_iter()
                                .map(|comment| MemberComment {
                                    id: encode_id(&comment.comment),
                                    author: comment.author.as_ref().map(encode_id),
                                    author_email: comment
                                        .author
                                        .and_then(|account| engine.person_name(account)),
                                    text: comment.text,
                                    created: comment.created,
                                    edited: comment.edited,
                                    deleted: comment.deleted,
                                    mine: comment.mine,
                                    pending: comment.pending,
                                })
                                .collect(),
                        })
                        .collect(),
                })
            })
        }
        Call::PostComment {
            workspace,
            resource,
            thread,
            range,
            text,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let thread = thread.as_deref().map(id).transpose()?;
            let reply = change(|engine| {
                engine
                    .post_comment(
                        workspace,
                        resource,
                        thread,
                        range.map(|range| range.start as usize..range.end as usize),
                        &text,
                        now(),
                    )
                    .map(|_| ())
            })?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::EditComment {
            workspace,
            resource,
            comment,
            text,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource, comment) = (id(&workspace)?, id(&resource)?, id(&comment)?);
            let reply =
                change(|engine| engine.edit_comment(workspace, resource, comment, &text, now()))?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::DeleteComment {
            workspace,
            resource,
            comment,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource, comment) = (id(&workspace)?, id(&resource)?, id(&comment)?);
            let reply =
                change(|engine| engine.delete_comment(workspace, resource, comment, now()))?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::ResolveThread {
            workspace,
            resource,
            thread,
            resolved,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource, thread) = (id(&workspace)?, id(&resource)?, id(&thread)?);
            let reply = change(|engine| {
                engine.resolve_thread(workspace, resource, thread, resolved, now())
            })?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::Versions {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let versions = engine.document_versions(workspace, resource)?;
                Ok(Reply::Versions {
                    versions: versions
                        .into_iter()
                        .map(|version| Version {
                            peer: version.peer,
                            counter: version.counter,
                            at: version.at,
                            author: version.author.as_ref().map(encode_id),
                            author_email: version
                                .author
                                .and_then(|account| engine.person_name(account)),
                            mine: version.mine,
                            own_account: version.own_account,
                        })
                        .collect(),
                    can_edit: engine
                        .permissions(workspace)
                        .is_some_and(|permissions| permissions.contains(Permission::Edit)),
                })
            })
        }
        Call::VersionText {
            workspace,
            resource,
            version,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let version = engine_version(&version)?;
            with_engine(|engine| {
                Ok(Reply::VersionText {
                    text: engine.document_text_at(workspace, resource, &version)?,
                })
            })
        }
        Call::RestoreVersion {
            workspace,
            resource,
            version,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let version = engine_version(&version)?;
            let reply = change(|engine| {
                engine
                    .restore_version(workspace, resource, &version, now())
                    .map(|_| ())
            })?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::Attach {
            workspace,
            resource,
            name,
            data,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let data = super::messages::decode_bytes(&data)
                .ok_or_else(|| "the file is not base64".to_owned())?;
            let (attachment, path) = with_engine(|engine| {
                engine.add_named_attachment(workspace, resource, &name, &data, now())
            })?;
            changed();
            tab_changes.document(ws_key, res_key);
            Ok(Reply::Attached {
                id: encode_id(&attachment),
                path,
            })
        }
        Call::DocumentAttachments {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let entries = with_engine(|engine| {
                Ok(engine
                    .document_attachments(workspace, resource)?
                    .into_iter()
                    .map(|(path, attachment)| (path, encode_id(&attachment)))
                    .collect())
            })?;
            Ok(Reply::DocumentAttachments { entries })
        }
        Call::Attachment {
            workspace,
            attachment,
        } => attachment_data(id(&workspace)?, id(&attachment)?).await,
        Call::AttachmentStatus {
            workspace,
            attachment,
        } => {
            let (workspace, attachment) = (id(&workspace)?, id(&attachment)?);
            let status = with_engine(|engine| engine.attachment_status(workspace, attachment))?;
            Ok(Reply::AttachmentStatus {
                status: status.map(|status| super::messages::AttachmentStatus {
                    chunks: status.chunks,
                    held: status.held,
                    size: status.size,
                }),
            })
        }
        Call::PluginState => with_engine(|engine| {
            let records = engine.device_setting("plugins")?;
            let mut modules = Vec::new();
            let parsed: serde_json::Value = records
                .as_deref()
                .and_then(|bytes| serde_json::from_slice(bytes).ok())
                .unwrap_or_default();
            for record in parsed
                .as_object()
                .into_iter()
                .flat_map(|records| records.values())
            {
                let Some(hash) = record["module"].as_str() else {
                    continue;
                };
                if let Some(module) = engine.device_setting(&format!("plugin-module.{hash}"))? {
                    modules.push((hash.to_owned(), super::messages::encode_bytes(&module)));
                }
            }
            Ok(Reply::PluginState {
                records: records.map(|records| super::messages::encode_bytes(&records)),
                modules,
            })
        }),
        Call::SetPluginSetting { name, value } => {
            if name != "plugins" && !name.starts_with("plugin-module.") {
                return Err("not a plugin setting".to_owned());
            }
            let value = value
                .map(|value| {
                    super::messages::decode_bytes(&value)
                        .ok_or_else(|| "the value is not base64".to_owned())
                })
                .transpose()?;
            let reply = with_engine(|engine| {
                engine.set_device_setting(&name, value.as_deref())?;
                Ok(Reply::Done)
            })?;
            tab_changes.account();
            Ok(reply)
        }
        Call::DeletePluginSecrets { plugin } => {
            let reply = with_engine(|engine| {
                engine.delete_plugin_secrets(&plugin)?;
                Ok(Reply::Done)
            })?;
            tab_changes.account();
            Ok(reply)
        }
        Call::WorkspacePlugins { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                let value = engine.plugin_data(
                    workspace,
                    crate::plugins::DataPlace::Workspace,
                    "org.refmd.workspace.plugins",
                )?;
                Ok(Reply::Setting { value })
            })
        }
        Call::SetWorkspacePlugins { workspace, value } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let reply = change(|engine| {
                engine.set_plugin_data(
                    workspace,
                    crate::plugins::DataPlace::Workspace,
                    "org.refmd.workspace.plugins",
                    Some(&value),
                    now(),
                )
            })?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::PluginHost {
            plugin,
            types,
            workspaces,
            reads,
            writes,
            personal,
            context,
            method,
            params,
        } => {
            let scope = crate::plugin_host::PluginScope {
                plugin,
                types,
                workspaces: workspaces
                    .iter()
                    .map(|workspace| id(workspace))
                    .collect::<Result<_, _>>()?,
                reads,
                writes,
                personal,
                context: context.into_iter().collect(),
            };
            let params: serde_json::Value =
                serde_json::from_str(&params).map_err(|error| error.to_string())?;
            let answer =
                with_engine(|engine| Ok(engine.plugin_host_call(&scope, &method, &params, now())))?;
            Ok(match answer {
                Ok(answer) => {
                    if answer.wrote {
                        changed();
                        record_plugin_host_changes(
                            &method,
                            &params,
                            &answer.value,
                            &workspaces,
                            tab_changes,
                        );
                    } else if method == "credentials.set" {
                        tab_changes.account();
                    }
                    Reply::PluginHost {
                        response: serde_json::json!({ "result": answer.value }).to_string(),
                        wrote: answer.wrote,
                        insertion: answer
                            .insertion
                            .map(|(document, end)| (document, end as u64)),
                        opening: answer.opening.map(|opening| opening.to_json().to_string()),
                    }
                }
                Err(error) => Reply::PluginHost {
                    response: serde_json::json!({
                        "error": { "code": error.code, "message": error.message }
                    })
                    .to_string(),
                    wrote: false,
                    insertion: None,
                    opening: None,
                },
            })
        }
        Call::WorkspaceSettings { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                Ok(Reply::WorkspaceSettings {
                    settings: engine.workspace_settings(workspace).map(|settings| {
                        refmd_web_api::WorkspaceSettings {
                            name: settings.name,
                            trash_days: settings.trash_days,
                            history_days: settings.history_days,
                        }
                    }),
                })
            })
        }
        Call::SaveWorkspaceSettings {
            workspace,
            settings,
        } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let settings = crate::WorkspaceSettingsSummary {
                name: settings.name,
                trash_days: settings.trash_days,
                history_days: settings.history_days,
            };
            let reply =
                change(|engine| engine.change_workspace_settings(workspace, &settings, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::Retention => with_engine(|engine| {
            let retention = engine.retention();
            let range = |bounds: crate::DayBounds| refmd_web_api::DayRange {
                min: bounds.min,
                max: bounds.max,
            };
            Ok(Reply::Retention {
                retention: refmd_web_api::Retention {
                    trash_days: range(retention.trash_days),
                    history_days: range(retention.history_days),
                },
            })
        }),
        Call::CanPublish {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let document = engine.documents(workspace)?.into_iter().any(|item| {
                    item.resource == resource && item.kind != crate::document::KIND_FOLDER
                });
                let allowed = document
                    && engine
                        .permissions(workspace)
                        .is_some_and(|permissions| permissions.contains(Permission::Publish));
                Ok(Reply::Allowed { allowed })
            })
        }
        Call::PublicationDraft {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let draft = engine.publication_draft(workspace, resource)?;
                Ok(Reply::PublicationDraft {
                    title: draft.title,
                    markdown: draft.markdown,
                })
            })
        }
        Call::Publish {
            workspace,
            resource,
            title,
            markdown,
            listed,
            language,
            theme,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let draft = match (title, markdown) {
                (Some(title), Some(markdown)) => {
                    crate::publication::PublicationDraft { title, markdown }
                }
                _ => with_engine(|engine| engine.publication_draft(workspace, resource))?,
            };
            let theme = theme.and_then(|raw| serde_json::from_str(&raw).ok());
            let reply = publish(workspace, resource, draft, listed, language, theme).await?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::PublicationStatus {
            workspace,
            resource,
        } => publication_status(id(&workspace)?, id(&resource)?).await,
        Call::WithdrawPublication {
            workspace,
            resource,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let reply = withdraw(id(&workspace)?, id(&resource)?).await?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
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
                            guest_limit: link.guest_limit,
                            invitee_name: link.invitee_name,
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
            guest_limit,
            invitee_name,
            password,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let host = host()?;
            let reply = with_engine(|engine| {
                let link = engine.create_share_link_with(
                    workspace,
                    resource,
                    level(share_level),
                    crate::LinkOptions {
                        expires,
                        guest_limit,
                        invitee_name,
                    },
                    now(),
                )?;
                let url = match engine.share_link_url(workspace, link, &host)? {
                    Some(url) => {
                        let url_text = url.to_string();
                        match password.as_deref().filter(|p| !p.is_empty()) {
                            Some(pw) => {
                                let wrapped = refmd_protocol::keys::ShareLinkUrl::parse(&url_text)
                                    .and_then(|parsed| parsed.to_password_url(pw))
                                    .map_err(|_| crate::Error::Internal("password wrap failed"))?;
                                Some((*wrapped).clone())
                            }
                            None => Some(url_text),
                        }
                    }
                    None => None,
                };
                Ok(Reply::LinkCreated {
                    id: encode_id(&link),
                    url,
                })
            })?;
            changed();
            tab_changes.workspace(encode_id(&workspace));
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
            let ws_key = workspace.clone();
            let (workspace, link) = (id(&workspace)?, id(&link)?);
            let reply = change(|engine| engine.revoke_share_link(workspace, link, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::ChangeShareLink {
            workspace,
            link,
            expires,
            guest_limit,
        } => {
            let ws_key = workspace.clone();
            let (workspace, link) = (id(&workspace)?, id(&link)?);
            let reply = change(|engine| {
                engine.change_share_link(workspace, link, expires, guest_limit, now())
            })?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        other => Err(format!("unsupported request: {other:?}")),
    }
}

fn record_plugin_host_changes(
    method: &str,
    params: &serde_json::Value,
    result: &serde_json::Value,
    scope_workspaces: &[String],
    tab_changes: &mut TabChanges,
) {
    let mut recorded = false;
    if let Some(doc) = params
        .get("document")
        .or_else(|| params.get("folder"))
        .and_then(serde_json::Value::as_str)
        && let Some((ws, res)) = doc.split_once('/')
    {
        tab_changes.document(ws, res);
        recorded = true;
    }
    if let Some(ws) = params.get("workspace").and_then(serde_json::Value::as_str) {
        tab_changes.workspace(ws);
        recorded = true;
    }
    if let Some(doc) = result.get("id").and_then(serde_json::Value::as_str)
        && let Some((ws, res)) = doc.split_once('/')
    {
        tab_changes.document(ws, res);
        recorded = true;
    }
    if method == "data.set"
        && let Some(place) = params.get("place")
    {
        if place.as_str() == Some("account") {
            tab_changes.account();
            recorded = true;
        } else if let Some(ws) = place.get("workspace").and_then(serde_json::Value::as_str) {
            tab_changes.workspace(ws);
            recorded = true;
        } else if let Some(doc) = place.get("document").and_then(serde_json::Value::as_str)
            && let Some((ws, res)) = doc.split_once('/')
        {
            tab_changes.document(ws, res);
            recorded = true;
        }
    }
    if !recorded {
        for ws in scope_workspaces {
            tab_changes.workspace(ws.clone());
        }
        tab_changes.account();
    }
}

/// Publishes a document's finished text as a plaintext web page, through a
/// request signed for the server over that text, and answers its address.
async fn publish(
    workspace: Id,
    resource: Id,
    publication: crate::publication::PublicationDraft,
    listed: bool,
    language: Option<String>,
    theme: Option<serde_json::Value>,
) -> Result<Reply, String> {
    let request = with_engine(|engine| {
        engine.sign_publication(workspace, resource, &publication.markdown, now())
    })?;
    let url = api_client::publish_signed(
        &WebTransport,
        &request,
        &publication.title,
        &publication.markdown,
        listed,
        language.as_deref(),
        theme.as_ref(),
    )
    .await
    .map_err(map_web_ui_error)?;
    with_engine(|engine| {
        engine.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Publish,
            resource,
            now(),
        )
    })?;
    changed();
    Ok(Reply::Url { url: Some(url) })
}

/// The address of a document's publication and whether search engines may
/// list it, as the server reports them to members.
async fn publication_status(workspace: Id, resource: Id) -> Result<Reply, String> {
    match api_client::publication_status(&WebTransport, workspace, resource)
        .await
        .map_err(map_web_ui_error)?
    {
        Some((url, listed)) => Ok(Reply::Publication {
            url: Some(url),
            listed,
        }),
        None => Ok(Reply::Publication {
            url: None,
            listed: false,
        }),
    }
}

/// Withdraws a document's publication.
async fn withdraw(workspace: Id, resource: Id) -> Result<Reply, String> {
    let request = with_engine(|engine| engine.withdraw_request(workspace, resource, now()))?;
    api_client::withdraw_signed(&WebTransport, &request)
        .await
        .map_err(map_web_ui_error)?;
    with_engine(|engine| {
        engine.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Withdraw,
            resource,
            now(),
        )
    })?;
    changed();
    Ok(Reply::Done)
}

/// Adds or invites `email` with `role`: an existing account is added at once,
/// trusted on first use (threat model, N8); an address without one receives a
/// signed invitation, and a device of a member who may add members adds its
/// account once it exists (sync, section 11.3).
async fn invite(workspace: Id, email: &str, role: Id) -> Result<Reply, String> {
    let engine = shared_engine()?;
    if let Some(crate::federation::InviteTarget::FederatedHandle(handle)) =
        crate::federation::InviteTarget::parse(email)
    {
        let handle_str = handle.to_string();
        let Some((account, home_server, batch)) =
            api_client::lookup_account_by_handle(&WebTransport, &handle_str, workspace)
                .await
                .map_err(map_web_ui_error)?
        else {
            return Err("Handle not found.".to_owned());
        };
        if !home_server.eq_ignore_ascii_case(&handle.server_name) {
            return Err("Home server mismatch.".to_owned());
        }
        let raw_invite = {
            let mut engine = engine.borrow_mut();
            if !engine
                .workspace(&workspace)
                .is_some_and(|view| view.is_v2())
            {
                return Err(
                    "Workspace must be upgraded before sending federated invitations.".to_owned(),
                );
            }
            for stored in &batch.objects {
                if let Ok(refmd_protocol::sync::AnyObject::AccountRecord(record)) =
                    stored.object.parse()
                {
                    engine
                        .add_account_record(account, &record)
                        .map_err(|error| error.to_string())?;
                }
            }
            if engine
                .members(workspace)
                .map_err(|error| error.to_string())?
                .iter()
                .any(|member| member.account == account)
            {
                return Ok(Reply::Invited {
                    invited: Invited::AlreadyMember,
                });
            }
            let invitee_log = engine
                .account_log(&account)
                .ok_or_else(|| "Unable to verify recipient account log.".to_owned())?
                .clone();
            if invitee_log.account() != account
                || !invitee_log
                    .home_server()
                    .is_some_and(|hs| hs.eq_ignore_ascii_case(&handle.server_name))
            {
                return Err("Unable to verify recipient home server in account log.".to_owned());
            }
            let auth_ref = engine
                .workspace_auth_ref_v2(workspace)
                .map_err(|error| error.to_string())?;
            let preview = engine.workspace_name(workspace).unwrap_or_default();
            let created = now();
            let expires = created.saturating_add(7 * 24 * 60 * 60 * 1000);
            let invite = engine
                .create_federated_invite(
                    workspace,
                    account,
                    &invitee_log,
                    Some(&handle.server_name),
                    role,
                    &preview,
                    auth_ref,
                    expires,
                    created,
                )
                .map_err(|error| error.to_string())?;
            refmd_protocol::wire::encode(&invite)
        };
        api_client::send_federated_invite(
            &WebTransport,
            workspace,
            &handle.server_name,
            &raw_invite,
        )
        .await
        .map_err(map_web_ui_error)?;
        return Ok(Reply::Invited {
            invited: Invited::Pending,
        });
    }
    let invited = match verified_account(&engine, email, workspace).await? {
        Some(account) => {
            let mut engine = engine.borrow_mut();
            let member = engine
                .members(workspace)
                .map_err(|error| error.to_string())?
                .iter()
                .any(|member| member.account == account);
            if member {
                Invited::AlreadyMember
            } else {
                let identity_changed = engine.other_account_for_email(email, account).is_some();
                engine
                    .add_member_by_address(workspace, account, email.trim(), role, now())
                    .map_err(|error| error.to_string())?;
                drop(engine);
                changed();
                Invited::Added {
                    account: encode_id(&account),
                    identity_changed,
                }
            }
        }
        None => {
            let invitation =
                with_engine(|engine| engine.sign_invitation(workspace, email, role, now()))?;
            http::invite(&invitation)
                .await
                .map_err(|error| error.to_string())?;
            Invited::Pending
        }
    };
    Ok(Reply::Invited { invited })
}

/// A fork as the page shows it.
fn web_fork(fork: &crate::Fork, own: Option<Id>) -> refmd_web_api::Fork {
    use crate::ForkEvidence as Evidence;
    use refmd_web_api::ForkEvidence as Web;
    let scope = match fork.scope {
        crate::Scope::Workspace(workspace) => refmd_web_api::ForkScope::Workspace {
            id: refmd_web_api::encode_id(&workspace.0),
        },
        crate::Scope::Account(account) => refmd_web_api::ForkScope::Account {
            id: refmd_web_api::encode_id(&account.0),
            own: Some(account) == own,
        },
    };
    let (evidence, sequence) = match fork.evidence {
        Evidence::SecondEntry { sequence } => (Web::SecondEntry, sequence),
        Evidence::OtherHistory { sequence } => (Web::OtherHistory, sequence),
        Evidence::ConflictingObject => (Web::ConflictingObject, 0),
        Evidence::SecondRecord { sequence } => (Web::SecondRecord, sequence),
    };
    refmd_web_api::Fork {
        scope,
        evidence,
        sequence,
    }
}

/// The engine's version a message names.
fn engine_version(version: &Version) -> Result<crate::DocumentVersion, String> {
    Ok(crate::DocumentVersion {
        peer: version.peer,
        counter: version.counter,
        at: version.at,
        author: version.author.as_deref().map(id).transpose()?,
        mine: version.mine,
        own_account: version.own_account,
    })
}

/// An attachment's contents, with the chunks this browser lacks downloaded
/// first.
async fn attachment_data(workspace: Id, attachment: Id) -> Result<Reply, String> {
    let missing = with_engine(|engine| engine.missing_chunks(workspace, attachment))?;
    for index in missing {
        let Ok(bytes) = http::download_chunk(workspace, attachment, index).await else {
            // Offline, or not yet uploaded: shown once it can be had.
            return Ok(Reply::Attachment { data: None });
        };
        with_engine(|engine| {
            engine.store_downloaded_chunk(workspace, attachment, index, &bytes, now())
        })?;
    }
    let data = with_engine(|engine| engine.attachment_data(workspace, attachment))?;
    if data.is_some() {
        // The cache keeps to its limit, never dropping what was just opened.
        let limit = cache_limit().await;
        with_engine(|engine| {
            engine.touch_attachment(workspace, attachment, now())?;
            engine.evict_attachments(limit, &[(workspace, attachment)])
        })?;
    }
    Ok(Reply::Attachment {
        data: data.map(|data| super::messages::encode_bytes(&data)),
    })
}

/// The size limit of this browser's attachment chunk cache (docs/storage.md,
/// section 6): the device setting if one is set, else the smaller of 500 MiB
/// and a fifth of the storage the browser grants this origin.
async fn cache_limit() -> u64 {
    const DEFAULT: u64 = 500 * 1024 * 1024;
    let setting =
        with_engine(|engine| engine.device_setting(crate::attachments::CACHE_LIMIT_SETTING))
            .ok()
            .flatten()
            .and_then(|value| String::from_utf8(value).ok()?.trim().parse::<u64>().ok());
    if let Some(limit) = setting {
        return limit;
    }
    match storage_quota().await {
        Some(quota) => DEFAULT.min(quota / 5),
        None => DEFAULT,
    }
}

/// The storage quota of this origin, from `navigator.storage.estimate()`.
async fn storage_quota() -> Option<u64> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::JsCast as _;
    let navigator = Reflect::get(&js_sys::global(), &"navigator".into()).ok()?;
    let storage = Reflect::get(&navigator, &"storage".into()).ok()?;
    let estimate: Function = Reflect::get(&storage, &"estimate".into())
        .ok()?
        .dyn_into()
        .ok()?;
    let promise: Promise = estimate.call0(&storage).ok()?.dyn_into().ok()?;
    let estimate = wasm_bindgen_futures::JsFuture::from(promise).await.ok()?;
    let quota = Reflect::get(&estimate, &"quota".into()).ok()?.as_f64()?;
    (quota > 0.).then_some(quota as u64)
}
