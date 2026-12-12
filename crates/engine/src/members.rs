//! Changes to a workspace's members and keys, which are authorization log
//! entries (key hierarchy, sections 4 and 5.4), and their reconstruction when
//! another entry takes their place in the log.
//!
//! The server accepts an entry only if it follows the current last entry
//! (sync, section 6). Each change is queued with its *intent*, the operation
//! the user asked for, so that after a `conflict` the engine catches up and
//! builds the change again on the new last entry, checking again that it is
//! still permitted, instead of dropping it.

use std::collections::BTreeSet;

use refmd_protocol::account::AccountLog;
use refmd_protocol::authorization::{
    AddMember, AuthorizationEntry, AuthorizationEntryContent, ChangeMemberRole, DeleteRole,
    KeyReplacementReason, Operation, Permissions, RemoveMember, ReplaceWorkspaceKey,
    RoleDefinition, authorization_entry_hash,
};
use refmd_protocol::keys::{
    NewResourceKey, NewResourceKeys, WorkspaceEpoch, WorkspaceKeyContext, chain_workspace_key,
    deliver_workspace_key, random_key, workspace_key_check,
};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::{aead, signature as label};
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{AuthorizationRef, Id, Signer, Timestamp};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::{Engine, Error, Scope, counters, document, outbox};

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

fn member_email_setting(account: Id) -> String {
    let hex: String = account.0.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("member-email.{hex}")
}

/// A resource key version held on this device: resource, version, key.
pub(crate) type KeyedVersion = (Id, u64, Zeroizing<[u8; 32]>);

/// A built change: the submission and the resource keys it creates.
struct Built {
    submission: Submission,
    keys: Vec<KeyedVersion>,
}

impl Engine {
    /// The members of a workspace, owners first, then by role name.
    pub fn members(&self, workspace: Id) -> Result<Vec<MemberSummary>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let own = self.account()?;
        let names: std::collections::BTreeMap<Id, String> = self
            .roles(workspace)?
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect();
        let mut members: Vec<MemberSummary> = view
            .log()
            .current()
            .members()
            .iter()
            .map(|(account, member)| {
                let owner = member.role == Id::OWNER_ROLE;
                MemberSummary {
                    account: *account,
                    role: member.role,
                    role_name: if owner {
                        "Owner".to_owned()
                    } else {
                        names.get(&member.role).cloned().unwrap_or_default()
                    },
                    owner,
                    you: Some(*account) == own,
                }
            })
            .collect();
        members.sort_by(|a, b| {
            b.owner
                .cmp(&a.owner)
                .then(a.role_name.cmp(&b.role_name))
                .then(a.account.cmp(&b.account))
        });
        Ok(members)
    }

    /// Whether this device's account holds the Owner role in `workspace`.
    pub fn is_owner(&self, workspace: Id) -> bool {
        let Ok(Some(account)) = self.account() else {
            return false;
        };
        self.workspace(&workspace).is_some_and(|view| {
            view.log()
                .current()
                .members()
                .get(&account)
                .is_some_and(|member| member.role == Id::OWNER_ROLE)
        })
    }

    /// Whether this device may permanently delete `workspace` or assign/transfer
    /// the Owner role: its account is an owner and this device is a full device.
    pub fn can_delete_workspace(&self, workspace: Id) -> bool {
        self.is_owner(workspace) && self.is_full_device().unwrap_or(false)
    }

    /// How many accounts currently hold the Owner role in `workspace`.
    pub fn owner_count(&self, workspace: Id) -> usize {
        self.workspace(&workspace).map_or(0, |view| {
            view.log()
                .current()
                .members()
                .values()
                .filter(|member| member.role == Id::OWNER_ROLE)
                .count()
        })
    }

    /// Whether this device's account is the sole owner of `workspace`.
    pub fn is_last_owner(&self, workspace: Id) -> bool {
        self.is_owner(workspace) && self.owner_count(workspace) == 1
    }

    /// Queues permanent deletion of `workspace` (owner on a full device only).
    pub fn delete_workspace(&mut self, workspace: Id, created: Timestamp) -> Result<(), Error> {
        self.change_members(workspace, Intent::DeleteWorkspace, created)
    }

    /// Promotes another member to the Owner role (making them a co-owner).
    pub fn promote_to_owner(
        &mut self,
        workspace: Id,
        account: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.change_members(
            workspace,
            Intent::ChangeMemberRole {
                account,
                role: Id::OWNER_ROLE,
            },
            created,
        )
    }

    /// Atomically promotes `account` to Owner and demotes this account to
    /// `demote_to`.
    pub fn transfer_ownership(
        &mut self,
        workspace: Id,
        account: Id,
        demote_to: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.change_members(
            workspace,
            Intent::TransferOwnership { account, demote_to },
            created,
        )
    }

    /// The permissions of this device's account in a workspace.
    pub fn permissions(&self, workspace: Id) -> Option<Permissions> {
        let account = self.account().ok()??;
        let permissions = self
            .workspace(&workspace)?
            .log()
            .current()
            .member_permissions(&account)?;
        // A restricted device holds only what its certificate grants in the
        // whole workspace.
        match self.device_scope() {
            Some(scope) => scope
                .iter()
                .find(|entry| entry.workspace == workspace && entry.resource.is_none())
                .and_then(|entry| {
                    Permissions::from_bits(permissions.bits() & entry.permissions.bits()).ok()
                }),
            None => Some(permissions),
        }
    }

    /// Queues the key replacement that a member's departure left pending, if
    /// this device is a full device of a remaining member and has not queued
    /// one already. Returns whether it queued one.
    pub fn replace_pending_keys(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let pending = self
            .workspace(&workspace)
            .is_some_and(|view| view.log().current().needs_key_replacement());
        if !pending || !self.is_full_device()? || self.permissions(workspace).is_none() {
            return Ok(false);
        }
        let queued = outbox::pending(self.store().connection(), Scope::Workspace(workspace))?
            .iter()
            .any(|item| item.intent.is_some());
        if queued {
            return Ok(false);
        }
        self.change_members(
            workspace,
            Intent::ReplaceKeys {
                reason: KeyReplacementReason::MemberRemoved,
            },
            created,
        )?;
        Ok(true)
    }

    /// Remembers the email address of an account, as this device invites or
    /// adds it: the entry that adds the account attests it, and a later
    /// account of the same address is recognized (threat model, C3).
    pub fn remember_member_email(&self, account: Id, email: &str) -> Result<(), Error> {
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![member_email_setting(account), email.trim().as_bytes()],
        )?;
        Ok(())
    }

    /// Adds an account to a workspace by the address it was found or
    /// invited with, which the entry attests (key hierarchy, section 6.9).
    pub fn add_member_by_address(
        &mut self,
        workspace: Id,
        account: Id,
        address: &str,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.remember_member_email(account, address)?;
        self.change_members(workspace, Intent::AddMember { account, role }, created)
    }

    /// The address of a member, as the entry that added it to a workspace
    /// attests it.
    pub fn member_email(&self, account: Id) -> Option<String> {
        self.attested_address(account)
            .map(|attested| attested.address)
    }

    /// The address this device added or invited an account with.
    pub fn remembered_email(&self, account: Id) -> Option<String> {
        self.store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [member_email_setting(account)],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .ok()
            .and_then(|value| String::from_utf8(value).ok())
    }

    /// The account this device remembers for an email address, other than
    /// `except`: after an account reset, the address's previous account
    /// (threat model, C3).
    pub fn other_account_for_email(&self, email: &str, except: Id) -> Option<Id> {
        let email = email.trim().to_lowercase();
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT name, value FROM settings WHERE name LIKE 'member-email.%'")
            .ok()?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .ok()?;
        rows.flatten()
            .filter(|(_, value)| String::from_utf8_lossy(value).trim().to_lowercase() == email)
            .filter_map(|(name, _)| {
                let hex = name.strip_prefix("member-email.")?;
                let bytes: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|index| u8::from_str_radix(hex.get(index..index + 2)?, 16).ok())
                    .collect::<Option<_>>()?;
                Some(Id(bytes.try_into().ok()?))
            })
            .find(|account| *account != except)
    }

    /// Adds the account of `member_log`, a verified account log, to a
    /// workspace with `role`, and delivers the current workspace key to it,
    /// in one submission.
    #[cfg(any(test, feature = "test-support"))]
    pub fn add_member(
        &mut self,
        workspace: Id,
        member_log: &AccountLog,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.account_log(&member_log.account()).is_none() {
            return Err(Error::NoAccount);
        }
        self.change_members(
            workspace,
            Intent::AddMember {
                account: member_log.account(),
                role,
            },
            created,
        )
    }

    /// Queues a change of the authorization log, after checking that the
    /// latest verified state permits it.
    pub fn change_members(
        &mut self,
        workspace: Id,
        intent: Intent,
        created: Timestamp,
    ) -> Result<(), Error> {
        let built = self.build_intent(workspace, intent, created)?;
        let encoded = intent.to_bytes();
        // The added member is told once the addition is stored, since a
        // notification goes only to members.
        if let Intent::AddMember { account, .. } = intent {
            self.remember_share(workspace, account)?;
        }
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                outbox::queue_with_intent(
                    transaction,
                    Scope::Workspace(workspace),
                    &built.submission,
                    Some(&encoded),
                    created,
                )?;
                for (resource, version, key) in &built.keys {
                    document::store_resource_key(transaction, workspace, *resource, *version, key)?;
                }
                Ok(())
            })
    }

    /// Builds the queued changes of a workspace again whose place in the log
    /// another entry has taken, now that the engine has caught up with it.
    pub fn rebuild_stale(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<Vec<Rebuilt>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(Vec::new());
        };
        let head = view.log().current().sequence();
        let queued = outbox::pending(self.store().connection(), Scope::Workspace(workspace))?;
        let mut results = Vec::new();
        for item in queued {
            let Some(intent) = item.intent.as_deref().and_then(Intent::from_bytes) else {
                continue;
            };
            let Some(Ok(AnyObject::AuthorizationEntry(entry))) =
                item.submission.objects.first().map(|object| object.parse())
            else {
                continue;
            };
            if entry.tbs.sequence > head {
                continue;
            }
            let reference = AuthorizationRef {
                sequence: entry.tbs.sequence,
                entry: authorization_entry_hash(&entry),
            };
            let stored = self
                .workspace(&workspace)
                .is_some_and(|view| view.log().state(&reference).is_ok());
            if stored {
                outbox::remove(self.store().connection(), item.id)?;
                results.push(Rebuilt::AlreadyStored);
                continue;
            }
            let replaced = matches!(
                intent,
                Intent::ReplaceKeys {
                    reason: KeyReplacementReason::MemberRemoved
                }
            ) && self
                .workspace(&workspace)
                .is_some_and(|view| !view.log().current().needs_key_replacement());
            if replaced {
                outbox::remove(self.store().connection(), item.id)?;
                results.push(Rebuilt::NoLongerNeeded);
                continue;
            }
            match self.build_intent(workspace, intent, created) {
                Ok(built) => {
                    self.store_mut()
                        .transaction(|transaction| -> Result<(), Error> {
                            outbox::replace(transaction, item.id, &built.submission)?;
                            for (resource, version, key) in &built.keys {
                                document::store_resource_key(
                                    transaction,
                                    workspace,
                                    *resource,
                                    *version,
                                    key,
                                )?;
                            }
                            Ok(())
                        })?;
                    results.push(Rebuilt::Rebuilt);
                }
                Err(error) => {
                    outbox::remove(self.store().connection(), item.id)?;
                    results.push(Rebuilt::Dropped(error.to_string()));
                }
            }
            // Later changes follow this one; they are built again after it
            // is stored.
            break;
        }
        Ok(results)
    }

    /// Builds the entries of an intent on the latest verified state, with the
    /// key deliveries and resource keys they need, and checks the result
    /// against that state.
    fn build_intent(
        &self,
        workspace: Id,
        intent: Intent,
        created: Timestamp,
    ) -> Result<Built, Error> {
        // While the server may be showing this device a history others do
        // not see, it delivers no keys and adds no members (forks.rs).
        let added = match intent {
            Intent::AddMember { account, .. } => Some(account),
            _ => None,
        };
        self.refuse_if_forked(Some(workspace), added)?;
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let state = view.log().current();
        let member_log = |member: &Id| -> Result<AccountLog, Error> {
            view.directory()
                .accounts
                .get(member)
                .or_else(|| self.account_log(member))
                .cloned()
                .ok_or(Error::NoAccount)
        };

        let mut members: BTreeSet<Id> = state.members().keys().copied().collect();
        // Nor to members whose account log may be forked.
        for member in &members {
            self.refuse_if_forked(None, Some(*member))?;
        }
        let mut operations = Vec::new();
        let mut replace = state
            .needs_key_replacement()
            .then_some(KeyReplacementReason::MemberRemoved);
        let mut added = None;
        match intent {
            Intent::AddMember { account, role } => {
                let log = member_log(&account)?;
                // The entry attests the address this device added the
                // member with (key hierarchy, section 6.9).
                let address = self
                    .remembered_email(account)
                    .map(|email| {
                        self.seal_member_metadata(
                            workspace,
                            account,
                            refmd_protocol::wire::label::aead::MEMBER_ADDRESS,
                            &email,
                        )
                    })
                    .transpose()?;
                operations.push(Operation::AddMember(AddMember {
                    account,
                    identity_fingerprint: log.fingerprint(),
                    role,
                    address,
                }));
                members.insert(account);
                added = Some(account);
            }
            Intent::ChangeMemberRole { account, role } => {
                operations.push(Operation::ChangeMemberRole(ChangeMemberRole {
                    account,
                    role,
                }));
            }
            Intent::RemoveMember { account: removed } => {
                operations.push(Operation::RemoveMember(RemoveMember { account: removed }));
                members.remove(&removed);
                // A member who leaves must not know the new key; a remaining
                // member replaces it (authorization, section 4, rule 7).
                replace = (removed != account).then_some(KeyReplacementReason::MemberRemoved);
            }
            Intent::ReplaceKeys { reason } => replace = Some(reason),
            Intent::CreateShareLink { link } => {
                operations.push(Operation::CreateShareLink(
                    self.link_operation(workspace, link)?,
                ));
            }
            Intent::ChangeSettings => {
                operations.push(Operation::ChangeSettings(
                    self.settings_operation(workspace)?,
                ));
            }
            Intent::RevokeShareLink { link } => {
                operations.push(Operation::RevokeShareLink(
                    refmd_protocol::authorization::RevokeShareLink { link },
                ));
            }
            Intent::ChangeShareLink {
                link,
                expires,
                guest_limit,
            } => {
                operations.push(Operation::ChangeShareLink(
                    refmd_protocol::authorization::ChangeShareLink {
                        link,
                        expires,
                        guest_limit,
                    },
                ));
            }
            Intent::DefineRole { role } => {
                operations.push(Operation::DefineRole(
                    self.role_definition_operation(workspace, role)?,
                ));
            }
            Intent::ChangeRole { role } => {
                operations.push(Operation::ChangeRole(
                    self.role_definition_operation(workspace, role)?,
                ));
            }
            Intent::DeleteRole { role } => {
                operations.push(Operation::DeleteRole(DeleteRole { role }));
            }
            Intent::DeleteWorkspace => {
                operations.push(Operation::DeleteWorkspace);
                replace = None;
            }
            Intent::TransferOwnership {
                account: target,
                demote_to,
            } => {
                if target == account {
                    return Err(Error::Refused("cannot transfer ownership to yourself"));
                }
                operations.push(Operation::ChangeMemberRole(ChangeMemberRole {
                    account: target,
                    role: Id::OWNER_ROLE,
                }));
                operations.push(Operation::ChangeMemberRole(ChangeMemberRole {
                    account,
                    role: demote_to,
                }));
            }
        }

        let old_epoch = state.epoch();
        let mut new_key = None;
        if let Some(reason) = replace {
            let key = random_key()?;
            let epoch = WorkspaceEpoch {
                workspace,
                epoch: old_epoch + 1,
            };
            let old_key = self
                .workspace_key(workspace, old_epoch)?
                .ok_or(Error::NoWorkspace)?;
            operations.push(Operation::ReplaceWorkspaceKey(ReplaceWorkspaceKey {
                epoch: epoch.epoch,
                reason,
                key_check: workspace_key_check(&epoch, &key),
                previous_key: chain_workspace_key(&key, &epoch, &old_key, &certificate, 0)?,
            }));
            new_key = Some(key);
        }

        let mut objects = Vec::new();
        let mut sequence = state.sequence();
        let mut previous = state.last_hash();
        for operation in operations {
            sequence += 1;
            let content = AuthorizationEntryContent {
                workspace,
                sequence,
                previous,
                created,
                author_account: account,
                author_certificate: certificate,
                author_account_sequence: account_sequence,
                operation,
            };
            let entry: AuthorizationEntry =
                signed(&device.signing, label::AUTHORIZATION_ENTRY, content)?;
            previous = authorization_entry_hash(&entry);
            objects.push(AnyObject::AuthorizationEntry(entry).to_object());
        }
        let signer = Signer {
            certificate,
            account_sequence,
            authorization: AuthorizationRef {
                sequence,
                entry: previous,
            },
        };

        // The new key goes to every remaining member; otherwise an added
        // member receives the current key.
        let (epoch, key, recipients): (u64, [u8; 32], Vec<Id>) = match &new_key {
            Some(key) => (old_epoch + 1, **key, members.iter().copied().collect()),
            None => {
                let key = self
                    .workspace_key(workspace, old_epoch)?
                    .ok_or(Error::NoWorkspace)?;
                (old_epoch, key, added.into_iter().collect())
            }
        };
        for recipient in recipients {
            let log = member_log(&recipient)?;
            let encryption = log.usable_encryption_key().ok_or(Error::NoAccount)?.clone();
            let context = WorkspaceKeyContext {
                workspace,
                epoch,
                recipient_account: recipient,
                encryption_generation: encryption.generation,
            };
            let delivery =
                deliver_workspace_key(context, &key, &encryption.key, signer, &device.signing)?;
            objects.push(AnyObject::WorkspaceKeyDelivery(delivery).to_object());
        }

        // A new version of every resource key, wrapped under the new epoch;
        // or after a link's revocation, of the keys the link covered.
        let mut keys = Vec::new();
        let rotation = match (&new_key, intent) {
            (Some(workspace_key), _) => Some((
                self.resource_key_heads(workspace)?,
                old_epoch + 1,
                Zeroizing::new(**workspace_key),
            )),
            (None, Intent::RevokeShareLink { link }) => {
                let covered: Vec<KeyedVersion> = self
                    .resource_key_heads(workspace)?
                    .into_iter()
                    .filter(|(resource, _, _)| {
                        view.resource_keys(resource)
                            .is_some_and(|versions| versions.links.contains_key(&link))
                    })
                    .collect();
                let key = self
                    .workspace_key(workspace, old_epoch)?
                    .ok_or(Error::NoWorkspace)?;
                Some((covered, old_epoch, Zeroizing::new(key)))
            }
            _ => None,
        };
        if let Some((current, epoch, workspace_key)) = rotation
            && let Some((batch, fresh)) =
                self.new_key_versions(workspace, &current, epoch, &workspace_key, signer, &device)?
        {
            objects.push(batch);
            keys = fresh;
        }
        if let Intent::CreateShareLink { link } = intent {
            objects.push(self.link_keys(workspace, link, signer, &device)?);
        }

        let submission = Submission { objects };
        // Every client evaluates the entries against the same rules; a change
        // the state does not permit is refused here rather than by them.
        if let Err((_, rejection)) = view.clone().apply(&submission) {
            return Err(Error::Refused(rejection.reason()));
        }
        Ok(Built { submission, keys })
    }

    /// A batch with a new version of each of `current`'s keys, wrapped under
    /// the workspace key of `epoch`.
    pub(crate) fn new_key_versions(
        &self,
        workspace: Id,
        current: &[KeyedVersion],
        epoch: u64,
        workspace_key: &[u8; 32],
        signer: Signer,
        device: &crate::account::DeviceKeys,
    ) -> Result<Option<(refmd_protocol::sync::Object, Vec<KeyedVersion>)>, Error> {
        if current.is_empty() {
            return Ok(None);
        }
        let mut fresh = Vec::new();
        for (resource, version, old) in current {
            fresh.push((*resource, version + 1, random_key()?, old.clone()));
        }
        let wrap_generation = counters::reserve(
            self.store().connection(),
            &document::key_base(b"workspace", workspace, epoch),
            aead::RESOURCE_KEY.as_str(),
            fresh.len() as u32,
        )?;
        let batch = NewResourceKeys {
            workspace,
            epoch,
            workspace_key,
            signer,
            keys: fresh
                .iter()
                .map(|(resource, version, key, old)| NewResourceKey {
                    resource: *resource,
                    version: *version,
                    key,
                    previous: Some(old),
                })
                .collect(),
            wrap_generation,
            chain_generation: 0,
        }
        .sign(&device.signing)?;
        Ok(Some((
            AnyObject::ResourceKeys(batch).to_object(),
            fresh
                .into_iter()
                .map(|(resource, version, key, _)| (resource, version, Zeroizing::new(*key)))
                .collect(),
        )))
    }

    /// Reads again the accepted resource key batches and updates of a
    /// workspace after a new workspace key arrived, for those that arrived
    /// before it.
    pub(crate) fn reread_with_new_key(
        &mut self,
        workspace: Id,
        changes: &mut crate::Changes,
    ) -> Result<(), Error> {
        // Only what could not be read for lack of a key is read again: key
        // batches of epochs whose key was missing, and update batches of
        // resource versions whose key was missing.
        let mut objects = Vec::new();
        {
            let mut statement = self.store().connection().prepare(
                "SELECT position, object FROM objects INDEXED BY objects_unread
                 WHERE scope_id = ?1 AND unread = 1 AND scope_kind = 1 ORDER BY position",
            )?;
            let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            for row in rows {
                let (position, bytes) = row?;
                if let Ok(object) =
                    refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&bytes)
                {
                    objects.push((position, object));
                }
            }
        }
        if objects.is_empty() {
            return Ok(());
        }
        self.in_batch(|engine| {
            for (position, object) in objects {
                let unread = match object.parse() {
                    Ok(AnyObject::ResourceKeys(keys)) => {
                        if engine
                            .workspace_key(workspace, keys.batch.tbs.epoch)?
                            .is_none()
                        {
                            continue;
                        }
                        for resource in engine.receive_resource_keys(workspace, &keys)? {
                            changes.documents.insert((workspace, resource));
                        }
                        crate::engine::Unread::No
                    }
                    Ok(AnyObject::Snapshot(snapshot)) => {
                        match engine.receive_snapshot(workspace, &snapshot) {
                            Ok(crate::engine::Read::NeedsKey) => continue,
                            Ok(crate::engine::Read::Imported) => {
                                changes
                                    .documents
                                    .insert((workspace, snapshot.tbs.header.resource));
                                crate::engine::Unread::No
                            }
                            Ok(crate::engine::Read::Unchanged) => crate::engine::Unread::No,
                            Err(Error::Store(error)) => return Err(Error::Store(error)),
                            Err(_) => crate::engine::Unread::Unreadable,
                        }
                    }
                    Ok(AnyObject::UpdateBatch(batch)) => {
                        match engine.receive_update_batch(workspace, &batch) {
                            Ok(crate::engine::Read::NeedsKey) => continue,
                            Ok(crate::engine::Read::Imported) => {
                                changes
                                    .documents
                                    .insert((workspace, batch.tbs.header.resource));
                                crate::engine::Unread::No
                            }
                            Ok(crate::engine::Read::Unchanged) => crate::engine::Unread::No,
                            Err(Error::Store(error)) => return Err(Error::Store(error)),
                            Err(_) => crate::engine::Unread::Unreadable,
                        }
                    }
                    _ => crate::engine::Unread::No,
                };
                engine.store().connection().execute(
                    "UPDATE objects SET unread = ?1,
                       reason = CASE WHEN ?1 = 2 THEN 'unreadable' ELSE reason END
                     WHERE scope_kind = 1 AND scope_id = ?2 AND position = ?3",
                    params![unread as i64, workspace.0.to_vec(), position],
                )?;
            }
            Ok(())
        })
    }

    /// Opens again the accepted workspace key deliveries of a workspace, for
    /// a device that could not open them when they arrived.
    pub(crate) fn reread_deliveries(
        &mut self,
        workspace: Id,
        changes: &mut crate::Changes,
    ) -> Result<(), Error> {
        let mut deliveries = Vec::new();
        {
            let mut statement = self.store().connection().prepare(
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 AND object_type = 17 AND status = ?2 ORDER BY position",
            )?;
            let rows = statement.query_map(
                params![workspace.0.to_vec(), crate::engine::Status::Accepted as i64],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows {
                if let Ok(object) =
                    refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&row?)
                    && let Ok(AnyObject::WorkspaceKeyDelivery(delivery)) = object.parse()
                {
                    deliveries.push(delivery);
                }
            }
        }
        let mut received = false;
        for delivery in deliveries {
            received |= self.receive_workspace_key(workspace, &delivery)?;
        }
        if received {
            changes.workspaces.insert(workspace);
            self.reread_with_new_key(workspace, changes)?;
        }
        Ok(())
    }

    /// Recovers the keys of the epochs before `epoch` from the chain that each
    /// key replacement carries (key hierarchy, section 5.1), so that a member
    /// added after a replacement reads what earlier epochs protect.
    pub(crate) fn recover_earlier_epochs(
        &self,
        workspace: Id,
        epoch: u64,
        key: &[u8; 32],
    ) -> Result<(), Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(());
        };
        let mut chained = std::collections::BTreeMap::new();
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = 16",
        )?;
        let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
            row.get::<_, Vec<u8>>(0)
        })?;
        for row in rows {
            let Ok(object) = refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&row?)
            else {
                continue;
            };
            if let Ok(AnyObject::AuthorizationEntry(entry)) = object.parse()
                && let Operation::ReplaceWorkspaceKey(replacement) = &entry.tbs.operation
            {
                chained.insert(replacement.epoch, replacement.previous_key.clone());
            }
        }
        let mut current = Zeroizing::new(*key);
        let mut epoch = epoch;
        while epoch > 0 {
            let Some(previous) = chained.get(&epoch) else {
                break;
            };
            let context = WorkspaceEpoch { workspace, epoch };
            let Ok(earlier) =
                refmd_protocol::keys::unchain_workspace_key(&current, &context, previous)
            else {
                break;
            };
            let earlier: [u8; 32] = *earlier;
            let check = view.log().current().epoch_key_check(epoch - 1);
            let expected = workspace_key_check(
                &WorkspaceEpoch {
                    workspace,
                    epoch: epoch - 1,
                },
                &earlier,
            );
            if check != Some(&expected) {
                break;
            }
            connection.execute(
                "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                params![workspace.0.to_vec(), (epoch - 1) as i64, earlier.to_vec()],
            )?;
            current = Zeroizing::new(earlier);
            epoch -= 1;
        }
        Ok(())
    }

    /// The latest version of every resource key of a workspace held on this
    /// device: the verified version, or for a resource whose keys the server
    /// has not returned yet, the version created here.
    pub(crate) fn resource_key_heads(&self, workspace: Id) -> Result<Vec<KeyedVersion>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let mut statement = self.store().connection().prepare(
            "SELECT resource, max(version) FROM resource_keys WHERE workspace = ?1 GROUP BY resource",
        )?;
        let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut heads = Vec::new();
        for row in rows {
            let (resource, local) = row?;
            let Ok(resource) = resource.try_into().map(Id) else {
                continue;
            };
            let version = match view.resource_keys(&resource) {
                Some(versions) => match versions.versions.iter().map(|v| v.version).max() {
                    Some(version) => version,
                    None => continue,
                },
                None => local as u64,
            };
            if let Some(key) =
                document::resource_key(self.store().connection(), workspace, resource, version)?
            {
                heads.push((resource, version, Zeroizing::new(key)));
            }
        }
        Ok(heads)
    }

    /// Defines a new custom role with `name` and `permissions` in `workspace`.
    pub fn define_role(
        &mut self,
        workspace: Id,
        name: &str,
        permissions: Permissions,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Refused("empty role name"));
        }
        let role = Id::random()?;
        self.store_pending_role(workspace, role, name, permissions)?;
        self.change_members(workspace, Intent::DefineRole { role }, created)?;
        Ok(role)
    }

    /// Updates an existing role's `name` and `permissions` in `workspace`.
    pub fn change_role(
        &mut self,
        workspace: Id,
        role: Id,
        name: &str,
        permissions: Permissions,
        created: Timestamp,
    ) -> Result<(), Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Refused("empty role name"));
        }
        self.store_pending_role(workspace, role, name, permissions)?;
        self.change_members(workspace, Intent::ChangeRole { role }, created)
    }

    /// Deletes a custom role from `workspace` (must not be assigned to any member).
    pub fn delete_role(
        &mut self,
        workspace: Id,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.change_members(workspace, Intent::DeleteRole { role }, created)
    }

    fn store_pending_role(
        &self,
        workspace: Id,
        role: Id,
        name: &str,
        permissions: Permissions,
    ) -> Result<(), Error> {
        let mut payload = Vec::with_capacity(2 + name.len());
        payload.extend_from_slice(&permissions.bits().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![pending_role_key(workspace, role), payload],
        )?;
        Ok(())
    }

    fn role_definition_operation(&self, workspace: Id, role: Id) -> Result<RoleDefinition, Error> {
        let stored: Vec<u8> = self
            .store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [pending_role_key(workspace, role)],
                |row| row.get(0),
            )
            .map_err(|_| Error::Refused("no role change"))?;
        if stored.len() < 3 {
            return Err(Error::Refused("no role change"));
        }
        let bits = u16::from_be_bytes([stored[0], stored[1]]);
        let permissions =
            Permissions::from_bits(bits).map_err(|_| Error::Refused("invalid permissions"))?;
        let name = self.encrypt_workspace_metadata(workspace, &stored[2..])?;
        Ok(RoleDefinition {
            role,
            permissions,
            name,
        })
    }
}

fn pending_role_key(workspace: Id, role: Id) -> String {
    let hex = |id: Id| -> String { id.0.iter().map(|b| format!("{b:02x}")).collect() };
    format!("role.{}.{}", hex(workspace), hex(role))
}

#[cfg(test)]
#[path = "members_tests.rs"]
mod scenario_tests;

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
        assert_eq!(Intent::from_bytes(&[99]), None);
        assert_eq!(Intent::from_bytes(&[]), None);
    }
}
