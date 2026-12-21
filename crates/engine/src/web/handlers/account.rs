//! Device, enrollment, auth, federation handle/invite, and notification handlers.

use super::*;

pub(super) async fn handle(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::RestoreWithRecoveryKey { .. }
        | Call::Devices
        | Call::RequestEnrollment
        | Call::ApproveEnrollment { .. }
        | Call::DenyEnrollment { .. }
        | Call::ChangeDeviceWorkspaces { .. }
        | Call::RemoveDevice { .. } => handle_device_call(call, tab_changes),
        Call::SignOutEverywhere
        | Call::AuthMethods
        | Call::SetPassword { .. }
        | Call::RequestPasswordResetCode
        | Call::RemovePassword
        | Call::RenamePasskey { .. }
        | Call::DeletePasskey { .. }
        | Call::UnlinkProvider { .. }
        | Call::RequestEmailChange { .. }
        | Call::ConfirmEmailChange { .. }
        | Call::AccountUsage
        | Call::Sessions
        | Call::RevokeSession { .. }
        | Call::AccountDeletionPreview
        | Call::SendDeleteAccountCode
        | Call::DeleteAccount { .. } => handle_auth_call(call, tab_changes).await,
        Call::ReceivedInvitations
        | Call::DeclineInvitation { .. }
        | Call::AccountHandle
        | Call::ClaimHandle { .. }
        | Call::FederatedInvites
        | Call::AcceptFederatedInvite { .. }
        | Call::DeclineFederatedInvite { .. }
        | Call::ResendInvitation { .. }
        | Call::WorkspacePublications { .. } => handle_federation_call(call, tab_changes).await,
        Call::Notifications
        | Call::MarkNotificationsRead { .. }
        | Call::WorkspaceAttachments { .. }
        | Call::DeleteAttachment { .. }
        | Call::GcAttachmentCache { .. }
        | Call::WorkspaceGraph { .. }
        | Call::SkippedObjects
        | Call::MemberDisplayName
        | Call::SetMemberDisplayName { .. } => handle_workspace_meta_call(call, tab_changes),
        other => Err(format!("unsupported request: {other:?}")),
    }
}

fn handle_device_call(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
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
        other => Err(format!("unsupported request: {other:?}")),
    }
}

async fn handle_auth_call(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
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
        other => Err(format!("unsupported request: {other:?}")),
    }
}

async fn handle_federation_call(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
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
            let engine = shared_engine()?;
            let (full_handle, recorded) =
                api_client::claim_handle_and_record(&WebTransport, &engine, &localpart, now())
                    .await
                    .map_err(map_web_workflow_error)?;
            if recorded {
                changed();
            }
            tab_changes.account();
            Ok(Reply::HandleClaimed { full_handle })
        }
        Call::FederatedInvites => {
            let engine = shared_engine()?;
            let invites = api_client::list_federated_invites_with_previews(&WebTransport, &engine)
                .await
                .map_err(map_web_ui_error)?;
            Ok(Reply::FederatedInvites { invites })
        }
        Call::AcceptFederatedInvite {
            id: invite_id,
            invite,
        } => {
            let engine = shared_engine()?;
            let workspace = api_client::accept_federated_invite_b64(
                &WebTransport,
                &engine,
                &invite_id,
                &invite,
                now(),
            )
            .await
            .map_err(map_web_workflow_error)?;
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
        other => Err(format!("unsupported request: {other:?}")),
    }
}

fn handle_workspace_meta_call(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::Notifications => handle_notifications(),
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
        Call::DeleteAttachment {
            workspace,
            resource,
            attachment,
        } => {
            let ws_id = id(&workspace)?;
            let res_id = id(&resource)?;
            let att_id = id(&attachment)?;
            with_engine(|engine| {
                let _ = engine.delete_attachment(ws_id, res_id, att_id, now())?;
                Ok(())
            })?;
            tab_changes.document(workspace, resource);
            Ok(Reply::Done)
        }
        Call::GcAttachmentCache { workspace } => {
            let workspace = id(&workspace)?;
            let reclaimed_bytes = with_engine(|engine| engine.gc_attachment_cache(workspace))?;
            Ok(Reply::AttachmentCacheCleared { reclaimed_bytes })
        }
        Call::WorkspaceGraph { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                let graph = engine.workspace_graph(workspace)?;
                let nodes = graph
                    .nodes
                    .into_iter()
                    .map(|node| refmd_web_api::GraphNode {
                        resource: encode_id(&node.resource),
                        title: node.title,
                        tags: node.tags,
                    })
                    .collect();
                let edges = graph
                    .edges
                    .into_iter()
                    .map(|(src, dst)| (encode_id(&src), encode_id(&dst)))
                    .collect();
                Ok(Reply::WorkspaceGraph { nodes, edges })
            })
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
        other => Err(format!("unsupported request: {other:?}")),
    }
}

fn handle_notifications() -> Result<Reply, String> {
    with_engine(|engine| {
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
    })
}
