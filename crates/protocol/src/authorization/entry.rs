//! Authorization log entries (wire format, section 6.1).

use super::permission::Permissions;
use crate::wire::label::hash as hash_label;
use crate::wire::ops::hash;
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey,
    Signed, Timestamp, Writer,
};

/// The version of `AuthorizationEntryContent`.
pub const AUTHORIZATION_ENTRY_VERSION: u16 = 1;

const U16_MAX: u64 = 0xffff;

/// `AuthorizationEntryContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizationEntryContent {
    pub workspace: Id,
    pub sequence: u64,
    pub previous: Hash,
    pub created: Timestamp,
    pub author_account: Id,
    pub author_certificate: Hash,
    /// The sequence number of the latest record of the author's account log
    /// that the author had verified when signing.
    pub author_account_sequence: u64,
    pub operation: Operation,
}

/// `AuthorizationEntry`.
pub type AuthorizationEntry = Signed<AuthorizationEntryContent>;

/// The authorization entry hash, *Hash(`refmd.v1.authorization-entry-hash`,
/// `AuthorizationEntry`)*.
pub fn authorization_entry_hash(entry: &AuthorizationEntry) -> Hash {
    hash(hash_label::AUTHORIZATION_ENTRY_HASH, entry)
}

/// The typed operation of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    CreateWorkspace(CreateWorkspace),
    AddMember(AddMember),
    ChangeMemberRole(ChangeMemberRole),
    RemoveMember(RemoveMember),
    DefineRole(RoleDefinition),
    ChangeRole(RoleDefinition),
    DeleteRole(DeleteRole),
    CreateShareLink(CreateShareLink),
    ChangeShareLink(ChangeShareLink),
    RevokeShareLink(RevokeShareLink),
    ReplaceWorkspaceKey(ReplaceWorkspaceKey),
    SetAuditKey(SetAuditKey),
    ChangeSettings(WorkspaceSettings),
    DeleteWorkspace,
}

/// `EncryptedMetadata`: data encrypted under the workspace metadata key of an
/// epoch. Its plaintext is not needed to evaluate the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedMetadata {
    pub epoch: u64,
    pub ciphertext: AeadCiphertext,
}

/// `RoleDefinition`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleDefinition {
    pub role: Id,
    pub permissions: Permissions,
    pub name: EncryptedMetadata,
}

/// `WorkspaceSettings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSettings {
    pub trash_retention_days: u32,
    pub history_retention_days: u32,
    pub private_settings: EncryptedMetadata,
}

/// `PrivateSettings`, the plaintext of `WorkspaceSettings.private_settings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateSettings {
    pub name: Vec<u8>,
    /// Plugins that members are offered to install (plugins, section 8).
    pub recommended_plugins: Vec<RecommendedPlugin>,
}

/// `RecommendedPlugin`: a plugin by its manifest identifier, the HTTPS URL of
/// its module, and the SHA-384 hash of the module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecommendedPlugin {
    pub id: Vec<u8>,
    pub url: Vec<u8>,
    pub module: Hash,
}

/// `CreateWorkspace`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateWorkspace {
    pub owner_fingerprint: Hash,
    pub roles: Vec<RoleDefinition>,
    pub settings: WorkspaceSettings,
    /// The workspace key check of epoch 0.
    pub key_check: Hash,
}

/// `AddMember`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddMember {
    pub account: Id,
    pub identity_fingerprint: Hash,
    pub role: Id,
    /// The address the author added the member with, encrypted under the
    /// workspace metadata key with the label `refmd.v1.member-address` and
    /// the context `MemberNameContext`.
    pub address: Option<EncryptedMetadata>,
}

/// `ChangeMemberRole`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeMemberRole {
    pub account: Id,
    pub role: Id,
}

/// `RemoveMember`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoveMember {
    pub account: Id,
}

/// `DeleteRole`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeleteRole {
    pub role: Id,
}

/// `ShareLevel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShareLevel {
    View,
    Comment,
    Edit,
}

/// `CreateShareLink`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateShareLink {
    pub link: Id,
    pub resource: Id,
    pub level: ShareLevel,
    pub expires: Option<Timestamp>,
    pub guest_limit: Option<u32>,
    pub grant_key: SignaturePublicKey,
    pub access_token: Hash,
    pub invitee_name: Option<EncryptedMetadata>,
}

/// `ChangeShareLink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeShareLink {
    pub link: Id,
    pub expires: Option<Timestamp>,
    pub guest_limit: Option<u32>,
}

/// `RevokeShareLink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RevokeShareLink {
    pub link: Id,
}

/// `KeyReplacementReason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyReplacementReason {
    MemberRemoved,
    DeviceRevoked,
    Manual,
}

/// `ReplaceWorkspaceKey`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceWorkspaceKey {
    pub epoch: u64,
    pub reason: KeyReplacementReason,
    /// The workspace key check of `epoch`.
    pub key_check: Hash,
    pub previous_key: AeadCiphertext,
}

/// `SetAuditKey`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetAuditKey {
    pub generation: u32,
    pub key: KemPublicKey,
}

impl Encode for AuthorizationEntryContent {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(AUTHORIZATION_ENTRY_VERSION);
        self.workspace.encode(writer);
        writer.u64(self.sequence);
        self.previous.encode(writer);
        writer.u64(self.created);
        self.author_account.encode(writer);
        self.author_certificate.encode(writer);
        writer.u64(self.author_account_sequence);
        match &self.operation {
            Operation::CreateWorkspace(operation) => tagged(writer, 1, operation),
            Operation::AddMember(operation) => tagged(writer, 2, operation),
            Operation::ChangeMemberRole(operation) => tagged(writer, 3, operation),
            Operation::RemoveMember(operation) => tagged(writer, 4, operation),
            Operation::DefineRole(operation) => tagged(writer, 5, operation),
            Operation::ChangeRole(operation) => tagged(writer, 6, operation),
            Operation::DeleteRole(operation) => tagged(writer, 7, operation),
            Operation::CreateShareLink(operation) => tagged(writer, 8, operation),
            Operation::ChangeShareLink(operation) => tagged(writer, 9, operation),
            Operation::RevokeShareLink(operation) => tagged(writer, 10, operation),
            Operation::ReplaceWorkspaceKey(operation) => tagged(writer, 11, operation),
            Operation::SetAuditKey(operation) => tagged(writer, 12, operation),
            Operation::ChangeSettings(operation) => tagged(writer, 13, operation),
            Operation::DeleteWorkspace => writer.u16(14),
        }
    }
}

fn tagged(writer: &mut Writer, tag: u16, operation: &impl Encode) {
    writer.u16(tag);
    operation.encode(writer);
}

impl Decode for AuthorizationEntryContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        if reader.u16()? != AUTHORIZATION_ENTRY_VERSION {
            return Err(Error::InvalidValue);
        }
        let workspace = Id::decode(reader)?;
        let sequence = reader.u64()?;
        let previous = Hash::decode(reader)?;
        let created = reader.u64()?;
        let author_account = Id::decode(reader)?;
        let author_certificate = Hash::decode(reader)?;
        let author_account_sequence = reader.u64()?;
        let operation = match reader.u16()? {
            1 => Operation::CreateWorkspace(Decode::decode(reader)?),
            2 => Operation::AddMember(Decode::decode(reader)?),
            3 => Operation::ChangeMemberRole(Decode::decode(reader)?),
            4 => Operation::RemoveMember(Decode::decode(reader)?),
            5 => Operation::DefineRole(Decode::decode(reader)?),
            6 => Operation::ChangeRole(Decode::decode(reader)?),
            7 => Operation::DeleteRole(Decode::decode(reader)?),
            8 => Operation::CreateShareLink(Decode::decode(reader)?),
            9 => Operation::ChangeShareLink(Decode::decode(reader)?),
            10 => Operation::RevokeShareLink(Decode::decode(reader)?),
            11 => Operation::ReplaceWorkspaceKey(Decode::decode(reader)?),
            12 => Operation::SetAuditKey(Decode::decode(reader)?),
            13 => Operation::ChangeSettings(Decode::decode(reader)?),
            14 => Operation::DeleteWorkspace,
            other => return Err(Error::InvalidEnumeration(other)),
        };
        Ok(Self {
            workspace,
            sequence,
            previous,
            created,
            author_account,
            author_certificate,
            author_account_sequence,
            operation,
        })
    }
}

impl Encode for EncryptedMetadata {
    fn encode(&self, writer: &mut Writer) {
        writer.u64(self.epoch);
        self.ciphertext.encode(writer);
    }
}

impl Decode for EncryptedMetadata {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            epoch: reader.u64()?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for RoleDefinition {
    fn encode(&self, writer: &mut Writer) {
        self.role.encode(writer);
        self.permissions.encode(writer);
        self.name.encode(writer);
    }
}

impl Decode for RoleDefinition {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            role: Id::decode(reader)?,
            permissions: Permissions::decode(reader)?,
            name: EncryptedMetadata::decode(reader)?,
        })
    }
}

impl Encode for WorkspaceSettings {
    fn encode(&self, writer: &mut Writer) {
        writer.u32(self.trash_retention_days);
        writer.u32(self.history_retention_days);
        self.private_settings.encode(writer);
    }
}

impl Decode for WorkspaceSettings {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            trash_retention_days: reader.u32()?,
            history_retention_days: reader.u32()?,
            private_settings: EncryptedMetadata::decode(reader)?,
        })
    }
}

impl Encode for PrivateSettings {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(U16_MAX, &self.name);
        writer.vector(U16_MAX, &self.recommended_plugins);
    }
}

impl Decode for PrivateSettings {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            name: reader.opaque(1, U16_MAX)?.to_vec(),
            recommended_plugins: reader.vector(0, U16_MAX)?,
        })
    }
}

impl Encode for RecommendedPlugin {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(255, &self.id);
        writer.opaque(U16_MAX, &self.url);
        self.module.encode(writer);
    }
}

impl Decode for RecommendedPlugin {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            id: reader.opaque(1, 255)?.to_vec(),
            url: reader.opaque(1, U16_MAX)?.to_vec(),
            module: Hash::decode(reader)?,
        })
    }
}

impl Encode for CreateWorkspace {
    fn encode(&self, writer: &mut Writer) {
        self.owner_fingerprint.encode(writer);
        writer.vector(U16_MAX, &self.roles);
        self.settings.encode(writer);
        self.key_check.encode(writer);
    }
}

impl Decode for CreateWorkspace {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            owner_fingerprint: Hash::decode(reader)?,
            roles: reader.vector(0, U16_MAX)?,
            settings: WorkspaceSettings::decode(reader)?,
            key_check: Hash::decode(reader)?,
        })
    }
}

impl Encode for AddMember {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.identity_fingerprint.encode(writer);
        self.role.encode(writer);
        writer.optional(self.address.as_ref());
    }
}

impl Decode for AddMember {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            identity_fingerprint: Hash::decode(reader)?,
            role: Id::decode(reader)?,
            address: reader.optional()?,
        })
    }
}

impl Encode for ChangeMemberRole {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.role.encode(writer);
    }
}

impl Decode for ChangeMemberRole {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            role: Id::decode(reader)?,
        })
    }
}

macro_rules! single_id {
    ($($type:ident { $field:ident }),+) => {
        $(
            impl Encode for $type {
                fn encode(&self, writer: &mut Writer) {
                    self.$field.encode(writer);
                }
            }

            impl Decode for $type {
                fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
                    Ok(Self { $field: Id::decode(reader)? })
                }
            }
        )+
    };
}

single_id!(
    RemoveMember { account },
    DeleteRole { role },
    RevokeShareLink { link }
);

impl Encode for ShareLevel {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::View => 1,
            Self::Comment => 2,
            Self::Edit => 3,
        });
    }
}

impl Decode for ShareLevel {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::View),
            2 => Ok(Self::Comment),
            3 => Ok(Self::Edit),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for CreateShareLink {
    fn encode(&self, writer: &mut Writer) {
        self.link.encode(writer);
        self.resource.encode(writer);
        self.level.encode(writer);
        writer.optional(self.expires.as_ref());
        writer.optional(self.guest_limit.as_ref());
        self.grant_key.encode(writer);
        self.access_token.encode(writer);
        writer.optional(self.invitee_name.as_ref());
    }
}

impl Decode for CreateShareLink {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            link: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            level: ShareLevel::decode(reader)?,
            expires: reader.optional()?,
            guest_limit: reader.optional()?,
            grant_key: SignaturePublicKey::decode(reader)?,
            access_token: Hash::decode(reader)?,
            invitee_name: reader.optional()?,
        })
    }
}

impl Encode for ChangeShareLink {
    fn encode(&self, writer: &mut Writer) {
        self.link.encode(writer);
        writer.optional(self.expires.as_ref());
        writer.optional(self.guest_limit.as_ref());
    }
}

impl Decode for ChangeShareLink {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            link: Id::decode(reader)?,
            expires: reader.optional()?,
            guest_limit: reader.optional()?,
        })
    }
}

impl Encode for KeyReplacementReason {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::MemberRemoved => 1,
            Self::DeviceRevoked => 2,
            Self::Manual => 3,
        });
    }
}

impl Decode for KeyReplacementReason {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::MemberRemoved),
            2 => Ok(Self::DeviceRevoked),
            3 => Ok(Self::Manual),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for ReplaceWorkspaceKey {
    fn encode(&self, writer: &mut Writer) {
        writer.u64(self.epoch);
        self.reason.encode(writer);
        self.key_check.encode(writer);
        self.previous_key.encode(writer);
    }
}

impl Decode for ReplaceWorkspaceKey {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            epoch: reader.u64()?,
            reason: KeyReplacementReason::decode(reader)?,
            key_check: Hash::decode(reader)?,
            previous_key: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for SetAuditKey {
    fn encode(&self, writer: &mut Writer) {
        writer.u32(self.generation);
        self.key.encode(writer);
    }
}

impl Decode for SetAuditKey {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            generation: reader.u32()?,
            key: KemPublicKey::decode(reader)?,
        })
    }
}
