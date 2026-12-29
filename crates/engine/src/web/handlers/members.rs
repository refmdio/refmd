//! Workspace member, role, and invitation handlers.

use super::*;

pub(super) async fn handle(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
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
                        home_server: member.home_server,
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
                    .map(|pending| refmd_model::PendingInvitation {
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
        other => Err(format!("unsupported request: {other:?}")),
    }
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
        let invited = match api_client::send_federated_handle_invite(
            &WebTransport,
            &engine,
            workspace,
            &handle,
            role,
            now(),
        )
        .await
        .map_err(map_web_workflow_error)?
        {
            FederatedInviteOutcome::AlreadyMember(_) => Invited::AlreadyMember,
            FederatedInviteOutcome::Sent => Invited::Pending,
        };
        return Ok(Reply::Invited { invited });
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
