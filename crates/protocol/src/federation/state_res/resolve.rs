//! Two-pass dynamic power-tier DAG state resolution.

use super::*;

/// Per-resolution mutable scratchpad carried across Pass 1 and Pass 2.
struct ResolutionScratch {
    seniority_counter: u64,
    role_writers: BTreeMap<Id, SlotWriter>,
    member_role_writers: BTreeMap<Id, SlotWriter>,
    settings_writer: Option<SlotWriter>,
    link_writers: BTreeMap<Id, SlotWriter>,
    seen_audit_pks: Vec<KemPublicKey>,
    audit_removal_nodes: BTreeSet<Hash>,
}

impl ResolutionScratch {
    fn new() -> Self {
        Self {
            seniority_counter: 1,
            role_writers: BTreeMap::new(),
            member_role_writers: BTreeMap::new(),
            settings_writer: None,
            link_writers: BTreeMap::new(),
            seen_audit_pks: Vec::new(),
            audit_removal_nodes: BTreeSet::new(),
        }
    }
}

/// Verified author context for applying a standard member-authored DAG node.
struct AuthorContext<'a> {
    node: &'a DagNode,
    hash: Hash,
    author_log: &'a AccountLog,
    author_member_role: Id,
    perms: Permissions,
    is_owner: bool,
    full_device: bool,
    tier: PowerTier,
    my_ancestors: Option<&'a BTreeSet<Hash>>,
}

impl AuthorContext<'_> {
    fn lww_allowed(&self, prev: Option<&SlotWriter>) -> bool {
        let causal =
            prev.is_some_and(|w| self.my_ancestors.is_some_and(|set| set.contains(&w.entry)));
        lww_slot_allowed(prev.map(|w| w.tier), self.tier, causal)
    }
}

impl AuthorizationDag {
    // ---- Two-Pass Dynamic Power-Tier State Resolution ----

    pub(super) fn resolve_uncached(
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

        let mut scratch = ResolutionScratch::new();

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

        self.run_pass(&power_nodes, &ancestors, accounts, &mut state, &mut scratch);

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

        self.run_pass(&op_nodes, &ancestors, accounts, &mut state, &mut scratch);

        // Compute maximal active workspace keys (antichain over key_parents / entry ancestry).
        state.active_workspace_keys =
            maximal_key_ids(&state.workspace_keys, |key| &key.key_parents);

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
        state.active_audit_keys = maximal_key_ids(&state.audit_keys, |key| &key.key_parents);
        state.audit_pending = if state.active_audit_keys.is_empty() {
            false
        } else if state.active_audit_keys.len() > 1 {
            true
        } else {
            let only_ak_id = *state.active_audit_keys.iter().next().unwrap();
            let only_ak_entry = state.audit_keys[&only_ak_id].entry_hash;
            let only_anc = ancestors.get(&only_ak_entry);
            !scratch
                .audit_removal_nodes
                .iter()
                .all(|rem| *rem == only_ak_entry || only_anc.is_some_and(|s| s.contains(rem)))
        };

        Ok(state)
    }

    fn run_pass(
        &self,
        pass_nodes: &BTreeSet<Hash>,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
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

            self.try_apply_node(next, ancestors, accounts, state, scratch);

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

    fn try_apply_node(
        &self,
        hash: Hash,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) {
        if state.deleted {
            return;
        }
        let node = &self.nodes[&hash];

        if !self.has_monotonic_author_sequence(hash, node, ancestors, accounts) {
            return;
        }

        // Special case: `AcceptInvite` is authored by the invitee (not yet a
        // member), authorized by the inviter's signed `FederatedInvite`.
        if matches!(node.operation, NormalizedOp::AcceptInvite { .. }) {
            self.try_apply_accept_invite(hash, node, ancestors, accounts, state, scratch);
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
        let ctx = AuthorContext {
            node,
            hash,
            author_log,
            author_member_role: author_member.role,
            perms,
            is_owner: state.is_owner(&node.author_account, &author_cert.kind),
            full_device: matches!(author_cert.kind, DeviceKind::Full),
            tier: self.author_power_tier(node, state, accounts),
            my_ancestors: ancestors.get(&hash),
        };

        let accepted = match &node.operation {
            NormalizedOp::CreateWorkspace { .. } | NormalizedOp::AcceptInvite { .. } => false,
            NormalizedOp::AddMember { .. }
            | NormalizedOp::ChangeMemberRole { .. }
            | NormalizedOp::RemoveMember { .. } => self.apply_membership_op(&ctx, state, scratch),
            NormalizedOp::DefineRole { .. }
            | NormalizedOp::ChangeRole { .. }
            | NormalizedOp::DeleteRole { .. } => self.apply_role_op(&ctx, state, scratch),
            NormalizedOp::CreateShareLink { .. }
            | NormalizedOp::ChangeShareLink { .. }
            | NormalizedOp::RevokeShareLink { .. } => {
                self.apply_share_link_op(&ctx, state, scratch)
            }
            NormalizedOp::ReplaceWorkspaceKey { .. } => {
                self.apply_replace_workspace_key(&ctx, ancestors, accounts, state, scratch)
            }
            NormalizedOp::SetAuditKey { .. } => self.apply_set_audit_key(&ctx, state, scratch),
            NormalizedOp::ChangeSettings { .. } | NormalizedOp::DeleteWorkspace => {
                self.apply_settings_or_delete_op(&ctx, state, scratch)
            }
        };

        if accepted {
            state.accepted_entries.insert(hash);
        }
    }

    /// Causal-ancestor monotonic `author_account_sequence` check across ALL
    /// non-revoked same-account ancestors in `ancestors[hash]` (covering both
    /// Pass 1 and Pass 2 ancestors so a Pass 1 child cannot regress past a
    /// Pass 2 ancestor's sequence).
    fn has_monotonic_author_sequence(
        &self,
        hash: Hash,
        node: &DagNode,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
    ) -> bool {
        let Some(anc_set) = ancestors.get(&hash) else {
            return true;
        };
        for &anc in anc_set {
            if let Some(anc_node) = self.nodes.get(&anc)
                && anc_node.author_account == node.author_account
                && accounts
                    .account_log(&anc_node.author_account)
                    .is_some_and(|l| l.device_revoked_at(&anc_node.author_certificate).is_none())
                && node.author_account_sequence < anc_node.author_account_sequence
            {
                return false;
            }
        }
        true
    }

    fn try_apply_accept_invite(
        &self,
        hash: Hash,
        node: &DagNode,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) {
        let NormalizedOp::AcceptInvite {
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
        else {
            return;
        };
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
                && accounts
                    .account_log(inviter_account)
                    .is_some_and(|l| l.device_revoked_at(&anc_node.author_certificate).is_none())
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
        let Some(inviter_perms) = state.effective_permissions(inviter_account, &inviter_cert.kind)
        else {
            return;
        };
        let inviter_owner = state.is_owner(inviter_account, &inviter_cert.kind);
        let inviter_can_invite = inviter_perms.contains(Permission::ManageMembers)
            && can_assign_role(state, inviter_owner, inviter_perms, *role);
        let invite_consumed = state.consumed_invites.contains(invite_hash);
        if !crate::policy::can_accept_federated_invite_decision(
            invite_consumed,
            false,
            inviter_can_invite,
            true,
        ) {
            return;
        }
        let inviter_tier = compute_power_tier(
            true,
            inviter_owner,
            *inviter_account == state.creator,
            inviter_perms,
        );
        let seniority = scratch.seniority_counter;
        scratch.seniority_counter += 1;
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
        scratch.member_role_writers.insert(
            *invitee_account,
            SlotWriter {
                entry: hash,
                tier: inviter_tier,
            },
        );
        state.accepted_entries.insert(hash);
    }

    fn apply_membership_op(
        &self,
        ctx: &AuthorContext<'_>,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) -> bool {
        match &ctx.node.operation {
            NormalizedOp::AddMember {
                account,
                identity_fingerprint,
                role,
                home_server,
            } => {
                if !ctx.perms.contains(Permission::ManageMembers)
                    || state.members.contains_key(account)
                    || !can_assign_role(state, ctx.is_owner, ctx.perms, *role)
                {
                    return false;
                }
                let seniority = scratch.seniority_counter;
                scratch.seniority_counter += 1;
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
                scratch.member_role_writers.insert(
                    *account,
                    SlotWriter {
                        entry: ctx.hash,
                        tier: ctx.tier,
                    },
                );
                true
            }
            NormalizedOp::ChangeMemberRole { account, role } => {
                if !ctx.perms.contains(Permission::ManageMembers)
                    || !ctx.lww_allowed(scratch.member_role_writers.get(account))
                    || !can_act_on_member(state, ctx.is_owner, ctx.perms, *account)
                    || !can_assign_role(state, ctx.is_owner, ctx.perms, *role)
                {
                    return false;
                }
                let Some(existing) = state.members.get(account).cloned() else {
                    return false;
                };
                // Rule 6: cannot demote the last owner.
                if !preserves_workspace_owner(
                    existing.role == Id::OWNER_ROLE,
                    *role == Id::OWNER_ROLE,
                    owner_count(state),
                ) {
                    return false;
                }
                let had_audit = role_has_audit(state, existing.role);
                let keeps_audit = role_has_audit(state, *role);
                if had_audit && !keeps_audit {
                    scratch.audit_removal_nodes.insert(ctx.hash);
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
                        m.seniority = scratch.seniority_counter;
                        scratch.seniority_counter += 1;
                    }
                }
                scratch.member_role_writers.insert(
                    *account,
                    SlotWriter {
                        entry: ctx.hash,
                        tier: ctx.tier,
                    },
                );
                true
            }
            NormalizedOp::RemoveMember { account } => {
                let self_remove = *account == ctx.node.author_account;
                let allowed = self_remove
                    || (ctx.perms.contains(Permission::ManageMembers)
                        && can_act_on_member(state, ctx.is_owner, ctx.perms, *account));
                if !allowed || !state.members.contains_key(account) {
                    return false;
                }
                let target = &state.members[account];
                // Rule 6: cannot remove the last owner.
                if !preserves_workspace_owner(
                    target.role == Id::OWNER_ROLE,
                    false,
                    owner_count(state),
                ) {
                    return false;
                }
                if role_has_audit(state, target.role) {
                    scratch.audit_removal_nodes.insert(ctx.hash);
                }
                state.members.remove(account);
                state.accepted_removals.insert(ctx.hash);
                true
            }
            _ => false,
        }
    }

    fn apply_role_op(
        &self,
        ctx: &AuthorContext<'_>,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) -> bool {
        match &ctx.node.operation {
            NormalizedOp::DefineRole {
                role,
                permissions,
                name,
            } => {
                if !ctx.perms.contains(Permission::ManageRoles)
                    || *role == Id::OWNER_ROLE
                    || state.roles.contains_key(role)
                    || !ctx.perms.includes(*permissions)
                {
                    return false;
                }
                state.roles.insert(*role, *permissions);
                state.role_names.insert(*role, name.clone());
                scratch.role_writers.insert(
                    *role,
                    SlotWriter {
                        entry: ctx.hash,
                        tier: ctx.tier,
                    },
                );
                true
            }
            NormalizedOp::ChangeRole {
                role,
                permissions,
                name,
            } => {
                if !ctx.lww_allowed(scratch.role_writers.get(role)) {
                    return false;
                }
                let Some(&current) = state.roles.get(role) else {
                    return false;
                };
                if !can_change_role_decision(ctx.perms, current, *permissions) {
                    return false;
                }
                if current.contains(Permission::ViewAudit)
                    && !permissions.contains(Permission::ViewAudit)
                    && state.members.values().any(|m| m.role == *role)
                {
                    scratch.audit_removal_nodes.insert(ctx.hash);
                }
                state.roles.insert(*role, *permissions);
                state.role_names.insert(*role, name.clone());
                scratch.role_writers.insert(
                    *role,
                    SlotWriter {
                        entry: ctx.hash,
                        tier: ctx.tier,
                    },
                );
                true
            }
            NormalizedOp::DeleteRole { role } => {
                if !ctx.perms.contains(Permission::ManageRoles)
                    || !ctx.lww_allowed(scratch.role_writers.get(role))
                {
                    return false;
                }
                let Some(&current) = state.roles.get(role) else {
                    return false;
                };
                let in_use = state.members.values().any(|m| m.role == *role);
                if in_use || !ctx.perms.includes(current) {
                    return false;
                }
                state.roles.remove(role);
                state.role_names.remove(role);
                scratch.role_writers.remove(role);
                true
            }
            _ => false,
        }
    }

    fn apply_share_link_op(
        &self,
        ctx: &AuthorContext<'_>,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) -> bool {
        match &ctx.node.operation {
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
                let needed = crate::authorization::required_for_level(*level);
                if !ctx.perms.includes(needed) || state.links.contains_key(link) {
                    return false;
                }
                state.links.insert(
                    *link,
                    ResolvedShareLink {
                        link: *link,
                        resource: *resource,
                        level: *level,
                        creator: ctx.node.author_account,
                        expires: *expires,
                        guest_limit: *guest_limit,
                        grant_key: grant_key.clone(),
                        access_token: *access_token,
                        invitee_name: invitee_name.clone(),
                        revoked_by: None,
                    },
                );
                scratch.link_writers.insert(
                    *link,
                    SlotWriter {
                        entry: ctx.hash,
                        tier: ctx.tier,
                    },
                );
                true
            }
            NormalizedOp::ChangeShareLink {
                link,
                expires,
                guest_limit,
            } => {
                if !ctx.lww_allowed(scratch.link_writers.get(link)) {
                    return false;
                }
                let Some(existing) = state.links.get_mut(link) else {
                    return false;
                };
                let can_manage = ctx.perms.contains(Permission::ManageSharing)
                    || (existing.creator == ctx.node.author_account
                        && ctx.perms.contains(Permission::Share));
                if existing.revoked_by.is_some() || !can_manage {
                    return false;
                }
                existing.expires = *expires;
                existing.guest_limit = *guest_limit;
                scratch.link_writers.insert(
                    *link,
                    SlotWriter {
                        entry: ctx.hash,
                        tier: ctx.tier,
                    },
                );
                true
            }
            NormalizedOp::RevokeShareLink { link } => {
                let Some(existing) = state.links.get_mut(link) else {
                    return false;
                };
                let expired = existing.expires.is_some_and(|exp| ctx.node.created >= exp);
                let can_manage = expired
                    || ctx.perms.contains(Permission::ManageSharing)
                    || (existing.creator == ctx.node.author_account
                        && ctx.perms.contains(Permission::Share));
                if existing.revoked_by.is_some() || !can_manage {
                    return false;
                }
                existing.revoked_by = Some(ctx.hash);
                true
            }
            _ => false,
        }
    }

    fn apply_replace_workspace_key(
        &self,
        ctx: &AuthorContext<'_>,
        ancestors: &BTreeMap<Hash, BTreeSet<Hash>>,
        accounts: &impl Accounts,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) -> bool {
        let NormalizedOp::ReplaceWorkspaceKey {
            reason,
            key_id,
            key_parents,
            covered_accounts,
            is_legacy_key,
        } = &ctx.node.operation
        else {
            return false;
        };
        // Reject duplicate key_id (prevents cycle / overwrite attacks).
        if !ctx.full_device || state.workspace_keys.contains_key(key_id) {
            return false;
        }
        let active_wk_ids = maximal_key_ids(&state.workspace_keys, |wk| &wk.key_parents);
        // For legacy v1 entries (linear epoch chain), automatically link
        // `key_parents` to all currently maximal legacy keys so v1 epochs
        // supersede their predecessor cleanly.
        let effective_key_parents: Vec<Hash> = if *is_legacy_key && key_parents.is_empty() {
            active_wk_ids
                .iter()
                .copied()
                .filter(|id| state.workspace_keys[id].is_legacy_v1)
                .collect()
        } else {
            key_parents.clone()
        };

        // Every parent key must exist AND its entry must lie in the causal past
        // of this rotation entry.
        let parents_valid = effective_key_parents.iter().all(|p| {
            state.workspace_keys.get(p).is_some_and(|wk| {
                ctx.my_ancestors
                    .is_some_and(|anc| anc.contains(&wk.entry_hash))
            })
        });

        // Validate every `covered_accounts` entry against known verified
        // account logs (blocking forged `u64::MAX` values).
        let covered_valid = covered_accounts.iter().all(|c| {
            accounts
                .account_log(&c.account)
                .is_some_and(|log| c.sequence <= log.sequence())
        });

        let current_active_entries: Vec<Hash> = active_wk_ids
            .iter()
            .map(|id| state.workspace_keys[id].entry_hash)
            .collect();

        let reason_ok = match reason {
            KeyReplacementReasonV2::Manual => ctx.perms.contains(Permission::ManageMembers),
            KeyReplacementReasonV2::MemberRemoved => {
                // Allowed only when an accepted removal is not yet universally
                // dominated by a unique active key.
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
                    .get(&ctx.node.author_account)
                    .copied()
                    .unwrap_or(0);
                ctx.author_log
                    .revoked_device_between(covered_prev, ctx.node.author_account_sequence)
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
                // Allowed ONCE when upgrading from legacy v1 keys into native
                // v2 (no native v2 key accepted yet) and chaining all active
                // legacy v1 key(s).
                let has_native_v2 = state.workspace_keys.values().any(|wk| !wk.is_legacy_v1);
                let active_legacy: BTreeSet<Hash> = active_wk_ids
                    .iter()
                    .copied()
                    .filter(|id| state.workspace_keys[id].is_legacy_v1)
                    .collect();
                let provided: BTreeSet<Hash> = effective_key_parents.iter().copied().collect();
                !has_native_v2 && !active_legacy.is_empty() && provided == active_legacy
            }
        };
        if !(parents_valid && covered_valid && reason_ok) {
            return false;
        }

        state.workspace_keys.insert(
            *key_id,
            AcceptedWorkspaceKey {
                key_id: *key_id,
                entry_hash: ctx.hash,
                key_parents: effective_key_parents,
                is_legacy_v1: *is_legacy_key,
            },
        );
        state.accepted_key_rotations.insert(ctx.hash);
        let mut this_rot_covered = BTreeMap::new();
        if matches!(reason, KeyReplacementReasonV2::DeviceRevoked) {
            if role_has_audit(state, ctx.author_member_role) {
                scratch.audit_removal_nodes.insert(ctx.hash);
            }
            let entry_cov = state
                .covered_device_revocations
                .entry(ctx.node.author_account)
                .or_insert(0);
            *entry_cov = (*entry_cov).max(ctx.node.author_account_sequence);
            this_rot_covered.insert(ctx.node.author_account, ctx.node.author_account_sequence);
        }
        for cov in covered_accounts {
            if let Some(member) = state.members.get(&cov.account) {
                let prev_cov = state
                    .covered_device_revocations
                    .get(&cov.account)
                    .copied()
                    .unwrap_or(0);
                let covers_revocation = matches!(reason, KeyReplacementReasonV2::DeviceRevoked)
                    || accounts
                        .account_log(&cov.account)
                        .is_some_and(|log| log.revoked_device_between(prev_cov, cov.sequence));
                if covers_revocation && role_has_audit(state, member.role) {
                    scratch.audit_removal_nodes.insert(ctx.hash);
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
                .insert(ctx.hash, this_rot_covered);
        }
        true
    }

    fn apply_set_audit_key(
        &self,
        ctx: &AuthorContext<'_>,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) -> bool {
        let NormalizedOp::SetAuditKey {
            key_id,
            key_parents,
            key,
        } = &ctx.node.operation
        else {
            return false;
        };
        // Auto-chain legacy v1 SetAuditKey entries to active audit keys.
        let effective_parents: Vec<Hash> =
            if matches!(ctx.node.origin, NodeOrigin::LegacyV1 { .. }) && key_parents.is_empty() {
                maximal_key_ids(&state.audit_keys, |ak| &ak.key_parents)
                    .into_iter()
                    .collect()
            } else {
                key_parents.clone()
            };
        // Reject duplicate audit_key_id, non-causal parents, OR replay of any
        // previously seen KEM public key.
        let parents_valid = effective_parents.iter().all(|p| {
            state.audit_keys.get(p).is_some_and(|ak| {
                ctx.my_ancestors
                    .is_some_and(|anc| anc.contains(&ak.entry_hash))
            })
        });
        let pk_reused = scratch
            .seen_audit_pks
            .iter()
            .any(|existing| existing == key);
        if !ctx.full_device
            || !ctx.perms.contains(Permission::ViewAudit)
            || state.audit_keys.contains_key(key_id)
            || !parents_valid
            || pk_reused
        {
            return false;
        }
        scratch.seen_audit_pks.push(key.clone());
        state.audit_keys.insert(
            *key_id,
            AcceptedAuditKey {
                key_id: *key_id,
                entry_hash: ctx.hash,
                key: key.clone(),
                key_parents: effective_parents,
            },
        );
        true
    }

    fn apply_settings_or_delete_op(
        &self,
        ctx: &AuthorContext<'_>,
        state: &mut ResolvedWorkspaceState,
        scratch: &mut ResolutionScratch,
    ) -> bool {
        match &ctx.node.operation {
            NormalizedOp::ChangeSettings {
                trash_retention_days,
                history_retention_days,
                private_settings,
            } => {
                if !ctx.perms.contains(Permission::ManageWorkspace)
                    || !ctx.lww_allowed(scratch.settings_writer.as_ref())
                {
                    return false;
                }
                state.trash_retention_days = *trash_retention_days;
                state.history_retention_days = *history_retention_days;
                state.private_settings = private_settings.clone();
                scratch.settings_writer = Some(SlotWriter {
                    entry: ctx.hash,
                    tier: ctx.tier,
                });
                true
            }
            NormalizedOp::DeleteWorkspace if ctx.is_owner => {
                state.deleted = true;
                true
            }
            _ => false,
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

fn maximal_key_ids<V>(keys: &BTreeMap<Hash, V>, parents: impl Fn(&V) -> &[Hash]) -> BTreeSet<Hash> {
    let superseded: Vec<Hash> = keys
        .values()
        .flat_map(|value| parents(value).iter().copied())
        .collect();
    keys.keys()
        .copied()
        .filter(|id| crate::policy::is_maximal_key(id, &superseded))
        .collect()
}
