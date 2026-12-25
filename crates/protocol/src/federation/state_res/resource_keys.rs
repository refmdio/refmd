//! Resource Key DAG and monotonic base snapshot selection (v2).

use super::*;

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceKeyDag {
    pub(crate) nodes: BTreeMap<Hash, ResourceKeyNode>,
    /// Links that have wrapped each `resource_key_id`.
    pub(crate) link_wraps: BTreeMap<Hash, BTreeSet<Id>>,
    /// Keys quarantined after `previous_keys` unchain verification failed.
    pub(crate) poisoned: BTreeSet<Hash>,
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
