//! The authorization state of a workspace and the evaluation of entries
//! (authorization, sections 3 to 8).

use std::collections::BTreeMap;

use core::fmt;

use super::entry::*;
use super::permission::{Permission, Permissions};
use crate::account::{AccountLog, DeviceCertificate, DeviceKind};
use crate::wire::label::signature as label;
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, Timestamp};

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
    /// The author lacks a permission or device kind the operation requires.
    Forbidden,
    /// The operation names something that does not exist, or already exists.
    InvalidTarget,
    /// The operation would leave the workspace without an owner.
    NoOwner,
    /// An epoch or generation does not increase by one.
    WrongGeneration,
    /// A ciphertext inside the entry names a sender other than the author.
    Malformed,
}

impl fmt::Display for EntryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl core::error::Error for EntryError {}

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
    /// The sequence number of the entry that revoked the link.
    pub revoked_at: Option<u64>,
}

impl ShareLink {
    /// Whether the link is revoked.
    pub fn revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

/// The authorization state after an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceState {
    pub(crate) workspace: Id,
    pub(crate) sequence: u64,
    pub(crate) last: Hash,
    pub(crate) members: BTreeMap<Id, Member>,
    pub(crate) roles: BTreeMap<Id, Role>,
    pub(crate) links: BTreeMap<Id, ShareLink>,
    pub(crate) epoch: u64,
    pub(crate) epoch_checks: BTreeMap<u64, Hash>,
    pub(crate) removal_pending: bool,
    pub(crate) last_removal: Option<u64>,
    pub(crate) last_device_revoked_replacement: Option<u64>,
    pub(crate) audit_keys: BTreeMap<u32, KemPublicKey>,
    pub(crate) audit_pending: bool,
    pub(crate) settings: WorkspaceSettings,
    pub(crate) account_sequences: BTreeMap<Id, u64>,
    pub(crate) deleted: bool,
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
        check_senders(content)?;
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
        Ok(Self {
            workspace: content.workspace,
            sequence: 0,
            last: authorization_entry_hash(entry),
            members,
            roles,
            links: BTreeMap::new(),
            epoch: 0,
            epoch_checks: BTreeMap::from([(0, creation.key_check)]),
            removal_pending: false,
            last_removal: None,
            last_device_revoked_replacement: None,
            audit_keys: BTreeMap::new(),
            audit_pending: false,
            settings: creation.settings.clone(),
            account_sequences: BTreeMap::from([(
                content.author_account,
                content.author_account_sequence,
            )]),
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
        check_senders(content)?;
        let author = verify_author(entry, accounts)?;
        let member = *self
            .members
            .get(&author.account)
            .ok_or(EntryError::NotMember)?;
        if member.fingerprint != author.log.fingerprint() {
            return Err(EntryError::FingerprintMismatch);
        }
        let previous_account_sequence = self.account_sequences.get(&author.account).copied();
        if previous_account_sequence
            .is_some_and(|previous| content.author_account_sequence < previous)
        {
            return Err(EntryError::AccountStateDecreased);
        }

        let mut next = self.clone();
        next.sequence = content.sequence;
        next.last = authorization_entry_hash(entry);
        next.account_sequences
            .insert(author.account, content.author_account_sequence);
        let permissions = self.author_permissions(&author, member.role);
        let full_device = matches!(author.certificate.kind, DeviceKind::Full);
        let owner = member.role == Id::OWNER_ROLE && full_device;
        let require = |permission: Permission| {
            if permissions.contains(permission) {
                Ok(())
            } else {
                Err(EntryError::Forbidden)
            }
        };
        let holds_audit = |role: Id| self.role_permissions(role).contains(Permission::ViewAudit);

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
                if holds_audit(target.role) && !holds_audit(change.role) {
                    next.audit_pending = true;
                }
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
                if holds_audit(target.role) {
                    next.audit_pending = true;
                }
                next.members.remove(&remove.account);
                next.removal_pending = true;
                next.last_removal = Some(content.sequence);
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
                let loses_audit = current.permissions.contains(Permission::ViewAudit)
                    && !definition.permissions.contains(Permission::ViewAudit);
                if loses_audit
                    && self
                        .members
                        .values()
                        .any(|member| member.role == definition.role)
                {
                    next.audit_pending = true;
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
                        revoked_at: None,
                    },
                );
            }
            Operation::ChangeShareLink(change) => {
                self.check_link_manager(&change.link, author.account, permissions)?;
                let link = next.links.get_mut(&change.link).expect("link");
                link.expires = change.expires;
                link.guest_limit = change.guest_limit;
            }
            Operation::RevokeShareLink(revoke) => {
                let link = self
                    .links
                    .get(&revoke.link)
                    .ok_or(EntryError::InvalidTarget)?;
                if link.revoked() {
                    return Err(EntryError::InvalidTarget);
                }
                // Rule 5: any member may revoke a link once it has expired.
                let expired = link
                    .expires
                    .is_some_and(|expires| content.created >= expires);
                if !expired {
                    self.check_link_manager(&revoke.link, author.account, permissions)?;
                }
                next.links.get_mut(&revoke.link).expect("link").revoked_at = Some(content.sequence);
            }
            Operation::ReplaceWorkspaceKey(replace) => {
                if replace.epoch != self.epoch + 1 {
                    return Err(EntryError::WrongGeneration);
                }
                let allowed = match replace.reason {
                    KeyReplacementReason::Manual => permissions.contains(Permission::ManageMembers),
                    KeyReplacementReason::MemberRemoved => self.removal_pending,
                    KeyReplacementReason::DeviceRevoked => author.log.revoked_device_between(
                        previous_account_sequence.unwrap_or(0),
                        content.author_account_sequence,
                    ),
                };
                if !allowed || !full_device {
                    return Err(EntryError::Forbidden);
                }
                if replace.reason == KeyReplacementReason::DeviceRevoked {
                    next.last_device_revoked_replacement = Some(content.sequence);
                    if holds_audit(member.role) {
                        next.audit_pending = true;
                    }
                }
                next.epoch = replace.epoch;
                next.epoch_checks.insert(replace.epoch, replace.key_check);
                next.removal_pending = false;
            }
            Operation::SetAuditKey(set) => {
                require(Permission::ViewAudit)?;
                if !full_device {
                    return Err(EntryError::Forbidden);
                }
                let expected = match self.audit_keys.last_key_value() {
                    None => 0,
                    Some((generation, _)) => generation
                        .checked_add(1)
                        .ok_or(EntryError::WrongGeneration)?,
                };
                if set.generation != expected {
                    return Err(EntryError::WrongGeneration);
                }
                next.audit_keys.insert(set.generation, set.key.clone());
                next.audit_pending = false;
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
    /// Whether a member with `permissions`, who is an owner acting from a
    /// full device if `owner`, may give a member `role` (rule 1).
    pub fn assignable(&self, role: Id, permissions: Permissions, owner: bool) -> bool {
        self.check_assignable(role, permissions, owner).is_ok()
    }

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
    ) -> Result<(), EntryError> {
        let link = self.links.get(link).ok_or(EntryError::InvalidTarget)?;
        if link.revoked() {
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

    /// The workspace key check recorded for `epoch`.
    pub fn epoch_key_check(&self, epoch: u64) -> Option<&Hash> {
        self.epoch_checks.get(&epoch)
    }

    /// Whether the workspace keys are pending replacement after a removal;
    /// clients encrypt no new content meanwhile (authorization, section 8).
    pub fn needs_key_replacement(&self) -> bool {
        self.removal_pending
    }

    /// The sequence number of the entry of the latest member removal.
    pub fn last_removal(&self) -> Option<u64> {
        self.last_removal
    }

    /// The sequence number of the latest workspace key replacement with the
    /// reason `device_revoked`.
    pub fn last_device_revoked_replacement(&self) -> Option<u64> {
        self.last_device_revoked_replacement
    }

    /// The current audit key and its generation.
    pub fn audit_key(&self) -> Option<(u32, &KemPublicKey)> {
        self.audit_keys
            .last_key_value()
            .map(|(generation, key)| (*generation, key))
    }

    /// The audit key recorded for `generation`.
    pub fn audit_key_of(&self, generation: u32) -> Option<&KemPublicKey> {
        self.audit_keys.get(&generation)
    }

    /// Whether the audit key is pending replacement; clients write no audit
    /// entries meanwhile (authorization, section 8).
    #[cfg(any(test, feature = "fuzzing", hax))]
    pub fn audit_key_pending(&self) -> bool {
        self.audit_pending
    }

    /// The account log sequence referred to by the latest entry of `account`.
    pub fn account_sequence(&self, account: &Id) -> Option<u64> {
        self.account_sequences.get(account).copied()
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

/// The sender of every ciphertext inside an entry is its author (wire format,
/// section 9).
pub(crate) fn check_senders(content: &AuthorizationEntryContent) -> Result<(), EntryError> {
    let author = content.author_certificate;
    let metadata = |metadata: &EncryptedMetadata| metadata.ciphertext.sender_certificate == author;
    let valid = match &content.operation {
        Operation::CreateWorkspace(creation) => {
            creation.roles.iter().all(|role| metadata(&role.name))
                && metadata(&creation.settings.private_settings)
        }
        Operation::DefineRole(role) | Operation::ChangeRole(role) => metadata(&role.name),
        Operation::AddMember(add) => add.address.as_ref().is_none_or(metadata),
        Operation::CreateShareLink(link) => link.invitee_name.as_ref().is_none_or(metadata),
        Operation::ReplaceWorkspaceKey(replace) => {
            replace.previous_key.sender_certificate == author
        }
        Operation::ChangeSettings(settings) => metadata(&settings.private_settings),
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(EntryError::Malformed)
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
