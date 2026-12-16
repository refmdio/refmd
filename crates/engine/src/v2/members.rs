//! Role definitions and membership / key-rotation changes in v2 workspaces.

use super::*;

impl Engine {
    /// Defines a new custom role in a v2 workspace with a hash-derived role ID.
    pub(crate) fn define_role_v2(
        &mut self,
        workspace: Id,
        name: &str,
        permissions: Permissions,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let (wk_id, wk) = self
            .active_workspace_key_v2(workspace)?
            .ok_or(Error::NoWorkspace)?;
        let view = self
            .workspace(&workspace)
            .ok_or(Error::NoWorkspace)?
            .clone();
        let parents = view.dag().current_heads().heads;
        let salt = random_salt()?;
        let role = derive_role_id(workspace, account, certificate, salt);
        let submission =
            self.store_mut()
                .transaction(|transaction| -> Result<Submission, Error> {
                    let enc_name = Self::seal_workspace_metadata_v2(
                        transaction,
                        workspace,
                        wk_id,
                        &wk,
                        &certificate,
                        name.as_bytes(),
                    )?;
                    let entry: AuthorizationEntryV2 = signed(
                        &device.signing,
                        sig_label::AUTHORIZATION_ENTRY_V2,
                        AuthorizationEntryContentV2 {
                            workspace,
                            parents: parents.clone(),
                            auth_parents: parents.clone(),
                            created,
                            author_account: account,
                            author_certificate: certificate,
                            author_account_sequence: account_sequence,
                            operation: OperationV2::DefineRole(RoleDefinitionV2 {
                                role,
                                salt,
                                permissions,
                                name: enc_name,
                            }),
                        },
                    )?;
                    let submission = Submission {
                        objects: vec![AnyObject::AuthorizationEntryV2(entry).to_object()],
                    };
                    if let Err((_, rejection)) = view.clone().apply(&submission) {
                        return Err(Error::Refused(rejection.reason()));
                    }
                    outbox::queue(
                        transaction,
                        Scope::Workspace(workspace),
                        &submission,
                        created,
                    )?;
                    Ok(submission)
                })?;
        let _ = submission;
        Ok(role)
    }

    /// Determines the exact `KeyReplacementReasonV2` required by DAG state
    /// resolution for a workspace whose `needs_key_replacement` flag is set:
    /// - `MemberRemoved` if any accepted removal is not causally dominated by
    ///   all active workspace keys;
    /// - `DeviceRevoked` if any active member has an uncovered device revocation;
    /// - `Manual` otherwise (e.g., merging concurrent active workspace keys).
    pub(crate) fn pending_key_replacement_reason_v2(
        &self,
        view: &refmd_protocol::federation::FederatedWorkspaceView,
    ) -> KeyReplacementReasonV2 {
        let state = view.current_state();
        let dag = view.dag();
        let active_entries: Vec<Hash> = state
            .active_workspace_keys
            .iter()
            .filter_map(|kid| state.workspace_keys.get(kid).map(|wk| wk.entry_hash))
            .collect();
        let has_uncovered_removal = !state.accepted_removals.is_empty()
            && state.accepted_removals.iter().any(|rem| {
                active_entries.is_empty()
                    || active_entries
                        .iter()
                        .any(|entry_hash| !dag.is_ancestor(*rem, *entry_hash))
            });
        if has_uncovered_removal {
            return KeyReplacementReasonV2::MemberRemoved;
        }
        let has_uncovered_device_revocation = state.members.keys().any(|member_id| {
            let Some(log) = view
                .directory()
                .accounts
                .get(member_id)
                .or_else(|| self.account_log(member_id))
            else {
                return false;
            };
            let prev = state
                .covered_device_revocations
                .get(member_id)
                .copied()
                .unwrap_or(0);
            log.revoked_device_between(prev, log.sequence())
        });
        if has_uncovered_device_revocation {
            KeyReplacementReasonV2::DeviceRevoked
        } else {
            KeyReplacementReasonV2::Manual
        }
    }

    /// Queues a v2 DAG authorization change (member management, key rotation,
    /// settings, roles, link revocation, workspace deletion) with local
    /// verification against the workspace view.
    pub(crate) fn change_members_v2(
        &mut self,
        workspace: Id,
        intent: crate::members::Intent,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::authorization::{
            ChangeMemberRole, ChangeShareLink, DeleteRole, KeyReplacementReason, RemoveMember,
            RevokeShareLink,
        };
        use refmd_protocol::federation::{AddMemberV2, CoveredAccountSequence};

        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self
            .workspace(&workspace)
            .ok_or(Error::NoWorkspace)?
            .clone();
        let state = view.current_state();
        let (wk_id, wk) = self
            .active_workspace_key_v2(workspace)?
            .ok_or(Error::NoWorkspace)?;

        let mut member_logs: std::collections::BTreeMap<Id, refmd_protocol::account::AccountLog> =
            view.directory().accounts.clone();
        for &m in state.members.keys() {
            if !member_logs.contains_key(&m)
                && let Some(l) = self.account_log(&m)
            {
                member_logs.insert(m, l.clone());
            }
        }
        if let crate::members::Intent::AddMember {
            account: target, ..
        } = intent
            && !member_logs.contains_key(&target)
            && let Some(l) = self.account_log(&target)
        {
            member_logs.insert(target, l.clone());
        }
        let member_log = |member: &Id| -> Result<refmd_protocol::account::AccountLog, Error> {
            member_logs.get(member).cloned().ok_or(Error::NoAccount)
        };

        let mut members: BTreeSet<Id> = state.members.keys().copied().collect();
        let mut replace = state
            .needs_key_replacement
            .then(|| self.pending_key_replacement_reason_v2(&view));
        let mut added: Option<Id> = None;

        // Pre-load pending metadata for settings/role changes before starting transaction.
        let pending_settings = match intent {
            crate::members::Intent::ChangeSettings => Some(self.pending_settings_raw(workspace)?),
            _ => None,
        };
        let pending_role = match intent {
            crate::members::Intent::ChangeRole { role } => {
                Some((role, self.pending_role_raw(workspace, role)?))
            }
            _ => None,
        };
        let can_rotate_resources = self.permissions(workspace).is_some_and(|p| {
            p.contains(Permission::Edit) || p.contains(Permission::ManageWorkspace)
        });
        let added_log = match intent {
            crate::members::Intent::AddMember {
                account: target, ..
            } => Some((target, member_log(&target)?, self.remembered_email(target))),
            _ => None,
        };
        let create_link_data = match intent {
            crate::members::Intent::CreateShareLink { link } => {
                let stored = self
                    .stored_link(link)?
                    .ok_or(Error::Refused("unknown link"))?;
                let subtree: Vec<Id> = self
                    .subtree(workspace, stored.resource)?
                    .into_iter()
                    .filter(|res| !view.is_resource_purged(res))
                    .collect();
                let mut existing_keys: Vec<(Id, Hash, Zeroizing<[u8; 32]>)> = Vec::new();
                let mut upgrade_parents: Vec<(Id, Vec<KeyPairV2>)> = Vec::new();
                for &res in &subtree {
                    let dag = view.resource_keys_v2(&res);
                    let active_ids = view.active_resource_key_ids(&res);
                    let needs_rot = dag.is_none_or(|d| d.needs_new_version(view.dag(), state, res));
                    let mut reusable = None;
                    if !needs_rot {
                        for &rk_id in &active_ids {
                            if let Some(rk) = self.load_resource_key_v2(workspace, res, rk_id)? {
                                reusable = Some((rk_id, rk));
                                break;
                            }
                        }
                    }
                    if let Some((rk_id, rk)) = reusable {
                        existing_keys.push((res, rk_id, rk));
                    } else if can_rotate_resources {
                        let mut parents_vec: Vec<KeyPairV2> = Vec::new();
                        for &rk_id in &active_ids {
                            if dag
                                .and_then(|d| d.node(&rk_id))
                                .is_some_and(|n| n.is_legacy_v1)
                            {
                                continue;
                            }
                            if let Some(rk) = self.load_resource_key_v2(workspace, res, rk_id)? {
                                parents_vec.push((rk_id, rk));
                            }
                        }
                        if let Some((ver, check)) = view.latest_legacy_resource_key_check(&res)
                            && active_ids.contains(&check)
                            && !parents_vec.iter().any(|(h, _)| *h == check)
                            && let Some(old_k) = document::resource_key(
                                self.store().connection(),
                                workspace,
                                res,
                                ver,
                            )?
                        {
                            parents_vec.push((check, Zeroizing::new(old_k)));
                        }
                        if !parents_vec.is_empty() || dag.is_none() {
                            upgrade_parents.push((res, parents_vec));
                        }
                    }
                }
                Some((link, stored, subtree, existing_keys, upgrade_parents))
            }
            _ => None,
        };

        // Snapshot all active keys + parent keys for rotation before entering transaction.
        let active_key_ids: Vec<Hash> = state.active_workspace_keys.iter().copied().collect();
        let mut active_keys_material: Vec<KeyPairV2> = Vec::new();
        for &kid in &active_key_ids {
            if let Some(k) = self.load_workspace_key_v2(workspace, kid)? {
                active_keys_material.push((kid, k));
            }
        }
        // Snapshot active v2 resource keys to re-wrap on workspace key rotation
        // or share-link revocation, skipping permanently purged resources.
        let mut v2_resource_heads: ResourceKeyHeadsV2 = Vec::new();
        if can_rotate_resources {
            let mut stmt = self.store().connection().prepare(
                "SELECT DISTINCT resource FROM resource_keys_v2 WHERE workspace = ?1 AND poisoned = 0",
            )?;
            let res_ids: Vec<Id> = stmt
                .query_map(params![workspace.0.as_slice()], |row| {
                    row.get::<_, Vec<u8>>(0)
                })?
                .filter_map(|r| r.ok())
                .filter_map(|b| <[u8; 16]>::try_from(b.as_slice()).ok().map(Id))
                .collect();
            for res in res_ids {
                if view.is_resource_purged(&res) {
                    continue;
                }
                let mut parents = Vec::new();
                for rk_id in view.active_resource_key_ids(&res) {
                    if let Some(rk) = self.load_resource_key_v2(workspace, res, rk_id)? {
                        parents.push((rk_id, rk));
                    }
                }
                if !parents.is_empty() {
                    v2_resource_heads.push((res, parents));
                }
            }
        }

        let mut parents = view.dag().current_heads().heads;
        let mut objects: Vec<Object> = Vec::new();
        let mut new_wk_pair: Option<(Hash, Zeroizing<[u8; 32]>)> = None;
        let mut new_rk_rows: Vec<(Id, Hash, Zeroizing<[u8; 32]>)> = Vec::new();
        let encoded_intent = intent.to_bytes();

        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let mut operations: Vec<OperationV2> = Vec::new();
                match intent {
                    crate::members::Intent::AddMember {
                        account: target,
                        role,
                    } => {
                        let (_, tlog, email) = added_log
                            .as_ref()
                            .ok_or(Error::NoAccount)?;
                        let address = email
                            .as_ref()
                            .map(|addr| {
                                let generation = counters::reserve(
                                    transaction,
                                    &metadata_base_v2(workspace, wk_id),
                                    aead::MEMBER_ADDRESS_V2.as_str(),
                                    1,
                                )?;
                                Ok::<_, Error>(
                                    refmd_protocol::federation::seal_member_metadata_v2(
                                        workspace,
                                        wk_id,
                                        target,
                                        aead::MEMBER_ADDRESS_V2,
                                        addr.as_bytes(),
                                        &wk,
                                        &certificate,
                                        generation,
                                    )?,
                                )
                            })
                            .transpose()?;
                        operations.push(OperationV2::AddMember(AddMemberV2 {
                            account: target,
                            identity_fingerprint: tlog.fingerprint(),
                            role,
                            home_server: None,
                            address,
                        }));
                        members.insert(target);
                        added = Some(target);
                    }
                    crate::members::Intent::ChangeMemberRole {
                        account: target,
                        role,
                    } => {
                        operations.push(OperationV2::ChangeMemberRole(ChangeMemberRole {
                            account: target,
                            role,
                        }));
                    }
                    crate::members::Intent::RemoveMember { account: removed } => {
                        operations.push(OperationV2::RemoveMember(RemoveMember {
                            account: removed,
                        }));
                        members.remove(&removed);
                        replace = (removed != account)
                            .then_some(KeyReplacementReasonV2::MemberRemoved);
                    }
                    crate::members::Intent::ReplaceKeys { reason } => {
                        replace = Some(match reason {
                            KeyReplacementReason::MemberRemoved => {
                                KeyReplacementReasonV2::MemberRemoved
                            }
                            KeyReplacementReason::DeviceRevoked => {
                                KeyReplacementReasonV2::DeviceRevoked
                            }
                            KeyReplacementReason::Manual => KeyReplacementReasonV2::Manual,
                        });
                    }
                    crate::members::Intent::ChangeSettings => {
                        let (trash, history, private) = pending_settings
                            .as_ref()
                            .ok_or(Error::Refused("no settings change"))?;
                        let private_settings = Self::seal_workspace_metadata_v2(
                            transaction,
                            workspace,
                            wk_id,
                            &wk,
                            &certificate,
                            &encode(private),
                        )?;
                        operations.push(OperationV2::ChangeSettings(WorkspaceSettingsV2 {
                            trash_retention_days: *trash,
                            history_retention_days: *history,
                            private_settings,
                        }));
                    }
                    crate::members::Intent::RevokeShareLink { link } => {
                        operations.push(OperationV2::RevokeShareLink(RevokeShareLink { link }));
                    }
                    crate::members::Intent::ChangeShareLink {
                        link,
                        expires,
                        guest_limit,
                    } => {
                        operations.push(OperationV2::ChangeShareLink(ChangeShareLink {
                            link,
                            expires,
                            guest_limit,
                        }));
                    }
                    crate::members::Intent::ChangeRole { role } => {
                        let (_, (permissions, name_bytes)) = pending_role
                            .as_ref()
                            .ok_or(Error::Refused("no role change"))?;
                        let enc_name = Self::seal_workspace_metadata_v2(
                            transaction,
                            workspace,
                            wk_id,
                            &wk,
                            &certificate,
                            name_bytes,
                        )?;
                        operations.push(OperationV2::ChangeRole(RoleDefinitionV2 {
                            role,
                            salt: [0u8; 16],
                            permissions: *permissions,
                            name: enc_name,
                        }));
                    }
                    crate::members::Intent::DefineRole { .. } => {
                        return Err(Error::Refused("use define_role for v2 roles"));
                    }
                    crate::members::Intent::DeleteRole { role } => {
                        operations.push(OperationV2::DeleteRole(DeleteRole { role }));
                    }
                    crate::members::Intent::DeleteWorkspace => {
                        operations.push(OperationV2::DeleteWorkspace);
                        replace = None;
                    }
                    crate::members::Intent::TransferOwnership {
                        account: target,
                        demote_to,
                    } => {
                        if target == account {
                            return Err(Error::Refused("cannot transfer ownership to yourself"));
                        }
                        operations.push(OperationV2::ChangeMemberRole(ChangeMemberRole {
                            account: target,
                            role: Id::OWNER_ROLE,
                        }));
                        operations.push(OperationV2::ChangeMemberRole(ChangeMemberRole {
                            account,
                            role: demote_to,
                        }));
                    }
                    crate::members::Intent::CreateShareLink { link } => {
                        let (_, stored, _, _, _) = create_link_data
                            .as_ref()
                            .ok_or(Error::Refused("unknown link"))?;
                        let secrets = refmd_protocol::keys::LinkSecrets::derive(
                            &stored.secret,
                            &refmd_protocol::keys::LinkId { workspace, link },
                        )?;
                        let invitee_name = stored
                            .invitee_name
                            .as_ref()
                            .map(|name| {
                                Self::seal_workspace_metadata_v2(
                                    transaction,
                                    workspace,
                                    wk_id,
                                    &wk,
                                    &certificate,
                                    name.as_bytes(),
                                )
                            })
                            .transpose()?;
                        operations.push(OperationV2::CreateShareLink(
                            refmd_protocol::federation::CreateShareLinkV2 {
                                link,
                                resource: stored.resource,
                                level: stored.level,
                                expires: stored.expires,
                                guest_limit: stored.guest_limit,
                                grant_key: refmd_protocol::wire::SignaturePublicKey(
                                    secrets.grant_key.verifying_key(),
                                ),
                                access_token: secrets.access_token_hash(),
                                invitee_name,
                            },
                        ));
                    }
                }

                for operation in operations {
                    let entry: AuthorizationEntryV2 = signed(
                        &device.signing,
                        sig_label::AUTHORIZATION_ENTRY_V2,
                        AuthorizationEntryContentV2 {
                            workspace,
                            parents: parents.clone(),
                            auth_parents: parents.clone(),
                            created,
                            author_account: account,
                            author_certificate: certificate,
                            author_account_sequence: account_sequence,
                            operation,
                        },
                    )?;
                    let h = authorization_entry_hash_v2(&entry);
                    parents = vec![h];
                    objects.push(AnyObject::AuthorizationEntryV2(entry).to_object());
                }

                if let Some(reason) = replace {
                    if active_keys_material.len() != active_key_ids.len() {
                        return Err(Error::NoWorkspace);
                    }
                    let new_wk = random_key()?;
                    let mut key_parents: Vec<Hash> =
                        active_keys_material.iter().map(|(id, _)| *id).collect();
                    key_parents.sort();
                    let new_key_id = workspace_key_id(
                        &WorkspaceKeyIdContext {
                            workspace,
                            auth_parents: parents.clone(),
                            key_parents: key_parents.clone(),
                            author_certificate: certificate,
                        },
                        &new_wk,
                    );
                    let mut previous_keys = Vec::with_capacity(key_parents.len());
                    if !key_parents.is_empty() {
                        let base_gen = counters::reserve(
                            transaction,
                            &key_chain_base_v2(workspace, new_key_id),
                            aead::KEY_CHAIN_V2.as_str(),
                            key_parents.len() as u32,
                        )?;
                        for parent_id in &key_parents {
                            let (_, parent_key) = active_keys_material
                                .iter()
                                .find(|(id, _)| id == parent_id)
                                .ok_or(Error::NoWorkspace)?;
                            let chained = chain_workspace_key_v2(
                                &new_wk,
                                &WorkspaceKeyChainContextV2 {
                                    workspace,
                                    new_key_id,
                                    parent_key_id: *parent_id,
                                },
                                parent_key,
                                &certificate,
                                base_gen,
                            )?;
                            previous_keys.push(chained);
                        }
                    }
                    let mut covered_accounts: Vec<CoveredAccountSequence> = Vec::new();
                    for &member_id in &members {
                        if let Ok(mlog) = member_log(&member_id) {
                            covered_accounts.push(CoveredAccountSequence {
                                account: member_id,
                                sequence: mlog.sequence(),
                            });
                        }
                    }
                    covered_accounts.sort();
                    let entry: AuthorizationEntryV2 = signed(
                        &device.signing,
                        sig_label::AUTHORIZATION_ENTRY_V2,
                        AuthorizationEntryContentV2 {
                            workspace,
                            parents: parents.clone(),
                            auth_parents: parents.clone(),
                            created,
                            author_account: account,
                            author_certificate: certificate,
                            author_account_sequence: account_sequence,
                            operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                                reason,
                                key_id: new_key_id,
                                key_parents,
                                covered_accounts,
                                previous_keys,
                            }),
                        },
                    )?;
                    let h = authorization_entry_hash_v2(&entry);
                    parents = vec![h];
                    objects.push(AnyObject::AuthorizationEntryV2(entry).to_object());
                    new_wk_pair = Some((new_key_id, new_wk));
                }

                let signer = SignerV2 {
                    certificate,
                    account_sequence,
                    authorization: AuthorizationRefV2 { heads: parents },
                };

                // Deliver new key to all remaining members, or current key to newly added member.
                let (delivery_wk_id, delivery_wk, recipients): (Hash, [u8; 32], Vec<Id>) =
                    match &new_wk_pair {
                        Some((kid, k)) => (*kid, **k, members.iter().copied().collect()),
                        None => (wk_id, *wk, added.into_iter().collect()),
                    };
                for recipient in recipients {
                    let rlog = member_log(&recipient)?;
                    let enc = rlog
                        .usable_encryption_key()
                        .ok_or(Error::NoAccount)?
                        .clone();
                    let delivery = deliver_workspace_key_v2(
                        WorkspaceKeyContextV2 {
                            workspace,
                            workspace_key_id: delivery_wk_id,
                            recipient_account: recipient,
                            encryption_generation: enc.generation,
                        },
                        &delivery_wk,
                        &enc.key,
                        signer.clone(),
                        &device.signing,
                    )?;
                    objects.push(AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object());
                }

                // On workspace key rotation, rotate all v2 resource keys under
                // the new key; on share-link revocation without workspace key
                // rotation, rotate all resources wrapped for that revoked link.
                let rotation_target = match (&new_wk_pair, intent) {
                    (Some((new_kid, new_wk)), _) => Some((
                        *new_kid,
                        **new_wk,
                        v2_resource_heads.iter().collect::<Vec<_>>(),
                    )),
                    (None, crate::members::Intent::RevokeShareLink { link }) => {
                        let covered = v2_resource_heads
                            .iter()
                            .filter(|(res, rks)| {
                                view.resource_keys_v2(res).is_some_and(|dag| {
                                    rks.iter()
                                        .any(|(rk_id, _)| dag.is_wrapped_for_link(rk_id, &link))
                                })
                            })
                            .collect::<Vec<_>>();
                        Some((wk_id, *wk, covered))
                    }
                    _ => None,
                };
                if let Some((wrap_wk_id, wrap_wk, target_resources)) = rotation_target
                    && !target_resources.is_empty()
                {
                    let wrap_base_gen = counters::reserve(
                        transaction,
                        &resource_wrap_base_v2(workspace, wrap_wk_id),
                        aead::RESOURCE_KEY_V2.as_str(),
                        target_resources.len() as u32,
                    )?;
                    let mut items = Vec::with_capacity(target_resources.len());
                    for (res, res_parents) in &target_resources {
                        let new_rk = random_key()?;
                        let parents_refs: Vec<(Hash, &[u8; 32])> =
                            res_parents.iter().map(|(h, k)| (*h, &**k)).collect();
                        let item = build_resource_key_item_v2(
                            workspace,
                            *res,
                            wrap_wk_id,
                            &wrap_wk,
                            &new_rk,
                            &parents_refs,
                            &certificate,
                            wrap_base_gen,
                            0,
                        )?;
                        new_rk_rows.push((*res, item.key_id, new_rk));
                        items.push(item);
                    }
                    let batch = ResourceKeysV2::sign(
                        workspace,
                        wrap_wk_id,
                        signer.clone(),
                        items,
                        &device.signing,
                    )?;
                    objects.push(AnyObject::ResourceKeysV2(batch).to_object());
                }

                if let Some((link, stored, subtree, existing_keys, upgrade_parents)) =
                    &create_link_data
                {
                    let mut keys_to_wrap: Vec<(Id, Hash, Zeroizing<[u8; 32]>)> = Vec::new();
                    let mut need_mint: Vec<&(Id, Vec<KeyPairV2>)> = Vec::new();
                    for &res in subtree {
                        if let Some((_, rk_id, rk)) = new_rk_rows.iter().find(|(r, _, _)| *r == res)
                        {
                            keys_to_wrap.push((res, *rk_id, rk.clone()));
                        } else if let Some((_, rk_id, rk)) =
                            existing_keys.iter().find(|(r, _, _)| *r == res)
                        {
                            keys_to_wrap.push((res, *rk_id, rk.clone()));
                        } else if let Some(entry) = upgrade_parents.iter().find(|(r, _)| *r == res)
                        {
                            need_mint.push(entry);
                        }
                    }
                    if !need_mint.is_empty() {
                        let wrap_base_gen = counters::reserve(
                            transaction,
                            &resource_wrap_base_v2(workspace, delivery_wk_id),
                            aead::RESOURCE_KEY_V2.as_str(),
                            need_mint.len() as u32,
                        )?;
                        let mut mint_items = Vec::with_capacity(need_mint.len());
                        for (res, res_parents) in &need_mint {
                            let new_rk = random_key()?;
                            let parents_refs: Vec<(Hash, &[u8; 32])> =
                                res_parents.iter().map(|(h, k)| (*h, &**k)).collect();
                            let item = build_resource_key_item_v2(
                                workspace,
                                *res,
                                delivery_wk_id,
                                &delivery_wk,
                                &new_rk,
                                &parents_refs,
                                &certificate,
                                wrap_base_gen,
                                0,
                            )?;
                            let rk_id = item.key_id;
                            new_rk_rows.push((*res, rk_id, new_rk.clone()));
                            keys_to_wrap.push((*res, rk_id, new_rk));
                            mint_items.push(item);
                        }
                        let batch = ResourceKeysV2::sign(
                            workspace,
                            delivery_wk_id,
                            signer.clone(),
                            mint_items,
                            &device.signing,
                        )?;
                        objects.push(AnyObject::ResourceKeysV2(batch).to_object());
                    }
                    if !keys_to_wrap.is_empty() {
                        let secrets = refmd_protocol::keys::LinkSecrets::derive(
                            &stored.secret,
                            &refmd_protocol::keys::LinkId {
                                workspace,
                                link: *link,
                            },
                        )?;
                        let generation = counters::reserve(
                            transaction,
                            &link_wrap_base_v2(workspace, *link),
                            aead::LINK_KEY_V2.as_str(),
                            keys_to_wrap.len().max(1) as u32,
                        )?;
                        let key_refs: Vec<(Id, Hash, &[u8; 32])> = keys_to_wrap
                            .iter()
                            .map(|(res, rk_id, rk)| (*res, *rk_id, &**rk))
                            .collect();
                        let wrapped = refmd_protocol::federation::wrap_link_keys_v2(
                            workspace,
                            *link,
                            &secrets.wrapping_key,
                            &key_refs,
                            signer,
                            &device.signing,
                            generation,
                        )?;
                        objects.push(AnyObject::LinkKeysV2(wrapped).to_object());
                    }
                }

                let submission = Submission { objects };
                if let Err((_, rejection)) = view.clone().apply(&submission) {
                    return Err(Error::Refused(rejection.reason()));
                }
                if let Some((new_kid, ref new_wk)) = new_wk_pair {
                    transaction.execute(
                        "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
                         VALUES (?1, ?2, ?3, 0)",
                        params![
                            workspace.0.as_slice(),
                            new_kid.0.as_slice(),
                            new_wk.as_slice()
                        ],
                    )?;
                }
                for (res, rk_id, rk) in &new_rk_rows {
                    transaction.execute(
                        "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
                         VALUES (?1, ?2, ?3, ?4, 0)",
                        params![
                            workspace.0.as_slice(),
                            res.0.as_slice(),
                            rk_id.0.as_slice(),
                            rk.as_slice()
                        ],
                    )?;
                }
                outbox::queue_with_intent(
                    transaction,
                    Scope::Workspace(workspace),
                    &submission,
                    Some(&encoded_intent),
                    created,
                )?;
                Ok(())
            })?;
        if let crate::members::Intent::AddMember {
            account: target, ..
        } = intent
        {
            self.remember_share(workspace, target)?;
        }
        Ok(())
    }
}
