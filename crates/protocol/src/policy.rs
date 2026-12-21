//! Pure security-invariant decision policies for the protocol core and client
//! engine.
//!
//! All functions in this module are total, deterministic, and I/O-free so that
//! both `refmd-engine` and `refmd-protocol`'s state resolution share a single
//! source of truth whose safety invariants are machine-checked in Lean 4 via
//! `hax` (`crates/protocol/lean/`).

#![allow(clippy::manual_range_contains)]

use crate::authorization::{Permission, Permissions};
use crate::wire::{Error, Hash, Id};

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

// ---------------------------------------------------------------------------
// Sender counter & AES-GCM generation rollover (wire format, section 3.2)
// ---------------------------------------------------------------------------

/// Maximum encryptions permitted under a single sender key generation (`2^31 - 1`).
pub const SENDER_COUNTER_LIMIT: u32 = (1 << 31) - 1;

/// Reserves `count` encryptions against an optional persisted `(generation, reserved)`
/// pair, returning the updated `(generation, reserved)` state.
///
/// Rejects `count == 0`, `count > SENDER_COUNTER_LIMIT`, and generation rollover
/// past `u32::MAX`.
pub fn reserve_counter_batch(current: Option<(u32, u32)>, count: u32) -> Result<(u32, u32), Error> {
    if count == 0 || count > SENDER_COUNTER_LIMIT {
        return Err(Error::InvalidValue);
    }
    match current {
        Some((generation, reserved)) => {
            let total = (reserved as u64) + (count as u64);
            if total <= (SENDER_COUNTER_LIMIT as u64) {
                Ok((generation, total as u32))
            } else {
                let next_gen = generation.checked_add(1).ok_or(Error::InvalidValue)?;
                Ok((next_gen, count))
            }
        }
        None => Ok((0, count)),
    }
}

// ---------------------------------------------------------------------------
// Directed taint propagation for key-chain quarantine (no sibling over-quarantine)
// ---------------------------------------------------------------------------

/// Performs one reverse-dependency taint propagation pass over directed
/// `(child, parent)` edges: if `tainted[parent]` is true and both endpoints are
/// in bounds, marks `tainted[child] = true`. Returns whether any bit changed.
pub fn propagate_taint_pass(tainted: &mut [bool], edges: &[(usize, usize)]) -> bool {
    let mut changed = false;
    let mut i: usize = 0;
    while i < edges.len() {
        let (child, parent) = edges[i];
        if child < tainted.len() && parent < tainted.len() && tainted[parent] && !tainted[child] {
            tainted[child] = true;
            changed = true;
        }
        i += 1;
    }
    changed
}

/// Computes the exact set of quarantined nodes in a local parent-dependency
/// graph given `locally_bad[node]` and directed `(child, parent)` edges.
///
/// A node is tainted if and only if it is locally bad or has a directed path
/// through parent edges to a locally bad ancestor. Clean sibling branches are
/// never tainted.
pub fn compute_tainted_nodes(locally_bad: &[bool], edges: &[(usize, usize)]) -> Vec<bool> {
    let n = locally_bad.len();
    let mut tainted = Vec::with_capacity(n);
    let mut i: usize = 0;
    while i < n {
        tainted.push(locally_bad[i]);
        i += 1;
    }
    let mut round: usize = 0;
    while round < n {
        if !propagate_taint_pass(&mut tainted, edges) {
            break;
        }
        round += 1;
    }
    tainted
}

// ---------------------------------------------------------------------------
// Strict loopback host validator (prevents http:// downgrade / userinfo bypass)
// ---------------------------------------------------------------------------

/// Validates an ASCII decimal port slice (`1..=5` digits, numeric value `1..=65535`).
pub fn is_valid_port_bytes(port: &[u8]) -> bool {
    if port.is_empty() || port.len() > 5 {
        return false;
    }
    if port[0] == b'0' {
        return false;
    }
    let mut value: u32 = 0;
    let mut i: usize = 0;
    while i < port.len() {
        let b = port[i];
        if b < b'0' || b > b'9' {
            return false;
        }
        value = value * 10 + ((b - b'0') as u32);
        i += 1;
    }
    value >= 1 && value <= 65535
}

/// Parses one decimal IPv4 octet (`1..=3` ASCII digits, value `0..=255`).
pub fn is_valid_ipv4_octet(bytes: &[u8], start: usize, end: usize) -> bool {
    if start >= end || end > bytes.len() || end - start > 3 {
        return false;
    }
    let mut value: u32 = 0;
    let mut i: usize = start;
    while i < end {
        let b = bytes[i];
        if b < b'0' || b > b'9' {
            return false;
        }
        value = value * 10 + ((b - b'0') as u32);
        i += 1;
    }
    value <= 255
}

/// Checks whether `bytes` is a strict IPv4 loopback literal `127.<o1>.<o2>.<o3>`
/// where each octet is 1..=3 ASCII digits with value `0..=255`.
pub fn is_ipv4_loopback_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 7 || bytes.len() > 15 {
        return false;
    }
    if bytes[0] != b'1' || bytes[1] != b'2' || bytes[2] != b'7' || bytes[3] != b'.' {
        return false;
    }
    let mut dot_count: usize = 0;
    let mut octet_start: usize = 4;
    let mut i: usize = 4;
    while i < bytes.len() {
        if bytes[i] == b'.' {
            if !is_valid_ipv4_octet(bytes, octet_start, i) {
                return false;
            }
            dot_count += 1;
            octet_start = i + 1;
        }
        i += 1;
    }
    dot_count == 2 && is_valid_ipv4_octet(bytes, octet_start, bytes.len())
}

/// Checks whether `bytes` equals ASCII `"localhost"`.
pub fn is_localhost_bytes(bytes: &[u8]) -> bool {
    bytes.len() == 9
        && bytes[0] == b'l'
        && bytes[1] == b'o'
        && bytes[2] == b'c'
        && bytes[3] == b'a'
        && bytes[4] == b'l'
        && bytes[5] == b'h'
        && bytes[6] == b'o'
        && bytes[7] == b's'
        && bytes[8] == b't'
}

/// Returns whether `bytes` contains any authority/URL separator or control
/// character (`@`, `/`, `\`, `?`, `#`, or `<= b' '`).
pub fn has_forbidden_host_byte(bytes: &[u8]) -> bool {
    let mut k: usize = 0;
    while k < bytes.len() {
        let b = bytes[k];
        if b == b'@' || b == b'/' || b == b'\\' || b == b'?' || b == b'#' || b <= b' ' {
            return true;
        }
        k += 1;
    }
    false
}

/// Scans `bytes` for `:` separators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColonScan {
    None,
    Single(usize),
    Multiple,
}

/// Counts colons in `bytes`, returning `Single(pos)` iff exactly one `:` exists.
pub fn scan_colons(bytes: &[u8]) -> ColonScan {
    let mut result = ColonScan::None;
    let mut i: usize = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            match result {
                ColonScan::None => result = ColonScan::Single(i),
                ColonScan::Single(_) | ColonScan::Multiple => return ColonScan::Multiple,
            }
        }
        i += 1;
    }
    result
}

/// Checks whether `bytes` is a strict loopback host (with optional `:port`).
///
/// Accepts ONLY `localhost`, `127.<0-255>.<0-255>.<0-255>`, or `[::1]`
/// (optionally followed by `:<1-65535>`). Rejects userinfo (`@`), paths (`/`),
/// queries (`?`), fragments (`#`), whitespace, and trailing host suffixes.
pub fn is_loopback_host_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || has_forbidden_host_byte(bytes) {
        return false;
    }
    if bytes[0] == b'[' {
        // Must be exactly "[::1]" or "[::1]:<port>".
        if bytes.len() < 5
            || bytes[1] != b':'
            || bytes[2] != b':'
            || bytes[3] != b'1'
            || bytes[4] != b']'
        {
            return false;
        }
        if bytes.len() == 5 {
            true
        } else {
            bytes[5] == b':' && is_valid_port_bytes(&bytes[6..])
        }
    } else {
        match scan_colons(bytes) {
            ColonScan::Multiple => false,
            ColonScan::Single(pos) => {
                is_valid_port_bytes(&bytes[pos + 1..])
                    && (is_localhost_bytes(&bytes[..pos]) || is_ipv4_loopback_bytes(&bytes[..pos]))
            }
            ColonScan::None => is_localhost_bytes(bytes) || is_ipv4_loopback_bytes(bytes),
        }
    }
}

// ---------------------------------------------------------------------------
// RFC 9162 Merkle tree split point
// ---------------------------------------------------------------------------

/// The largest power of two strictly smaller than `size`, for `size >= 2`
/// (returns `0` when `size < 2`).
pub fn merkle_split(size: usize) -> usize {
    if size < 2 {
        return 0;
    }
    let mut split: usize = 1;
    while split < size - split {
        split += split;
    }
    split
}

// ---------------------------------------------------------------------------
// Canonical strictly-sorted hash list verification
// ---------------------------------------------------------------------------

/// Lexicographic strict `<` on two 48-byte SHA-384 hashes.
pub fn hash_lt(a: &Hash, b: &Hash) -> bool {
    let mut i: usize = 0;
    while i < 48 {
        if a.0[i] < b.0[i] {
            return true;
        }
        if a.0[i] > b.0[i] {
            return false;
        }
        i += 1;
    }
    false
}

/// Returns whether `hashes` is strictly ascending with no duplicates.
pub fn is_strictly_sorted_hashes(hashes: &[Hash]) -> bool {
    let mut i: usize = 1;
    while i < hashes.len() {
        if !hash_lt(&hashes[i - 1], &hashes[i]) {
            return false;
        }
        i += 1;
    }
    true
}

// ---------------------------------------------------------------------------
// Condorcet-free lexicographic snapshot dominance predicate
// ---------------------------------------------------------------------------

/// Strict lexicographic dominance `lex(covers_superset, auth_dominance)` given
/// the pairwise coverage and authorization preorder outcomes between `a` and `b`.
pub fn snapshot_lex_dominates(
    a_cov_b: bool,
    b_cov_a: bool,
    a_auth_b: bool,
    b_auth_a: bool,
) -> bool {
    if !a_cov_b {
        false
    } else if !b_cov_a {
        true
    } else {
        a_auth_b && !b_auth_a
    }
}

// ---------------------------------------------------------------------------
// Recovery key 280-bit Crockford Base32 bit packing & padding check
// ---------------------------------------------------------------------------

/// Extracts the `index`-th 5-bit group (`0 <= index < 56`) from a 35-byte
/// (280-bit) recovery key payload.
pub fn pack_recovery_five_bits(bytes: &[u8; 35], index: usize) -> u8 {
    let mut value: u8 = 0;
    let mut bit: usize = 0;
    while bit < 5 {
        let position = index * 5 + bit;
        let byte_idx = position / 8;
        let shift = 7 - (position % 8);
        let set = (bytes[byte_idx] >> shift) & 1;
        value = (value << 1) | set;
        bit += 1;
    }
    value
}

/// Reassembles 56 5-bit values into 35 bytes (280 bits), rejecting any value
/// `>= 32` and rejecting non-zero 4-bit padding in `bits[32] >> 4`.
pub fn unpack_recovery_280(values: &[u8; 56]) -> Result<[u8; 35], Error> {
    let mut bits = [0u8; 35];
    let mut index: usize = 0;
    while index < 56 {
        let value = values[index];
        if value >= 32 {
            return Err(Error::InvalidValue);
        }
        let mut bit: usize = 0;
        while bit < 5 {
            if ((value >> (4 - bit)) & 1) == 1 {
                let position = index * 5 + bit;
                let byte_idx = position / 8;
                let mask = 0x80u8 >> (position % 8);
                bits[byte_idx] |= mask;
            }
            bit += 1;
        }
        index += 1;
    }
    if (bits[32] >> 4) != 0 {
        return Err(Error::InvalidValue);
    }
    Ok(bits)
}

// ---------------------------------------------------------------------------
// Federated handle localpart syntax validator
// ---------------------------------------------------------------------------

/// Whether byte `b` is lowercase ASCII alphanumeric (`a..=z` or `0..=9`).
pub fn is_ascii_lower_alnum(b: u8) -> bool {
    (b >= b'a' && b <= b'z') || (b >= b'0' && b <= b'9')
}

/// Validates the syntax of a federated handle localpart (`3..=32` bytes,
/// lowercase alphanumeric start/end, allowed `[a-z0-9._-]`, no `".."`).
pub fn is_valid_handle_localpart_syntax(bytes: &[u8]) -> bool {
    if bytes.len() < 3 || bytes.len() > 32 {
        return false;
    }
    if !is_ascii_lower_alnum(bytes[0]) || !is_ascii_lower_alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    let mut i: usize = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !(is_ascii_lower_alnum(b) || b == b'.' || b == b'_' || b == b'-') {
            return false;
        }
        if i > 0 && bytes[i - 1] == b'.' && b == b'.' {
            return false;
        }
        i += 1;
    }
    true
}

// ---------------------------------------------------------------------------
// Canonical server name syntax validator (federation, S2S)
// ---------------------------------------------------------------------------

/// Validates a canonical server-name port suffix (`1..=5` ASCII digits, no
/// leading `'0'`, numeric value `443` or `1024..=65535`).
pub fn is_valid_server_port_bytes(port: &[u8]) -> bool {
    if port.is_empty() || port.len() > 5 {
        return false;
    }
    if port[0] == b'0' {
        return false;
    }
    let mut value: u32 = 0;
    let mut i: usize = 0;
    while i < port.len() {
        let b = port[i];
        if b < b'0' || b > b'9' {
            return false;
        }
        value = value * 10 + ((b - b'0') as u32);
        i += 1;
    }
    value == 443 || (value >= 1024 && value <= 65535)
}

/// Validates a canonical lowercase server host (`example.com`, `1..=253` bytes,
/// at least 2 dot-separated labels, each label `1..=63` bytes of `[a-z0-9-]`,
/// no leading/trailing `-`, and TLD not all digits).
pub fn is_valid_server_host_bytes(host: &[u8]) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host[0] == b'.' || host[host.len() - 1] == b'.' {
        return false;
    }
    let mut i: usize = 0;
    let mut label_len: usize = 0;
    let mut dot_count: usize = 0;
    let mut label_all_digits: bool = true;
    let mut prev_was_hyphen: bool = false;
    while i < host.len() {
        let b = host[i];
        if b == b'.' {
            if label_len == 0 || label_len > 63 || prev_was_hyphen {
                return false;
            }
            dot_count += 1;
            label_len = 0;
            label_all_digits = true;
            prev_was_hyphen = false;
        } else {
            if !(is_ascii_lower_alnum(b) || b == b'-') {
                return false;
            }
            if label_len == 0 && b == b'-' {
                return false;
            }
            if b < b'0' || b > b'9' {
                label_all_digits = false;
            }
            prev_was_hyphen = b == b'-';
            label_len += 1;
            if label_len > 63 {
                return false;
            }
        }
        i += 1;
    }
    dot_count >= 1 && label_len >= 1 && label_len <= 63 && !prev_was_hyphen && !label_all_digits
}

/// Validates a canonical lowercase server name (`example.com` or
/// `example.com:8448`, `1..=255` bytes).
///
/// Rejects empty strings, overlong names, uppercase ASCII, whitespace/control
/// bytes, userinfo (`@`), paths (`/`), brackets (`[`, `]`), IP literals,
/// all-numeric TLDs, and ports outside `{443} ∪ 1024..=65535`.
pub fn is_valid_server_name_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > 255 {
        return false;
    }
    match scan_colons(bytes) {
        ColonScan::Multiple => false,
        ColonScan::Single(pos) => {
            is_valid_server_port_bytes(&bytes[pos + 1..])
                && is_valid_server_host_bytes(&bytes[..pos])
        }
        ColonScan::None => is_valid_server_host_bytes(bytes),
    }
}

// ---------------------------------------------------------------------------
// Resource purge tombstone permanent-refusal policy
// ---------------------------------------------------------------------------

/// Whether a resource object may be admitted given whether the resource has
/// been permanently purged by a verified `ResourcePurgeTombstone`.
///
/// Once purged, all content, resource-key, and trash admissions
/// (`is_control_tombstone == false`) are permanently rejected; only control
/// purge tombstones (`is_control_tombstone == true`) may still be processed.
pub fn can_admit_after_purge(purged: bool, is_control_tombstone: bool) -> bool {
    !purged || is_control_tombstone
}

/// Whether an actor is authorized to issue a `ResourcePurgeTombstone`.
///
/// Requires either workspace ownership (`is_owner`) or the explicit
/// `Permission::Purge` permission bit.
pub fn can_purge_resource_decision(actor_perms: Permissions, is_owner: bool) -> bool {
    is_owner || actor_perms.contains(Permission::Purge)
}

// ---------------------------------------------------------------------------
// DAG maximal-key dominance, tie-break, and federated invite admission
// ---------------------------------------------------------------------------

/// Byte-wise equality for two 48-byte SHA-384 hashes.
pub fn hash_eq(a: &Hash, b: &Hash) -> bool {
    let mut i: usize = 0;
    while i < 48 {
        if a.0[i] != b.0[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether `key_id` is maximal (not superseded by any parent reference in
/// `parents`).
pub fn is_maximal_key(key_id: &Hash, parents: &[Hash]) -> bool {
    let mut i: usize = 0;
    while i < parents.len() {
        if hash_eq(&parents[i], key_id) {
            return false;
        }
        i += 1;
    }
    true
}

/// Deterministic, commutative, associative tie-break between two competing key
/// IDs: selects the lexicographically greater 48-byte hash so every replica
/// converges to the same dominant key independent of arrival order.
pub fn select_dominant_key_id(a: &Hash, b: &Hash) -> Hash {
    if hash_lt(a, b) { *b } else { *a }
}

/// Whether a federated `AcceptInvite` operation may be accepted during DAG
/// state resolution.
///
/// Consumed (replayed), expired, unauthorized, or improperly signed invites
/// are always rejected.
pub fn can_accept_federated_invite_decision(
    invite_consumed: bool,
    expired: bool,
    inviter_can_invite: bool,
    sigs_valid: bool,
) -> bool {
    !invite_consumed && !expired && inviter_can_invite && sigs_valid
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

    #[test]
    fn taint_propagation_never_quarantines_clean_sibling_branches() {
        // Merge key 0 depends on honest sibling 1 and poisoned branch 2 (which depends on bad 3).
        let locally_bad = [false, false, false, true];
        let edges = [(0, 1), (0, 2), (2, 3)];
        let tainted = compute_tainted_nodes(&locally_bad, &edges);
        assert_eq!(tainted, vec![true, false, true, true]);
    }

    #[test]
    fn loopback_validator_rejects_userinfo_suffix_and_non_numeric_octets() {
        for ok in [
            "localhost",
            "localhost:4000",
            "127.0.0.1",
            "127.255.0.1:8080",
            "[::1]",
            "[::1]:4000",
        ] {
            assert!(is_loopback_host_bytes(ok.as_bytes()), "expected ok: {ok}");
        }
        for bad in [
            "",
            "[::1]@evil.com",
            "[::1].evil.com",
            "[::1]:0",
            "[::1]:70000",
            "127.evil.co.uk",
            "127.0.1@evil.com",
            "127.0.0.256",
            "127.0.0.1:0",
            "localhost@evil.com",
            "localhost:80:80",
            "example.com",
        ] {
            assert!(
                !is_loopback_host_bytes(bad.as_bytes()),
                "expected reject: {bad}"
            );
        }
    }

    #[test]
    fn counter_batch_enforces_limit_and_overflow() {
        assert_eq!(reserve_counter_batch(None, 0), Err(Error::InvalidValue));
        assert_eq!(
            reserve_counter_batch(None, SENDER_COUNTER_LIMIT + 1),
            Err(Error::InvalidValue)
        );
        assert_eq!(reserve_counter_batch(None, 5), Ok((0, 5)));
        assert_eq!(
            reserve_counter_batch(Some((0, SENDER_COUNTER_LIMIT)), 1),
            Ok((1, 1))
        );
        assert_eq!(
            reserve_counter_batch(Some((u32::MAX, SENDER_COUNTER_LIMIT)), 1),
            Err(Error::InvalidValue)
        );
    }

    #[test]
    fn recovery_bit_pack_unpack_round_trips_and_rejects_nonzero_padding() {
        let mut payload = [0u8; 35];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37);
        }
        payload[32] &= 0x0f; // 4 high padding bits must be zero
        let mut vals = [0u8; 56];
        for (i, v) in vals.iter_mut().enumerate() {
            *v = pack_recovery_five_bits(&payload, i);
            assert!(*v < 32);
        }
        assert_eq!(unpack_recovery_280(&vals), Ok(payload));

        // Flip one of the 4 padding bits -> must reject
        let mut bad_payload = payload;
        bad_payload[32] |= 0x10;
        let mut bad_vals = [0u8; 56];
        for (i, v) in bad_vals.iter_mut().enumerate() {
            *v = pack_recovery_five_bits(&bad_payload, i);
        }
        assert_eq!(unpack_recovery_280(&bad_vals), Err(Error::InvalidValue));
    }

    #[test]
    fn merkle_split_power_of_two_bounds() {
        assert_eq!(merkle_split(0), 0);
        assert_eq!(merkle_split(1), 0);
        for n in 2..=257 {
            let s = merkle_split(n);
            assert!(s.is_power_of_two());
            assert!(s < n && n <= s * 2);
        }
    }

    #[test]
    fn server_name_purge_maximal_key_and_invite_policies() {
        assert!(is_valid_server_name_bytes(b"example.com"));
        assert!(is_valid_server_name_bytes(b"example.com:443"));
        assert!(is_valid_server_name_bytes(b"sub.example.com:8448"));
        for bad in [
            b"".as_slice(),
            b"EXAMPLE.COM",
            b"example.com/path",
            b"user@example.com",
            b"example.com:80",
            b"example.com:0443",
            b"127.0.0.1",
            b"[::1]",
            b"localhost",
        ] {
            assert!(!is_valid_server_name_bytes(bad));
        }

        assert!(!can_admit_after_purge(true, false));
        assert!(can_admit_after_purge(true, true));
        assert!(can_admit_after_purge(false, false));
        assert!(!can_purge_resource_decision(Permissions::of(&[]), false));
        assert!(can_purge_resource_decision(Permissions::of(&[]), true));
        assert!(can_purge_resource_decision(
            Permissions::of(&[Permission::Purge]),
            false
        ));

        let a = Hash([1u8; 48]);
        let b = Hash([2u8; 48]);
        let c = Hash([3u8; 48]);
        assert!(is_maximal_key(&c, &[a, b]));
        assert!(!is_maximal_key(&a, &[a, b]));
        assert_eq!(select_dominant_key_id(&a, &b), b);
        assert_eq!(select_dominant_key_id(&b, &a), b);
        assert_eq!(
            select_dominant_key_id(&select_dominant_key_id(&a, &b), &c),
            select_dominant_key_id(&a, &select_dominant_key_id(&b, &c))
        );

        assert!(!can_accept_federated_invite_decision(
            true, false, true, true
        ));
        assert!(!can_accept_federated_invite_decision(
            false, true, true, true
        ));
        assert!(!can_accept_federated_invite_decision(
            false, false, false, true
        ));
        assert!(!can_accept_federated_invite_decision(
            false, false, true, false
        ));
        assert!(can_accept_federated_invite_decision(
            false, false, true, true
        ));
    }
}
