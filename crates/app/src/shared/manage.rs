//! What the shared panels for members, share links, devices, and the trash
//! need from a client's engine, beyond [`Backend`]: the desktop answers from
//! its engine at once, and the web client from its engine worker.

use super::backend::{Backend, Reply};
use super::model::{DocumentItem, ItemId};

pub use refmd_web_api::ShareLevel;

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
}

/// A role of a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleItem {
    pub role: ItemId,
    pub name: String,
}

/// The members and roles of a workspace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Members {
    pub members: Vec<MemberItem>,
    pub roles: Vec<RoleItem>,
    /// Whether this account may add, change, and remove members.
    pub can_manage: bool,
}

/// The result of inviting an email address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invited {
    /// The address belongs to this account, which is added after the user
    /// compares its safety number.
    Account {
        account: ItemId,
        safety_number: Option<String>,
    },
    AlreadyMember,
    /// The server emails an invitation; the account is offered for
    /// confirmation when it is created.
    Pending,
}

/// An invited address that created an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvitationItem {
    pub email: String,
    pub account: ItemId,
    pub workspace: ItemId,
    pub safety_number: Option<String>,
}

/// An active share link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkItem {
    pub link: ItemId,
    pub resource: ItemId,
    pub level: ShareLevel,
    pub expires: Option<u64>,
    /// Whether this device holds the link's secret, and so can show its URL.
    pub has_secret: bool,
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
}

/// The progress of adding another device from this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddingDevice {
    Idle,
    /// Waiting for the new device's request.
    Waiting,
    /// Both devices show this code; the user confirms that they match.
    Confirm {
        code: String,
    },
}

fn unsupported<T: 'static>() -> Reply<T> {
    Box::pin(futures::future::ready(Err(
        "This isn't available in this client yet.".to_owned(),
    )))
}

/// Members, share links, devices, and the trash. Every method has a default
/// that answers that it is unavailable.
pub trait Manage: Backend {
    fn members(&self, _workspace: ItemId) -> Reply<Members> {
        unsupported()
    }
    /// Looks up the account of `email`, or asks the server to email an
    /// invitation; an invited account joins with `role`.
    fn invite(&self, _workspace: ItemId, _email: String, _role: ItemId) -> Reply<Invited> {
        unsupported()
    }
    /// Adds an account after the user compared its safety number.
    fn add_member(
        &self,
        _workspace: ItemId,
        _account: ItemId,
        _role: ItemId,
        _email: String,
    ) -> Reply<()> {
        unsupported()
    }
    fn change_member_role(&self, _workspace: ItemId, _account: ItemId, _role: ItemId) -> Reply<()> {
        unsupported()
    }
    /// Removes a member, or this account itself to leave the workspace.
    fn remove_member(&self, _workspace: ItemId, _account: ItemId) -> Reply<()> {
        unsupported()
    }
    fn accepted_invitations(&self) -> Reply<Vec<InvitationItem>> {
        unsupported()
    }
    fn settle_invitation(&self, _invitation: InvitationItem, _add: bool) -> Reply<()> {
        unsupported()
    }

    fn share_links(&self, _workspace: ItemId) -> Reply<Links> {
        unsupported()
    }
    /// Creates a share link and returns it with its URL.
    fn create_share_link(
        &self,
        _workspace: ItemId,
        _resource: ItemId,
        _level: ShareLevel,
        _expires: Option<u64>,
    ) -> Reply<(ItemId, Option<String>)> {
        unsupported()
    }
    fn share_link_url(&self, _workspace: ItemId, _link: ItemId) -> Reply<Option<String>> {
        unsupported()
    }
    fn revoke_share_link(&self, _workspace: ItemId, _link: ItemId) -> Reply<()> {
        unsupported()
    }

    fn devices(&self) -> Reply<Vec<DeviceItem>> {
        unsupported()
    }
    fn start_adding_device(&self) -> Reply<()> {
        unsupported()
    }
    fn adding_device_progress(&self) -> Reply<AddingDevice> {
        unsupported()
    }
    fn approve_device(&self) -> Reply<()> {
        unsupported()
    }
    fn cancel_adding_device(&self) -> Reply<()> {
        unsupported()
    }

    /// The documents and folders in the trash.
    fn trashed(&self, _workspace: ItemId) -> Reply<Vec<DocumentItem>> {
        unsupported()
    }
    /// Deletes a document in the trash for every member.
    fn purge(&self, _workspace: ItemId, _resource: ItemId) -> Reply<()> {
        unsupported()
    }
}
