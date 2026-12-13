//! Permission sets (wire format, section 6.2).

use crate::wire::{Decode, Encode, Error, Reader, Writer};

/// A permission (authorization, section 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Permission {
    Edit = 0,
    Delete = 1,
    Purge = 2,
    Comment = 3,
    ManageComments = 4,
    Share = 5,
    ManageSharing = 6,
    Publish = 7,
    ViewAudit = 8,
    ManageMembers = 9,
    ManageRoles = 10,
    ManageWorkspace = 11,
    Automation = 12,
    PersonalPlugins = 13,
    Export = 14,
}

impl Permission {
    /// Every permission, in bit order.
    pub const ALL: [Self; 15] = [
        Self::Edit,
        Self::Delete,
        Self::Purge,
        Self::Comment,
        Self::ManageComments,
        Self::Share,
        Self::ManageSharing,
        Self::Publish,
        Self::ViewAudit,
        Self::ManageMembers,
        Self::ManageRoles,
        Self::ManageWorkspace,
        Self::Automation,
        Self::PersonalPlugins,
        Self::Export,
    ];

    /// The name used in the specifications.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Delete => "delete",
            Self::Purge => "purge",
            Self::Comment => "comment",
            Self::ManageComments => "manage_comments",
            Self::Share => "share",
            Self::ManageSharing => "manage_sharing",
            Self::Publish => "publish",
            Self::ViewAudit => "view_audit",
            Self::ManageMembers => "manage_members",
            Self::ManageRoles => "manage_roles",
            Self::ManageWorkspace => "manage_workspace",
            Self::Automation => "automation",
            Self::PersonalPlugins => "personal_plugins",
            Self::Export => "export",
        }
    }

    const fn bit(self) -> u16 {
        1 << (self as u8)
    }
}

/// A set of permissions, encoded as a `uint16` with one bit per permission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Permissions(u16);

impl Permissions {
    /// The bits that name permissions; bit 15 is reserved and must be zero.
    const DEFINED: u16 = 0x7fff;

    /// No permissions.
    pub const NONE: Self = Self(0);
    /// Every permission.
    pub const ALL: Self = Self(Self::DEFINED);

    /// The set encoded as `bits`, which must not set reserved bit 15.
    pub const fn from_bits(bits: u16) -> Result<Self, Error> {
        if bits & !Self::DEFINED == 0 {
            Ok(Self(bits))
        } else {
            Err(Error::InvalidValue)
        }
    }

    /// The set of the given permissions.
    pub fn of(permissions: &[Permission]) -> Self {
        Self(
            permissions
                .iter()
                .fold(0, |bits, permission| bits | permission.bit()),
        )
    }

    /// The encoded bits.
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Whether the set contains `permission`.
    pub const fn contains(self, permission: Permission) -> bool {
        self.0 & permission.bit() != 0
    }

    /// Whether every permission of `other` is in this set.
    pub const fn includes(self, other: Self) -> bool {
        other.0 & !self.0 == 0
    }

    /// The permissions of both sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The permissions common to both sets.
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// The permissions of the set, in bit order.
    pub fn iter(self) -> impl Iterator<Item = Permission> {
        Permission::ALL
            .into_iter()
            .filter(move |permission| self.contains(*permission))
    }
}

impl Encode for Permissions {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.0);
    }
}

impl Decode for Permissions {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Self::from_bits(reader.u16()?)
    }
}
