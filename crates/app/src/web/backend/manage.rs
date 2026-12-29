//! [`Manage`] implementation for [`WebBackend`].

use refmd_model::{Call, Reply as Answer};

use super::{Transport, WebBackend, document_items, item};
use crate::shared::manage::{
    DeviceItem, EnrollmentAccess, Invited, LinkItem, Links, Manage, MemberItem, Members,
    PendingInvitationItem, Retention, RoleItem, ShareLevel, WorkspaceSettings,
};
use crate::shared::{Backend, DocumentItem, ItemId, Reply};

impl<T: Transport> Manage for WebBackend<T> {
    fn send_platform_notification(&self, title: &str, body: &str) {
        #[cfg(target_arch = "wasm32")]
        crate::web::notifications::send_browser_notification(title, body);
        #[cfg(test)]
        self.platform_notifications
            .borrow_mut()
            .push((title.to_owned(), body.to_owned()));
        #[cfg(all(not(target_arch = "wasm32"), not(test)))]
        let _ = (title, body);
    }

    fn supports_web_push(&self) -> bool {
        cfg!(target_arch = "wasm32")
    }

    fn enable_web_push(&self) {
        #[cfg(target_arch = "wasm32")]
        crate::web::notifications::enable_web_push();
    }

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
                            home_server: member.home_server,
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
                refmd_model::Invited::Added {
                    account,
                    identity_changed,
                } => Invited::Added {
                    account: item(&account)?,
                    identity_changed,
                },
                refmd_model::Invited::AlreadyMember => Invited::AlreadyMember,
                refmd_model::Invited::Pending => Invited::Pending,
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
            Answer::WorkspaceSettings { settings } => Some(settings),
            _ => None,
        })
    }

    fn retention(&self) -> Reply<Retention> {
        self.ask(Call::Retention, |answer| match answer {
            Answer::Retention { retention } => Some(retention),
            _ => None,
        })
    }

    fn save_workspace_settings(&self, workspace: ItemId, settings: WorkspaceSettings) -> Reply<()> {
        self.done(Call::SaveWorkspaceSettings {
            workspace: workspace.encode(),
            settings,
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
                if error == refmd_model::WRONG_RECOVERY_KEY {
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

    fn account_handle(&self) -> Reply<crate::shared::manage::FederatedHandleInfo> {
        if !self.connected() {
            return Box::pin(futures::future::ready(Ok(
                crate::shared::manage::FederatedHandleInfo::default(),
            )));
        }
        self.ask(Call::AccountHandle, |answer| match answer {
            Answer::AccountHandle { info } => Some(info),
            _ => None,
        })
    }

    fn claim_handle(&self, localpart: String) -> Reply<String> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.ask(Call::ClaimHandle { localpart }, |answer| match answer {
            Answer::HandleClaimed { full_handle } => Some(full_handle),
            _ => None,
        })
    }

    fn federated_invites(&self) -> Reply<Vec<crate::shared::manage::FederatedInviteItem>> {
        if !self.connected() {
            return Box::pin(futures::future::ready(Ok(Vec::new())));
        }
        self.ask(Call::FederatedInvites, |answer| match answer {
            Answer::FederatedInvites { invites } => Some(invites),
            _ => None,
        })
    }

    fn accept_federated_invite(&self, id: String, invite: String) -> Reply<ItemId> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.ask(
            Call::AcceptFederatedInvite { id, invite },
            |answer| match answer {
                Answer::FederatedInviteAccepted { workspace } => ItemId::decode(&workspace),
                _ => None,
            },
        )
    }

    fn decline_federated_invite(&self, id: String) -> Reply<()> {
        if let Some(refused) = self.offline() {
            return refused;
        }
        self.done(Call::DeclineFederatedInvite { id })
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

    fn delete_attachment(
        &self,
        workspace: ItemId,
        resource: ItemId,
        attachment: ItemId,
    ) -> Reply<()> {
        self.ask(
            Call::DeleteAttachment {
                workspace: workspace.encode(),
                resource: resource.encode(),
                attachment: attachment.encode(),
            },
            |answer| matches!(answer, Answer::Done).then_some(()),
        )
    }

    fn gc_attachment_cache(&self, workspace: ItemId) -> Reply<u64> {
        self.ask(
            Call::GcAttachmentCache {
                workspace: workspace.encode(),
            },
            |answer| match answer {
                Answer::AttachmentCacheCleared { reclaimed_bytes } => Some(reclaimed_bytes),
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

    fn empty_trash(&self, workspace: ItemId) -> Reply<()> {
        self.done(Call::EmptyTrash {
            workspace: workspace.encode(),
        })
    }

    fn notifications(&self) -> Reply<Vec<refmd_model::NotificationItem>> {
        self.ask(Call::Notifications, |answer| match answer {
            Answer::Notifications { items } => Some(items),
            _ => None,
        })
    }

    fn mark_notifications_read(&self, ids: Vec<String>) -> Reply<()> {
        self.done(Call::MarkNotificationsRead { ids })
    }
}
