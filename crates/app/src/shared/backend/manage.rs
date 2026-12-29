//! What the shared panels for members, share links, devices, and the trash
//! need from a client's engine, beyond [`Backend`]: the desktop answers from
//! its engine at once, and the web client from its engine worker.

use crate::shared::backend::{Backend, Reply};
use crate::shared::model::{DocumentItem, ItemId};

pub use refmd_model::{
    AccountDeletionPreview, AccountUsage, AuthMethods, FederatedHandleInfo, FederatedInviteItem,
    ReceivedInvitationItem, Retention, SessionItem, ShareLevel, WorkspaceAttachmentItem,
    WorkspacePublicationItem, WorkspaceSettings,
};

/// A member of a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberItem {
    pub account: ItemId,
    pub role: ItemId,
    /// The role's name, or `Owner`.
    pub role_name: String,
    pub owner: bool,
    /// Whether this is the account of this device.
    pub you: bool,
    /// The address the member was added with, if this device knows it.
    pub email: Option<String>,
    /// The name the member published, if any; nothing verifies it.
    pub name: Option<String>,
    /// Who attested the address, by name, when another member added it.
    pub added_by: Option<String>,
    /// The code the user can compare with the member, once both account logs
    /// are verified; none for this account.
    pub safety_number: Option<String>,
    /// Whether the user marked the member as verified on this device, for its
    /// current identity key.
    pub verified: bool,
    /// Verified home server of this member (when known from federation/v2 state).
    pub home_server: Option<String>,
}

/// A role of a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleItem {
    pub role: ItemId,
    pub name: String,
    /// Bitmask of `refmd_protocol::authorization::Permission` flags.
    pub permissions: u16,
}

/// The members and roles of a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Members {
    pub members: Vec<MemberItem>,
    pub roles: Vec<RoleItem>,
    /// Whether this account may add, change, and remove members.
    pub can_manage: bool,
    /// Whether this account may define, edit, and delete roles.
    pub can_manage_roles: bool,
    /// Whether this account may change the workspace's settings.
    pub can_configure: bool,
    /// Whether this account holds the Owner role in the workspace.
    pub is_owner: bool,
    /// Whether this device may delete the workspace or assign/transfer Owner.
    pub can_delete_workspace: bool,
    /// Whether this account is the sole owner of the workspace.
    pub is_last_owner: bool,
}

/// Why a device could not be removed.
pub const WRONG_RECOVERY_KEY: &str = refmd_model::WRONG_RECOVERY_KEY;

/// The result of inviting an email address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invited {
    /// The address belongs to this account, which was added, trusted on first
    /// use; users can verify it later.
    Added {
        account: ItemId,
        /// Whether this device knew the address as another account's, as after
        /// an account reset.
        identity_changed: bool,
    },
    AlreadyMember,
    /// The server holds the invitation and emails the address; a device of a
    /// member who may add members adds the account once it exists.
    Pending,
}

/// An invitation the server holds for a workspace (sync, section 11.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingInvitationItem {
    pub email: String,
    pub role_name: String,
    /// Who invited, by the address this device knows, if it knows one.
    pub inviter: Option<String>,
    /// When it was signed, in milliseconds since 1970.
    pub created: u64,
    /// Whether it expired or its inviter may no longer give the role.
    pub lapsed: bool,
    /// Whether the address has an account now, which a device adds.
    pub accepted: bool,
}

/// The text of a document to publish, before the client finishes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublicationDraft {
    pub title: String,
    /// Markdown with attached images inlined as `data:` URLs.
    pub markdown: String,
}

/// What to publish, and how.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Publish {
    pub title: String,
    /// The finished Markdown, whose hash the request binds.
    pub markdown: String,
    /// Whether search engines may list the page.
    pub listed: bool,
    /// The publisher's interface language, as a BCP 47 tag.
    pub language: String,
    /// Theme tokens for the published page.
    pub theme: Option<serde_json::Value>,
}

/// A document's publication: its address and whether search engines may
/// list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationState {
    pub url: String,
    pub listed: bool,
}

/// An active share link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkItem {
    pub link: ItemId,
    pub resource: ItemId,
    pub level: ShareLevel,
    pub expires: Option<u64>,
    /// How many guests may join through it, if limited.
    pub guest_limit: Option<u32>,
    /// For a guest invitation, the name its creator gave the guest.
    pub invitee_name: Option<String>,
    /// Whether this device holds the link's secret, and so can show its URL.
    pub has_secret: bool,
}

/// What a new share link allows besides its level (F-SHARE-2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkSettings {
    /// When it stops opening, in milliseconds since 1970.
    pub expires: Option<u64>,
    /// How many guests may join through it.
    pub guest_limit: Option<u32>,
    /// A guest invitation: the name of its one guest, which members read.
    pub invitee_name: Option<String>,
    /// Optional password used to encrypt the returned link's fragment secret.
    pub password: Option<String>,
}

/// The share links of a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Links {
    pub links: Vec<LinkItem>,
    /// Whether this account may create share links.
    pub can_share: bool,
}

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceItem {
    pub device: ItemId,
    pub full: bool,
    pub revoked: bool,
    pub this_device: bool,
    /// For a device with limited access, its workspaces, and whether it may
    /// edit in them.
    pub scope: Vec<ItemId>,
    pub edit: bool,
    /// How the device described itself when it asked to join; nothing
    /// verifies it.
    pub name: Option<String>,
}

/// What a device being added may do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnrollmentAccess {
    /// Everything this device may do.
    Full,
    /// Only these workspaces: to comment and, if `edit`, to change
    /// documents.
    Limited { workspaces: Vec<ItemId>, edit: bool },
}

use crate::shared::backend::unsupported;

/// Members, share links, devices, and the trash. Every method has a default
/// that answers that it is unavailable.
pub trait Manage: Backend {
    fn members(&self, _workspace: ItemId) -> Reply<Members> {
        unsupported()
    }
    /// Adds the account of `email` with `role`, or invites an address without
    /// one; its account is added with `role` once it exists.
    fn invite(&self, _workspace: ItemId, _email: String, _role: ItemId) -> Reply<Invited> {
        unsupported()
    }
    /// The invitations the server holds for a workspace.
    fn pending_invitations(&self, _workspace: ItemId) -> Reply<Vec<PendingInvitationItem>> {
        unsupported()
    }
    /// Asks the server to forget an invitation.
    fn cancel_invitation(&self, _workspace: ItemId, _email: String) -> Reply<()> {
        unsupported()
    }
    /// Marks an account as verified on this device, after the user compared
    /// its safety number, or removes the mark.
    fn set_identity_verified(&self, _account: ItemId, _verified: bool) -> Reply<()> {
        unsupported()
    }
    fn change_member_role(&self, _workspace: ItemId, _account: ItemId, _role: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Removes a member, or this account itself to leave the workspace.
    fn remove_member(&self, _workspace: ItemId, _account: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Permanently deletes the workspace (owner on a full device only).
    fn delete_workspace(&self, _workspace: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Promotes another member to the Owner role (making them a co-owner).
    fn promote_to_owner(&self, _workspace: ItemId, _account: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Atomically promotes `account` to Owner and demotes this account to
    /// `demote_to`.
    fn transfer_ownership(
        &self,
        _workspace: ItemId,
        _account: ItemId,
        _demote_to: ItemId,
    ) -> Reply<()> {
        unsupported()
    }
    /// Defines a new custom role in the workspace.
    fn define_role(&self, _workspace: ItemId, _name: String, _permissions: u16) -> Reply<ItemId> {
        unsupported()
    }
    /// Updates an existing role's name and permission bitmask.
    fn change_role(
        &self,
        _workspace: ItemId,
        _role: ItemId,
        _name: String,
        _permissions: u16,
    ) -> Reply<()> {
        unsupported()
    }
    /// Deletes an unused custom role from the workspace.
    fn delete_role(&self, _workspace: ItemId, _role: ItemId) -> Reply<()> {
        unsupported()
    }
    /// The workspace's settings, if this device can read them.
    fn workspace_settings(&self, _workspace: ItemId) -> Reply<Option<WorkspaceSettings>> {
        unsupported()
    }
    /// The retention periods the server accepts; the last known ones while it
    /// cannot be reached.
    fn retention(&self) -> Reply<Retention> {
        Box::pin(futures::future::ready(Ok(Retention::default())))
    }
    fn save_workspace_settings(
        &self,
        _workspace: ItemId,
        _settings: WorkspaceSettings,
    ) -> Reply<()> {
        unsupported()
    }

    fn share_links(&self, _workspace: ItemId) -> Reply<Links> {
        unsupported()
    }
    /// Creates a share link with an expiry, a guest limit, or as a guest
    /// invitation, and returns it with its URL.
    fn create_share_link_with(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _level: ShareLevel,
        _settings: LinkSettings,
    ) -> Reply<(ItemId, Option<String>)> {
        unsupported()
    }
    fn share_link_url(&self, _workspace: ItemId, _link: ItemId) -> Reply<Option<String>> {
        unsupported()
    }
    fn revoke_share_link(&self, _workspace: ItemId, _link: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Updates an active share link's expiry and guest limit.
    fn change_share_link(
        &self,
        _workspace: ItemId,
        _link: ItemId,
        _expires: Option<u64>,
        _guest_limit: Option<u32>,
    ) -> Reply<()> {
        unsupported()
    }
    /// Whether this account may publish the document as a web page.
    fn can_publish(&self, _workspace: ItemId, _resource: ItemId) -> Reply<bool> {
        Box::pin(futures::future::ready(Ok(false)))
    }
    /// The title and Markdown of the document to publish, with attached
    /// images inlined, for the client to finish.
    fn publication_draft(&self, _workspace: ItemId, _resource: ItemId) -> Reply<PublicationDraft> {
        unsupported()
    }
    /// Publishes finished text without encryption; answers its address.
    fn publish(&self, _workspace: ItemId, _resource: ItemId, _: Publish) -> Reply<String> {
        unsupported()
    }
    /// The document's publication, if it is published.
    fn publication(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
    ) -> Reply<Option<PublicationState>> {
        Box::pin(futures::future::ready(Ok(None)))
    }
    fn withdraw_publication(&self, _workspace: ItemId, _resource: ItemId) -> Reply<()> {
        unsupported()
    }

    fn devices(&self) -> Reply<Vec<DeviceItem>> {
        unsupported()
    }
    /// Changes the workspaces of a device with limited access, to comment
    /// and, if `edit`, to change documents. The device deletes what it held
    /// of workspaces it no longer has.
    fn change_device_workspaces(
        &self,
        _device: ItemId,
        _workspaces: Vec<ItemId>,
        _edit: bool,
    ) -> Reply<()> {
        unsupported()
    }
    /// Removes a device of the account. A full device needs the recovery
    /// key; a wrong key answers [`WRONG_RECOVERY_KEY`].
    /// On a full device: approves the request to join the account with
    /// hash `request`, whose prompt showed `emoji`, with `access`.
    fn approve_enrollment(
        &self,
        _request: String,
        _emoji: [u8; 7],
        _access: EnrollmentAccess,
    ) -> Reply<()> {
        unsupported()
    }

    /// On a full device: denies the request to join the account with hash
    /// `request`.
    fn deny_enrollment(&self, _request: String) -> Reply<()> {
        unsupported()
    }

    fn remove_device(&self, _device: ItemId, _recovery_key: Option<String>) -> Reply<()> {
        unsupported()
    }
    /// Whether this client can add a passkey to the account, with which the
    /// user signs in to the server without a password.
    fn can_add_passkey(&self) -> bool {
        false
    }
    fn add_passkey(&self) -> Reply<()> {
        unsupported()
    }
    /// Whether every device can be signed out from here.
    /// The name this account publishes to its workspaces (key hierarchy,
    /// section 6.9).
    fn display_name(&self) -> Reply<Option<String>> {
        unsupported()
    }

    /// How many objects from the server this device skipped because this
    /// version of RefMD does not know their type.
    fn skipped_objects(&self) -> Reply<u64> {
        unsupported()
    }

    /// Sets the name this account publishes to its workspaces.
    fn set_display_name(&self, _name: String) -> Reply<()> {
        unsupported()
    }

    fn can_sign_out_everywhere(&self) -> bool {
        false
    }
    fn sign_out_everywhere(&self) -> Reply<()> {
        unsupported()
    }

    /// The signed-in user's configured and server-enabled sign-in methods.
    fn auth_methods(&self) -> Reply<Option<AuthMethods>> {
        Box::pin(futures::future::ready(Ok(None)))
    }

    /// Sets a password for a passwordless user, or changes an existing password
    /// using `current_password` or an emailed `reset_code`.
    fn set_password(
        &self,
        _current_password: Option<String>,
        _reset_code: Option<String>,
        _password: String,
        _password_confirmation: String,
    ) -> Reply<()> {
        unsupported()
    }

    /// Emails a password reset code to the signed-in user.
    fn request_password_reset_code(&self) -> Reply<()> {
        unsupported()
    }

    /// Removes the signed-in user's password when another method remains.
    fn remove_password(&self) -> Reply<()> {
        unsupported()
    }

    /// Renames a registered passkey.
    fn rename_passkey(&self, _id: String, _label: String) -> Reply<()> {
        unsupported()
    }

    /// Deletes a registered passkey (unless it is the last method).
    fn delete_passkey(&self, _id: String) -> Reply<()> {
        unsupported()
    }

    /// Unlinks an external OIDC or GitHub provider from the user's account.
    fn unlink_provider(&self, _provider: String) -> Reply<()> {
        unsupported()
    }

    /// URL to open in a browser to link an external OIDC or GitHub provider.
    fn link_provider_url(&self, _provider: &str) -> Option<String> {
        None
    }

    /// Requests an email change confirmation code to `email`.
    fn request_email_change(&self, _email: String) -> Reply<()> {
        unsupported()
    }

    /// Confirms changing the user's email address to `email`.
    fn confirm_email_change(
        &self,
        _email: String,
        _code: String,
        _current_password: Option<String>,
    ) -> Reply<()> {
        unsupported()
    }

    /// Previews personal and blocking shared workspaces before deleting the account.
    fn account_deletion_preview(&self) -> Reply<AccountDeletionPreview> {
        unsupported()
    }

    /// Emails a one-time verification code for deleting the account.
    fn send_delete_account_code(&self) -> Reply<()> {
        unsupported()
    }

    /// Permanently deletes the signed-in user's account after re-authentication.
    fn delete_account(&self, _password: Option<String>, _code: Option<String>) -> Reply<()> {
        unsupported()
    }

    fn account_usage(&self) -> Reply<Option<AccountUsage>> {
        Box::pin(futures::future::ready(Ok(None)))
    }

    fn sessions(&self) -> Reply<Vec<SessionItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }

    fn revoke_session(&self, _kind: String, _id: String) -> Reply<()> {
        unsupported()
    }

    fn received_invitations(&self) -> Reply<Vec<ReceivedInvitationItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }

    fn decline_invitation(&self, _id: String) -> Reply<()> {
        unsupported()
    }

    fn account_handle(&self) -> Reply<FederatedHandleInfo> {
        Box::pin(futures::future::ready(Ok(FederatedHandleInfo::default())))
    }

    fn claim_handle(&self, _localpart: String) -> Reply<String> {
        unsupported()
    }

    fn federated_invites(&self) -> Reply<Vec<FederatedInviteItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }

    fn accept_federated_invite(&self, _id: String, _invite: String) -> Reply<ItemId> {
        unsupported()
    }

    fn decline_federated_invite(&self, _id: String) -> Reply<()> {
        unsupported()
    }

    fn resend_invitation(&self, _workspace: ItemId, _email: String) -> Reply<()> {
        unsupported()
    }

    fn workspace_publications(&self, _workspace: ItemId) -> Reply<Vec<WorkspacePublicationItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }

    fn workspace_attachments(&self, _workspace: ItemId) -> Reply<Vec<WorkspaceAttachmentItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }

    fn delete_attachment(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _attachment: ItemId,
    ) -> Reply<()> {
        unsupported()
    }

    fn gc_attachment_cache(&self, _workspace: ItemId) -> Reply<u64> {
        Box::pin(futures::future::ready(Ok(0)))
    }

    /// The documents and folders in the trash.
    fn trashed(&self, _workspace: ItemId) -> Reply<Vec<DocumentItem>> {
        unsupported()
    }
    /// Whether this account may delete documents in the trash permanently.
    fn can_purge(&self, _workspace: ItemId) -> Reply<bool> {
        Box::pin(futures::future::ready(Ok(false)))
    }
    /// Deletes a document in the trash for every member.
    fn purge(&self, _workspace: ItemId, _resource: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Queues permanent deletion for every item currently in `workspace`'s trash.
    fn empty_trash(&self, _workspace: ItemId) -> Reply<()> {
        unsupported()
    }
    /// The account's notifications, newest first.
    fn notifications(&self) -> Reply<Vec<refmd_model::NotificationItem>> {
        Box::pin(futures::future::ready(Ok(Vec::new())))
    }
    /// Marks the notifications with `ids` as read.
    fn mark_notifications_read(&self, _ids: Vec<String>) -> Reply<()> {
        unsupported()
    }
    /// Dispatches a platform notification (OS notification on Desktop, Browser
    /// Notification on Web when the tab is hidden).
    fn send_platform_notification(&self, _title: &str, _body: &str) {}
    /// Whether this client supports Web Push subscription enrollment.
    fn supports_web_push(&self) -> bool {
        false
    }
    /// Requests browser notification permission and enrolls Web Push.
    fn enable_web_push(&self) {}
}
