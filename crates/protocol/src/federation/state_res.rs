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
#[derive(Clone, Debug)]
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
#[derive(Clone, Debug)]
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
#[derive(Clone, Debug)]
pub struct AuthorizationDag {
    workspace: Id,
    root: Hash,
    nodes: BTreeMap<Hash, DagNode>,
    children: BTreeMap<Hash, BTreeSet<Hash>>,
    /// Tracks legacy v1 sequence -> hash to enforce C4 fork detection on v1 prefix.
    legacy_sequences: BTreeMap<u64, Hash>,
    /// Highest v1 sequence at which a v2 node branched off (one-way ratchet cutoff).
    v2_upgrade_cutoff: Option<u64>,
    /// Bounded cache of resolved states keyed by `frontier_hash`.
    cache: BTreeMap<Hash, ResolvedWorkspaceState>,
}

impl AuthorizationDag {
    /// Creates a new DAG from a native v2 `CreateWorkspace` entry.
    pub fn create_v2(
        entry: &AuthorizationEntryV2,
        accounts: &impl Accounts,
    ) -> Result<Self, DagError> {
        let node = Self::verify_and_normalize_v2(entry, None, accounts)?;
        if !matches!(node.operation, NormalizedOp::CreateWorkspace { .. }) {
            return Err(DagError::InvalidCreation);
        }
        let root = node.hash;
        let workspace = node.workspace;
        let mut nodes = BTreeMap::new();
        nodes.insert(root, node);
        Ok(Self {
            workspace,
            root,
            nodes,
            children: BTreeMap::new(),
            legacy_sequences: BTreeMap::new(),
            v2_upgrade_cutoff: Some(0),
            cache: BTreeMap::new(),
        })
    }

    /// Creates a DAG from a frozen read-only legacy v1 `CreateWorkspace` entry.
    pub fn create_legacy_v1(
        entry: &AuthorizationEntry,
        accounts: &impl Accounts,
    ) -> Result<Self, DagError> {
        let node = Self::verify_and_normalize_v1(entry, None, accounts)?;
        if !matches!(node.operation, NormalizedOp::CreateWorkspace { .. }) {
            return Err(DagError::InvalidCreation);
        }
        let root = node.hash;
        let workspace = node.workspace;
        let mut nodes = BTreeMap::new();
        nodes.insert(root, node);
        let mut legacy_sequences = BTreeMap::new();
        legacy_sequences.insert(0, root);
        Ok(Self {
            workspace,
            root,
            nodes,
            children: BTreeMap::new(),
            legacy_sequences,
            v2_upgrade_cutoff: None,
            cache: BTreeMap::new(),
        })
    }

    /// Inserts a frozen read-only legacy v1 entry into the DAG, enforcing the
    /// one-way v1->v2 ratchet and v1 linear prefix fork detection (C4).
    pub fn insert_legacy_v1(
        &mut self,
        entry: &AuthorizationEntry,
        accounts: &impl Accounts,
    ) -> Result<Hash, DagError> {
        let hash = authorization_entry_hash(entry);
        if self.nodes.contains_key(&hash) {
            return Err(DagError::DuplicateEntry(hash));
        }
        let seq = entry.tbs.sequence;
        if let Some(existing) = self.legacy_sequences.get(&seq) {
            return Err(DagError::LegacyFork {
                sequence: seq,
                existing: *existing,
                found: hash,
            });
        }
        // One-way ratchet: reject any legacy v1 entry beyond the v2 upgrade point.
        if let Some(cutoff) = self.v2_upgrade_cutoff
            && seq > cutoff
        {
            return Err(DagError::DowngradeRejected);
        }
        // Parent must exist and must ALSO be legacy v1 (v1 can never descend from v2).
        let parent = self
            .nodes
            .get(&entry.tbs.previous)
            .ok_or(DagError::MissingParent(entry.tbs.previous))?;
        match parent.origin {
            NodeOrigin::LegacyV1 {
                sequence: parent_seq,
            } if parent_seq + 1 == seq => {}
            _ => return Err(DagError::DowngradeRejected),
        }

        let node = Self::verify_and_normalize_v1(entry, Some(self.workspace), accounts)?;
        for p in &node.parents {
            self.children.entry(*p).or_default().insert(hash);
        }
        self.legacy_sequences.insert(seq, hash);
        self.nodes.insert(hash, node);
        self.cache.clear();
        Ok(hash)
    }

    /// Inserts a native v2 DAG entry after verifying cryptographic authenticity,
    /// parent existence, metadata sender certificates, and role/invite bindings.
    pub fn insert_v2(
        &mut self,
        entry: &AuthorizationEntryV2,
        accounts: &impl Accounts,
    ) -> Result<Hash, DagError> {
        let hash = authorization_entry_hash_v2(entry);
        if self.nodes.contains_key(&hash) {
            return Err(DagError::DuplicateEntry(hash));
        }
        if entry.tbs.parents.is_empty()
            || entry.tbs.auth_parents.is_empty()
            || entry.tbs.parents.len() > MAX_DAG_PARENTS
            || entry.tbs.auth_parents.len() > MAX_DAG_PARENTS
        {
            return Err(DagError::TooManyParents);
        }
        if matches!(entry.tbs.operation, OperationV2::CreateWorkspace(_)) {
            return Err(DagError::InvalidCreation);
        }
        for p in &entry.tbs.parents {
            if !self.nodes.contains_key(p) {
                return Err(DagError::MissingParent(*p));
            }
        }
        for p in &entry.tbs.auth_parents {
            if !self.nodes.contains_key(p) {
                return Err(DagError::MissingParent(*p));
            }
        }
        // Every `auth_parent` must lie in the causal past of `parents`.
        let parents_ref = AuthorizationRefV2 {
            heads: entry.tbs.parents.clone(),
        };
        let parents_past = self.causal_past(&parents_ref)?;
        for ap in &entry.tbs.auth_parents {
            if !parents_past.contains(ap) {
                return Err(DagError::InvalidCreation);
            }
        }

        // If any parent is a legacy v1 entry, enforce the one-way upgrade
        // boundary: ONLY `ReplaceWorkspaceKeyV2(ProtocolUpgrade)` attaching to
        // the latest known legacy v1 sequence may bridge v1 -> v2.
        let has_legacy_parent = entry.tbs.parents.iter().any(|p| {
            matches!(
                self.nodes.get(p).map(|n| n.origin),
                Some(NodeOrigin::LegacyV1 { .. })
            )
        });
        if has_legacy_parent {
            let is_upgrade = matches!(
                &entry.tbs.operation,
                OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::ProtocolUpgrade,
                    ..
                })
            );
            let latest_legacy = self
                .legacy_sequences
                .last_key_value()
                .map(|(s, h)| (*s, *h));
            if !is_upgrade || latest_legacy.is_none_or(|(_, tip)| entry.tbs.parents != vec![tip]) {
                return Err(DagError::DowngradeRejected);
            }
        }

        let node = Self::verify_and_normalize_v2(entry, Some(self.workspace), accounts)?;

        // Update one-way v1->v2 upgrade ratchet cutoff and children map for both
        // `parents` and `auth_parents`.
        for p in &node.parents {
            if let Some(DagNode {
                origin: NodeOrigin::LegacyV1 { sequence },
                ..
            }) = self.nodes.get(p)
            {
                self.v2_upgrade_cutoff = Some(match self.v2_upgrade_cutoff {
                    Some(prev) => prev.max(*sequence),
                    None => *sequence,
                });
            }
            self.children.entry(*p).or_default().insert(hash);
        }
        for ap in &node.auth_parents {
            self.children.entry(*ap).or_default().insert(hash);
        }

        self.nodes.insert(hash, node);
        self.cache.clear();
        Ok(hash)
    }

    /// The workspace identifier.
    pub fn workspace(&self) -> Id {
        self.workspace
    }

    /// The root (`CreateWorkspace`) entry hash.
    pub fn root(&self) -> Hash {
        self.root
    }

    /// Whether the DAG contains at least one native v2 entry.
    pub fn has_v2_entries(&self) -> bool {
        self.nodes
            .values()
            .any(|n| matches!(n.origin, NodeOrigin::NativeV2))
    }

    /// Clears the cached frontier resolutions (MUST be called whenever any
    /// principal's `AccountLog` is updated so newly learned device revocations
    /// and home-server hints take effect immediately).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Returns ALL current maximal DAG heads (entries with no children), sorted
    /// canonically, without truncation.
    pub fn all_heads(&self) -> Vec<Hash> {
        let mut heads: Vec<Hash> = self
            .nodes
            .keys()
            .copied()
            .filter(|h| self.children.get(h).is_none_or(BTreeSet::is_empty))
            .collect();
        heads.sort();
        heads
    }

    /// Returns maximal DAG heads bounded to `MAX_FRONTIER_HEADS` for wire
    /// encoding inside `AuthorizationRefV2`.
    pub fn current_heads(&self) -> AuthorizationRefV2 {
        let mut heads = self.all_heads();
        heads.truncate(super::dag::MAX_FRONTIER_HEADS);
        AuthorizationRefV2 { heads }
    }

    /// Looks up a DAG node by hash.
    pub fn node(&self, hash: &Hash) -> Option<&DagNode> {
        self.nodes.get(hash)
    }

    /// Returns up to `limit` DAG entry hashes in topological (causal) order
    /// that are NOT in the causal past of `known_heads` (bounded causal backfill
    /// for `POST /_refmd/federation/v1/workspaces/:workspace/missing`).
    pub fn missing_from_known(&self, known_heads: &[Hash], limit: usize) -> Vec<Hash> {
        if limit == 0 {
            return Vec::new();
        }
        // Compute causal past of all known heads that exist in this DAG.
        let mut known_past: BTreeSet<Hash> = BTreeSet::new();
        let mut queue: VecDeque<Hash> = VecDeque::new();
        for &h in known_heads {
            if self.nodes.contains_key(&h) && known_past.insert(h) {
                queue.push_back(h);
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(node) = self.nodes.get(&cur) {
                for &p in node.parents.iter().chain(node.auth_parents.iter()) {
                    if self.nodes.contains_key(&p) && known_past.insert(p) {
                        queue.push_back(p);
                    }
                }
            }
        }

        // Collect all nodes not in known_past, then Kahn-sort them causally.
        let missing: BTreeSet<Hash> = self
            .nodes
            .keys()
            .copied()
            .filter(|h| !known_past.contains(h))
            .collect();
        if missing.is_empty() {
            return Vec::new();
        }

        let mut in_deg: BTreeMap<Hash, usize> = BTreeMap::new();
        let mut deps_out: BTreeMap<Hash, BTreeSet<Hash>> = BTreeMap::new();
        for &h in &missing {
            let mut deg = 0usize;
            if let Some(node) = self.nodes.get(&h) {
                let mut parents_seen: BTreeSet<Hash> = BTreeSet::new();
                for &p in node.parents.iter().chain(node.auth_parents.iter()) {
                    if missing.contains(&p) && parents_seen.insert(p) {
                        deg += 1;
                        deps_out.entry(p).or_default().insert(h);
                    }
                }
            }
            in_deg.insert(h, deg);
        }

        let mut ready: BTreeSet<Hash> = in_deg
            .iter()
            .filter_map(|(&h, &d)| (d == 0).then_some(h))
            .collect();
        let mut out = Vec::with_capacity(missing.len().min(limit));
        while let Some(cur) = ready.pop_first() {
            out.push(cur);
            if out.len() >= limit {
                break;
            }
            if let Some(kids) = deps_out.get(&cur) {
                for &k in kids {
                    if let Some(d) = in_deg.get_mut(&k) {
                        *d -= 1;
                        if *d == 0 {
                            ready.insert(k);
                        }
                    }
                }
            }
        }
        out
    }

    /// Maximum `author_account_sequence` authored by `account` on a non-revoked
    /// device within the causal past of `frontier`.
    pub fn max_account_sequence_in_past(
        &self,
        account: &Id,
        frontier: &AuthorizationRefV2,
        accounts: &impl Accounts,
    ) -> Result<u64, DagError> {
        let past = self.causal_past(frontier)?;
        let log = accounts.account_log(account);
        let mut max_seq = 0u64;
        for h in past {
            if let Some(node) = self.nodes.get(&h)
                && node.author_account == *account
                && log.is_none_or(|l| l.device_revoked_at(&node.author_certificate).is_none())
            {
                max_seq = max_seq.max(node.author_account_sequence);
            }
        }
        Ok(max_seq)
    }

    /// Number of stored DAG nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// All share link IDs ever declared in this workspace DAG (used for
    /// thorough local secret cleanup when forgetting a workspace).
    pub fn known_links(&self) -> BTreeSet<Id> {
        self.nodes
            .values()
            .filter_map(|node| match &node.operation {
                NormalizedOp::CreateShareLink { link, .. } => Some(*link),
                _ => None,
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns whether `ancestor` is a causal ancestor of (or equal to) `descendant`.
    pub fn is_ancestor(&self, ancestor: Hash, descendant: Hash) -> bool {
        if ancestor == descendant {
            return self.nodes.contains_key(&ancestor);
        }
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(descendant);
        visited.insert(descendant);
        while let Some(cur) = queue.pop_front() {
            if let Some(node) = self.nodes.get(&cur) {
                for &p in node.parents.iter().chain(node.auth_parents.iter()) {
                    if p == ancestor {
                        return true;
                    }
                    if visited.insert(p) {
                        queue.push_back(p);
                    }
                }
            }
        }
        false
    }

    /// Returns whether `ancestor` is in the causal past of any head in `frontier`.
    pub fn is_in_frontier_past(&self, ancestor: Hash, frontier: &AuthorizationRefV2) -> bool {
        frontier
            .heads
            .iter()
            .any(|&head| self.is_ancestor(ancestor, head))
    }

    /// Computes the set of all nodes in the causal past of `frontier`.
    pub fn causal_past(&self, frontier: &AuthorizationRefV2) -> Result<BTreeSet<Hash>, DagError> {
        let mut past = BTreeSet::new();
        let mut queue = VecDeque::new();
        for &head in &frontier.heads {
            if !self.nodes.contains_key(&head) {
                return Err(DagError::UnknownFrontierHead(head));
            }
            if past.insert(head) {
                queue.push_back(head);
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(node) = self.nodes.get(&cur) {
                for &p in node.parents.iter().chain(node.auth_parents.iter()) {
                    if past.insert(p) {
                        queue.push_back(p);
                    }
                }
            }
        }
        Ok(past)
    }

    /// Resolves `frontier` without mutating the internal LRU cache (reusing any
    /// already-cached entry).
    pub(crate) fn resolve_readonly(
        &self,
        frontier: &AuthorizationRefV2,
        accounts: &impl Accounts,
    ) -> Result<ResolvedWorkspaceState, DagError> {
        let key = frontier.frontier_hash();
        if let Some(cached) = self.cache.get(&key) {
            return Ok(cached.clone());
        }
        self.resolve_uncached(frontier, accounts)
    }

    /// Resolves the deterministic workspace state at `frontier` (cached by
    /// `frontier_hash`).
    pub fn resolve(
        &mut self,
        frontier: &AuthorizationRefV2,
        accounts: &impl Accounts,
    ) -> Result<ResolvedWorkspaceState, DagError> {
        let key = frontier.frontier_hash();
        if let Some(cached) = self.cache.get(&key) {
            return Ok(cached.clone());
        }
        let state = self.resolve_uncached(frontier, accounts)?;
        if self.cache.len() >= MAX_STATE_CACHE_ENTRIES
            && let Some(first_key) = self.cache.keys().next().copied()
        {
            self.cache.remove(&first_key);
        }
        self.cache.insert(key, state.clone());
        Ok(state)
    }

    /// Resolves the latest state across ALL current DAG heads (never silently
    /// truncating heads, preventing 16-leaf censorship/rollback attacks).
    pub fn resolve_current(
        &mut self,
        accounts: &impl Accounts,
    ) -> Result<ResolvedWorkspaceState, DagError> {
        let heads = AuthorizationRefV2 {
            heads: self.all_heads(),
        };
        self.resolve(&heads, accounts)
    }

    /// Detects A4 silent-eclipse / stale-branch edits: returns `true` when
    /// `incoming_frontier` fails to causally include a locally accepted
    /// `RemoveMember` or `ReplaceWorkspaceKey(DeviceRevoked)` entry.
    pub fn is_stale_branch_change(
        &mut self,
        incoming_frontier: &AuthorizationRefV2,
        accounts: &impl Accounts,
    ) -> Result<bool, DagError> {
        let current = self.resolve_current(accounts)?;
        let incoming_past = self.causal_past(incoming_frontier)?;
        for &removal in &current.accepted_removals {
            if !incoming_past.contains(&removal) {
                return Ok(true);
            }
        }
        for &rot_hash in &current.accepted_key_rotations {
            if let Some(node) = self.nodes.get(&rot_hash)
                && matches!(
                    node.operation,
                    NormalizedOp::ReplaceWorkspaceKey {
                        reason: KeyReplacementReasonV2::DeviceRevoked,
                        ..
                    }
                )
                && !incoming_past.contains(&rot_hash)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ---- Two-Pass Dynamic Power-Tier State Resolution ----

    fn resolve_uncached(
        &self,
        frontier: &AuthorizationRefV2,
        accounts: &impl Accounts,
    ) -> Result<ResolvedWorkspaceState, DagError> {
        let past = self.causal_past(frontier)?;
        let root_node = self
            .nodes
            .get(&self.root)
            .ok_or(DagError::InvalidCreation)?;
        let NormalizedOp::CreateWorkspace {
            owner_fingerprint,
            roles: init_roles,
            trash_retention_days,
            history_retention_days,
            private_settings: init_private_settings,
            key_id: root_key_id,
            is_legacy_key: root_is_legacy,
        } = &root_node.operation
        else {
            return Err(DagError::InvalidCreation);
        };

        // Precompute full ancestor closure within `past` for O(1) reachability checks.
        let ancestors = self.compute_ancestors(&past);

        // Pre-filter: deterministically exclude entries signed by a revoked
        // device that are concurrent with (not causal ancestors of) an entry
        // referencing `author_account_sequence >= revoked_at`.
        let excluded_revoked = self.revoked_device_excluded_nodes(&past, &ancestors, accounts);

        let mut members = BTreeMap::new();
        members.insert(
            root_node.author_account,
            ResolvedMember {
                account: root_node.author_account,
                fingerprint: *owner_fingerprint,
                role: Id::OWNER_ROLE,
                home_server: accounts
                    .account_log(&root_node.author_account)
                    .and_then(|l| l.home_server().map(str::to_owned)),
                seniority: 0,
            },
        );
        let mut roles = BTreeMap::new();
        let mut role_names = BTreeMap::new();
        for (role_id, perms, name) in init_roles {
            if *role_id != Id::OWNER_ROLE {
                roles.insert(*role_id, *perms);
                role_names.insert(*role_id, name.clone());
            }
        }
        let mut workspace_keys = BTreeMap::new();
        workspace_keys.insert(
            *root_key_id,
            AcceptedWorkspaceKey {
                key_id: *root_key_id,
                entry_hash: self.root,
                key_parents: Vec::new(),
                is_legacy_v1: *root_is_legacy,
            },
        );

        let mut state = ResolvedWorkspaceState {
            workspace: self.workspace,
            creator: root_node.author_account,
            frontier: frontier.clone(),
            deleted: false,
            members,
            roles,
            role_names,
            links: BTreeMap::new(),
            trash_retention_days: *trash_retention_days,
            history_retention_days: *history_retention_days,
            private_settings: init_private_settings.clone(),
            workspace_keys,
            active_workspace_keys: BTreeSet::new(),
            accepted_removals: BTreeSet::new(),
            accepted_key_rotations: BTreeSet::new(),
            covered_device_revocations: BTreeMap::new(),
            needs_key_replacement: false,
            audit_keys: BTreeMap::new(),
            active_audit_keys: BTreeSet::new(),
            audit_pending: false,
            accepted_entries: BTreeSet::from([self.root]),
            consumed_invites: BTreeSet::new(),
            // The workspace's root key was minted at `root_node.author_account_sequence`,
            // so any device of the creator already revoked at or before that sequence
            // never held this workspace's key.
            rotation_covered_accounts: BTreeMap::from([(
                self.root,
                BTreeMap::from([(root_node.author_account, root_node.author_account_sequence)]),
            )]),
        };

        let mut seniority_counter: u64 = 1;
        let mut role_writers: BTreeMap<Id, SlotWriter> = BTreeMap::new();
        let mut member_role_writers: BTreeMap<Id, SlotWriter> = BTreeMap::new();
        let mut settings_writer: Option<SlotWriter> = None;
        let mut link_writers: BTreeMap<Id, SlotWriter> = BTreeMap::new();
        let mut seen_audit_pks: Vec<KemPublicKey> = Vec::new();
        let mut audit_removal_nodes: BTreeSet<Hash> = BTreeSet::new();

        // Pass 1: Power Events (dynamic power-tier Kahn sort, NEVER by depth).
        let power_nodes: BTreeSet<Hash> = past
            .iter()
            .copied()
            .filter(|h| {
                *h != self.root
                    && !excluded_revoked.contains(h)
                    && self
                        .nodes
                        .get(h)
                        .is_some_and(|n| n.operation.is_power_event())
            })
            .collect();

        self.run_pass(
            &power_nodes,
            &ancestors,
            accounts,
            &mut state,
            &mut seniority_counter,
            &mut role_writers,
            &mut member_role_writers,
            &mut settings_writer,
            &mut link_writers,
            &mut seen_audit_pks,
            &mut audit_removal_nodes,
        );

        // Pass 2: Operational Events (ShareLinks, WorkspaceKeys, AuditKeys, Settings).
        let op_nodes: BTreeSet<Hash> = past
            .iter()
            .copied()
            .filter(|h| {
                *h != self.root
                    && !excluded_revoked.contains(h)
                    && self
                        .nodes
                        .get(h)
                        .is_some_and(|n| !n.operation.is_power_event())
            })
            .collect();

        self.run_pass(
            &op_nodes,
            &ancestors,
            accounts,
            &mut state,
            &mut seniority_counter,
            &mut role_writers,
            &mut member_role_writers,
            &mut settings_writer,
            &mut link_writers,
            &mut seen_audit_pks,
            &mut audit_removal_nodes,
        );

        // Compute maximal active workspace keys (antichain over key_parents / entry ancestry).
        let mut superseded_wk = BTreeSet::new();
        for key in state.workspace_keys.values() {
            for p in &key.key_parents {
                superseded_wk.insert(*p);
            }
        }
        state.active_workspace_keys = state
            .workspace_keys
            .keys()
            .copied()
            .filter(|id| !superseded_wk.contains(id))
            .collect();

        // Universal single-dominating-key invariant (C5):
        // needs_key_replacement == false IFF |active_workspace_keys| == 1 AND
        // that unique key's entry causally dominates ALL accepted RemoveMember
        // entries AND causally dominates a key rotation covering every active
        // member's latest device revocation.
        state.needs_key_replacement =
            if state.active_workspace_keys.len() != 1 {
                needs_key_replacement_decision(state.active_workspace_keys.len(), false, false)
            } else {
                let only_key_id = *state.active_workspace_keys.iter().next().unwrap();
                let only_entry = state.workspace_keys[&only_key_id].entry_hash;
                let only_anc = ancestors.get(&only_entry);
                let all_removals_dominated = state
                    .accepted_removals
                    .iter()
                    .all(|rem| *rem == only_entry || only_anc.is_some_and(|set| set.contains(rem)));
                let all_revocations_covered =
                    state.members.keys().all(|acct| {
                        let latest_rev = accounts
                            .account_log(acct)
                            .and_then(AccountLog::latest_revocation_sequence);
                        match latest_rev {
                            None => true,
                            Some(rev_seq) => state.rotation_covered_accounts.iter().any(
                                |(&rot_entry, cov_map)| {
                                    let rot_dominated = rot_entry == only_entry
                                        || only_anc.is_some_and(|set| set.contains(&rot_entry));
                                    rot_dominated
                                        && cov_map.get(acct).is_some_and(|&cov| cov >= rev_seq)
                                },
                            ),
                        }
                    });
                needs_key_replacement_decision(
                    state.active_workspace_keys.len(),
                    all_removals_dominated,
                    all_revocations_covered,
                )
            };

        // Compute maximal active audit keys and universal audit dominance.
        let mut superseded_ak = BTreeSet::new();
        for key in state.audit_keys.values() {
            for p in &key.key_parents {
                superseded_ak.insert(*p);
            }
        }
        state.active_audit_keys = state
            .audit_keys
            .keys()
            .copied()
            .filter(|id| !superseded_ak.contains(id))
            .collect();
        state.audit_pending = if state.active_audit_keys.is_empty() {
            false
        } else if state.active_audit_keys.len() > 1 {
            true
        } else {
            let only_ak_id = *state.active_audit_keys.iter().next().unwrap();
            let only_ak_entry = state.audit_keys[&only_ak_id].entry_hash;
            let only_anc = ancestors.get(&only_ak_entry);
            !audit_removal_nodes
                .iter()
                .all(|rem| *rem == only_ak_entry || only_anc.is_some_and(|s| s.contains(rem)))
        };

        Ok(state)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_pass(
        &self,
        pass_nodes: &BTreeSet<Hash>,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
        state: &mut ResolvedWorkspaceState,
        seniority_counter: &mut u64,
        role_writers: &mut BTreeMap<Id, SlotWriter>,
        member_role_writers: &mut BTreeMap<Id, SlotWriter>,
        settings_writer: &mut Option<SlotWriter>,
        link_writers: &mut BTreeMap<Id, SlotWriter>,
        seen_audit_pks: &mut Vec<KemPublicKey>,
        audit_removal_nodes: &mut BTreeSet<Hash>,
    ) {
        // Build induced dependencies restricted to `pass_nodes` so unrelated
        // operational events can never block higher-tier power events.
        let mut in_degree: BTreeMap<Hash, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<Hash, Vec<Hash>> = BTreeMap::new();

        for &h in pass_nodes {
            let mut deg = 0usize;
            if let Some(anc_set) = ancestors.get(&h) {
                for &a in anc_set {
                    if pass_nodes.contains(&a) {
                        deg += 1;
                        dependents.entry(a).or_default().push(h);
                    }
                }
            }
            in_degree.insert(h, deg);
        }

        let mut ready: BTreeSet<Hash> = in_degree
            .iter()
            .filter_map(|(&h, &deg)| (deg == 0).then_some(h))
            .collect();

        while !ready.is_empty() {
            // Dynamic power-tier selection against the CURRENT resolved state.
            let next = ready
                .iter()
                .copied()
                .max_by_key(|h| self.node_priority_key(*h, state, accounts))
                .expect("ready is non-empty");
            ready.remove(&next);

            self.try_apply_node(
                next,
                ancestors,
                accounts,
                state,
                seniority_counter,
                role_writers,
                member_role_writers,
                settings_writer,
                link_writers,
                seen_audit_pks,
                audit_removal_nodes,
            );

            if let Some(deps) = dependents.get(&next) {
                for &dep in deps {
                    if let Some(deg) = in_degree.get_mut(&dep) {
                        *deg -= 1;
                        if *deg == 0 {
                            ready.insert(dep);
                        }
                    }
                }
            }
        }
    }

    /// Computes dynamic priority key:
    /// `(PowerTier, intra_tier_op_priority, Reverse(seniority), Reverse(entry_hash))`
    fn node_priority_key(
        &self,
        hash: Hash,
        state: &ResolvedWorkspaceState,
        accounts: &impl Accounts,
    ) -> (PowerTier, u8, Reverse<u64>, Reverse<Hash>) {
        let node = &self.nodes[&hash];
        let tier = self.author_power_tier(node, state, accounts);
        let priority_account = match &node.operation {
            NormalizedOp::AcceptInvite {
                inviter_account, ..
            } => inviter_account,
            _ => &node.author_account,
        };
        let seniority = state
            .members
            .get(priority_account)
            .map_or(u64::MAX, |m| m.seniority);
        (
            tier,
            node.operation.intra_tier_priority(),
            Reverse(seniority),
            Reverse(hash),
        )
    }

    fn author_power_tier(
        &self,
        node: &DagNode,
        state: &ResolvedWorkspaceState,
        accounts: &impl Accounts,
    ) -> PowerTier {
        let (account, cert_hash, account_seq) = match &node.operation {
            NormalizedOp::AcceptInvite {
                inviter_account,
                inviter_certificate,
                inviter_account_sequence,
                ..
            } => (
                inviter_account,
                inviter_certificate,
                *inviter_account_sequence,
            ),
            _ => (
                &node.author_account,
                &node.author_certificate,
                node.author_account_sequence,
            ),
        };
        let Some(log) = accounts.account_log(account) else {
            return compute_power_tier(false, false, false, Permissions::NONE);
        };
        let Some(cert) = log.certificate_at(cert_hash, account_seq) else {
            return compute_power_tier(false, false, false, Permissions::NONE);
        };
        let Some(perms) = state.effective_permissions(account, &cert.kind) else {
            return compute_power_tier(false, false, false, Permissions::NONE);
        };
        let is_owner = state.is_owner(account, &cert.kind);
        compute_power_tier(true, is_owner, *account == state.creator, perms)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_apply_node(
        &self,
        hash: Hash,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
        state: &mut ResolvedWorkspaceState,
        seniority_counter: &mut u64,
        role_writers: &mut BTreeMap<Id, SlotWriter>,
        member_role_writers: &mut BTreeMap<Id, SlotWriter>,
        settings_writer: &mut Option<SlotWriter>,
        link_writers: &mut BTreeMap<Id, SlotWriter>,
        seen_audit_pks: &mut Vec<KemPublicKey>,
        audit_removal_nodes: &mut BTreeSet<Hash>,
    ) {
        if state.deleted {
            return;
        }
        let node = &self.nodes[&hash];

        // Causal-ancestor monotonic `author_account_sequence` check across ALL
        // non-revoked same-account ancestors in `ancestors[hash]` (covering both
        // Pass 1 and Pass 2 ancestors so a Pass 1 child cannot regress past a
        // Pass 2 ancestor's sequence).
        if let Some(anc_set) = ancestors.get(&hash) {
            for &anc in anc_set {
                if let Some(anc_node) = self.nodes.get(&anc)
                    && anc_node.author_account == node.author_account
                    && accounts
                        .account_log(&anc_node.author_account)
                        .is_some_and(|l| {
                            l.device_revoked_at(&anc_node.author_certificate).is_none()
                        })
                    && node.author_account_sequence < anc_node.author_account_sequence
                {
                    return;
                }
            }
        }

        // Special case: `AcceptInvite` is authored by the invitee (not yet a
        // member), authorized by the inviter's signed `FederatedInvite`.
        if let NormalizedOp::AcceptInvite {
            invite_hash,
            inviter_account,
            inviter_certificate,
            inviter_account_sequence,
            inviter_authorization,
            invitee_account,
            invitee_fingerprint,
            invitee_home_server,
            role,
        } = &node.operation
        {
            if node.author_account != *invitee_account
                || state.members.contains_key(invitee_account)
                || state.consumed_invites.contains(invite_hash)
            {
                return;
            }
            // Inviter's cited authorization frontier must lie in the causal past
            // of this AcceptInvite entry.
            let Some(anc_set) = ancestors.get(&hash) else {
                return;
            };
            if !inviter_authorization
                .heads
                .iter()
                .all(|h| anc_set.contains(h))
            {
                return;
            }
            // Enforce inviter `account_sequence` monotonicity against non-revoked
            // causal ancestors of this entry.
            for &anc in anc_set {
                if let Some(anc_node) = self.nodes.get(&anc)
                    && anc_node.author_account == *inviter_account
                    && accounts.account_log(inviter_account).is_some_and(|l| {
                        l.device_revoked_at(&anc_node.author_certificate).is_none()
                    })
                    && *inviter_account_sequence < anc_node.author_account_sequence
                {
                    return;
                }
            }
            let Some(inviter_log) = accounts.account_log(inviter_account) else {
                return;
            };
            let Some(inviter_cert) =
                inviter_log.certificate_at(inviter_certificate, *inviter_account_sequence)
            else {
                return;
            };
            let Some(inviter_member) = state.members.get(inviter_account) else {
                return;
            };
            if inviter_member.fingerprint != inviter_log.fingerprint() {
                return;
            }
            let Some(inviter_perms) =
                state.effective_permissions(inviter_account, &inviter_cert.kind)
            else {
                return;
            };
            let inviter_owner = state.is_owner(inviter_account, &inviter_cert.kind);
            if !inviter_perms.contains(Permission::ManageMembers) {
                return;
            }
            if !can_assign_role(state, inviter_owner, inviter_perms, *role) {
                return;
            }
            let inviter_tier = if inviter_owner && *inviter_account == state.creator {
                PowerTier {
                    rank: 4,
                    perm_count: 16,
                }
            } else if inviter_owner {
                PowerTier {
                    rank: 3,
                    perm_count: 16,
                }
            } else {
                PowerTier {
                    rank: 2,
                    perm_count: inviter_perms.bits().count_ones() as u8,
                }
            };
            let seniority = *seniority_counter;
            *seniority_counter += 1;
            state.members.insert(
                *invitee_account,
                ResolvedMember {
                    account: *invitee_account,
                    fingerprint: *invitee_fingerprint,
                    role: *role,
                    home_server: invitee_home_server.clone(),
                    seniority,
                },
            );
            state.consumed_invites.insert(*invite_hash);
            member_role_writers.insert(
                *invitee_account,
                SlotWriter {
                    entry: hash,
                    tier: inviter_tier,
                },
            );
            state.accepted_entries.insert(hash);
            return;
        }

        // Standard member-authored operations.
        let Some(author_log) = accounts.account_log(&node.author_account) else {
            return;
        };
        let Some(author_cert) =
            author_log.certificate_at(&node.author_certificate, node.author_account_sequence)
        else {
            return;
        };
        let Some(author_member) = state.members.get(&node.author_account) else {
            return;
        };
        if author_member.fingerprint != author_log.fingerprint() {
            return;
        }
        let Some(perms) = state.effective_permissions(&node.author_account, &author_cert.kind)
        else {
            return;
        };
        let is_owner = state.is_owner(&node.author_account, &author_cert.kind);
        let full_device = matches!(author_cert.kind, DeviceKind::Full);
        let tier = self.author_power_tier(node, state, accounts);
        let my_ancestors = ancestors.get(&hash);

        let lww_allowed = |prev: Option<&SlotWriter>| -> bool {
            let causal =
                prev.is_some_and(|w| my_ancestors.is_some_and(|set| set.contains(&w.entry)));
            lww_slot_allowed(prev.map(|w| w.tier), tier, causal)
        };

        let accepted = match &node.operation {
            NormalizedOp::CreateWorkspace { .. } | NormalizedOp::AcceptInvite { .. } => false,

            NormalizedOp::AddMember {
                account,
                identity_fingerprint,
                role,
                home_server,
            } => {
                if !perms.contains(Permission::ManageMembers)
                    || state.members.contains_key(account)
                    || !can_assign_role(state, is_owner, perms, *role)
                {
                    false
                } else {
                    let seniority = *seniority_counter;
                    *seniority_counter += 1;
                    state.members.insert(
                        *account,
                        ResolvedMember {
                            account: *account,
                            fingerprint: *identity_fingerprint,
                            role: *role,
                            home_server: home_server.clone(),
                            seniority,
                        },
                    );
                    member_role_writers.insert(*account, SlotWriter { entry: hash, tier });
                    true
                }
            }

            NormalizedOp::ChangeMemberRole { account, role } => {
                if !perms.contains(Permission::ManageMembers)
                    || !lww_allowed(member_role_writers.get(account))
                    || !can_act_on_member(state, is_owner, perms, *account)
                    || !can_assign_role(state, is_owner, perms, *role)
                {
                    false
                } else {
                    let Some(existing) = state.members.get(account).cloned() else {
                        return;
                    };
                    // Rule 6: cannot demote the last owner.
                    if !preserves_workspace_owner(
                        existing.role == Id::OWNER_ROLE,
                        *role == Id::OWNER_ROLE,
                        owner_count(state),
                    ) {
                        false
                    } else {
                        let had_audit = role_has_audit(state, existing.role);
                        let keeps_audit = role_has_audit(state, *role);
                        if had_audit && !keeps_audit {
                            audit_removal_nodes.insert(hash);
                        }
                        let old_perms = state.role_permissions(existing.role);
                        let new_perms = state.role_permissions(*role);
                        let gained_admin_tier = (!old_perms.contains(Permission::ManageMembers)
                            && !old_perms.contains(Permission::ManageRoles))
                            && (new_perms.contains(Permission::ManageMembers)
                                || new_perms.contains(Permission::ManageRoles));
                        if let Some(m) = state.members.get_mut(account) {
                            m.role = *role;
                            if (*role == Id::OWNER_ROLE && existing.role != Id::OWNER_ROLE)
                                || gained_admin_tier
                            {
                                m.seniority = *seniority_counter;
                                *seniority_counter += 1;
                            }
                        }
                        member_role_writers.insert(*account, SlotWriter { entry: hash, tier });
                        true
                    }
                }
            }

            NormalizedOp::RemoveMember { account } => {
                let self_remove = *account == node.author_account;
                let allowed = self_remove
                    || (perms.contains(Permission::ManageMembers)
                        && can_act_on_member(state, is_owner, perms, *account));
                if !allowed || !state.members.contains_key(account) {
                    false
                } else {
                    let target = &state.members[account];
                    // Rule 6: cannot remove the last owner.
                    if !preserves_workspace_owner(
                        target.role == Id::OWNER_ROLE,
                        false,
                        owner_count(state),
                    ) {
                        false
                    } else {
                        if role_has_audit(state, target.role) {
                            audit_removal_nodes.insert(hash);
                        }
                        state.members.remove(account);
                        state.accepted_removals.insert(hash);
                        true
                    }
                }
            }

            NormalizedOp::DefineRole {
                role,
                permissions,
                name,
            } => {
                if !perms.contains(Permission::ManageRoles)
                    || *role == Id::OWNER_ROLE
                    || state.roles.contains_key(role)
                    || !perms.includes(*permissions)
                {
                    false
                } else {
                    state.roles.insert(*role, *permissions);
                    state.role_names.insert(*role, name.clone());
                    role_writers.insert(*role, SlotWriter { entry: hash, tier });
                    true
                }
            }

            NormalizedOp::ChangeRole {
                role,
                permissions,
                name,
            } => {
                if !lww_allowed(role_writers.get(role)) {
                    false
                } else if let Some(&current) = state.roles.get(role) {
                    if !can_change_role_decision(perms, current, *permissions) {
                        false
                    } else {
                        if current.contains(Permission::ViewAudit)
                            && !permissions.contains(Permission::ViewAudit)
                            && state.members.values().any(|m| m.role == *role)
                        {
                            audit_removal_nodes.insert(hash);
                        }
                        state.roles.insert(*role, *permissions);
                        state.role_names.insert(*role, name.clone());
                        role_writers.insert(*role, SlotWriter { entry: hash, tier });
                        true
                    }
                } else {
                    false
                }
            }

            NormalizedOp::DeleteRole { role } => {
                if !perms.contains(Permission::ManageRoles) || !lww_allowed(role_writers.get(role))
                {
                    false
                } else if let Some(&current) = state.roles.get(role) {
                    let in_use = state.members.values().any(|m| m.role == *role);
                    if in_use || !perms.includes(current) {
                        false
                    } else {
                        state.roles.remove(role);
                        state.role_names.remove(role);
                        role_writers.remove(role);
                        true
                    }
                } else {
                    false
                }
            }

            NormalizedOp::CreateShareLink {
                link,
                resource,
                level,
                expires,
                guest_limit,
                grant_key,
                access_token,
                invitee_name,
            } => {
                let needed = share_level_permissions(*level);
                if !perms.includes(needed) || state.links.contains_key(link) {
                    false
                } else {
                    state.links.insert(
                        *link,
                        ResolvedShareLink {
                            link: *link,
                            resource: *resource,
                            level: *level,
                            creator: node.author_account,
                            expires: *expires,
                            guest_limit: *guest_limit,
                            grant_key: grant_key.clone(),
                            access_token: *access_token,
                            invitee_name: invitee_name.clone(),
                            revoked_by: None,
                        },
                    );
                    link_writers.insert(*link, SlotWriter { entry: hash, tier });
                    true
                }
            }

            NormalizedOp::ChangeShareLink {
                link,
                expires,
                guest_limit,
            } => {
                if !lww_allowed(link_writers.get(link)) {
                    false
                } else if let Some(existing) = state.links.get_mut(link) {
                    let can_manage = perms.contains(Permission::ManageSharing)
                        || (existing.creator == node.author_account
                            && perms.contains(Permission::Share));
                    if existing.revoked_by.is_some() || !can_manage {
                        false
                    } else {
                        existing.expires = *expires;
                        existing.guest_limit = *guest_limit;
                        link_writers.insert(*link, SlotWriter { entry: hash, tier });
                        true
                    }
                } else {
                    false
                }
            }

            NormalizedOp::RevokeShareLink { link } => {
                if let Some(existing) = state.links.get_mut(link) {
                    let expired = existing.expires.is_some_and(|exp| node.created >= exp);
                    let can_manage = expired
                        || perms.contains(Permission::ManageSharing)
                        || (existing.creator == node.author_account
                            && perms.contains(Permission::Share));
                    if existing.revoked_by.is_some() || !can_manage {
                        false
                    } else {
                        existing.revoked_by = Some(hash);
                        true
                    }
                } else {
                    false
                }
            }

            NormalizedOp::ReplaceWorkspaceKey {
                reason,
                key_id,
                key_parents,
                covered_accounts,
                is_legacy_key,
            } => {
                // Reject duplicate key_id (prevents cycle / overwrite attacks).
                if !full_device || state.workspace_keys.contains_key(key_id) {
                    false
                } else {
                    // For legacy v1 entries (linear epoch chain), automatically
                    // link `key_parents` to all currently maximal legacy keys so
                    // v1 epochs supersede their predecessor cleanly.
                    let effective_key_parents: Vec<Hash> =
                        if *is_legacy_key && key_parents.is_empty() {
                            let mut sup = BTreeSet::new();
                            for wk in state.workspace_keys.values() {
                                for p in &wk.key_parents {
                                    sup.insert(*p);
                                }
                            }
                            state
                                .workspace_keys
                                .values()
                                .filter(|wk| wk.is_legacy_v1 && !sup.contains(&wk.key_id))
                                .map(|wk| wk.key_id)
                                .collect()
                        } else {
                            key_parents.clone()
                        };

                    // Every parent key must exist AND its entry must lie in the
                    // causal past of this rotation entry.
                    let parents_valid = effective_key_parents.iter().all(|p| {
                        state.workspace_keys.get(p).is_some_and(|wk| {
                            ancestors
                                .get(&hash)
                                .is_some_and(|anc| anc.contains(&wk.entry_hash))
                        })
                    });

                    // Validate every `covered_accounts` entry against known
                    // verified account logs (blocking forged `u64::MAX` values).
                    let covered_valid = covered_accounts.iter().all(|c| {
                        accounts
                            .account_log(&c.account)
                            .is_some_and(|log| c.sequence <= log.sequence())
                    });

                    // Compute currently maximal workspace keys to check whether
                    // removals are already dominated or v2 already exists.
                    let current_sup: BTreeSet<Hash> = state
                        .workspace_keys
                        .values()
                        .flat_map(|wk| wk.key_parents.iter().copied())
                        .collect();
                    let current_active_entries: Vec<Hash> = state
                        .workspace_keys
                        .values()
                        .filter(|wk| !current_sup.contains(&wk.key_id))
                        .map(|wk| wk.entry_hash)
                        .collect();

                    let reason_ok = match reason {
                        KeyReplacementReasonV2::Manual => perms.contains(Permission::ManageMembers),
                        KeyReplacementReasonV2::MemberRemoved => {
                            // Allowed only when an accepted removal is not yet
                            // universally dominated by a unique active key.
                            !state.accepted_removals.is_empty()
                                && (current_active_entries.len() != 1
                                    || state.accepted_removals.iter().any(|rem| {
                                        let active_e = current_active_entries[0];
                                        *rem != active_e
                                            && !ancestors
                                                .get(&active_e)
                                                .is_some_and(|anc| anc.contains(rem))
                                    }))
                        }
                        KeyReplacementReasonV2::DeviceRevoked => {
                            let covered_prev = state
                                .covered_device_revocations
                                .get(&node.author_account)
                                .copied()
                                .unwrap_or(0);
                            author_log
                                .revoked_device_between(covered_prev, node.author_account_sequence)
                                || covered_accounts.iter().any(|c| {
                                    accounts.account_log(&c.account).is_some_and(|log| {
                                        let prev = state
                                            .covered_device_revocations
                                            .get(&c.account)
                                            .copied()
                                            .unwrap_or(0);
                                        c.sequence <= log.sequence()
                                            && log.revoked_device_between(prev, c.sequence)
                                    })
                                })
                        }
                        KeyReplacementReasonV2::ProtocolUpgrade => {
                            // Allowed ONCE when upgrading from legacy v1 keys
                            // into native v2 (no native v2 key accepted yet) and
                            // chaining all active legacy v1 key(s).
                            let has_native_v2 =
                                state.workspace_keys.values().any(|wk| !wk.is_legacy_v1);
                            let active_legacy: BTreeSet<Hash> = state
                                .workspace_keys
                                .values()
                                .filter(|wk| wk.is_legacy_v1 && !current_sup.contains(&wk.key_id))
                                .map(|wk| wk.key_id)
                                .collect();
                            let provided: BTreeSet<Hash> =
                                effective_key_parents.iter().copied().collect();
                            !has_native_v2 && !active_legacy.is_empty() && provided == active_legacy
                        }
                    };
                    if parents_valid && covered_valid && reason_ok {
                        state.workspace_keys.insert(
                            *key_id,
                            AcceptedWorkspaceKey {
                                key_id: *key_id,
                                entry_hash: hash,
                                key_parents: effective_key_parents,
                                is_legacy_v1: *is_legacy_key,
                            },
                        );
                        state.accepted_key_rotations.insert(hash);
                        let mut this_rot_covered = BTreeMap::new();
                        if matches!(reason, KeyReplacementReasonV2::DeviceRevoked) {
                            if role_has_audit(state, author_member.role) {
                                audit_removal_nodes.insert(hash);
                            }
                            let entry_cov = state
                                .covered_device_revocations
                                .entry(node.author_account)
                                .or_insert(0);
                            *entry_cov = (*entry_cov).max(node.author_account_sequence);
                            this_rot_covered
                                .insert(node.author_account, node.author_account_sequence);
                        }
                        for cov in covered_accounts {
                            if let Some(member) = state.members.get(&cov.account) {
                                let prev_cov = state
                                    .covered_device_revocations
                                    .get(&cov.account)
                                    .copied()
                                    .unwrap_or(0);
                                let covers_revocation =
                                    matches!(reason, KeyReplacementReasonV2::DeviceRevoked)
                                        || accounts.account_log(&cov.account).is_some_and(|log| {
                                            log.revoked_device_between(prev_cov, cov.sequence)
                                        });
                                if covers_revocation && role_has_audit(state, member.role) {
                                    audit_removal_nodes.insert(hash);
                                }
                                let entry_cov = state
                                    .covered_device_revocations
                                    .entry(cov.account)
                                    .or_insert(0);
                                *entry_cov = (*entry_cov).max(cov.sequence);
                                let per_rot = this_rot_covered.entry(cov.account).or_insert(0);
                                *per_rot = (*per_rot).max(cov.sequence);
                            }
                        }
                        if !this_rot_covered.is_empty() {
                            state
                                .rotation_covered_accounts
                                .insert(hash, this_rot_covered);
                        }
                        true
                    } else {
                        false
                    }
                }
            }

            NormalizedOp::SetAuditKey {
                key_id,
                key_parents,
                key,
            } => {
                // Auto-chain legacy v1 SetAuditKey entries to active audit keys.
                let effective_parents: Vec<Hash> =
                    if matches!(node.origin, NodeOrigin::LegacyV1 { .. }) && key_parents.is_empty()
                    {
                        let sup: BTreeSet<Hash> = state
                            .audit_keys
                            .values()
                            .flat_map(|ak| ak.key_parents.iter().copied())
                            .collect();
                        state
                            .audit_keys
                            .keys()
                            .copied()
                            .filter(|id| !sup.contains(id))
                            .collect()
                    } else {
                        key_parents.clone()
                    };
                // Reject duplicate audit_key_id, non-causal parents, OR replay of
                // any previously seen KEM public key.
                let parents_valid = effective_parents.iter().all(|p| {
                    state.audit_keys.get(p).is_some_and(|ak| {
                        ancestors
                            .get(&hash)
                            .is_some_and(|anc| anc.contains(&ak.entry_hash))
                    })
                });
                let pk_reused = seen_audit_pks.iter().any(|existing| existing == key);
                if !full_device
                    || !perms.contains(Permission::ViewAudit)
                    || state.audit_keys.contains_key(key_id)
                    || !parents_valid
                    || pk_reused
                {
                    false
                } else {
                    seen_audit_pks.push(key.clone());
                    state.audit_keys.insert(
                        *key_id,
                        AcceptedAuditKey {
                            key_id: *key_id,
                            entry_hash: hash,
                            key: key.clone(),
                            key_parents: effective_parents,
                        },
                    );
                    true
                }
            }

            NormalizedOp::ChangeSettings {
                trash_retention_days,
                history_retention_days,
                private_settings,
            } => {
                if !perms.contains(Permission::ManageWorkspace)
                    || !lww_allowed(settings_writer.as_ref())
                {
                    false
                } else {
                    state.trash_retention_days = *trash_retention_days;
                    state.history_retention_days = *history_retention_days;
                    state.private_settings = private_settings.clone();
                    *settings_writer = Some(SlotWriter { entry: hash, tier });
                    true
                }
            }

            NormalizedOp::DeleteWorkspace => {
                if is_owner {
                    state.deleted = true;
                    true
                } else {
                    false
                }
            }
        };

        if accepted {
            state.accepted_entries.insert(hash);
        }
    }

    fn compute_ancestors(&self, past: &BTreeSet<Hash>) -> BTreeMap<Hash, BTreeSet<Hash>> {
        // Compute transitive ancestor sets within `past`.
        let mut memo: BTreeMap<Hash, BTreeSet<Hash>> = BTreeMap::new();
        // Kahn topological order over `past`.
        let mut in_deg: BTreeMap<Hash, usize> = BTreeMap::new();
        let mut children_in_past: BTreeMap<Hash, Vec<Hash>> = BTreeMap::new();
        for &h in past {
            let mut deg = 0usize;
            if let Some(node) = self.nodes.get(&h) {
                let mut unique_parents = BTreeSet::new();
                for &p in node.parents.iter().chain(node.auth_parents.iter()) {
                    if past.contains(&p) && unique_parents.insert(p) {
                        deg += 1;
                        children_in_past.entry(p).or_default().push(h);
                    }
                }
            }
            in_deg.insert(h, deg);
        }
        let mut queue: VecDeque<Hash> = in_deg
            .iter()
            .filter_map(|(&h, &d)| (d == 0).then_some(h))
            .collect();
        while let Some(cur) = queue.pop_front() {
            let mut set = BTreeSet::new();
            if let Some(node) = self.nodes.get(&cur) {
                for &p in node.parents.iter().chain(node.auth_parents.iter()) {
                    if past.contains(&p) {
                        set.insert(p);
                        if let Some(p_anc) = memo.get(&p) {
                            set.extend(p_anc.iter().copied());
                        }
                    }
                }
            }
            memo.insert(cur, set);
            if let Some(kids) = children_in_past.get(&cur) {
                for &k in kids {
                    if let Some(d) = in_deg.get_mut(&k) {
                        *d -= 1;
                        if *d == 0 {
                            queue.push_back(k);
                        }
                    }
                }
            }
        }
        memo
    }

    /// Deterministic pre-filter blocking backdated `AuthorizationEntryV2`
    /// (and `AcceptInvite` signed by a revoked inviter device) forged by a
    /// stolen/revoked device.
    ///
    /// Only non-revoked devices of the SAME account with
    /// `author_account_sequence >= revoked_at` serve as witnesses (blocking
    /// third-party forged `ReplaceWorkspaceKey` witness erasure attacks).
    fn revoked_device_excluded_nodes(
        &self,
        past: &BTreeSet<Hash>,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
    ) -> BTreeSet<Hash> {
        let is_excluded_for_signer = |h: Hash, acct: Id, cert: Hash| -> bool {
            let Some(log) = accounts.account_log(&acct) else {
                return false;
            };
            let Some(revoked_at) = log.device_revoked_at(&cert) else {
                return false;
            };
            // Find entries in `past` signed by a non-revoked device of the SAME
            // account referencing `author_account_sequence >= revoked_at`.
            let witness_nodes: Vec<Hash> = past
                .iter()
                .copied()
                .filter(|&w| {
                    let wn = &self.nodes[&w];
                    wn.author_account == acct
                        && log.device_revoked_at(&wn.author_certificate).is_none()
                        && wn.author_account_sequence >= revoked_at
                })
                .collect();

            if witness_nodes.is_empty() {
                false
            } else {
                !witness_nodes
                    .iter()
                    .any(|w| ancestors.get(w).is_some_and(|anc| anc.contains(&h)))
            }
        };

        let mut excluded = BTreeSet::new();
        for &h in past {
            if h == self.root {
                continue;
            }
            let node = &self.nodes[&h];
            if is_excluded_for_signer(h, node.author_account, node.author_certificate) {
                excluded.insert(h);
                continue;
            }
            // For `AcceptInvite`, also check whether the inviter's signing device
            // was revoked (and not an ancestor of a post-revocation inviter entry).
            if let NormalizedOp::AcceptInvite {
                inviter_account,
                inviter_certificate,
                ..
            } = &node.operation
                && accounts
                    .account_log(inviter_account)
                    .and_then(|l| l.device_revoked_at(inviter_certificate))
                    .is_some()
            {
                let inv_excluded =
                    is_excluded_for_signer(h, *inviter_account, *inviter_certificate);
                // Even without a later same-account witness, an inviter whose
                // device is already revoked in their AccountLog cannot authorize
                // a fresh AcceptInvite unless this AcceptInvite is already in the
                // causal past of a non-revoked inviter witness.
                let has_witness_after = past.iter().any(|&w| {
                    let wn = &self.nodes[&w];
                    wn.author_account == *inviter_account
                        && accounts
                            .account_log(inviter_account)
                            .is_some_and(|l| l.device_revoked_at(&wn.author_certificate).is_none())
                        && ancestors.get(&w).is_some_and(|anc| anc.contains(&h))
                });
                if inv_excluded || !has_witness_after {
                    excluded.insert(h);
                }
            }
        }
        excluded
    }

    fn verify_and_normalize_v1(
        entry: &AuthorizationEntry,
        expected_workspace: Option<Id>,
        accounts: &impl Accounts,
    ) -> Result<DagNode, DagError> {
        let content = &entry.tbs;
        if let Some(ws) = expected_workspace
            && content.workspace != ws
        {
            return Err(DagError::WrongWorkspace);
        }
        let log = accounts
            .account_log(&content.author_account)
            .ok_or(DagError::UnknownAccount(content.author_account))?;
        if content.author_account_sequence > log.sequence() {
            return Err(DagError::AccountAhead);
        }
        let cert = log
            .certificate_at(&content.author_certificate, content.author_account_sequence)
            .ok_or(DagError::InvalidCertificate)?;
        verify_signed(&cert.signing_key, sig_label::AUTHORIZATION_ENTRY, entry)
            .map_err(|_| DagError::InvalidSignature)?;

        let parents = if content.sequence == 0 {
            if !content.previous.is_zero() {
                return Err(DagError::InvalidCreation);
            }
            Vec::new()
        } else {
            vec![content.previous]
        };

        let operation = match &content.operation {
            Operation::CreateWorkspace(c) => {
                if content.sequence != 0
                    || !matches!(cert.kind, DeviceKind::Full)
                    || log.fingerprint() != c.owner_fingerprint
                {
                    return Err(DagError::InvalidCreation);
                }
                NormalizedOp::CreateWorkspace {
                    owner_fingerprint: c.owner_fingerprint,
                    roles: c
                        .roles
                        .iter()
                        .map(|r| (r.role, r.permissions, ResolvedMetadata::V1(r.name.clone())))
                        .collect(),
                    trash_retention_days: c.settings.trash_retention_days,
                    history_retention_days: c.settings.history_retention_days,
                    private_settings: ResolvedMetadata::V1(c.settings.private_settings.clone()),
                    key_id: c.key_check,
                    is_legacy_key: true,
                }
            }
            Operation::AddMember(a) => NormalizedOp::AddMember {
                account: a.account,
                identity_fingerprint: a.identity_fingerprint,
                role: a.role,
                home_server: None,
            },
            Operation::ChangeMemberRole(c) => NormalizedOp::ChangeMemberRole {
                account: c.account,
                role: c.role,
            },
            Operation::RemoveMember(r) => NormalizedOp::RemoveMember { account: r.account },
            Operation::DefineRole(r) => NormalizedOp::DefineRole {
                role: r.role,
                permissions: r.permissions,
                name: ResolvedMetadata::V1(r.name.clone()),
            },
            Operation::ChangeRole(r) => NormalizedOp::ChangeRole {
                role: r.role,
                permissions: r.permissions,
                name: ResolvedMetadata::V1(r.name.clone()),
            },
            Operation::DeleteRole(d) => NormalizedOp::DeleteRole { role: d.role },
            Operation::CreateShareLink(l) => NormalizedOp::CreateShareLink {
                link: l.link,
                resource: l.resource,
                level: l.level,
                expires: l.expires,
                guest_limit: l.guest_limit,
                grant_key: l.grant_key.clone(),
                access_token: l.access_token,
                invitee_name: l.invitee_name.clone().map(ResolvedMetadata::V1),
            },
            Operation::ChangeShareLink(c) => NormalizedOp::ChangeShareLink {
                link: c.link,
                expires: c.expires,
                guest_limit: c.guest_limit,
            },
            Operation::RevokeShareLink(r) => NormalizedOp::RevokeShareLink { link: r.link },
            Operation::ReplaceWorkspaceKey(r) => {
                // Legacy v1 chains to the previous epoch's key_check (resolved from parent).
                let reason = match r.reason {
                    crate::authorization::KeyReplacementReason::MemberRemoved => {
                        KeyReplacementReasonV2::MemberRemoved
                    }
                    crate::authorization::KeyReplacementReason::DeviceRevoked => {
                        KeyReplacementReasonV2::DeviceRevoked
                    }
                    crate::authorization::KeyReplacementReason::Manual => {
                        KeyReplacementReasonV2::Manual
                    }
                };
                NormalizedOp::ReplaceWorkspaceKey {
                    reason,
                    key_id: r.key_check,
                    key_parents: Vec::new(),
                    covered_accounts: Vec::new(),
                    is_legacy_key: true,
                }
            }
            Operation::SetAuditKey(s) => {
                // Internal deterministic ID for legacy v1 audit keys, domain-separated
                // from the v2 wire label `refmd.v2.audit-key-id`.
                let encoded_pk = crate::wire::encode(&s.key);
                let legacy_id = Hash(crate::suite::hash::sha384(&[
                    b"refmd.v1.legacy-audit-key-id\0",
                    &content.workspace.0,
                    &s.generation.to_be_bytes(),
                    &encoded_pk,
                ]));
                NormalizedOp::SetAuditKey {
                    key_id: legacy_id,
                    key_parents: Vec::new(),
                    key: s.key.clone(),
                }
            }
            Operation::ChangeSettings(s) => NormalizedOp::ChangeSettings {
                trash_retention_days: s.trash_retention_days,
                history_retention_days: s.history_retention_days,
                private_settings: ResolvedMetadata::V1(s.private_settings.clone()),
            },
            Operation::DeleteWorkspace => NormalizedOp::DeleteWorkspace,
        };

        Ok(DagNode {
            hash: authorization_entry_hash(entry),
            origin: NodeOrigin::LegacyV1 {
                sequence: content.sequence,
            },
            workspace: content.workspace,
            auth_parents: parents.clone(),
            parents,
            created: content.created,
            author_account: content.author_account,
            author_certificate: content.author_certificate,
            author_account_sequence: content.author_account_sequence,
            operation,
        })
    }

    fn verify_and_normalize_v2(
        entry: &AuthorizationEntryV2,
        expected_workspace: Option<Id>,
        accounts: &impl Accounts,
    ) -> Result<DagNode, DagError> {
        let content = &entry.tbs;
        if let Some(ws) = expected_workspace
            && content.workspace != ws
        {
            return Err(DagError::WrongWorkspace);
        }
        check_v2_metadata_senders(content)?;

        let log = accounts
            .account_log(&content.author_account)
            .ok_or(DagError::UnknownAccount(content.author_account))?;
        if content.author_account_sequence > log.sequence() {
            return Err(DagError::AccountAhead);
        }
        let cert = log
            .certificate_at(&content.author_certificate, content.author_account_sequence)
            .ok_or(DagError::InvalidCertificate)?;
        verify_signed(&cert.signing_key, sig_label::AUTHORIZATION_ENTRY_V2, entry)
            .map_err(|_| DagError::InvalidSignature)?;

        let operation = match &content.operation {
            OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                owner_fingerprint,
                roles,
                settings,
                key_id,
            }) => {
                if !matches!(cert.kind, DeviceKind::Full) || log.fingerprint() != *owner_fingerprint
                {
                    return Err(DagError::InvalidCreation);
                }
                let mut seen_roles = BTreeSet::new();
                for r in roles {
                    let expected = derive_role_id(
                        content.workspace,
                        content.author_account,
                        content.author_certificate,
                        r.salt,
                    );
                    if r.role != expected || r.role == Id::OWNER_ROLE || !seen_roles.insert(r.role)
                    {
                        return Err(DagError::InvalidRoleId);
                    }
                }
                NormalizedOp::CreateWorkspace {
                    owner_fingerprint: *owner_fingerprint,
                    roles: roles
                        .iter()
                        .map(|r| (r.role, r.permissions, ResolvedMetadata::V2(r.name.clone())))
                        .collect(),
                    trash_retention_days: settings.trash_retention_days,
                    history_retention_days: settings.history_retention_days,
                    private_settings: ResolvedMetadata::V2(settings.private_settings.clone()),
                    key_id: *key_id,
                    is_legacy_key: false,
                }
            }

            OperationV2::AddMember(AddMemberV2 {
                account,
                identity_fingerprint,
                role,
                home_server,
                ..
            }) => NormalizedOp::AddMember {
                account: *account,
                identity_fingerprint: *identity_fingerprint,
                role: *role,
                home_server: home_server
                    .as_ref()
                    .and_then(|b| String::from_utf8(b.clone()).ok()),
            },

            OperationV2::AcceptInvite(accept) => verify_accept_invite(content, accept, accounts)?,

            OperationV2::ChangeMemberRole(c) => NormalizedOp::ChangeMemberRole {
                account: c.account,
                role: c.role,
            },
            OperationV2::RemoveMember(r) => NormalizedOp::RemoveMember { account: r.account },
            OperationV2::DefineRole(RoleDefinitionV2 {
                role,
                salt,
                permissions,
                name,
            }) => {
                let expected = derive_role_id(
                    content.workspace,
                    content.author_account,
                    content.author_certificate,
                    *salt,
                );
                if *role != expected || *role == Id::OWNER_ROLE {
                    return Err(DagError::InvalidRoleId);
                }
                NormalizedOp::DefineRole {
                    role: *role,
                    permissions: *permissions,
                    name: ResolvedMetadata::V2(name.clone()),
                }
            }
            OperationV2::ChangeRole(RoleDefinitionV2 {
                role,
                permissions,
                name,
                ..
            }) => NormalizedOp::ChangeRole {
                role: *role,
                permissions: *permissions,
                name: ResolvedMetadata::V2(name.clone()),
            },
            OperationV2::DeleteRole(d) => NormalizedOp::DeleteRole { role: d.role },
            OperationV2::CreateShareLink(CreateShareLinkV2 {
                link,
                resource,
                level,
                expires,
                guest_limit,
                grant_key,
                access_token,
                invitee_name,
            }) => NormalizedOp::CreateShareLink {
                link: *link,
                resource: *resource,
                level: *level,
                expires: *expires,
                guest_limit: *guest_limit,
                grant_key: grant_key.clone(),
                access_token: *access_token,
                invitee_name: invitee_name.clone().map(ResolvedMetadata::V2),
            },
            OperationV2::ChangeShareLink(c) => NormalizedOp::ChangeShareLink {
                link: c.link,
                expires: c.expires,
                guest_limit: c.guest_limit,
            },
            OperationV2::RevokeShareLink(r) => NormalizedOp::RevokeShareLink { link: r.link },
            OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                reason,
                key_id,
                key_parents,
                covered_accounts,
                ..
            }) => {
                for cov in covered_accounts {
                    let cov_log = accounts
                        .account_log(&cov.account)
                        .ok_or(DagError::UnknownAccount(cov.account))?;
                    if cov.sequence > cov_log.sequence() {
                        return Err(DagError::AccountAhead);
                    }
                }
                NormalizedOp::ReplaceWorkspaceKey {
                    reason: *reason,
                    key_id: *key_id,
                    key_parents: key_parents.clone(),
                    covered_accounts: covered_accounts.clone(),
                    is_legacy_key: false,
                }
            }
            OperationV2::SetAuditKey(SetAuditKeyV2 {
                key_id,
                key_parents,
                key,
            }) => {
                let expected_id = audit_key_id(
                    &AuditKeyIdContext {
                        workspace: content.workspace,
                        auth_parents: content.auth_parents.clone(),
                        key_parents: key_parents.clone(),
                        author_certificate: content.author_certificate,
                    },
                    key,
                );
                if *key_id != expected_id {
                    return Err(DagError::InvalidCreation);
                }
                NormalizedOp::SetAuditKey {
                    key_id: *key_id,
                    key_parents: key_parents.clone(),
                    key: key.clone(),
                }
            }
            OperationV2::ChangeSettings(WorkspaceSettingsV2 {
                trash_retention_days,
                history_retention_days,
                private_settings,
            }) => NormalizedOp::ChangeSettings {
                trash_retention_days: *trash_retention_days,
                history_retention_days: *history_retention_days,
                private_settings: ResolvedMetadata::V2(private_settings.clone()),
            },
            OperationV2::DeleteWorkspace => NormalizedOp::DeleteWorkspace,
        };

        Ok(DagNode {
            hash: authorization_entry_hash_v2(entry),
            origin: NodeOrigin::NativeV2,
            workspace: content.workspace,
            parents: content.parents.clone(),
            auth_parents: content.auth_parents.clone(),
            created: content.created,
            author_account: content.author_account,
            author_certificate: content.author_certificate,
            author_account_sequence: content.author_account_sequence,
            operation,
        })
    }
}

fn verify_accept_invite(
    content: &super::dag::AuthorizationEntryContentV2,
    accept: &AcceptInvite,
    accounts: &impl Accounts,
) -> Result<NormalizedOp, DagError> {
    let inv = &accept.invite.tbs;
    let acc = &accept.acceptance.tbs;
    let invite_hash = federated_invite_hash(&accept.invite);
    if inv.workspace != content.workspace
        || acc.workspace != content.workspace
        || acc.invitee_account != inv.invitee_account
        || acc.invitee_account != content.author_account
        || acc.invitee_certificate != content.author_certificate
        || acc.invitee_account_sequence != content.author_account_sequence
        || acc.invite_hash != invite_hash
        || acc.created > inv.expires
    {
        return Err(DagError::InvalidInvite);
    }
    let inviter_log = accounts
        .account_log(&inv.inviter_account)
        .ok_or(DagError::UnknownAccount(inv.inviter_account))?;
    if inv.signer.account_sequence > inviter_log.sequence() {
        return Err(DagError::AccountAhead);
    }
    let inviter_cert = inviter_log
        .certificate_at(&inv.signer.certificate, inv.signer.account_sequence)
        .ok_or(DagError::InvalidCertificate)?;
    verify_signed(
        &inviter_cert.signing_key,
        sig_label::FEDERATED_INVITE,
        &accept.invite,
    )
    .map_err(|_| DagError::InvalidSignature)?;

    let invitee_log = accounts
        .account_log(&acc.invitee_account)
        .ok_or(DagError::UnknownAccount(acc.invitee_account))?;
    if acc.invitee_account_sequence > invitee_log.sequence() {
        return Err(DagError::AccountAhead);
    }
    if invitee_log.fingerprint() != inv.invitee_fingerprint {
        return Err(DagError::InvalidInvite);
    }
    let invitee_cert = invitee_log
        .certificate_at(&acc.invitee_certificate, acc.invitee_account_sequence)
        .ok_or(DagError::InvalidCertificate)?;
    verify_signed(
        &invitee_cert.signing_key,
        sig_label::INVITE_ACCEPTANCE,
        &accept.acceptance,
    )
    .map_err(|_| DagError::InvalidSignature)?;

    Ok(NormalizedOp::AcceptInvite {
        invite_hash,
        inviter_account: inv.inviter_account,
        inviter_certificate: inv.signer.certificate,
        inviter_account_sequence: inv.signer.account_sequence,
        inviter_authorization: inv.signer.authorization.clone(),
        invitee_account: inv.invitee_account,
        invitee_fingerprint: inv.invitee_fingerprint,
        invitee_home_server: inv
            .invitee_home_server
            .as_ref()
            .and_then(|b| String::from_utf8(b.clone()).ok()),
        role: inv.role,
    })
}

fn check_v2_metadata_senders(
    content: &super::dag::AuthorizationEntryContentV2,
) -> Result<(), DagError> {
    let check_meta = |meta: &EncryptedMetadataV2| -> Result<(), DagError> {
        if meta.ciphertext.sender_certificate != content.author_certificate {
            return Err(DagError::InvalidMetadataSender);
        }
        Ok(())
    };
    match &content.operation {
        OperationV2::CreateWorkspace(c) => {
            for r in &c.roles {
                check_meta(&r.name)?;
            }
            check_meta(&c.settings.private_settings)?;
        }
        OperationV2::AddMember(a) => {
            if let Some(addr) = &a.address {
                check_meta(addr)?;
            }
        }
        OperationV2::DefineRole(r) | OperationV2::ChangeRole(r) => check_meta(&r.name)?,
        OperationV2::CreateShareLink(l) => {
            if let Some(name) = &l.invitee_name {
                check_meta(name)?;
            }
        }
        OperationV2::ReplaceWorkspaceKey(r) => {
            for c in &r.previous_keys {
                if c.ciphertext.sender_certificate != content.author_certificate {
                    return Err(DagError::InvalidMetadataSender);
                }
            }
        }
        OperationV2::ChangeSettings(s) => check_meta(&s.private_settings)?,
        _ => {}
    }
    Ok(())
}

fn owner_count(state: &ResolvedWorkspaceState) -> usize {
    state
        .members
        .values()
        .filter(|m| m.role == Id::OWNER_ROLE)
        .count()
}

fn role_has_audit(state: &ResolvedWorkspaceState, role: Id) -> bool {
    role == Id::OWNER_ROLE
        || state
            .roles
            .get(&role)
            .is_some_and(|p| p.contains(Permission::ViewAudit))
}

fn can_assign_role(
    state: &ResolvedWorkspaceState,
    is_owner: bool,
    perms: Permissions,
    role: Id,
) -> bool {
    can_assign_role_decision(
        is_owner,
        perms,
        role == Id::OWNER_ROLE,
        state.roles.get(&role).copied(),
    )
}

fn can_act_on_member(
    state: &ResolvedWorkspaceState,
    is_owner: bool,
    perms: Permissions,
    target: Id,
) -> bool {
    let Some(member) = state.members.get(&target) else {
        return false;
    };
    can_assign_role_decision(
        is_owner,
        perms,
        member.role == Id::OWNER_ROLE,
        state.roles.get(&member.role).copied(),
    )
}

fn share_level_permissions(level: ShareLevel) -> Permissions {
    match level {
        ShareLevel::View => Permissions::of(&[Permission::Share]),
        ShareLevel::Comment => Permissions::of(&[Permission::Share, Permission::Comment]),
        ShareLevel::Edit => {
            Permissions::of(&[Permission::Share, Permission::Comment, Permission::Edit])
        }
    }
}

// ---- Resource Key DAG & Monotonic Base Snapshot Selection ----

/// Metadata for one content-addressed resource key node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyNode {
    pub key_id: Hash,
    pub workspace_key_id: Hash,
    pub authorization: AuthorizationRefV2,
    pub key_parents: Vec<Hash>,
    pub author_certificate: Hash,
    pub is_legacy_v1: bool,
}

/// Per-resource DAG of content-addressed resource keys with poisoned-key
/// quarantine and restricted-device forged-root rejection.
#[derive(Clone, Debug, Default)]
pub struct ResourceKeyDag {
    nodes: BTreeMap<Hash, ResourceKeyNode>,
    /// Links that have wrapped each `resource_key_id`.
    link_wraps: BTreeMap<Hash, BTreeSet<Id>>,
    /// Keys quarantined after `previous_keys` unchain verification failed.
    poisoned: BTreeSet<Hash>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceKeyDagError {
    DuplicateKeyId,
    DuplicateRoot,
    UnknownParent,
    PoisonedParent,
}

impl ResourceKeyDag {
    /// Inserts a resource key node, rejecting duplicate IDs, duplicate roots
    /// (`key_parents.is_empty()` when the resource already has a key — blocks
    /// restricted-device forged-root escalation), and missing/poisoned parents.
    pub fn insert(&mut self, node: ResourceKeyNode) -> Result<(), ResourceKeyDagError> {
        if self.nodes.contains_key(&node.key_id) {
            return Err(ResourceKeyDagError::DuplicateKeyId);
        }
        if node.key_parents.is_empty() && !self.nodes.is_empty() {
            return Err(ResourceKeyDagError::DuplicateRoot);
        }
        for p in &node.key_parents {
            if !self.nodes.contains_key(p) {
                return Err(ResourceKeyDagError::UnknownParent);
            }
            if self.poisoned.contains(p) {
                return Err(ResourceKeyDagError::PoisonedParent);
            }
        }
        self.nodes.insert(node.key_id, node);
        Ok(())
    }

    /// Marks a key (and transitively all of its existing descendants) as
    /// poisoned after a client detects a tampered `ChainedKey` inside
    /// `previous_keys`. Poisoned keys are excluded from encryption and child
    /// creation.
    pub fn mark_poisoned(&mut self, key_id: Hash) {
        let mut queue = VecDeque::new();
        if self.poisoned.insert(key_id) {
            queue.push_back(key_id);
        }
        while let Some(bad) = queue.pop_front() {
            for (child_id, node) in &self.nodes {
                if node.key_parents.contains(&bad) && self.poisoned.insert(*child_id) {
                    queue.push_back(*child_id);
                }
            }
        }
    }

    /// Records that `resource_key_id` was wrapped for share link `link`.
    pub fn record_link_wrap(&mut self, resource_key_id: Hash, link: Id) {
        self.link_wraps
            .entry(resource_key_id)
            .or_default()
            .insert(link);
    }

    /// Returns whether `resource_key_id` is present and not poisoned.
    pub fn contains_valid(&self, key_id: &Hash) -> bool {
        self.nodes.contains_key(key_id) && !self.poisoned.contains(key_id)
    }

    /// Returns the stored metadata node for `key_id`, if present.
    pub fn node(&self, key_id: &Hash) -> Option<&ResourceKeyNode> {
        self.nodes.get(key_id)
    }

    /// Returns whether `resource_key_id` has been wrapped for share link `link`.
    pub fn is_wrapped_for_link(&self, key_id: &Hash, link: &Id) -> bool {
        self.link_wraps
            .get(key_id)
            .is_some_and(|links| links.contains(link))
    }

    /// Collects all transitive ancestor `key_id`s of `start` (excluding `start`).
    fn key_ancestors(&self, start: Hash) -> BTreeSet<Hash> {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        if let Some(node) = self.nodes.get(&start) {
            for &p in &node.key_parents {
                if visited.insert(p) {
                    queue.push_back(p);
                }
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(node) = self.nodes.get(&cur) {
                for &p in &node.key_parents {
                    if visited.insert(p) {
                        queue.push_back(p);
                    }
                }
            }
        }
        visited
    }

    /// Returns the maximal (antichain) non-poisoned resource `key_id`s whose
    /// batch authorization frontier lies in the causal past of `frontier`.
    pub fn current_at(
        &self,
        auth_dag: &AuthorizationDag,
        frontier: &AuthorizationRefV2,
    ) -> BTreeSet<Hash> {
        let eligible: BTreeSet<Hash> = self
            .nodes
            .values()
            .filter(|n| {
                !self.poisoned.contains(&n.key_id)
                    && n.authorization
                        .heads
                        .iter()
                        .all(|&h| auth_dag.is_in_frontier_past(h, frontier))
            })
            .map(|n| n.key_id)
            .collect();
        let mut superseded = BTreeSet::new();
        for &id in &eligible {
            superseded.extend(self.key_ancestors(id));
        }
        eligible
            .into_iter()
            .filter(|id| !superseded.contains(id))
            .collect()
    }

    /// Universal causal dominance check for whether a resource needs a fresh
    /// key before writing new content:
    /// returns `false` IFF there is a single active non-poisoned native v2 key
    /// `k*` whose batch authorization frontier causally dominates all accepted
    /// `RemoveMember` entries, all `DeviceRevoked` key rotations, and every
    /// revoked share link that wrapped `k*` or any ancestor of `k*` (including
    /// folder share links whose `link.resource != resource`).
    pub fn needs_new_version(
        &self,
        auth_dag: &AuthorizationDag,
        state: &ResolvedWorkspaceState,
        resource: Id,
    ) -> bool {
        let active = self.current_at(auth_dag, &state.frontier);
        if active.len() != 1 {
            return true;
        }
        let only_id = *active.iter().next().unwrap();
        let node = &self.nodes[&only_id];

        // Legacy v1 keys must rotate to a fresh native v2 key before new v2 writes.
        if node.is_legacy_v1 {
            return true;
        }

        // Must be wrapped under the unique active native v2 workspace key.
        if state.needs_key_replacement
            || !state.active_workspace_keys.contains(&node.workspace_key_id)
            || state
                .workspace_keys
                .get(&node.workspace_key_id)
                .is_none_or(|wk| wk.is_legacy_v1)
        {
            return true;
        }

        // Batch authorization frontier must causally dominate all removals.
        for &rem in &state.accepted_removals {
            if !auth_dag.is_in_frontier_past(rem, &node.authorization) {
                return true;
            }
        }

        // Batch authorization frontier must causally dominate all DeviceRevoked
        // workspace key rotations.
        for &rot_hash in &state.accepted_key_rotations {
            if let Some(rot_node) = auth_dag.node(&rot_hash)
                && matches!(
                    rot_node.operation,
                    NormalizedOp::ReplaceWorkspaceKey {
                        reason: KeyReplacementReasonV2::DeviceRevoked,
                        ..
                    }
                )
                && !auth_dag.is_in_frontier_past(rot_hash, &node.authorization)
            {
                return true;
            }
        }

        // Collect all share links that wrapped `only_id` or any ancestor of
        // `only_id` (covers folder share links where `link.resource != resource`),
        // plus any direct share link targeting `resource`.
        let mut relevant_links = BTreeSet::new();
        if let Some(wraps) = self.link_wraps.get(&only_id) {
            relevant_links.extend(wraps.iter().copied());
        }
        for anc in self.key_ancestors(only_id) {
            if let Some(wraps) = self.link_wraps.get(&anc) {
                relevant_links.extend(wraps.iter().copied());
            }
        }
        for (link_id, link) in &state.links {
            if link.resource == resource {
                relevant_links.insert(*link_id);
            }
        }

        for link_id in relevant_links {
            if let Some(link) = state.links.get(&link_id)
                && let Some(revoked_entry) = link.revoked_by
                && !auth_dag.is_in_frontier_past(revoked_entry, &node.authorization)
            {
                return true;
            }
        }

        false
    }
}

/// Candidate metadata for deterministic, monotonic `base_snapshot` selection
/// (resistant to `max_depth` inflation attacks).
#[derive(Clone, Debug)]
pub struct SnapshotCandidate {
    pub index: usize,
    pub authorization: AuthorizationRefV2,
    pub sender_certificate: Hash,
    pub header_sequence: u64,
    pub covers: Vec<Coverage>,
}

/// Returns whether `newer` monotonically covers every `(sender, seq)` covered
/// by `older`.
pub fn covers_superset(newer: &[Coverage], older: &[Coverage]) -> bool {
    older.iter().all(|o| {
        newer.iter().any(|n| {
            n.sender_certificate == o.sender_certificate && n.last_sequence >= o.last_sequence
        })
    })
}

/// Returns whether `a` strictly dominates `b` in the transitive lexicographic
/// partial order `lex(covers_superset, auth_dominance)`:
/// `covers(a) > covers(b)` OR (`covers(a) == covers(b)` AND `auth(a) > auth(b)`).
fn snapshot_strictly_dominates(
    auth_dag: &AuthorizationDag,
    a: &SnapshotCandidate,
    b: &SnapshotCandidate,
) -> bool {
    let a_cov_b = covers_superset(&a.covers, &b.covers);
    let b_cov_a = covers_superset(&b.covers, &a.covers);
    let a_auth_b = b
        .authorization
        .heads
        .iter()
        .all(|&h| auth_dag.is_in_frontier_past(h, &a.authorization));
    let b_auth_a = a
        .authorization
        .heads
        .iter()
        .all(|&h| auth_dag.is_in_frontier_past(h, &b.authorization));
    snapshot_lex_dominates(a_cov_b, b_cov_a, a_auth_b, b_auth_a)
}

/// Selects the deterministic, order-independent base snapshot among
/// Rule-4-valid candidates (eliminating Condorcet cycles):
/// 1. Filter to the maximal antichain under the strict dominance partial order
///    (no candidate can be superseded unless the successor covers a superset).
/// 2. Pick the unique maximum over the maximal antichain using a strict total
///    order `(Reverse(sender_certificate), header_sequence, authorization.heads, Reverse(index))`.
pub fn select_base_snapshot_v2(
    auth_dag: &AuthorizationDag,
    candidates: &[SnapshotCandidate],
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    let maximal: Vec<&SnapshotCandidate> = candidates
        .iter()
        .enumerate()
        .filter(|(i, cand)| {
            !candidates
                .iter()
                .enumerate()
                .any(|(j, other)| *i != j && snapshot_strictly_dominates(auth_dag, other, cand))
        })
        .map(|(_, c)| c)
        .collect();
    let pool = if maximal.is_empty() {
        candidates.iter().collect()
    } else {
        maximal
    };
    pool.into_iter()
        .max_by(|a, b| {
            (
                Reverse(a.sender_certificate),
                a.header_sequence,
                &a.authorization.heads,
                Reverse(a.index),
            )
                .cmp(&(
                    Reverse(b.sender_certificate),
                    b.header_sequence,
                    &b.authorization.heads,
                    Reverse(b.index),
                ))
        })
        .map(|c| c.index)
}
