//! Authorization DAG insertion, frontier queries, and entry normalization.

use super::*;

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
        // boundary: ONLY `ReplaceWorkspaceKeyV2(ProtocolUpgrade)` or
        // `DeleteWorkspace` attaching to the latest known legacy v1 sequence
        // may bridge v1 -> v2.
        let has_legacy_parent = entry.tbs.parents.iter().any(|p| {
            matches!(
                self.nodes.get(p).map(|n| n.origin),
                Some(NodeOrigin::LegacyV1 { .. })
            )
        });
        if has_legacy_parent {
            let is_legacy_bridge = matches!(
                &entry.tbs.operation,
                OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::ProtocolUpgrade,
                    ..
                }) | OperationV2::DeleteWorkspace
            );
            let latest_legacy = self
                .legacy_sequences
                .last_key_value()
                .map(|(s, h)| (*s, *h));
            if !is_legacy_bridge
                || latest_legacy.is_none_or(|(_, tip)| entry.tbs.parents != vec![tip])
            {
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

    /// Whether the DAG contains any frozen legacy v1 entry (including a legacy
    /// v1 workspace root beneath later v2 entries).
    pub fn has_legacy_v1_entries(&self) -> bool {
        self.nodes
            .values()
            .any(|n| matches!(n.origin, NodeOrigin::LegacyV1 { .. }))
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
        heads.truncate(crate::federation::dag::MAX_FRONTIER_HEADS);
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

    /// Resolves `frontier` without mutating the internal cache (reusing any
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
        crate::authorization::check_senders(content)
            .map_err(|_| DagError::InvalidMetadataSender)?;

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
    content: &crate::federation::dag::AuthorizationEntryContentV2,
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
    content: &crate::federation::dag::AuthorizationEntryContentV2,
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
