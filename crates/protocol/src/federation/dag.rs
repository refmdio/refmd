//! Content-Addressed Key DAG structures, frontier references, federated
//! consent invites, and persistent trash/purge workspace objects (v2).

use zeroize::Zeroizing;

use crate::authorization::{
    ChangeMemberRole, ChangeShareLink, DeleteRole, Permissions, RemoveMember, RevokeShareLink,
    ShareLevel,
};
use crate::suite::{kem, signature};
use crate::wire::label::{hash as hash_label, hpke as hpke_label, signature as sig_label};
use crate::wire::ops::{hash, open, seal, signed, verify_signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, HpkeCiphertext, Id, KemPublicKey, Reader,
    SignaturePublicKey, Signed, Timestamp, Writer,
};

use super::is_valid_server_name;

/// The version of `AuthorizationEntryContentV2`.
pub const AUTHORIZATION_ENTRY_V2_VERSION: u16 = 2;

/// Maximum number of parent hashes in a DAG entry (bounds DAG explosion).
pub const MAX_DAG_PARENTS: usize = 16;

/// Maximum number of head hashes in a frontier reference (`AuthorizationRefV2`).
pub const MAX_FRONTIER_HEADS: usize = 16;

/// Maximum number of chained previous keys in a key merge.
pub const MAX_CHAINED_KEYS: usize = 16;

const U16_MAX: u64 = 0xffff;

/// Canonical strictly-ascending unique list of hashes.
pub(crate) fn is_canonical_hash_list(hashes: &[Hash]) -> bool {
    crate::policy::is_strictly_sorted_hashes(hashes)
}

/// A frontier reference to a DAG authorization state (1..=16 canonical sorted
/// head hashes).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuthorizationRefV2 {
    pub heads: Vec<Hash>,
}

impl AuthorizationRefV2 {
    /// Creates a canonical frontier reference from a single head hash.
    pub fn single(head: Hash) -> Self {
        Self { heads: vec![head] }
    }

    /// Creates a canonical sorted, deduplicated frontier reference.
    pub fn from_heads(mut heads: Vec<Hash>) -> Result<Self, Error> {
        heads.sort();
        heads.dedup();
        if heads.is_empty() || heads.len() > MAX_FRONTIER_HEADS {
            return Err(Error::InvalidValue);
        }
        Ok(Self { heads })
    }

    /// Deterministic hash identifying this exact frontier (`refmd.v2.frontier-hash`).
    pub fn frontier_hash(&self) -> Hash {
        hash(hash_label::FRONTIER_HASH, self)
    }
}

/// `SignerV2`: identifies a device or guest certificate, its account log
/// sequence, and the authorization DAG frontier it verified when signing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerV2 {
    pub certificate: Hash,
    pub account_sequence: u64,
    pub authorization: AuthorizationRefV2,
}

/// A parent key wrapped under a child key for history recovery across DAG
/// merges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainedKey {
    pub key_id: Hash,
    pub ciphertext: AeadCiphertext,
}

/// Workspace metadata encrypted under the workspace metadata key derived from
/// `workspace_key_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedMetadataV2 {
    pub workspace_key_id: Hash,
    pub ciphertext: AeadCiphertext,
}

/// `RoleDefinitionV2`: role identifier is cryptographically bound to
/// `(workspace, author_account, author_certificate, salt)` to prevent
/// concurrent `DefineRole` bait-and-switch hijacking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleDefinitionV2 {
    pub role: Id,
    pub salt: [u8; 16],
    pub permissions: Permissions,
    pub name: EncryptedMetadataV2,
}

/// Derives the unique hash-bound role ID for `DefineRoleV2`.
pub fn derive_role_id(
    workspace: Id,
    author_account: Id,
    author_certificate: Hash,
    salt: [u8; 16],
) -> Id {
    struct RoleIdInput {
        workspace: Id,
        author_account: Id,
        author_certificate: Hash,
        salt: [u8; 16],
    }
    impl Encode for RoleIdInput {
        fn encode(&self, writer: &mut Writer) {
            self.workspace.encode(writer);
            self.author_account.encode(writer);
            self.author_certificate.encode(writer);
            writer.fixed(&self.salt);
        }
    }
    let digest = hash(
        hash_label::ROLE_ID_V2,
        &RoleIdInput {
            workspace,
            author_account,
            author_certificate,
            salt,
        },
    );
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest.0[..16]);
    Id(id)
}

/// `WorkspaceSettingsV2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSettingsV2 {
    pub trash_retention_days: u32,
    pub history_retention_days: u32,
    pub private_settings: EncryptedMetadataV2,
}

/// `CreateWorkspaceV2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateWorkspaceV2 {
    pub owner_fingerprint: Hash,
    pub roles: Vec<RoleDefinitionV2>,
    pub settings: WorkspaceSettingsV2,
    /// Cryptographic key identifier committing to `(workspace, [], [], author_cert, key)`.
    pub key_id: Hash,
}

/// `AddMemberV2`: optional `home_server` routing hint (canonical server name).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddMemberV2 {
    pub account: Id,
    pub identity_fingerprint: Hash,
    pub role: Id,
    pub home_server: Option<Vec<u8>>,
    pub address: Option<EncryptedMetadataV2>,
}

/// `CreateShareLinkV2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateShareLinkV2 {
    pub link: Id,
    pub resource: Id,
    pub level: ShareLevel,
    pub expires: Option<Timestamp>,
    pub guest_limit: Option<u32>,
    pub grant_key: SignaturePublicKey,
    pub access_token: Hash,
    pub invitee_name: Option<EncryptedMetadataV2>,
}

/// `KeyReplacementReasonV2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyReplacementReasonV2 {
    MemberRemoved,
    DeviceRevoked,
    Manual,
    /// One-way upgrade from a frozen legacy v1 workspace tip into v2 Key DAG.
    ProtocolUpgrade,
}

/// Records the `AccountLog` sequence number of a member covered by a
/// `ReplaceWorkspaceKeyV2` entry (prevents `DeviceRevoked` deadlock and
/// enables universal causal dominance checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CoveredAccountSequence {
    pub account: Id,
    pub sequence: u64,
}

/// `ReplaceWorkspaceKeyV2`: content-addressed workspace key rotation/merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceWorkspaceKeyV2 {
    pub reason: KeyReplacementReasonV2,
    /// Cryptographic key identifier committing to
    /// `(workspace, auth_parents, key_parents, author_certificate, key)`.
    pub key_id: Hash,
    /// Canonical ascending list of parent workspace `key_id`s being superseded.
    pub key_parents: Vec<Hash>,
    /// Canonical ascending list of `(account, account_sequence)` covered by this
    /// rotation (for `DeviceRevoked` causal coverage).
    pub covered_accounts: Vec<CoveredAccountSequence>,
    /// Parent workspace keys encrypted under the new key; must match
    /// `key_parents` 1-to-1 in canonical ascending order.
    pub previous_keys: Vec<ChainedKey>,
}

/// `SetAuditKeyV2`: content-addressed audit KEM public key rotation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetAuditKeyV2 {
    /// Cryptographic key identifier committing to
    /// `(workspace, auth_parents, key_parents, author_certificate, key)`.
    pub key_id: Hash,
    pub key_parents: Vec<Hash>,
    pub key: KemPublicKey,
}

/// Off-DAG federated invitation signed by a member holding `ManageMembers`.
///
/// Never mutates the workspace DAG until the invitee explicitly signs an
/// [`InviteAcceptance`], preventing spam replication DoS and decline key
/// rotation storms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FederatedInviteContent {
    pub workspace: Id,
    pub invite_id: Id,
    pub inviter_account: Id,
    pub invitee_account: Id,
    pub invitee_fingerprint: Hash,
    pub invitee_home_server: Option<Vec<u8>>,
    pub role: Id,
    pub created: Timestamp,
    pub expires: Timestamp,
    pub signer: SignerV2,
    /// Optional workspace name / preview sealed via HPKE (`refmd.v2.invite-preview`)
    /// to the invitee's account encryption key so the invitee can inspect the
    /// workspace name before accepting without revealing it to any server.
    pub preview: Option<HpkeCiphertext>,
}

pub type FederatedInvite = Signed<FederatedInviteContent>;

/// Hash of a `FederatedInvite`, bound into [`InviteAcceptanceContent`].
pub fn federated_invite_hash(invite: &FederatedInvite) -> Hash {
    hash(hash_label::FEDERATED_INVITE_HASH, invite)
}

/// Explicit cryptographic consent signed by the invited account's device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteAcceptanceContent {
    pub invite_hash: Hash,
    pub workspace: Id,
    pub invitee_account: Id,
    pub invitee_certificate: Hash,
    pub invitee_account_sequence: u64,
    pub created: Timestamp,
}

pub type InviteAcceptance = Signed<InviteAcceptanceContent>;

/// `AcceptInvite`: DAG operation committing a mutually-consented federated
/// membership addition (validates deterministically via
/// `acceptance.created <= invite.expires`, never wall-clock `now`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptInvite {
    pub invite: FederatedInvite,
    pub acceptance: InviteAcceptance,
}

/// Context binding an HPKE-sealed invite preview (`refmd.v2.invite-preview`)
/// to a specific workspace, invite, invitee, and encryption key generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvitePreviewContext {
    pub workspace: Id,
    pub invite_id: Id,
    pub invitee_account: Id,
    pub encryption_generation: u32,
}

impl Encode for InvitePreviewContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.invite_id.encode(writer);
        self.invitee_account.encode(writer);
        writer.u32(self.encryption_generation);
    }
}

/// Seals an optional workspace preview to the invitee's KEM public key under
/// `refmd.v2.invite-preview`.
pub fn seal_invite_preview(
    context: &InvitePreviewContext,
    preview: &[u8],
    invitee_encryption_key: &KemPublicKey,
) -> Result<HpkeCiphertext, Error> {
    seal(
        &invitee_encryption_key.0,
        hpke_label::INVITE_PREVIEW,
        context,
        preview,
    )
}

/// Opens an HPKE-sealed invite preview with the invitee's KEM decapsulation key.
pub fn open_invite_preview(
    context: &InvitePreviewContext,
    ciphertext: &HpkeCiphertext,
    invitee_decapsulation_key: &kem::DecapsulationKey,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    open(
        invitee_decapsulation_key,
        hpke_label::INVITE_PREVIEW,
        context,
        ciphertext,
    )
}

/// Signs Stage 1 (`FederatedInvite`) under `refmd.v2.federated-invite`.
pub fn sign_federated_invite(
    content: FederatedInviteContent,
    inviter_key: &signature::SigningKey,
) -> Result<FederatedInvite, Error> {
    signed(inviter_key, sig_label::FEDERATED_INVITE, content)
}

/// Signs Stage 2 (`InviteAcceptance`) under `refmd.v2.invite-acceptance`.
pub fn sign_invite_acceptance(
    content: InviteAcceptanceContent,
    invitee_key: &signature::SigningKey,
) -> Result<InviteAcceptance, Error> {
    signed(invitee_key, sig_label::INVITE_ACCEPTANCE, content)
}

/// Verifies both signatures and cross-stage bindings of an `AcceptInvite`
/// payload, returning the canonical `federated_invite_hash` for replay tracking.
pub fn verify_accept_invite(
    accept: &AcceptInvite,
    expected_workspace: Id,
    inviter_signing_key: &SignaturePublicKey,
    invitee_signing_key: &SignaturePublicKey,
) -> Result<Hash, Error> {
    let inv = &accept.invite.tbs;
    let acc = &accept.acceptance.tbs;
    let invite_hash = federated_invite_hash(&accept.invite);
    if inv.workspace != expected_workspace
        || acc.workspace != expected_workspace
        || acc.invitee_account != inv.invitee_account
        || acc.invite_hash != invite_hash
    {
        return Err(Error::InvalidValue);
    }
    verify_signed(
        inviter_signing_key,
        sig_label::FEDERATED_INVITE,
        &accept.invite,
    )?;
    verify_signed(
        invitee_signing_key,
        sig_label::INVITE_ACCEPTANCE,
        &accept.acceptance,
    )?;
    Ok(invite_hash)
}

/// `OperationV2`: all DAG authorization operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationV2 {
    CreateWorkspace(CreateWorkspaceV2),
    AddMember(AddMemberV2),
    ChangeMemberRole(ChangeMemberRole),
    RemoveMember(RemoveMember),
    DefineRole(RoleDefinitionV2),
    ChangeRole(RoleDefinitionV2),
    DeleteRole(DeleteRole),
    CreateShareLink(CreateShareLinkV2),
    ChangeShareLink(ChangeShareLink),
    RevokeShareLink(RevokeShareLink),
    ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2),
    SetAuditKey(SetAuditKeyV2),
    ChangeSettings(WorkspaceSettingsV2),
    DeleteWorkspace,
    AcceptInvite(Box<AcceptInvite>),
}

/// `AuthorizationEntryContentV2`: multi-parent DAG entry with separated
/// `parents` (causal merge) and `auth_parents` (power/authorization ancestry).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizationEntryContentV2 {
    pub workspace: Id,
    /// Canonical ascending parent entry hashes (0 for CreateWorkspace, 1..=16 otherwise).
    pub parents: Vec<Hash>,
    /// Canonical ascending authorization-relevant parent entry hashes (subset of causal past, 0..=16).
    pub auth_parents: Vec<Hash>,
    pub created: Timestamp,
    pub author_account: Id,
    pub author_certificate: Hash,
    pub author_account_sequence: u64,
    pub operation: OperationV2,
}

pub type AuthorizationEntryV2 = Signed<AuthorizationEntryContentV2>;

/// Hash of a v2 DAG authorization entry (`refmd.v2.authorization-entry-hash`).
pub fn authorization_entry_hash_v2(entry: &AuthorizationEntryV2) -> Hash {
    hash(hash_label::AUTHORIZATION_ENTRY_HASH_V2, entry)
}

/// Persistent signed resource trash/restore event (replaces ephemeral ±5m
/// `ServerRequest` across federated servers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrashAction {
    Trash,
    Restore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTrashEventContent {
    pub workspace: Id,
    pub resource: Id,
    pub action: TrashAction,
    pub parents: Vec<Hash>,
    pub created: Timestamp,
    pub signer: SignerV2,
}

pub type ResourceTrashEvent = Signed<ResourceTrashEventContent>;

/// Persistent signed tombstone for permanent resource purge across federated
/// servers (prevents zombie resurrection when offline servers reconnect).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourcePurgeTombstoneContent {
    pub workspace: Id,
    pub resource: Id,
    pub created: Timestamp,
    pub signer: SignerV2,
}

pub type ResourcePurgeTombstone = Signed<ResourcePurgeTombstoneContent>;

// ---- Cryptographically acyclic key identifier derivations (hax-extractable) ----

/// Commitment context for `workspace_key_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceKeyIdContext {
    pub workspace: Id,
    pub auth_parents: Vec<Hash>,
    pub key_parents: Vec<Hash>,
    pub author_certificate: Hash,
}

/// Computes `workspace_key_id = Hash("refmd.v2.workspace-key-id", {context, key})`.
///
/// Commits to `auth_parents`, `key_parents`, `author_certificate`, and `key`
/// before signing, cryptographically guaranteeing DAG acyclicity and preventing
/// key-reuse/re-binding attacks.
pub fn workspace_key_id(context: &WorkspaceKeyIdContext, key: &[u8; 32]) -> Hash {
    struct Input<'a> {
        context: &'a WorkspaceKeyIdContext,
        key: &'a [u8; 32],
    }
    impl Encode for Input<'_> {
        #[cfg_attr(
            hax,
            hax_lib::proverif::replace_body("rust_primitives__hax__Tuple0__Tuple0")
        )]
        fn encode(&self, writer: &mut Writer) {
            self.context.encode(writer);
            writer.fixed(self.key);
        }
    }
    hash(hash_label::WORKSPACE_KEY_ID, &Input { context, key })
}

/// Commitment context for `resource_key_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyIdContext {
    pub workspace: Id,
    pub resource: Id,
    pub workspace_key_id: Hash,
    pub key_parents: Vec<Hash>,
    pub author_certificate: Hash,
}

/// Computes `resource_key_id = Hash("refmd.v2.resource-key-id", {context, key})`.
pub fn resource_key_id(context: &ResourceKeyIdContext, key: &[u8; 32]) -> Hash {
    struct Input<'a> {
        context: &'a ResourceKeyIdContext,
        key: &'a [u8; 32],
    }
    impl Encode for Input<'_> {
        #[cfg_attr(
            hax,
            hax_lib::proverif::replace_body("rust_primitives__hax__Tuple0__Tuple0")
        )]
        fn encode(&self, writer: &mut Writer) {
            self.context.encode(writer);
            writer.fixed(self.key);
        }
    }
    hash(hash_label::RESOURCE_KEY_ID, &Input { context, key })
}

/// Commitment context for `audit_key_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditKeyIdContext {
    pub workspace: Id,
    pub auth_parents: Vec<Hash>,
    pub key_parents: Vec<Hash>,
    pub author_certificate: Hash,
}

/// Computes `audit_key_id = Hash("refmd.v2.audit-key-id", {context, kem_pk})`.
pub fn audit_key_id(context: &AuditKeyIdContext, key: &KemPublicKey) -> Hash {
    struct Input<'a> {
        context: &'a AuditKeyIdContext,
        key: &'a KemPublicKey,
    }
    impl Encode for Input<'_> {
        #[cfg_attr(
            hax,
            hax_lib::proverif::replace_body("rust_primitives__hax__Tuple0__Tuple0")
        )]
        fn encode(&self, writer: &mut Writer) {
            self.context.encode(writer);
            self.key.encode(writer);
        }
    }
    hash(hash_label::AUDIT_KEY_ID, &Input { context, key })
}

// ---- Canonical Wire Encodings ----

fn encode_hash_vec(writer: &mut Writer, hashes: &[Hash]) {
    writer.vector(U16_MAX, hashes);
}

fn decode_canonical_hash_vec(
    reader: &mut Reader<'_>,
    min_count: usize,
    max_count: usize,
) -> Result<Vec<Hash>, Error> {
    let hashes: Vec<Hash> = reader.vector(0, U16_MAX)?;
    if hashes.len() < min_count || hashes.len() > max_count || !is_canonical_hash_list(&hashes) {
        return Err(Error::InvalidValue);
    }
    Ok(hashes)
}

fn encode_opt_server_name(writer: &mut Writer, server: &Option<Vec<u8>>) {
    match server {
        None => writer.u8(0),
        Some(bytes) => {
            writer.u8(1);
            writer.opaque(255, bytes);
        }
    }
}

fn decode_opt_server_name(reader: &mut Reader<'_>) -> Result<Option<Vec<u8>>, Error> {
    match reader.u8()? {
        0 => Ok(None),
        1 => {
            let bytes = reader.opaque(1, 255)?.to_vec();
            if !is_valid_server_name(&bytes) {
                return Err(Error::InvalidValue);
            }
            Ok(Some(bytes))
        }
        other => Err(Error::InvalidPresence(other)),
    }
}

impl Encode for AuthorizationRefV2 {
    fn encode(&self, writer: &mut Writer) {
        encode_hash_vec(writer, &self.heads);
    }
}

impl Decode for AuthorizationRefV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let heads = decode_canonical_hash_vec(reader, 1, MAX_FRONTIER_HEADS)?;
        Ok(Self { heads })
    }
}

impl Encode for SignerV2 {
    fn encode(&self, writer: &mut Writer) {
        self.certificate.encode(writer);
        writer.u64(self.account_sequence);
        self.authorization.encode(writer);
    }
}

impl Decode for SignerV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            certificate: Hash::decode(reader)?,
            account_sequence: reader.u64()?,
            authorization: AuthorizationRefV2::decode(reader)?,
        })
    }
}

impl Encode for ChainedKey {
    fn encode(&self, writer: &mut Writer) {
        self.key_id.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for ChainedKey {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            key_id: Hash::decode(reader)?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for EncryptedMetadataV2 {
    fn encode(&self, writer: &mut Writer) {
        self.workspace_key_id.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for EncryptedMetadataV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace_key_id: Hash::decode(reader)?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for RoleDefinitionV2 {
    fn encode(&self, writer: &mut Writer) {
        self.role.encode(writer);
        writer.fixed(&self.salt);
        self.permissions.encode(writer);
        self.name.encode(writer);
    }
}

impl Decode for RoleDefinitionV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            role: Id::decode(reader)?,
            salt: reader.fixed()?,
            permissions: Permissions::decode(reader)?,
            name: EncryptedMetadataV2::decode(reader)?,
        })
    }
}

impl Encode for WorkspaceSettingsV2 {
    fn encode(&self, writer: &mut Writer) {
        writer.u32(self.trash_retention_days);
        writer.u32(self.history_retention_days);
        self.private_settings.encode(writer);
    }
}

impl Decode for WorkspaceSettingsV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            trash_retention_days: reader.u32()?,
            history_retention_days: reader.u32()?,
            private_settings: EncryptedMetadataV2::decode(reader)?,
        })
    }
}

impl Encode for CreateWorkspaceV2 {
    fn encode(&self, writer: &mut Writer) {
        self.owner_fingerprint.encode(writer);
        writer.vector(U16_MAX, &self.roles);
        self.settings.encode(writer);
        self.key_id.encode(writer);
    }
}

impl Decode for CreateWorkspaceV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            owner_fingerprint: Hash::decode(reader)?,
            roles: reader.vector(0, U16_MAX)?,
            settings: WorkspaceSettingsV2::decode(reader)?,
            key_id: Hash::decode(reader)?,
        })
    }
}

impl Encode for AddMemberV2 {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.identity_fingerprint.encode(writer);
        self.role.encode(writer);
        encode_opt_server_name(writer, &self.home_server);
        writer.optional(self.address.as_ref());
    }
}

impl Decode for AddMemberV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            identity_fingerprint: Hash::decode(reader)?,
            role: Id::decode(reader)?,
            home_server: decode_opt_server_name(reader)?,
            address: reader.optional()?,
        })
    }
}

impl Encode for CreateShareLinkV2 {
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

impl Decode for CreateShareLinkV2 {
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

impl Encode for KeyReplacementReasonV2 {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::MemberRemoved => 1,
            Self::DeviceRevoked => 2,
            Self::Manual => 3,
            Self::ProtocolUpgrade => 4,
        });
    }
}

impl Decode for KeyReplacementReasonV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::MemberRemoved),
            2 => Ok(Self::DeviceRevoked),
            3 => Ok(Self::Manual),
            4 => Ok(Self::ProtocolUpgrade),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for CoveredAccountSequence {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        writer.u64(self.sequence);
    }
}

impl Decode for CoveredAccountSequence {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            sequence: reader.u64()?,
        })
    }
}

impl Encode for ReplaceWorkspaceKeyV2 {
    fn encode(&self, writer: &mut Writer) {
        self.reason.encode(writer);
        self.key_id.encode(writer);
        encode_hash_vec(writer, &self.key_parents);
        writer.vector(U16_MAX, &self.covered_accounts);
        writer.vector(U16_MAX, &self.previous_keys);
    }
}

impl Decode for ReplaceWorkspaceKeyV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let reason = KeyReplacementReasonV2::decode(reader)?;
        let key_id = Hash::decode(reader)?;
        let key_parents = decode_canonical_hash_vec(reader, 1, MAX_CHAINED_KEYS)?;
        let covered_accounts: Vec<CoveredAccountSequence> = reader.vector(0, U16_MAX)?;
        if !covered_accounts
            .windows(2)
            .all(|w| w[0].account < w[1].account)
        {
            return Err(Error::InvalidValue);
        }
        let previous_keys: Vec<ChainedKey> = reader.vector(0, U16_MAX)?;
        if previous_keys.len() != key_parents.len() {
            return Err(Error::InvalidValue);
        }
        for (parent, chained) in key_parents.iter().zip(previous_keys.iter()) {
            if *parent != chained.key_id {
                return Err(Error::InvalidValue);
            }
        }
        Ok(Self {
            reason,
            key_id,
            key_parents,
            covered_accounts,
            previous_keys,
        })
    }
}

impl Encode for SetAuditKeyV2 {
    fn encode(&self, writer: &mut Writer) {
        self.key_id.encode(writer);
        encode_hash_vec(writer, &self.key_parents);
        self.key.encode(writer);
    }
}

impl Decode for SetAuditKeyV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let key_id = Hash::decode(reader)?;
        let key_parents = decode_canonical_hash_vec(reader, 0, MAX_CHAINED_KEYS)?;
        let key = KemPublicKey::decode(reader)?;
        Ok(Self {
            key_id,
            key_parents,
            key,
        })
    }
}

impl Encode for FederatedInviteContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.invite_id.encode(writer);
        self.inviter_account.encode(writer);
        self.invitee_account.encode(writer);
        self.invitee_fingerprint.encode(writer);
        encode_opt_server_name(writer, &self.invitee_home_server);
        self.role.encode(writer);
        writer.u64(self.created);
        writer.u64(self.expires);
        self.signer.encode(writer);
        writer.optional(self.preview.as_ref());
    }
}

impl Decode for FederatedInviteContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let workspace = Id::decode(reader)?;
        let invite_id = Id::decode(reader)?;
        let inviter_account = Id::decode(reader)?;
        let invitee_account = Id::decode(reader)?;
        let invitee_fingerprint = Hash::decode(reader)?;
        let invitee_home_server = decode_opt_server_name(reader)?;
        let role = Id::decode(reader)?;
        let created = reader.u64()?;
        let expires = reader.u64()?;
        if expires < created {
            return Err(Error::InvalidValue);
        }
        let signer = SignerV2::decode(reader)?;
        let preview = reader.optional()?;
        Ok(Self {
            workspace,
            invite_id,
            inviter_account,
            invitee_account,
            invitee_fingerprint,
            invitee_home_server,
            role,
            created,
            expires,
            signer,
            preview,
        })
    }
}

impl Encode for InviteAcceptanceContent {
    fn encode(&self, writer: &mut Writer) {
        self.invite_hash.encode(writer);
        self.workspace.encode(writer);
        self.invitee_account.encode(writer);
        self.invitee_certificate.encode(writer);
        writer.u64(self.invitee_account_sequence);
        writer.u64(self.created);
    }
}

impl Decode for InviteAcceptanceContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            invite_hash: Hash::decode(reader)?,
            workspace: Id::decode(reader)?,
            invitee_account: Id::decode(reader)?,
            invitee_certificate: Hash::decode(reader)?,
            invitee_account_sequence: reader.u64()?,
            created: reader.u64()?,
        })
    }
}

impl Encode for AcceptInvite {
    fn encode(&self, writer: &mut Writer) {
        self.invite.encode(writer);
        self.acceptance.encode(writer);
    }
}

impl Decode for AcceptInvite {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            invite: FederatedInvite::decode(reader)?,
            acceptance: InviteAcceptance::decode(reader)?,
        })
    }
}

impl Encode for AuthorizationEntryContentV2 {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(AUTHORIZATION_ENTRY_V2_VERSION);
        self.workspace.encode(writer);
        encode_hash_vec(writer, &self.parents);
        encode_hash_vec(writer, &self.auth_parents);
        writer.u64(self.created);
        self.author_account.encode(writer);
        self.author_certificate.encode(writer);
        writer.u64(self.author_account_sequence);
        match &self.operation {
            OperationV2::CreateWorkspace(op) => tagged(writer, 1, op),
            OperationV2::AddMember(op) => tagged(writer, 2, op),
            OperationV2::ChangeMemberRole(op) => tagged(writer, 3, op),
            OperationV2::RemoveMember(op) => tagged(writer, 4, op),
            OperationV2::DefineRole(op) => tagged(writer, 5, op),
            OperationV2::ChangeRole(op) => tagged(writer, 6, op),
            OperationV2::DeleteRole(op) => tagged(writer, 7, op),
            OperationV2::CreateShareLink(op) => tagged(writer, 8, op),
            OperationV2::ChangeShareLink(op) => tagged(writer, 9, op),
            OperationV2::RevokeShareLink(op) => tagged(writer, 10, op),
            OperationV2::ReplaceWorkspaceKey(op) => tagged(writer, 11, op),
            OperationV2::SetAuditKey(op) => tagged(writer, 12, op),
            OperationV2::ChangeSettings(op) => tagged(writer, 13, op),
            OperationV2::DeleteWorkspace => writer.u16(14),
            OperationV2::AcceptInvite(op) => tagged(writer, 15, op.as_ref()),
        }
    }
}

fn tagged(writer: &mut Writer, tag: u16, op: &impl Encode) {
    writer.u16(tag);
    op.encode(writer);
}

impl Decode for AuthorizationEntryContentV2 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        if reader.u16()? != AUTHORIZATION_ENTRY_V2_VERSION {
            return Err(Error::InvalidValue);
        }
        let workspace = Id::decode(reader)?;
        let parents = decode_canonical_hash_vec(reader, 0, MAX_DAG_PARENTS)?;
        let auth_parents = decode_canonical_hash_vec(reader, 0, MAX_DAG_PARENTS)?;
        let created = reader.u64()?;
        let author_account = Id::decode(reader)?;
        let author_certificate = Hash::decode(reader)?;
        let author_account_sequence = reader.u64()?;
        let operation = match reader.u16()? {
            1 => OperationV2::CreateWorkspace(Decode::decode(reader)?),
            2 => OperationV2::AddMember(Decode::decode(reader)?),
            3 => OperationV2::ChangeMemberRole(Decode::decode(reader)?),
            4 => OperationV2::RemoveMember(Decode::decode(reader)?),
            5 => OperationV2::DefineRole(Decode::decode(reader)?),
            6 => OperationV2::ChangeRole(Decode::decode(reader)?),
            7 => OperationV2::DeleteRole(Decode::decode(reader)?),
            8 => OperationV2::CreateShareLink(Decode::decode(reader)?),
            9 => OperationV2::ChangeShareLink(Decode::decode(reader)?),
            10 => OperationV2::RevokeShareLink(Decode::decode(reader)?),
            11 => OperationV2::ReplaceWorkspaceKey(Decode::decode(reader)?),
            12 => OperationV2::SetAuditKey(Decode::decode(reader)?),
            13 => OperationV2::ChangeSettings(Decode::decode(reader)?),
            14 => OperationV2::DeleteWorkspace,
            15 => OperationV2::AcceptInvite(Box::new(Decode::decode(reader)?)),
            other => return Err(Error::InvalidEnumeration(other)),
        };
        let is_create = matches!(operation, OperationV2::CreateWorkspace(_));
        if is_create && (!parents.is_empty() || !auth_parents.is_empty()) {
            return Err(Error::InvalidValue);
        }
        if !is_create && parents.is_empty() {
            return Err(Error::InvalidValue);
        }
        Ok(Self {
            workspace,
            parents,
            auth_parents,
            created,
            author_account,
            author_certificate,
            author_account_sequence,
            operation,
        })
    }
}

impl Encode for TrashAction {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::Trash => 1,
            Self::Restore => 2,
        });
    }
}

impl Decode for TrashAction {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::Trash),
            2 => Ok(Self::Restore),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for ResourceTrashEventContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.action.encode(writer);
        encode_hash_vec(writer, &self.parents);
        writer.u64(self.created);
        self.signer.encode(writer);
    }
}

impl Decode for ResourceTrashEventContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            action: TrashAction::decode(reader)?,
            parents: decode_canonical_hash_vec(reader, 0, MAX_DAG_PARENTS)?,
            created: reader.u64()?,
            signer: SignerV2::decode(reader)?,
        })
    }
}

impl Encode for ResourcePurgeTombstoneContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        writer.u64(self.created);
        self.signer.encode(writer);
    }
}

impl Decode for ResourcePurgeTombstoneContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            created: reader.u64()?,
            signer: SignerV2::decode(reader)?,
        })
    }
}

impl Encode for WorkspaceKeyIdContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        encode_hash_vec(writer, &self.auth_parents);
        encode_hash_vec(writer, &self.key_parents);
        self.author_certificate.encode(writer);
    }
}

impl Encode for ResourceKeyIdContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.workspace_key_id.encode(writer);
        encode_hash_vec(writer, &self.key_parents);
        self.author_certificate.encode(writer);
    }
}

impl Encode for AuditKeyIdContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        encode_hash_vec(writer, &self.auth_parents);
        encode_hash_vec(writer, &self.key_parents);
        self.author_certificate.encode(writer);
    }
}
