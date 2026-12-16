//! Pure security-invariant decision policies for the protocol core and client
//! engine.
//!
//! All functions in this module are total, deterministic, and I/O-free so that
//! both `refmd-engine` and `refmd-protocol`'s state resolution share a single
//! source of truth whose safety invariants are machine-checked in Lean 4 via
//! `hax` (`crates/protocol/lean/`).

use crate::authorization::{Permission, Permissions};
use crate::wire::Id;

// ---------------------------------------------------------------------------
// Fork & rollback detection (threat model, C4)
// ---------------------------------------------------------------------------

/// Fork evidence classification for a rejected authorization entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthEntryFork {
    /// No fork evidence (idempotent replay of an accepted entry, or a future
    /// entry waiting for missing predecessors).
    None,
    /// A second, conflicting entry at a sequence number already accepted.
    SecondEntry,
    /// An entry at `current + 1` that does not extend the accepted history.
    OtherHistory,
}

/// Classifies a rejected authorization entry against the highest accepted
/// sequence number.
///
/// Uses checked addition so `current_sequence == u64::MAX` never overflows.
pub fn classify_auth_entry_fork(
    entry_sequence: u64,
    current_sequence: u64,
    matches_accepted: bool,
) -> AuthEntryFork {
    if entry_sequence <= current_sequence {
        if matches_accepted {
            AuthEntryFork::None
        } else {
            AuthEntryFork::SecondEntry
        }
    } else if current_sequence < u64::MAX && entry_sequence == current_sequence + 1 {
        AuthEntryFork::OtherHistory
    } else {
        AuthEntryFork::None
    }
}

/// Whether key delivery or membership changes must be refused due to a fork on
/// the device's own account, the target workspace, or the target account.
pub fn should_refuse_forked(
    own_account_forked: bool,
    workspace_forked: bool,
    target_account_forked: bool,
) -> bool {
    own_account_forked || workspace_forked || target_account_forked
}

/// Whether queued submissions for a scope must be held until a fork is
/// dismissed.
pub fn should_hold_outbox(scope_forked: bool, own_account_forked: bool) -> bool {
    scope_forked || own_account_forked
}

// ---------------------------------------------------------------------------
// Restricted device scope boundary
// ---------------------------------------------------------------------------

/// Byte-wise equality for two 16-byte identifiers.
pub fn id_eq(a: &Id, b: &Id) -> bool {
    let mut i: usize = 0;
    while i < 16 {
        if a.0[i] != b.0[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether `workspace` appears in a restricted device's authorized workspace
/// list.
pub fn workspace_in_scope(scope_workspaces: &[Id], workspace: &Id) -> bool {
    let mut i: usize = 0;
    while i < scope_workspaces.len() {
        if id_eq(&scope_workspaces[i], workspace) {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether a device may operate in `workspace`.
///
/// Full devices (`is_restricted == false`) work in all account workspaces;
/// restricted devices work only in workspaces explicitly listed in their scope.
pub fn device_works_in_workspace(
    is_restricted: bool,
    scope_workspaces: &[Id],
    workspace: &Id,
) -> bool {
    if !is_restricted {
        true
    } else {
        workspace_in_scope(scope_workspaces, workspace)
    }
}

/// Whether a full device may deliver scoped keys for a workspace to a
/// restricted device.
pub fn can_deliver_scoped_workspace(
    is_full_device: bool,
    own_account_forked: bool,
    workspace_forked: bool,
    has_automation_permission: bool,
) -> bool {
    is_full_device && !own_account_forked && !workspace_forked && has_automation_permission
}

/// Whether a device may re-certify a restricted device with a new scope.
pub fn can_change_restricted_scope(
    is_full_device: bool,
    scope_len: usize,
    target_is_active_restricted: bool,
) -> bool {
    is_full_device && scope_len > 0 && target_is_active_restricted
}

/// Decision for completing or updating a restricted device's enrollment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestrictedEnrollmentDecision {
    /// Device is not an active restricted device in the account log.
    NotApplicable,
    /// Stored device certificate already matches the active certificate.
    AlreadyCurrent,
    /// Previously enrolled restricted device re-certified with a new
    /// certificate (scope update or certification key rotation).
    AdoptReissued,
    /// First-time restricted enrollment with a verified emoji comparison.
    CompleteFirstEnrollment,
    /// First-time restricted enrollment attempted without revealing the
    /// comparison nonce (must be refused).
    RefuseMissingComparison,
}

/// Evaluates whether a restricted device may adopt its latest certificate.
pub fn evaluate_restricted_enrollment(
    is_active_restricted: bool,
    matches_stored_cert: bool,
    previously_enrolled: bool,
    revealed_nonce: bool,
) -> RestrictedEnrollmentDecision {
    if !is_active_restricted {
        RestrictedEnrollmentDecision::NotApplicable
    } else if matches_stored_cert {
        RestrictedEnrollmentDecision::AlreadyCurrent
    } else if previously_enrolled {
        RestrictedEnrollmentDecision::AdoptReissued
    } else if revealed_nonce {
        RestrictedEnrollmentDecision::CompleteFirstEnrollment
    } else {
        RestrictedEnrollmentDecision::RefuseMissingComparison
    }
}

// ---------------------------------------------------------------------------
// One-way v1 -> v2 workspace upgrade eligibility & downgrade prevention
// ---------------------------------------------------------------------------

/// Inputs to the automatic v1 -> v2 workspace upgrade eligibility check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoUpgradeInput {
    pub server_dag_v2: bool,
    pub is_full_device: bool,
    pub has_outbox: bool,
    pub is_forked: bool,
    pub is_v2: bool,
    pub deleted: bool,
    pub needs_key_replacement: bool,
}

/// Whether a legacy v1 workspace is eligible for automatic upgrade to v2 DAG
/// mode on sync catch-up.
pub fn can_auto_upgrade_workspace(input: AutoUpgradeInput) -> bool {
    input.server_dag_v2
        && input.is_full_device
        && !input.has_outbox
        && !input.is_forked
        && !input.is_v2
        && !input.deleted
        && !input.needs_key_replacement
}

/// Inputs to the write-path v1 / v2 mode decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct V2WriteModeInput {
    pub has_active_v2_key: bool,
    pub is_v2: bool,
    pub server_dag_v2: bool,
    pub is_full_device: bool,
    pub deleted: bool,
    pub has_write_permission: bool,
    pub has_pending_v1_auth: bool,
}

/// Decision for how a client write proceeds on a workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V2WriteMode {
    /// Use the active v2 workspace key.
    UseActiveV2Key,
    /// Workspace is in v2 mode but no usable v2 key is held: fail closed and
    /// never fall back to legacy v1 writes.
    FailClosedNoV2Key,
    /// Workspace is deleted and cannot be upgraded.
    RefuseDeleted,
    /// Legacy v1 workspace is eligible for one-way upgrade to v2.
    EligibleToUpgrade,
    /// Workspace remains in legacy v1 mode for this write.
    StayLegacyV1,
}

/// Evaluates the write mode for a workspace, enforcing the one-way v1 -> v2
/// ratchet so a v2 workspace can never downgrade to legacy v1 writes.
pub fn evaluate_v2_write_mode(input: V2WriteModeInput) -> V2WriteMode {
    if input.has_active_v2_key {
        V2WriteMode::UseActiveV2Key
    } else if input.is_v2 {
        V2WriteMode::FailClosedNoV2Key
    } else if !input.server_dag_v2 || !input.is_full_device {
        V2WriteMode::StayLegacyV1
    } else if input.deleted {
        V2WriteMode::RefuseDeleted
    } else if input.has_write_permission && !input.has_pending_v1_auth {
        V2WriteMode::EligibleToUpgrade
    } else {
        V2WriteMode::StayLegacyV1
    }
}

// ---------------------------------------------------------------------------
// Key quarantine & transitive chain verification
// ---------------------------------------------------------------------------

/// Outcome of verifying a single key node during transitive parent-chain
/// traversal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainStepOutcome {
    /// Node is clean and all direct parent chains verified.
    Continue,
    /// Node was already marked poisoned: quarantine the root and all
    /// intermediate nodes discovered so far.
    QuarantineDescendants,
    /// Direct parent chain verification failed on this node: quarantine this
    /// node, the root, and all intermediate nodes discovered so far.
    QuarantineCurrentAndDescendants,
}

/// Evaluates a single key node during transitive chain verification.
pub fn evaluate_chain_node(node_already_poisoned: bool, chain_verified: bool) -> ChainStepOutcome {
    if node_already_poisoned {
        ChainStepOutcome::QuarantineDescendants
    } else if !chain_verified {
        ChainStepOutcome::QuarantineCurrentAndDescendants
    } else {
        ChainStepOutcome::Continue
    }
}

/// Atomic commit/quarantine decision after traversing a key's transitive
/// parent chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainFinalDecision {
    /// Every node in the transitive chain verified cleanly: store all keys.
    CommitAll,
    /// At least one ancestor failed or was poisoned: store no keys and
    /// quarantine every reachable descendant.
    QuarantineAll,
}

/// Finalizes a transitive key-chain verification.
pub fn finalize_key_chain(any_node_poisoned: bool) -> ChainFinalDecision {
    if any_node_poisoned {
        ChainFinalDecision::QuarantineAll
    } else {
        ChainFinalDecision::CommitAll
    }
}

/// Whether a v2 workspace key record is eligible for active selection.
pub fn can_use_workspace_key_v2(is_poisoned: bool, is_legacy_v1: bool) -> bool {
    !is_poisoned && !is_legacy_v1
}

// ---------------------------------------------------------------------------
// DAG state resolution & RBAC authorization invariants
// ---------------------------------------------------------------------------

/// Power tier used by the two-pass dynamic DAG state resolution algorithm.
///
/// Higher `(rank, perm_count)` strictly outranks lower tiers; never relies on
/// DAG depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PowerTier {
    /// 4 = Creator-Owner, 3 = Co-Owner, 2 = Sub-Admin, 1 = Regular Member, 0 = None
    pub rank: u8,
    /// Effective permission count for tie-breaking within a rank.
    pub perm_count: u8,
}

/// Computes an author's `PowerTier` from their verified membership, ownership,
/// and effective permissions.
pub fn compute_power_tier(
    is_member: bool,
    is_owner: bool,
    is_creator: bool,
    perms: Permissions,
) -> PowerTier {
    if !is_member {
        PowerTier {
            rank: 0,
            perm_count: 0,
        }
    } else if is_owner && is_creator {
        PowerTier {
            rank: 4,
            perm_count: 16,
        }
    } else if is_owner {
        PowerTier {
            rank: 3,
            perm_count: 16,
        }
    } else if perms.contains(Permission::ManageMembers) || perms.contains(Permission::ManageRoles) {
        PowerTier {
            rank: 2,
            perm_count: perms.bits().count_ones() as u8,
        }
    } else {
        PowerTier {
            rank: 1,
            perm_count: perms.bits().count_ones() as u8,
        }
    }
}

/// Whether `a` is greater than or equal to `b` in the `PowerTier` total order.
pub fn power_tier_ge(a: PowerTier, b: PowerTier) -> bool {
    a.rank > b.rank || (a.rank == b.rank && a.perm_count >= b.perm_count)
}

/// Last-writer-wins slot protection rule for DAG state resolution.
///
/// A concurrent lower-tier writer cannot overwrite a slot written by a
/// higher-tier writer unless the previous writer is a causal ancestor.
pub fn lww_slot_allowed(
    existing: Option<PowerTier>,
    writer: PowerTier,
    existing_is_causal_ancestor: bool,
) -> bool {
    match existing {
        None => true,
        Some(prev) => existing_is_causal_ancestor || power_tier_ge(writer, prev),
    }
}

/// RBAC Rule 1 & Rule 2 role assignment check:
/// - Only an owner may assign `OWNER_ROLE`.
/// - Non-owner roles must exist and be included in the actor's permissions.
pub fn can_assign_role_decision(
    actor_is_owner: bool,
    actor_perms: Permissions,
    target_is_owner_role: bool,
    target_role_perms: Option<Permissions>,
) -> bool {
    if target_is_owner_role {
        actor_is_owner
    } else {
        match target_role_perms {
            Some(role_perms) => actor_perms.includes(role_perms),
            None => false,
        }
    }
}

/// RBAC non-escalation check for modifying an existing role: the actor must
/// hold `ManageRoles` and include both the role's current and new permissions.
pub fn can_change_role_decision(
    actor_perms: Permissions,
    current_perms: Permissions,
    new_perms: Permissions,
) -> bool {
    actor_perms.contains(Permission::ManageRoles)
        && actor_perms.includes(current_perms.union(new_perms))
}

/// RBAC Rule 6 check: prevents demoting or removing the last owner of a
/// workspace.
pub fn preserves_workspace_owner(
    target_is_owner_role: bool,
    new_is_owner_role: bool,
    owner_count: usize,
) -> bool {
    !(target_is_owner_role && !new_is_owner_role && owner_count <= 1)
}

/// Universal single-dominating-key predicate (threat model, C5):
/// key replacement is no longer needed if and only if there is exactly one
/// active workspace key and it causally dominates every accepted member
/// removal and every active member's latest device revocation.
pub fn needs_key_replacement_decision(
    active_key_count: usize,
    all_removals_dominated: bool,
    all_revocations_covered: bool,
) -> bool {
    if active_key_count != 1 {
        true
    } else {
        !(all_removals_dominated && all_revocations_covered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_classification_handles_extremes_without_overflow() {
        assert_eq!(classify_auth_entry_fork(5, 5, true), AuthEntryFork::None);
        assert_eq!(
            classify_auth_entry_fork(5, 5, false),
            AuthEntryFork::SecondEntry
        );
        assert_eq!(
            classify_auth_entry_fork(6, 5, false),
            AuthEntryFork::OtherHistory
        );
        assert_eq!(classify_auth_entry_fork(7, 5, false), AuthEntryFork::None);
        assert_eq!(
            classify_auth_entry_fork(u64::MAX, u64::MAX, true),
            AuthEntryFork::None
        );
        assert_eq!(
            classify_auth_entry_fork(u64::MAX, u64::MAX, false),
            AuthEntryFork::SecondEntry
        );
    }

    #[test]
    fn v2_write_mode_never_downgrades_v2_workspace() {
        let active = evaluate_v2_write_mode(V2WriteModeInput {
            has_active_v2_key: true,
            is_v2: true,
            server_dag_v2: false,
            is_full_device: false,
            deleted: false,
            has_write_permission: false,
            has_pending_v1_auth: true,
        });
        assert_eq!(active, V2WriteMode::UseActiveV2Key);

        let missing = evaluate_v2_write_mode(V2WriteModeInput {
            has_active_v2_key: false,
            is_v2: true,
            server_dag_v2: true,
            is_full_device: true,
            deleted: false,
            has_write_permission: true,
            has_pending_v1_auth: false,
        });
        assert_eq!(missing, V2WriteMode::FailClosedNoV2Key);
    }

    #[test]
    fn rbac_and_lww_invariants() {
        assert!(!can_assign_role_decision(
            false,
            Permissions::ALL,
            true,
            None
        ));
        assert!(can_assign_role_decision(true, Permissions::ALL, true, None));
        assert!(!preserves_workspace_owner(true, false, 1));
        assert!(preserves_workspace_owner(true, false, 2));

        let owner = compute_power_tier(true, true, false, Permissions::ALL);
        let sub_admin = compute_power_tier(
            true,
            false,
            false,
            Permissions::of(&[Permission::ManageMembers]),
        );
        assert!(!lww_slot_allowed(Some(owner), sub_admin, false));
        assert!(lww_slot_allowed(Some(owner), sub_admin, true));
    }
}
