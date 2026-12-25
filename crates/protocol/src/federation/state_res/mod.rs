//! Unified DAG Authorization State Resolution (two-pass power-tier DAG state
//! resolution adapted to RefMD's RBAC + E2EE key hierarchy) and Resource Key
//! DAG evaluation.
//!
//! Legacy v1 `AuthorizationEntry` records are decoded read-only into 1-parent
//! DAG nodes with a strict one-way v1->v2 ratchet, eliminating v1/v2 dual state
//! machine maintenance while preserving zero-downtime migration.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::account::{AccountLog, DeviceKind};
use crate::authorization::{
    Accounts, AuthorizationEntry, Operation, Permission, Permissions, ShareLevel,
    authorization_entry_hash,
};
use crate::content::Coverage;
use crate::policy::{
    PowerTier, can_assign_role_decision, can_change_role_decision, compute_power_tier,
    lww_slot_allowed, needs_key_replacement_decision, preserves_workspace_owner,
    snapshot_lex_dominates,
};
use crate::wire::label::signature as sig_label;
use crate::wire::ops::verify_signed;
use crate::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, Timestamp};

use super::dag::{
    AcceptInvite, AddMemberV2, AuditKeyIdContext, AuthorizationEntryV2, AuthorizationRefV2,
    CoveredAccountSequence, CreateShareLinkV2, CreateWorkspaceV2, EncryptedMetadataV2,
    KeyReplacementReasonV2, MAX_DAG_PARENTS, OperationV2, ReplaceWorkspaceKeyV2, RoleDefinitionV2,
    SetAuditKeyV2, WorkspaceSettingsV2, audit_key_id, authorization_entry_hash_v2, derive_role_id,
    federated_invite_hash,
};

/// Maximum cached frontier resolutions per DAG instance (bounds memory DoS).
mod dag;
mod resolve;
mod resource_keys;

pub use resource_keys::*;

const MAX_STATE_CACHE_ENTRIES: usize = 64;

/// Errors when inserting or resolving DAG authorization entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DagError {
    WrongWorkspace,
    InvalidCreation,
    MissingParent(Hash),
    DuplicateEntry(Hash),
    LegacyFork {
        sequence: u64,
        existing: Hash,
        found: Hash,
    },
    DowngradeRejected,
    UnknownAccount(Id),
    AccountAhead,
    InvalidCertificate,
    InvalidSignature,
    InvalidMetadataSender,
    InvalidRoleId,
    InvalidInvite,
    TooManyParents,
    UnknownFrontierHead(Hash),
}

/// Distinguishes frozen read-only legacy v1 nodes from native v2 DAG nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeOrigin {
    LegacyV1 { sequence: u64 },
    NativeV2,
}

/// Internal unified DAG node (both frozen v1 and native v2 decode into this).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DagNode {
    pub hash: Hash,
    pub origin: NodeOrigin,
    pub workspace: Id,
    pub parents: Vec<Hash>,
    pub auth_parents: Vec<Hash>,
    pub created: Timestamp,
    pub author_account: Id,
    pub author_certificate: Hash,
    pub author_account_sequence: u64,
    pub operation: NormalizedOp,
}

/// Encrypted metadata carried by a resolved workspace state slot (either legacy
/// v1 epoch-keyed metadata or v2 content-addressed key metadata).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedMetadata {
    V1(crate::authorization::EncryptedMetadata),
    V2(super::dag::EncryptedMetadataV2),
}

/// Unified internal operation representation for the single DAG evaluator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NormalizedOp {
    CreateWorkspace {
        owner_fingerprint: Hash,
        roles: Vec<(Id, Permissions, ResolvedMetadata)>,
        trash_retention_days: u32,
        history_retention_days: u32,
        private_settings: ResolvedMetadata,
        key_id: Hash,
        is_legacy_key: bool,
    },
    AddMember {
        account: Id,
        identity_fingerprint: Hash,
        role: Id,
        home_server: Option<String>,
    },
    AcceptInvite {
        invite_hash: Hash,
        inviter_account: Id,
        inviter_certificate: Hash,
        inviter_account_sequence: u64,
        inviter_authorization: AuthorizationRefV2,
        invitee_account: Id,
        invitee_fingerprint: Hash,
        invitee_home_server: Option<String>,
        role: Id,
    },
    ChangeMemberRole {
        account: Id,
        role: Id,
    },
    RemoveMember {
        account: Id,
    },
    DefineRole {
        role: Id,
        permissions: Permissions,
        name: ResolvedMetadata,
    },
    ChangeRole {
        role: Id,
        permissions: Permissions,
        name: ResolvedMetadata,
    },
    DeleteRole {
        role: Id,
    },
    CreateShareLink {
        link: Id,
        resource: Id,
        level: ShareLevel,
        expires: Option<Timestamp>,
        guest_limit: Option<u32>,
        grant_key: SignaturePublicKey,
        access_token: Hash,
        invitee_name: Option<ResolvedMetadata>,
    },
    ChangeShareLink {
        link: Id,
        expires: Option<Timestamp>,
        guest_limit: Option<u32>,
    },
    RevokeShareLink {
        link: Id,
    },
    ReplaceWorkspaceKey {
        reason: KeyReplacementReasonV2,
        key_id: Hash,
        key_parents: Vec<Hash>,
        covered_accounts: Vec<CoveredAccountSequence>,
        is_legacy_key: bool,
    },
    SetAuditKey {
        key_id: Hash,
        key_parents: Vec<Hash>,
        key: KemPublicKey,
    },
    ChangeSettings {
        trash_retention_days: u32,
        history_retention_days: u32,
        private_settings: ResolvedMetadata,
    },
    DeleteWorkspace,
}

impl NormalizedOp {
    /// Pass 1 (Power Events) vs Pass 2 (Operational Events).
    pub fn is_power_event(&self) -> bool {
        matches!(
            self,
            Self::CreateWorkspace { .. }
                | Self::AddMember { .. }
                | Self::AcceptInvite { .. }
                | Self::ChangeMemberRole { .. }
                | Self::RemoveMember { .. }
                | Self::DefineRole { .. }
                | Self::ChangeRole { .. }
                | Self::DeleteRole { .. }
                | Self::DeleteWorkspace
        )
    }

    /// Operation priority within the same power tier.
    /// Defensive / revocation operations strictly outrank `DeleteWorkspace`.
    fn intra_tier_priority(&self) -> u8 {
        match self {
            Self::CreateWorkspace { .. } => 10,
            Self::RemoveMember { .. } => 9,
            Self::ChangeMemberRole { .. } => 8,
            Self::ChangeRole { .. } => 7,
            Self::DefineRole { .. } => 6,
            Self::AddMember { .. } | Self::AcceptInvite { .. } => 5,
            Self::DeleteRole { .. } => 4,
            Self::RevokeShareLink { .. } => 3,
            Self::ChangeShareLink { .. } | Self::CreateShareLink { .. } => 2,
            Self::ReplaceWorkspaceKey { .. }
            | Self::SetAuditKey { .. }
            | Self::ChangeSettings { .. } => 1,
            Self::DeleteWorkspace => 0,
        }
    }
}

/// Tracks the writer of a mutable slot for LWW tier protection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotWriter {
    entry: Hash,
    tier: PowerTier,
}

/// Active member in a resolved workspace state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedMember {
    pub account: Id,
    pub fingerprint: Hash,
    pub role: Id,
    pub home_server: Option<String>,
    /// Deterministic seniority counter (0 for creator, monotonically increasing).
    pub seniority: u64,
}

/// Share link state in a resolved workspace state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedShareLink {
    pub link: Id,
    pub resource: Id,
    pub level: ShareLevel,
    pub creator: Id,
    pub expires: Option<Timestamp>,
    pub guest_limit: Option<u32>,
    pub grant_key: SignaturePublicKey,
    pub access_token: Hash,
    pub invitee_name: Option<ResolvedMetadata>,
    pub revoked_by: Option<Hash>,
}

/// Accepted workspace key metadata in a resolved state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedWorkspaceKey {
    pub key_id: Hash,
    pub entry_hash: Hash,
    pub key_parents: Vec<Hash>,
    pub is_legacy_v1: bool,
}

/// Accepted audit key metadata in a resolved state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedAuditKey {
    pub key_id: Hash,
    pub entry_hash: Hash,
    pub key: KemPublicKey,
    pub key_parents: Vec<Hash>,
}

/// Deterministic resolved state of a workspace at a specific DAG frontier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWorkspaceState {
    pub workspace: Id,
    pub creator: Id,
    pub frontier: AuthorizationRefV2,
    pub deleted: bool,
    pub members: BTreeMap<Id, ResolvedMember>,
    pub roles: BTreeMap<Id, Permissions>,
    pub role_names: BTreeMap<Id, ResolvedMetadata>,
    pub links: BTreeMap<Id, ResolvedShareLink>,
    pub trash_retention_days: u32,
    pub history_retention_days: u32,
    pub private_settings: ResolvedMetadata,
    /// All accepted workspace keys keyed by `key_id`.
    pub workspace_keys: BTreeMap<Hash, AcceptedWorkspaceKey>,
    /// Maximal (antichain) accepted workspace `key_id`s.
    pub active_workspace_keys: BTreeSet<Hash>,
    /// All accepted `RemoveMember` entry hashes in this frontier's past.
    pub accepted_removals: BTreeSet<Hash>,
    /// All accepted `ReplaceWorkspaceKey` entry hashes in this frontier's past.
    pub accepted_key_rotations: BTreeSet<Hash>,
    /// Per-account highest covered `account_sequence` by accepted key rotations.
    pub covered_device_revocations: BTreeMap<Id, u64>,
    /// Universal single-dominating-key C5 predicate.
    pub needs_key_replacement: bool,
    /// All accepted audit keys keyed by `audit_key_id`.
    pub audit_keys: BTreeMap<Hash, AcceptedAuditKey>,
    /// Maximal accepted `audit_key_id`s.
    pub active_audit_keys: BTreeSet<Hash>,
    /// Whether audit key replacement is required.
    pub audit_pending: bool,
    /// Entry hashes of nodes accepted during state resolution.
    pub accepted_entries: BTreeSet<Hash>,
    /// Hashes of consumed `FederatedInvite` payloads (blocks infinite replay).
    pub consumed_invites: BTreeSet<Hash>,
    /// Per-rotation entry hash -> covered account sequences (for C5 causal dominance).
    pub rotation_covered_accounts: BTreeMap<Hash, BTreeMap<Id, u64>>,
}

impl ResolvedWorkspaceState {
    /// Permissions of `role`, returning `Permissions::ALL` for `Id::OWNER_ROLE`.
    pub fn role_permissions(&self, role: Id) -> Permissions {
        if role == Id::OWNER_ROLE {
            Permissions::ALL
        } else {
            self.roles.get(&role).copied().unwrap_or(Permissions::NONE)
        }
    }

    /// Effective workspace-wide permissions of a member's device in this state.
    pub fn effective_permissions(
        &self,
        account: &Id,
        device_kind: &DeviceKind,
    ) -> Option<Permissions> {
        self.effective_permissions_for(account, device_kind, None)
    }

    /// Effective permissions of a member's device for an optional `resource`
    /// (honoring both workspace-wide and resource-specific restricted device
    /// scopes).
    pub fn effective_permissions_for(
        &self,
        account: &Id,
        device_kind: &DeviceKind,
        resource: Option<Id>,
    ) -> Option<Permissions> {
        let member = self.members.get(account)?;
        let role_perms = if member.role == Id::OWNER_ROLE {
            Permissions::ALL
        } else {
            *self.roles.get(&member.role)?
        };
        match device_kind {
            DeviceKind::Full => Some(role_perms),
            DeviceKind::Restricted(scopes) => {
                let mut matched_any = false;
                let mut allowed = Permissions::NONE;
                for scope in scopes {
                    if scope.workspace == self.workspace
                        && (scope.resource.is_none()
                            || (resource.is_some() && scope.resource == resource))
                    {
                        matched_any = true;
                        allowed = allowed.union(scope.permissions);
                    }
                }
                matched_any.then_some(role_perms.intersection(allowed))
            }
        }
    }

    /// Whether `account` holds `OWNER_ROLE` with a full device.
    pub fn is_owner(&self, account: &Id, device_kind: &DeviceKind) -> bool {
        matches!(device_kind, DeviceKind::Full)
            && self
                .members
                .get(account)
                .is_some_and(|m| m.role == Id::OWNER_ROLE)
    }

    /// Returns the set of canonical federated server names hosting active
    /// members (derived from verified `AccountLog.home_server()`, falling back
    /// to `AddMemberV2.home_server` hints).
    pub fn participating_servers(&self, accounts: &impl Accounts) -> BTreeSet<String> {
        let mut servers = BTreeSet::new();
        for member in self.members.values() {
            if let Some(log) = accounts.account_log(&member.account)
                && let Some(hs) = log.home_server()
            {
                servers.insert(hs.to_owned());
                continue;
            }
            if let Some(hint) = &member.home_server {
                servers.insert(hint.clone());
            }
        }
        servers
    }
}

/// The single unified DAG authorization engine for a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizationDag {
    pub(crate) workspace: Id,
    pub(crate) root: Hash,
    pub(crate) nodes: BTreeMap<Hash, DagNode>,
    pub(crate) children: BTreeMap<Hash, BTreeSet<Hash>>,
    /// Tracks legacy v1 sequence -> hash to enforce C4 fork detection on v1 prefix.
    pub(crate) legacy_sequences: BTreeMap<u64, Hash>,
    /// Highest v1 sequence at which a v2 node branched off (one-way ratchet cutoff).
    pub(crate) v2_upgrade_cutoff: Option<u64>,
    /// Bounded cache of resolved states keyed by `frontier_hash`.
    pub(crate) cache: BTreeMap<Hash, ResolvedWorkspaceState>,
}
