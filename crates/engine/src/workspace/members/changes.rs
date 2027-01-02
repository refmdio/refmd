//! Role definitions and membership / key-rotation changes in v2 workspaces.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::account::AccountLog;
use refmd_protocol::authorization::{
    ChangeMemberRole, ChangeShareLink, DeleteRole, KeyReplacementReason, Permission, Permissions,
    PrivateSettings, RemoveMember, RevokeShareLink,
};
use refmd_protocol::federation::{
    AddMemberV2, AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2,
    CoveredAccountSequence, FederatedWorkspaceView, KeyReplacementReasonV2, OperationV2,
    ReplaceWorkspaceKeyV2, ResourceKeysV2, RoleDefinitionV2, SignerV2, WorkspaceKeyChainContextV2,
    WorkspaceKeyContextV2, WorkspaceKeyIdContext, WorkspaceSettingsV2, authorization_entry_hash_v2,
    build_resource_key_item_v2, chain_workspace_key_v2, deliver_workspace_key_v2, workspace_key_id,
};
use refmd_protocol::suite::signature::SigningKey;
use refmd_protocol::sync::{AnyObject, Object, Submission};
use refmd_protocol::wire::label::{aead, signature as sig_label};
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id, Timestamp, encode};
use rusqlite::{Connection, params};
use zeroize::Zeroizing;

use crate::federation::{
    KeyPair, key_chain_base, link_wrap_base, metadata_base, random_key, resource_wrap_base,
};
use crate::links::StoredLink;
use crate::{Engine, Error, Scope, counters, document, outbox};

type ResourceKeyHeads = Vec<(Id, Vec<KeyPair>)>;

struct PreparedLinkCreation {
    link: Id,
    stored: StoredLink,
    subtree: Vec<Id>,
    existing_keys: Vec<(Id, Hash, Zeroizing<[u8; 32]>)>,
    upgrade_parents: ResourceKeyHeads,
}

struct MemberChangeSnapshot {
    view: FederatedWorkspaceView,
    member_logs: BTreeMap<Id, AccountLog>,
    wk_id: Hash,
    wk: Zeroizing<[u8; 32]>,
    pending_settings: Option<(u32, u32, PrivateSettings)>,
    pending_role: Option<(Id, (Permissions, Vec<u8>))>,
    added_log: Option<(Id, AccountLog, Option<String>)>,
    create_link_data: Option<PreparedLinkCreation>,
    active_key_ids: Vec<Hash>,
    active_keys_material: Vec<KeyPair>,
    v2_resource_heads: ResourceKeyHeads,
}

impl Engine {
    /// Determines the exact `KeyReplacementReasonV2` required by DAG state
    /// resolution for a workspace whose `needs_key_replacement` flag is set:
    /// - `MemberRemoved` if any accepted removal is not causally dominated by
    ///   all active workspace keys;
    /// - `DeviceRevoked` if any active member has an uncovered device revocation;
    /// - `Manual` otherwise (e.g., merging concurrent active workspace keys).
    pub(crate) fn pending_key_replacement_reason(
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
    /// Queues a change of the authorization DAG, after checking that the
    /// latest verified state permits it.
    pub fn change_members(
        &mut self,
        workspace: Id,
        intent: crate::members::Intent,
        created: Timestamp,
    ) -> Result<(), Error> {
        if matches!(intent, crate::members::Intent::DeleteWorkspace) {
            return self.delete_workspace(workspace, created);
        }
        if !self.workspace(&workspace).is_some_and(|v| v.is_v2()) {
            return Err(Error::Refused("workspace migration required"));
        }

        // While the server may be showing this device a history others do
        // not see, it delivers no keys and adds no members (forks.rs).
        let added_for_fork = match intent {
            crate::members::Intent::AddMember { account, .. } => Some(account),
            _ => None,
        };
        self.refuse_if_forked(Some(workspace), added_for_fork)?;
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();

        let snapshot = self.prepare_member_change_snapshot(workspace, intent)?;
        let state = snapshot.view.current_state();
        let mut members: BTreeSet<Id> = state.members.keys().copied().collect();
        let mut replace = state
            .needs_key_replacement
            .then(|| self.pending_key_replacement_reason(&snapshot.view));
        let mut added: Option<Id> = None;

        let mut parents = snapshot.view.dag().current_heads().heads;
        let mut objects: Vec<Object> = Vec::new();
        let mut new_wk_pair: Option<(Hash, Zeroizing<[u8; 32]>)> = None;
        let mut new_rk_rows: Vec<(Id, Hash, Zeroizing<[u8; 32]>)> = Vec::new();
        let encoded_intent = intent.to_bytes();

        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let operations = build_intent_operations(
                    transaction,
                    workspace,
                    account,
                    certificate,
                    intent,
                    &snapshot,
                    &mut members,
                    &mut replace,
                    &mut added,
                )?;
                append_signed_auth_entries(
                    &device.signing,
                    workspace,
                    account,
                    certificate,
                    account_sequence,
                    created,
                    operations,
                    &mut parents,
                    &mut objects,
                )?;

                if let Some(reason) = replace {
                    new_wk_pair = Some(append_workspace_key_replacement(
                        transaction,
                        &device.signing,
                        workspace,
                        account,
                        certificate,
                        account_sequence,
                        created,
                        reason,
                        &snapshot,
                        &members,
                        &mut parents,
                        &mut objects,
                    )?);
                }

                let signer = SignerV2 {
                    certificate,
                    account_sequence,
                    authorization: AuthorizationRefV2 { heads: parents },
                };

                let (delivery_wk_id, delivery_wk) = append_workspace_key_deliveries(
                    &device.signing,
                    workspace,
                    &snapshot,
                    &new_wk_pair,
                    &members,
                    added,
                    &signer,
                    &mut objects,
                )?;

                rotate_resource_keys_if_needed(
                    transaction,
                    &device.signing,
                    workspace,
                    certificate,
                    intent,
                    &snapshot,
                    &new_wk_pair,
                    &signer,
                    &mut new_rk_rows,
                    &mut objects,
                )?;

                if let Some(link_data) = &snapshot.create_link_data {
                    wrap_share_link_keys(
                        transaction,
                        &device.signing,
                        workspace,
                        certificate,
                        delivery_wk_id,
                        &delivery_wk,
                        link_data,
                        signer,
                        &mut new_rk_rows,
                        &mut objects,
                    )?;
                }

                commit_member_change(
                    transaction,
                    workspace,
                    &snapshot.view,
                    Submission { objects },
                    &new_wk_pair,
                    &new_rk_rows,
                    &encoded_intent,
                    created,
                )
            })?;

        if let crate::members::Intent::AddMember {
            account: target, ..
        } = intent
        {
            self.remember_share(workspace, target)?;
        }
        Ok(())
    }

    fn prepare_member_change_snapshot(
        &self,
        workspace: Id,
        intent: crate::members::Intent,
    ) -> Result<MemberChangeSnapshot, Error> {
        let mut view = self
            .workspace(&workspace)
            .ok_or(Error::NoWorkspace)?
            .clone();
        let mut member_logs: BTreeMap<Id, AccountLog> = view.directory().accounts.clone();
        for &m in view.current_state().members.keys() {
            self.refuse_if_forked(None, Some(m))?;
            if let Some(l) = self.account_log(&m)
                && member_logs
                    .get(&m)
                    .is_none_or(|cur| l.sequence() > cur.sequence())
            {
                member_logs.insert(m, l.clone());
            }
        }
        if let crate::members::Intent::AddMember {
            account: target, ..
        } = intent
            && let Some(l) = self.account_log(&target)
            && member_logs
                .get(&target)
                .is_none_or(|cur| l.sequence() > cur.sequence())
        {
            member_logs.insert(target, l.clone());
        }
        for l in member_logs.values() {
            view.update_account(l.clone());
        }
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            let _ = view.apply(&queued.submission);
        }

        let state = view.current_state().clone();
        let (wk_id, wk) = self
            .active_workspace_key(workspace)?
            .ok_or(Error::NoWorkspace)?;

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
            } => {
                let tlog = member_logs.get(&target).cloned().ok_or(Error::NoAccount)?;
                Some((target, tlog, self.remembered_email(target)))
            }
            _ => None,
        };
        let create_link_data = match intent {
            crate::members::Intent::CreateShareLink { link } => {
                Some(self.prepare_link_creation_data(
                    workspace,
                    link,
                    &view,
                    &state,
                    can_rotate_resources,
                )?)
            }
            _ => None,
        };

        let active_key_ids: Vec<Hash> = state.active_workspace_keys.iter().copied().collect();
        let mut active_keys_material: Vec<KeyPair> = Vec::new();
        for &kid in &active_key_ids {
            if let Some(k) = self.load_workspace_key(workspace, kid)? {
                active_keys_material.push((kid, k));
            }
        }
        let v2_resource_heads = if can_rotate_resources || self.is_full_device()? {
            self.collect_v2_resource_heads(workspace, &view)?
        } else {
            Vec::new()
        };

        Ok(MemberChangeSnapshot {
            view,
            member_logs,
            wk_id,
            wk,
            pending_settings,
            pending_role,
            added_log,
            create_link_data,
            active_key_ids,
            active_keys_material,
            v2_resource_heads,
        })
    }

    fn prepare_link_creation_data(
        &self,
        workspace: Id,
        link: Id,
        view: &FederatedWorkspaceView,
        state: &refmd_protocol::federation::ResolvedWorkspaceState,
        can_rotate_resources: bool,
    ) -> Result<PreparedLinkCreation, Error> {
        let stored = self
            .stored_link(link)?
            .ok_or(Error::Refused("unknown link"))?;
        let subtree: Vec<Id> = self
            .subtree(workspace, stored.resource)?
            .into_iter()
            .filter(|res| !view.is_resource_purged(res))
            .collect();
        let mut existing_keys: Vec<(Id, Hash, Zeroizing<[u8; 32]>)> = Vec::new();
        let mut upgrade_parents: ResourceKeyHeads = Vec::new();
        for &res in &subtree {
            let dag = view.resource_keys_v2(&res);
            let active_ids = view.active_resource_key_ids(&res);
            let needs_rot = dag.is_none_or(|d| d.needs_new_version(view.dag(), state, res));
            let mut reusable = None;
            if !needs_rot {
                for &rk_id in &active_ids {
                    if let Some(rk) = self.load_resource_key(workspace, res, rk_id)? {
                        reusable = Some((rk_id, rk));
                        break;
                    }
                }
            }
            if let Some((rk_id, rk)) = reusable {
                existing_keys.push((res, rk_id, rk));
            } else if can_rotate_resources {
                let mut parents_vec: Vec<KeyPair> = Vec::new();
                for &rk_id in &active_ids {
                    if dag
                        .and_then(|d| d.node(&rk_id))
                        .is_some_and(|n| n.is_legacy_v1)
                    {
                        continue;
                    }
                    if let Some(rk) = self.load_resource_key(workspace, res, rk_id)? {
                        parents_vec.push((rk_id, rk));
                    }
                }
                if let Some((ver, check)) = view.latest_legacy_resource_key_check(&res)
                    && active_ids.contains(&check)
                    && !parents_vec.iter().any(|(h, _)| *h == check)
                    && let Some(old_k) =
                        document::resource_key(self.store().connection(), workspace, res, ver)?
                {
                    parents_vec.push((check, Zeroizing::new(old_k)));
                }
                if !parents_vec.is_empty() || dag.is_none() {
                    upgrade_parents.push((res, parents_vec));
                }
            }
        }
        Ok(PreparedLinkCreation {
            link,
            stored,
            subtree,
            existing_keys,
            upgrade_parents,
        })
    }

    fn collect_v2_resource_heads(
        &self,
        workspace: Id,
        view: &FederatedWorkspaceView,
    ) -> Result<ResourceKeyHeads, Error> {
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
        let mut heads = Vec::new();
        for res in res_ids {
            if view.is_resource_purged(&res) {
                continue;
            }
            let mut parents = Vec::new();
            for rk_id in view.active_resource_key_ids(&res) {
                if let Some(rk) = self.load_resource_key(workspace, res, rk_id)? {
                    parents.push((rk_id, rk));
                }
            }
            if !parents.is_empty() {
                heads.push((res, parents));
            }
        }
        Ok(heads)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_intent_operations(
    transaction: &Connection,
    workspace: Id,
    account: Id,
    certificate: Hash,
    intent: crate::members::Intent,
    snapshot: &MemberChangeSnapshot,
    members: &mut BTreeSet<Id>,
    replace: &mut Option<KeyReplacementReasonV2>,
    added: &mut Option<Id>,
) -> Result<Vec<OperationV2>, Error> {
    let mut operations = Vec::new();
    match intent {
        crate::members::Intent::AddMember {
            account: target,
            role,
        } => {
            let (_, tlog, email) = snapshot.added_log.as_ref().ok_or(Error::NoAccount)?;
            let address = email
                .as_ref()
                .map(|addr| {
                    let generation = counters::reserve(
                        transaction,
                        &metadata_base(workspace, snapshot.wk_id),
                        aead::MEMBER_ADDRESS_V2.as_str(),
                        1,
                    )?;
                    Ok::<_, Error>(refmd_protocol::federation::seal_member_metadata_v2(
                        workspace,
                        snapshot.wk_id,
                        target,
                        aead::MEMBER_ADDRESS_V2,
                        addr.as_bytes(),
                        &snapshot.wk,
                        &certificate,
                        generation,
                    )?)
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
            *added = Some(target);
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
            operations.push(OperationV2::RemoveMember(RemoveMember { account: removed }));
            members.remove(&removed);
            *replace = (removed != account).then_some(KeyReplacementReasonV2::MemberRemoved);
        }
        crate::members::Intent::ReplaceKeys { reason } => {
            *replace = Some(match reason {
                KeyReplacementReason::MemberRemoved => KeyReplacementReasonV2::MemberRemoved,
                KeyReplacementReason::DeviceRevoked => KeyReplacementReasonV2::DeviceRevoked,
                KeyReplacementReason::Manual => KeyReplacementReasonV2::Manual,
            });
        }
        crate::members::Intent::ChangeSettings => {
            let (trash, history, private) = snapshot
                .pending_settings
                .as_ref()
                .ok_or(Error::Refused("no settings change"))?;
            let private_settings = Engine::seal_workspace_metadata(
                transaction,
                workspace,
                snapshot.wk_id,
                &snapshot.wk,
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
            let (_, (permissions, name_bytes)) = snapshot
                .pending_role
                .as_ref()
                .ok_or(Error::Refused("no role change"))?;
            let enc_name = Engine::seal_workspace_metadata(
                transaction,
                workspace,
                snapshot.wk_id,
                &snapshot.wk,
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
            *replace = None;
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
            let link_data = snapshot
                .create_link_data
                .as_ref()
                .ok_or(Error::Refused("unknown link"))?;
            let stored = &link_data.stored;
            let secrets = refmd_protocol::keys::LinkSecrets::derive(
                &stored.secret,
                &refmd_protocol::keys::LinkId { workspace, link },
            )?;
            let invitee_name = stored
                .invitee_name
                .as_ref()
                .map(|name| {
                    Engine::seal_workspace_metadata(
                        transaction,
                        workspace,
                        snapshot.wk_id,
                        &snapshot.wk,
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
    Ok(operations)
}

#[allow(clippy::too_many_arguments)]
fn append_signed_auth_entries(
    signing: &SigningKey,
    workspace: Id,
    account: Id,
    certificate: Hash,
    account_sequence: u64,
    created: Timestamp,
    operations: Vec<OperationV2>,
    parents: &mut Vec<Hash>,
    objects: &mut Vec<Object>,
) -> Result<(), Error> {
    for operation in operations {
        let entry: AuthorizationEntryV2 = signed(
            signing,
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
        *parents = vec![h];
        objects.push(AnyObject::AuthorizationEntryV2(entry).to_object());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_workspace_key_replacement(
    transaction: &Connection,
    signing: &SigningKey,
    workspace: Id,
    account: Id,
    certificate: Hash,
    account_sequence: u64,
    created: Timestamp,
    reason: KeyReplacementReasonV2,
    snapshot: &MemberChangeSnapshot,
    members: &BTreeSet<Id>,
    parents: &mut Vec<Hash>,
    objects: &mut Vec<Object>,
) -> Result<(Hash, Zeroizing<[u8; 32]>), Error> {
    if snapshot.active_keys_material.len() != snapshot.active_key_ids.len() {
        return Err(Error::NoWorkspace);
    }
    let new_wk = random_key()?;
    let mut key_parents: Vec<Hash> = snapshot
        .active_keys_material
        .iter()
        .map(|(id, _)| *id)
        .collect();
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
            &key_chain_base(workspace, new_key_id),
            aead::KEY_CHAIN_V2.as_str(),
            key_parents.len() as u32,
        )?;
        for (idx, parent_id) in key_parents.iter().enumerate() {
            let (_, parent_key) = snapshot
                .active_keys_material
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
                base_gen + idx as u32,
            )?;
            previous_keys.push(chained);
        }
    }
    let mut covered_accounts: Vec<CoveredAccountSequence> = Vec::new();
    for &member_id in members {
        if let Some(mlog) = snapshot.member_logs.get(&member_id) {
            covered_accounts.push(CoveredAccountSequence {
                account: member_id,
                sequence: mlog.sequence(),
            });
        }
    }
    covered_accounts.sort();
    let entry: AuthorizationEntryV2 = signed(
        signing,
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
    *parents = vec![h];
    objects.push(AnyObject::AuthorizationEntryV2(entry).to_object());
    Ok((new_key_id, new_wk))
}

#[allow(clippy::too_many_arguments)]
fn append_workspace_key_deliveries(
    signing: &SigningKey,
    workspace: Id,
    snapshot: &MemberChangeSnapshot,
    new_wk_pair: &Option<(Hash, Zeroizing<[u8; 32]>)>,
    members: &BTreeSet<Id>,
    added: Option<Id>,
    signer: &SignerV2,
    objects: &mut Vec<Object>,
) -> Result<(Hash, [u8; 32]), Error> {
    let (delivery_wk_id, delivery_wk, recipients): (Hash, [u8; 32], Vec<Id>) = match new_wk_pair {
        Some((kid, k)) => (*kid, **k, members.iter().copied().collect()),
        None => (snapshot.wk_id, *snapshot.wk, added.into_iter().collect()),
    };
    for recipient in recipients {
        let rlog = snapshot
            .member_logs
            .get(&recipient)
            .ok_or(Error::NoAccount)?;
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
            signing,
        )?;
        objects.push(AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object());
    }
    Ok((delivery_wk_id, delivery_wk))
}

#[allow(clippy::too_many_arguments)]
fn rotate_resource_keys_if_needed(
    transaction: &Connection,
    signing: &SigningKey,
    workspace: Id,
    certificate: Hash,
    intent: crate::members::Intent,
    snapshot: &MemberChangeSnapshot,
    new_wk_pair: &Option<(Hash, Zeroizing<[u8; 32]>)>,
    signer: &SignerV2,
    new_rk_rows: &mut Vec<(Id, Hash, Zeroizing<[u8; 32]>)>,
    objects: &mut Vec<Object>,
) -> Result<(), Error> {
    // On workspace key rotation, rotate all v2 resource keys under the new key;
    // on share-link revocation without workspace key rotation, rotate all
    // resources wrapped for that revoked link.
    let rotation_target = match (new_wk_pair, intent) {
        (Some((new_kid, new_wk)), _) => Some((
            *new_kid,
            **new_wk,
            snapshot.v2_resource_heads.iter().collect::<Vec<_>>(),
        )),
        (None, crate::members::Intent::RevokeShareLink { link }) => {
            let covered = snapshot
                .v2_resource_heads
                .iter()
                .filter(|(res, rks)| {
                    snapshot.view.resource_keys_v2(res).is_some_and(|dag| {
                        rks.iter()
                            .any(|(rk_id, _)| dag.is_wrapped_for_link(rk_id, &link))
                    })
                })
                .collect::<Vec<_>>();
            Some((snapshot.wk_id, *snapshot.wk, covered))
        }
        _ => None,
    };
    let Some((wrap_wk_id, wrap_wk, target_resources)) = rotation_target else {
        return Ok(());
    };
    if target_resources.is_empty() {
        return Ok(());
    }
    let wrap_base_gen = counters::reserve(
        transaction,
        &resource_wrap_base(workspace, wrap_wk_id),
        aead::RESOURCE_KEY_V2.as_str(),
        target_resources.len() as u32,
    )?;
    let mut items = Vec::with_capacity(target_resources.len());
    for (idx, (res, res_parents)) in target_resources.iter().enumerate() {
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
            wrap_base_gen + idx as u32,
            0,
        )?;
        new_rk_rows.push((*res, item.key_id, new_rk));
        items.push(item);
    }
    // Keep each ResourceKeysV2 object well below the 8 MiB MAX_STRUCTURE_SIZE
    // wire limit even when rotating 10,000+ resources with multiple key parents.
    const MAX_RESOURCE_KEYS_PER_BATCH: usize = 2_000;
    let mut drain = items.into_iter();
    loop {
        let chunk: Vec<_> = drain.by_ref().take(MAX_RESOURCE_KEYS_PER_BATCH).collect();
        if chunk.is_empty() {
            break;
        }
        let batch = ResourceKeysV2::sign(workspace, wrap_wk_id, signer.clone(), chunk, signing)?;
        objects.push(AnyObject::ResourceKeysV2(batch).to_object());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn wrap_share_link_keys(
    transaction: &Connection,
    signing: &SigningKey,
    workspace: Id,
    certificate: Hash,
    delivery_wk_id: Hash,
    delivery_wk: &[u8; 32],
    link_data: &PreparedLinkCreation,
    signer: SignerV2,
    new_rk_rows: &mut Vec<(Id, Hash, Zeroizing<[u8; 32]>)>,
    objects: &mut Vec<Object>,
) -> Result<(), Error> {
    let mut keys_to_wrap: Vec<(Id, Hash, Zeroizing<[u8; 32]>)> = Vec::new();
    let mut need_mint: Vec<&(Id, Vec<KeyPair>)> = Vec::new();
    for &res in &link_data.subtree {
        if let Some((_, rk_id, rk)) = new_rk_rows.iter().find(|(r, _, _)| *r == res) {
            keys_to_wrap.push((res, *rk_id, rk.clone()));
        } else if let Some((_, rk_id, rk)) =
            link_data.existing_keys.iter().find(|(r, _, _)| *r == res)
        {
            keys_to_wrap.push((res, *rk_id, rk.clone()));
        } else if let Some(entry) = link_data.upgrade_parents.iter().find(|(r, _)| *r == res) {
            need_mint.push(entry);
        }
    }
    if !need_mint.is_empty() {
        let wrap_base_gen = counters::reserve(
            transaction,
            &resource_wrap_base(workspace, delivery_wk_id),
            aead::RESOURCE_KEY_V2.as_str(),
            need_mint.len() as u32,
        )?;
        let mut mint_items = Vec::with_capacity(need_mint.len());
        for (idx, (res, res_parents)) in need_mint.iter().enumerate() {
            let new_rk = random_key()?;
            let parents_refs: Vec<(Hash, &[u8; 32])> =
                res_parents.iter().map(|(h, k)| (*h, &**k)).collect();
            let item = build_resource_key_item_v2(
                workspace,
                *res,
                delivery_wk_id,
                delivery_wk,
                &new_rk,
                &parents_refs,
                &certificate,
                wrap_base_gen + idx as u32,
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
            signing,
        )?;
        objects.push(AnyObject::ResourceKeysV2(batch).to_object());
    }
    if !keys_to_wrap.is_empty() {
        let secrets = refmd_protocol::keys::LinkSecrets::derive(
            &link_data.stored.secret,
            &refmd_protocol::keys::LinkId {
                workspace,
                link: link_data.link,
            },
        )?;
        let generation = counters::reserve(
            transaction,
            &link_wrap_base(workspace, link_data.link),
            aead::LINK_KEY_V2.as_str(),
            keys_to_wrap.len().max(1) as u32,
        )?;
        let key_refs: Vec<(Id, Hash, &[u8; 32])> = keys_to_wrap
            .iter()
            .map(|(res, rk_id, rk)| (*res, *rk_id, &**rk))
            .collect();
        let wrapped = refmd_protocol::federation::wrap_link_keys_v2(
            workspace,
            link_data.link,
            &secrets.wrapping_key,
            &key_refs,
            signer,
            signing,
            generation,
        )?;
        objects.push(AnyObject::LinkKeysV2(wrapped).to_object());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn commit_member_change(
    transaction: &Connection,
    workspace: Id,
    view: &FederatedWorkspaceView,
    submission: Submission,
    new_wk_pair: &Option<(Hash, Zeroizing<[u8; 32]>)>,
    new_rk_rows: &[(Id, Hash, Zeroizing<[u8; 32]>)],
    encoded_intent: &[u8],
    created: Timestamp,
) -> Result<(), Error> {
    // Keep every queued Submission well under MAX_STRUCTURE_SIZE (8 MiB) so
    // `outbox::pending` can always decode it cleanly, packing objects greedily
    // in their existing causal order (AuthorizationEntryV2 -> WorkspaceKeyDeliveryV2
    // -> ResourceKeysV2 -> LinkKeysV2) without ever reordering dependencies.
    const MAX_SUBMISSION_TARGET: usize = 4 * 1024 * 1024;
    let submissions = if encode(&submission).len() <= MAX_SUBMISSION_TARGET {
        vec![submission]
    } else {
        let mut batches: Vec<Submission> = Vec::new();
        let mut current: Vec<Object> = Vec::new();
        let mut current_bytes: usize = 8;
        for object in submission.objects {
            let obj_bytes = encode(&object).len();
            if !current.is_empty() && current_bytes + obj_bytes > MAX_SUBMISSION_TARGET {
                batches.push(Submission {
                    objects: std::mem::take(&mut current),
                });
                current_bytes = 8;
            }
            current_bytes += obj_bytes;
            current.push(object);
        }
        if !current.is_empty() {
            batches.push(Submission { objects: current });
        }
        batches
    };

    let mut check_view = view.clone();
    for sub in &submissions {
        if let Err((_, rejection)) = check_view.apply(sub) {
            return Err(Error::Refused(rejection.reason()));
        }
    }
    if let Some((new_kid, new_wk)) = new_wk_pair {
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
    for (res, rk_id, rk) in new_rk_rows {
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
    let mut iter = submissions.into_iter();
    if let Some(primary) = iter.next() {
        outbox::queue_with_intent(
            transaction,
            Scope::Workspace(workspace),
            &primary,
            Some(encoded_intent),
            created,
        )?;
    }
    for follow_up in iter {
        outbox::queue(
            transaction,
            Scope::Workspace(workspace),
            &follow_up,
            created,
        )?;
    }
    Ok(())
}
