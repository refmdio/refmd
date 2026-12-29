//! Serializable authorization-log intents, member summaries, and rebuild
//! outcomes (key hierarchy, sections 4 and 5.4).

use refmd_protocol::authorization::KeyReplacementReason;
use refmd_protocol::wire::Id;

/// A change of the authorization log, as the user asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Adds an account with a role and delivers the workspace key to it.
    AddMember {
        account: Id,
        role: Id,
    },
    ChangeMemberRole {
        account: Id,
        role: Id,
    },
    /// Removes a member and replaces the keys it held.
    RemoveMember {
        account: Id,
    },
    /// Replaces the workspace key and every resource key.
    ReplaceKeys {
        reason: KeyReplacementReason,
    },
    /// Creates a share link whose secret and settings this device stores,
    /// and wraps the keys it covers.
    CreateShareLink {
        link: Id,
    },
    /// Revokes a share link and replaces the keys it covered.
    RevokeShareLink {
        link: Id,
    },
    /// Updates an existing share link's expiry and guest limit.
    ChangeShareLink {
        link: Id,
        expires: Option<u64>,
        guest_limit: Option<u32>,
    },
    /// Changes the workspace's settings to those this device stored.
    ChangeSettings,
    /// Defines a new custom role whose name and permissions this device stored.
    DefineRole {
        role: Id,
    },
    /// Updates an existing role's name and permissions.
    ChangeRole {
        role: Id,
    },
    /// Deletes an unused role.
    DeleteRole {
        role: Id,
    },
    /// Permanently deletes the workspace (owner on a full device only).
    DeleteWorkspace,
    /// Promotes `account` to owner and demotes this account to `demote_to`
    /// atomically in one submission.
    TransferOwnership {
        account: Id,
        demote_to: Id,
    },
}

impl Intent {
    /// The stored form: a tag and the fields.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(33);
        match self {
            Self::AddMember { account, role } => {
                bytes.push(1);
                bytes.extend_from_slice(&account.0);
                bytes.extend_from_slice(&role.0);
            }
            Self::ChangeMemberRole { account, role } => {
                bytes.push(2);
                bytes.extend_from_slice(&account.0);
                bytes.extend_from_slice(&role.0);
            }
            Self::RemoveMember { account } => {
                bytes.push(3);
                bytes.extend_from_slice(&account.0);
            }
            Self::ChangeSettings => bytes.push(7),
            Self::DefineRole { role } => {
                bytes.push(8);
                bytes.extend_from_slice(&role.0);
            }
            Self::ChangeRole { role } => {
                bytes.push(9);
                bytes.extend_from_slice(&role.0);
            }
            Self::DeleteRole { role } => {
                bytes.push(10);
                bytes.extend_from_slice(&role.0);
            }
            Self::DeleteWorkspace => bytes.push(11),
            Self::TransferOwnership { account, demote_to } => {
                bytes.push(12);
                bytes.extend_from_slice(&account.0);
                bytes.extend_from_slice(&demote_to.0);
            }
            Self::CreateShareLink { link } => {
                bytes.push(5);
                bytes.extend_from_slice(&link.0);
            }
            Self::RevokeShareLink { link } => {
                bytes.push(6);
                bytes.extend_from_slice(&link.0);
            }
            Self::ChangeShareLink {
                link,
                expires,
                guest_limit,
            } => {
                bytes.push(13);
                bytes.extend_from_slice(&link.0);
                bytes.push(u8::from(expires.is_some()));
                bytes.extend_from_slice(&expires.unwrap_or(0).to_be_bytes());
                bytes.push(u8::from(guest_limit.is_some()));
                bytes.extend_from_slice(&guest_limit.unwrap_or(0).to_be_bytes());
            }
            Self::ReplaceKeys { reason } => {
                bytes.push(4);
                bytes.push(match reason {
                    KeyReplacementReason::MemberRemoved => 0,
                    KeyReplacementReason::DeviceRevoked => 1,
                    KeyReplacementReason::Manual => 2,
                });
            }
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let id = |range: std::ops::Range<usize>| -> Option<Id> {
            Some(Id(bytes.get(range)?.try_into().ok()?))
        };
        match (bytes.first()?, bytes.len()) {
            (1, 33) => Some(Self::AddMember {
                account: id(1..17)?,
                role: id(17..33)?,
            }),
            (2, 33) => Some(Self::ChangeMemberRole {
                account: id(1..17)?,
                role: id(17..33)?,
            }),
            (3, 17) => Some(Self::RemoveMember {
                account: id(1..17)?,
            }),
            (7, 1) => Some(Self::ChangeSettings),
            (8, 17) => Some(Self::DefineRole { role: id(1..17)? }),
            (9, 17) => Some(Self::ChangeRole { role: id(1..17)? }),
            (10, 17) => Some(Self::DeleteRole { role: id(1..17)? }),
            (11, 1) => Some(Self::DeleteWorkspace),
            (12, 33) => Some(Self::TransferOwnership {
                account: id(1..17)?,
                demote_to: id(17..33)?,
            }),
            (5, 17) => Some(Self::CreateShareLink { link: id(1..17)? }),
            (6, 17) => Some(Self::RevokeShareLink { link: id(1..17)? }),
            (13, 31) => {
                let link = id(1..17)?;
                let has_expires = match bytes[17] {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let expires_val = u64::from_be_bytes(bytes[18..26].try_into().ok()?);
                let has_limit = match bytes[26] {
                    0 => false,
                    1 => true,
                    _ => return None,
                };
                let limit_val = u32::from_be_bytes(bytes[27..31].try_into().ok()?);
                Some(Self::ChangeShareLink {
                    link,
                    expires: has_expires.then_some(expires_val),
                    guest_limit: has_limit.then_some(limit_val),
                })
            }
            (4, 2) => Some(Self::ReplaceKeys {
                reason: match bytes[1] {
                    0 => KeyReplacementReason::MemberRemoved,
                    1 => KeyReplacementReason::DeviceRevoked,
                    2 => KeyReplacementReason::Manual,
                    _ => return None,
                },
            }),
            _ => None,
        }
    }
}

/// A member of a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberSummary {
    pub account: Id,
    pub role: Id,
    /// The role's name, or `Owner`.
    pub role_name: String,
    pub owner: bool,
    /// Whether this is the account of this device.
    pub you: bool,
    /// Verified home server of this member (when known from federation/v2 state).
    pub home_server: Option<String>,
}

/// What happened to a queued change whose place in the log was taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rebuilt {
    /// Built again on the new last entry.
    Rebuilt,
    /// The server had stored it after all; its reply was lost.
    AlreadyStored,
    /// It is no longer permitted or possible, for this reason.
    Dropped(String),
    /// Another member made the same change, such as a pending key
    /// replacement.
    NoLongerNeeded,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intents_round_trip() {
        for intent in [
            Intent::AddMember {
                account: Id([1; 16]),
                role: Id([2; 16]),
            },
            Intent::ChangeMemberRole {
                account: Id([3; 16]),
                role: Id([4; 16]),
            },
            Intent::RemoveMember {
                account: Id([5; 16]),
            },
            Intent::ReplaceKeys {
                reason: KeyReplacementReason::DeviceRevoked,
            },
            Intent::CreateShareLink { link: Id([6; 16]) },
            Intent::RevokeShareLink { link: Id([7; 16]) },
            Intent::ChangeShareLink {
                link: Id([7; 16]),
                expires: Some(1_700_000_000_000),
                guest_limit: Some(5),
            },
            Intent::ChangeShareLink {
                link: Id([7; 16]),
                expires: None,
                guest_limit: None,
            },
            Intent::ChangeSettings,
            Intent::DefineRole { role: Id([8; 16]) },
            Intent::ChangeRole { role: Id([9; 16]) },
            Intent::DeleteRole { role: Id([10; 16]) },
            Intent::DeleteWorkspace,
            Intent::TransferOwnership {
                account: Id([11; 16]),
                demote_to: Id([12; 16]),
            },
        ] {
            assert_eq!(Intent::from_bytes(&intent.to_bytes()), Some(intent));
        }
        assert_eq!(Intent::from_bytes(&[]), None);
        assert_eq!(Intent::from_bytes(&[99]), None);
    }
}
