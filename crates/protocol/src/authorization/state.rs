//! The authorization state of a workspace and the evaluation of entries
//! (authorization, sections 3 to 7).

use std::collections::{BTreeMap, BTreeSet};

use core::fmt;

use super::entry::*;
use super::permission::{Permission, Permissions};
use crate::account::{AccountLog, DeviceCertificate, DeviceKind};
use crate::wire::label::signature as label;
use crate::wire::ops::verify_signed;
use crate::wire::{self, Hash, Id, KemPublicKey, SignaturePublicKey, Timestamp};

/// Account logs that the evaluating client has verified.
pub trait Accounts {
    /// The verified log of `account`, if the client has it.
    fn account_log(&self, account: &Id) -> Option<&AccountLog>;
}

impl Accounts for BTreeMap<Id, AccountLog> {
    fn account_log(&self, account: &Id) -> Option<&AccountLog> {
        self.get(account)
    }
}

/// A reason to reject an authorization entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryError {
    WrongWorkspace,
    WrongSequence {
        expected: u64,
        found: u64,
    },
    BrokenChain,
    /// The first entry is not a creation entry, or a later one is.
    InvalidCreation,
    /// The workspace is deleted.
    Deleted,
    /// The author's account log is unknown, or does not reach the referenced
    /// sequence number.
    UnknownAccountState,
    /// The author's account fingerprint is not the one recorded for it.
    FingerprintMismatch,
    /// The author certificate is not valid at the referenced account state.
    InvalidCertificate,
    /// The referenced account state is earlier than one this author referred
    /// to before.
    AccountStateDecreased,
    InvalidSignature,
    NotMember,
    /// The author lacks a permission the operation requires.
    Forbidden,
    /// The operation names something that does not exist, or already exists.
    InvalidTarget,
    /// The operation would leave the workspace without an owner.
    NoOwner,
    /// An epoch or generation does not increase by one.
    WrongGeneration,
}

impl fmt::Display for EntryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl core::error::Error for EntryError {}

impl From<wire::Error> for EntryError {
    fn from(_: wire::Error) -> Self {
        Self::InvalidSignature
    }
}

/// A member of the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub fingerprint: Hash,
    pub role: Id,
}

/// A defined role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Role {
    pub permissions: Permissions,
    pub name: EncryptedMetadata,
}

/// A share link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareLink {
    pub creator: Id,
    pub resource: Id,
    pub level: ShareLevel,
    pub expires: Option<Timestamp>,
    pub guest_limit: Option<u32>,
    pub grant_key: SignaturePublicKey,
    pub access_token: Hash,
    pub invitee_name: Option<EncryptedMetadata>,
    pub revoked: bool,
    pub revoked_guests: BTreeSet<Hash>,
}

/// The authorization state after an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceState {
    workspace: Id,
    sequence: u64,
    last: Hash,
    members: BTreeMap<Id, Member>,
    roles: BTreeMap<Id, Role>,
    links: BTreeMap<Id, ShareLink>,
    epoch: u64,
    removal_pending: bool,
    audit_key: Option<(u32, KemPublicKey)>,
    settings: WorkspaceSettings,
    account_sequences: BTreeMap<Id, u64>,
    deleted: bool,
}

/// The principal that signed an entry, as verified.
struct Author<'a> {
    account: Id,
    certificate: &'a DeviceCertificate,
    log: &'a AccountLog,
}

impl WorkspaceState {
    /// Evaluates the creation entry of a workspace.
    pub fn create(
        entry: &AuthorizationEntry,
        accounts: &impl Accounts,
    ) -> Result<Self, EntryError> {
        let content = &entry.tbs;
        let Operation::CreateWorkspace(creation) = &content.operation else {
            return Err(EntryError::InvalidCreation);
        };
        if content.sequence != 0 {
            return Err(EntryError::WrongSequence {
                expected: 0,
                found: content.sequence,
            });
        }
        if !content.previous.is_zero() {
            return Err(EntryError::BrokenChain);
        }
        let author = verify_author(entry, accounts)?;
        if author.log.fingerprint() != creation.owner_fingerprint {
            return Err(EntryError::FingerprintMismatch);
        }
        if !matches!(author.certificate.kind, DeviceKind::Full) {
            return Err(EntryError::Forbidden);
        }
        let mut roles = BTreeMap::new();
        for role in &creation.roles {
            if role.role == Id::OWNER_ROLE || roles.contains_key(&role.role) {
                return Err(EntryError::InvalidTarget);
            }
            roles.insert(
                role.role,
                Role {
                    permissions: role.permissions,
                    name: role.name.clone(),
                },
            );
        }
        let mut members = BTreeMap::new();
        members.insert(
            content.author_account,
            Member {
                fingerprint: creation.owner_fingerprint,
                role: Id::OWNER_ROLE,
            },
        );
        let mut account_sequences = BTreeMap::new();
        account_sequences.insert(content.author_account, content.author_account_sequence);
        Ok(Self {
            workspace: content.workspace,
            sequence: 0,
            last: authorization_entry_hash(entry),
            members,
            roles,
            links: BTreeMap::new(),
            epoch: 0,
            removal_pending: false,
            audit_key: None,
            settings: creation.settings.clone(),
            account_sequences,
            deleted: false,
        })
    }

    /// Evaluates the entry that follows this state and returns the state it
    /// produces. An entry takes effect only if its author is permitted to
    /// perform its operation in this state (authorization, section 7).
    pub fn apply(
        &self,
        entry: &AuthorizationEntry,
        accounts: &impl Accounts,
    ) -> Result<Self, EntryError> {
        let content = &entry.tbs;
        if content.workspace != self.workspace {
            return Err(EntryError::WrongWorkspace);
        }
        if self.deleted {
            return Err(EntryError::Deleted);
        }
        let expected = self.sequence + 1;
        if content.sequence != expected {
            return Err(EntryError::WrongSequence {
                expected,
                found: content.sequence,
            });
        }
        if content.previous != self.last {
            return Err(EntryError::BrokenChain);
        }
        let author = verify_author(entry, accounts)?;
        let member = *self
            .members
            .get(&author.account)
            .ok_or(EntryError::NotMember)?;
        if member.fingerprint != author.log.fingerprint() {
            return Err(EntryError::FingerprintMismatch);
        }
        if self
            .account_sequences
            .get(&author.account)
            .is_some_and(|previous| content.author_account_sequence < *previous)
        {
            return Err(EntryError::AccountStateDecreased);
        }

        let mut next = self.clone();
        next.sequence = content.sequence;
        next.last = authorization_entry_hash(entry);
        next.account_sequences
            .insert(author.account, content.author_account_sequence);
        let permissions = self.author_permissions(&author, member.role);
        let owner =
            member.role == Id::OWNER_ROLE && matches!(author.certificate.kind, DeviceKind::Full);
        let require = |permission: Permission| {
            if permissions.contains(permission) {
                Ok(())
            } else {
                Err(EntryError::Forbidden)
            }
        };

        match &content.operation {
            Operation::CreateWorkspace(_) => return Err(EntryError::InvalidCreation),
            Operation::AddMember(add) => {
                require(Permission::ManageMembers)?;
                if next.members.contains_key(&add.account) {
                    return Err(EntryError::InvalidTarget);
                }
                self.check_assignable(add.role, permissions, owner)?;
                next.members.insert(
                    add.account,
                    Member {
                        fingerprint: add.identity_fingerprint,
                        role: add.role,
                    },
                );
            }
            Operation::ChangeMemberRole(change) => {
                require(Permission::ManageMembers)?;
                let target = *self
                    .members
                    .get(&change.account)
                    .ok_or(EntryError::InvalidTarget)?;
                self.check_actionable(target, permissions, owner)?;
                self.check_assignable(change.role, permissions, owner)?;
                next.members.get_mut(&change.account).expect("member").role = change.role;
            }
            Operation::RemoveMember(remove) => {
                let target = *self
                    .members
                    .get(&remove.account)
                    .ok_or(EntryError::InvalidTarget)?;
                if remove.account != author.account {
                    require(Permission::ManageMembers)?;
                    self.check_actionable(target, permissions, owner)?;
                }
                next.members.remove(&remove.account);
                next.removal_pending = true;
            }
            Operation::DefineRole(definition) => {
                require(Permission::ManageRoles)?;
                if definition.role == Id::OWNER_ROLE || self.roles.contains_key(&definition.role) {
                    return Err(EntryError::InvalidTarget);
                }
                if !permissions.includes(definition.permissions) {
                    return Err(EntryError::Forbidden);
                }
                next.roles.insert(
                    definition.role,
                    Role {
                        permissions: definition.permissions,
                        name: definition.name.clone(),
                    },
                );
            }
            Operation::ChangeRole(definition) => {
                require(Permission::ManageRoles)?;
                let current = self
                    .roles
                    .get(&definition.role)
                    .ok_or(EntryError::InvalidTarget)?;
                if !permissions.includes(current.permissions.union(definition.permissions)) {
                    return Err(EntryError::Forbidden);
                }
                next.roles.insert(
                    definition.role,
                    Role {
                        permissions: definition.permissions,
                        name: definition.name.clone(),
                    },
                );
            }
            Operation::DeleteRole(delete) => {
                require(Permission::ManageRoles)?;
                let current = self
                    .roles
                    .get(&delete.role)
                    .ok_or(EntryError::InvalidTarget)?;
                if !permissions.includes(current.permissions) {
                    return Err(EntryError::Forbidden);
                }
                if self
                    .members
                    .values()
                    .any(|member| member.role == delete.role)
                {
                    return Err(EntryError::InvalidTarget);
                }
                next.roles.remove(&delete.role);
            }
            Operation::CreateShareLink(create) => {
                if !permissions.includes(required_for_level(create.level)) {
                    return Err(EntryError::Forbidden);
                }
                if self.links.contains_key(&create.link) {
                    return Err(EntryError::InvalidTarget);
                }
                next.links.insert(
                    create.link,
                    ShareLink {
                        creator: author.account,
                        resource: create.resource,
                        level: create.level,
                        expires: create.expires,
                        guest_limit: create.guest_limit,
                        grant_key: create.grant_key.clone(),
                        access_token: create.access_token,
                        invitee_name: create.invitee_name.clone(),
                        revoked: false,
                        revoked_guests: BTreeSet::new(),
                    },
                );
            }
            Operation::ChangeShareLink(change) => {
                self.check_link_manager(&change.link, author.account, permissions, false)?;
                let link = next.links.get_mut(&change.link).expect("link");
                link.expires = change.expires;
                link.guest_limit = change.guest_limit;
            }
            Operation::RevokeShareLink(revoke) => {
                self.check_link_manager(&revoke.link, author.account, permissions, false)?;
                next.links.get_mut(&revoke.link).expect("link").revoked = true;
            }
            Operation::RevokeGuest(revoke) => {
                self.check_link_manager(&revoke.link, author.account, permissions, true)?;
                let link = next.links.get_mut(&revoke.link).expect("link");
                if !link.revoked_guests.insert(revoke.guest_certificate) {
                    return Err(EntryError::InvalidTarget);
                }
            }
            Operation::ReplaceWorkspaceKey(replace) => {
                if replace.epoch != self.epoch + 1 {
                    return Err(EntryError::WrongGeneration);
                }
                let allowed = match replace.reason {
                    KeyReplacementReason::Manual => permissions.contains(Permission::ManageMembers),
                    KeyReplacementReason::MemberRemoved => self.removal_pending,
                    KeyReplacementReason::DeviceRevoked => author
                        .log
                        .revoked_any_device_by(content.author_account_sequence),
                };
                if !allowed {
                    return Err(EntryError::Forbidden);
                }
                next.epoch = replace.epoch;
                next.removal_pending = false;
            }
            Operation::SetAuditKey(set) => {
                require(Permission::ViewAudit)?;
                let expected = match &self.audit_key {
                    None => 0,
                    Some((generation, _)) => generation
                        .checked_add(1)
                        .ok_or(EntryError::WrongGeneration)?,
                };
                if set.generation != expected {
                    return Err(EntryError::WrongGeneration);
                }
                next.audit_key = Some((set.generation, set.key.clone()));
            }
            Operation::ChangeSettings(settings) => {
                require(Permission::ManageWorkspace)?;
                next.settings = settings.clone();
            }
            Operation::DeleteWorkspace => {
                if !owner {
                    return Err(EntryError::Forbidden);
                }
                next.deleted = true;
            }
        }
        if !next.deleted
            && !next
                .members
                .values()
                .any(|member| member.role == Id::OWNER_ROLE)
        {
            return Err(EntryError::NoOwner);
        }
        Ok(next)
    }

    /// The permissions of the device that signed an entry: its account's role
    /// permissions, limited for a restricted device to its workspace-wide
    /// scope (authorization, section 6).
    fn author_permissions(&self, author: &Author<'_>, role: Id) -> Permissions {
        let role_permissions = self.role_permissions(role);
        match &author.certificate.kind {
            DeviceKind::Full => role_permissions,
            DeviceKind::Restricted(scope) => {
                let granted = scope
                    .iter()
                    .filter(|entry| entry.workspace == self.workspace && entry.resource.is_none())
                    .fold(Permissions::NONE, |granted, entry| {
                        granted.union(entry.permissions)
                    });
                role_permissions.intersection(granted)
            }
        }
    }

    /// The permissions of a role; owners hold every permission.
    pub fn role_permissions(&self, role: Id) -> Permissions {
        if role == Id::OWNER_ROLE {
            Permissions::ALL
        } else {
            self.roles
                .get(&role)
                .map(|role| role.permissions)
                .unwrap_or(Permissions::NONE)
        }
    }

    /// The permissions of a member account in this state.
    pub fn member_permissions(&self, account: &Id) -> Option<Permissions> {
        self.members
            .get(account)
            .map(|member| self.role_permissions(member.role))
    }

    /// Rule 1: a role can be assigned only if it exists and its permissions
    /// are within the author's; only owners assign the owner role.
    fn check_assignable(
        &self,
        role: Id,
        permissions: Permissions,
        owner: bool,
    ) -> Result<(), EntryError> {
        if role == Id::OWNER_ROLE {
            return if owner {
                Ok(())
            } else {
                Err(EntryError::Forbidden)
            };
        }
        let role = self.roles.get(&role).ok_or(EntryError::InvalidTarget)?;
        if permissions.includes(role.permissions) {
            Ok(())
        } else {
            Err(EntryError::Forbidden)
        }
    }

    /// Rule 2: no action against a more privileged member; only owners act on
    /// owners.
    fn check_actionable(
        &self,
        target: Member,
        permissions: Permissions,
        owner: bool,
    ) -> Result<(), EntryError> {
        if target.role == Id::OWNER_ROLE {
            return if owner {
                Ok(())
            } else {
                Err(EntryError::Forbidden)
            };
        }
        if permissions.includes(self.role_permissions(target.role)) {
            Ok(())
        } else {
            Err(EntryError::Forbidden)
        }
    }

    /// Rule 5: a link is changed or revoked by its creator while the creator
    /// holds `share`, or by a member holding `manage_sharing`.
    fn check_link_manager(
        &self,
        link: &Id,
        author: Id,
        permissions: Permissions,
        allow_revoked: bool,
    ) -> Result<(), EntryError> {
        let link = self.links.get(link).ok_or(EntryError::InvalidTarget)?;
        if link.revoked && !allow_revoked {
            return Err(EntryError::InvalidTarget);
        }
        let creator = link.creator == author && permissions.contains(Permission::Share);
        if creator || permissions.contains(Permission::ManageSharing) {
            Ok(())
        } else {
            Err(EntryError::Forbidden)
        }
    }

    pub fn workspace(&self) -> Id {
        self.workspace
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// The authorization entry hash of the latest entry.
    pub fn last_hash(&self) -> Hash {
        self.last
    }

    pub fn members(&self) -> &BTreeMap<Id, Member> {
        &self.members
    }

    pub fn roles(&self) -> &BTreeMap<Id, Role> {
        &self.roles
    }

    pub fn links(&self) -> &BTreeMap<Id, ShareLink> {
        &self.links
    }

    /// The current workspace key epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether a member was removed since the current epoch began. Clients
    /// replace the workspace key before encrypting new content.
    pub fn needs_key_replacement(&self) -> bool {
        self.removal_pending
    }

    pub fn audit_key(&self) -> Option<&(u32, KemPublicKey)> {
        self.audit_key.as_ref()
    }

    pub fn settings(&self) -> &WorkspaceSettings {
        &self.settings
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted
    }
}

/// The permissions required to create a link of `level` (authorization,
/// section 5).
pub fn required_for_level(level: ShareLevel) -> Permissions {
    match level {
        ShareLevel::View => Permissions::of(&[Permission::Share]),
        ShareLevel::Comment => Permissions::of(&[Permission::Share, Permission::Comment]),
        ShareLevel::Edit => {
            Permissions::of(&[Permission::Share, Permission::Comment, Permission::Edit])
        }
    }
}

/// Verifies the author's certificate at the referenced account state and the
/// entry's signature.
fn verify_author<'a>(
    entry: &AuthorizationEntry,
    accounts: &'a impl Accounts,
) -> Result<Author<'a>, EntryError> {
    let content = &entry.tbs;
    let log = accounts
        .account_log(&content.author_account)
        .ok_or(EntryError::UnknownAccountState)?;
    if content.author_account_sequence > log.sequence() {
        return Err(EntryError::UnknownAccountState);
    }
    let certificate = log
        .certificate_at(&content.author_certificate, content.author_account_sequence)
        .ok_or(EntryError::InvalidCertificate)?;
    verify_signed(&certificate.signing_key, label::AUTHORIZATION_ENTRY, entry)
        .map_err(|_| EntryError::InvalidSignature)?;
    Ok(Author {
        account: content.author_account,
        certificate,
        log,
    })
}
