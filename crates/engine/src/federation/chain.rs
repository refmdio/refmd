//! Incoming v2 workspace and resource key reception with transitive parent
//! key-chain verification and poisoned-key quarantine.

use std::collections::{BTreeMap, VecDeque};

use refmd_protocol::federation::{
    AuthorizationEntryV2, OperationV2, ResourceKeyChainContextV2, ResourceKeyIdContext,
    ResourceKeyItemV2, ResourceKeysV2, WorkspaceKeyChainContextV2, WorkspaceKeyDeliveryV2,
    WorkspaceKeyIdContext, open_workspace_key_v2, unchain_resource_key_v2,
    unchain_workspace_key_v2, workspace_key_id,
};
use refmd_protocol::keys::{
    ResourceVersion, WorkspaceEpoch, resource_key_check, workspace_key_check,
};
use refmd_protocol::policy::{
    ChainFinalDecision, ChainStepOutcome, compute_tainted_nodes, evaluate_chain_node,
    finalize_key_chain,
};
use refmd_protocol::suite::kem;
use refmd_protocol::sync::{AnyObject, Object, ObjectType};
use refmd_protocol::wire::{Hash, Id, decode};
use rusqlite::params;
use zeroize::Zeroizing;

use super::KeyPair;
use crate::{Engine, Error, document, secrets};

type RecoveredParentKey = (Hash, Zeroizing<[u8; 32]>, Option<u64>);

enum VerifiedKeyGraph {
    Quarantine(Vec<Hash>),
    Accept {
        v2_keys: Vec<KeyPair>,
        v1_keys: Vec<(u64, Zeroizing<[u8; 32]>)>,
    },
}

/// Verifies an entire transitive parent key graph in memory BEFORE storing any
/// key, propagating taint strictly backwards along `(child, parent)` edges so a
/// poisoned ancestor quarantines its descendants (including the root) without
/// ever over-quarantining clean sibling branches of a merge key.
fn verify_key_chain_graph<C>(
    root_id: Hash,
    root_key: Zeroizing<[u8; 32]>,
    root_context: C,
    is_poisoned: impl Fn(&Hash) -> Result<bool, Error>,
    verify_chains: impl Fn(&C, &[u8; 32]) -> Result<Vec<RecoveredParentKey>, ()>,
    lookup_parent_context: impl Fn(Hash) -> Option<C>,
) -> Result<VerifiedKeyGraph, Error> {
    let mut nodes: Vec<KeyPair> = vec![(root_id, root_key)];
    let mut node_index: BTreeMap<Hash, usize> = BTreeMap::from([(root_id, 0)]);
    let mut locally_bad: Vec<bool> = vec![false];
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut v1_keys: Vec<(u64, Zeroizing<[u8; 32]>)> = Vec::new();
    let mut queue: VecDeque<(usize, C)> = VecDeque::from([(0, root_context)]);

    while let Some((cur_idx, cur_ctx)) = queue.pop_front() {
        let (cur_id, cur_key) = (nodes[cur_idx].0, nodes[cur_idx].1.clone());
        let already_poisoned = is_poisoned(&cur_id)?;
        let parents_result = if already_poisoned {
            Err(())
        } else {
            verify_chains(&cur_ctx, &cur_key)
        };
        match evaluate_chain_node(already_poisoned, parents_result.is_ok()) {
            ChainStepOutcome::QuarantineDescendants
            | ChainStepOutcome::QuarantineCurrentAndDescendants => {
                locally_bad[cur_idx] = true;
            }
            ChainStepOutcome::Continue => {
                let parents = parents_result.expect("verified when continuing");
                for (parent_id, parent_key, legacy_ver) in parents {
                    if let Some(ver) = legacy_ver {
                        v1_keys.push((ver, parent_key));
                    } else {
                        let parent_idx = match node_index.get(&parent_id) {
                            Some(&idx) => idx,
                            None => {
                                let idx = nodes.len();
                                nodes.push((parent_id, parent_key));
                                locally_bad.push(false);
                                node_index.insert(parent_id, idx);
                                if let Some(parent_ctx) = lookup_parent_context(parent_id) {
                                    queue.push_back((idx, parent_ctx));
                                } else if is_poisoned(&parent_id)? {
                                    locally_bad[idx] = true;
                                }
                                idx
                            }
                        };
                        edges.push((cur_idx, parent_idx));
                    }
                }
            }
        }
    }

    let tainted = compute_tainted_nodes(&locally_bad, &edges);
    if finalize_key_chain(tainted[0]) == ChainFinalDecision::QuarantineAll {
        let quarantined = nodes
            .iter()
            .enumerate()
            .filter_map(|(idx, (id, _))| tainted[idx].then_some(*id))
            .collect();
        Ok(VerifiedKeyGraph::Quarantine(quarantined))
    } else {
        Ok(VerifiedKeyGraph::Accept {
            v2_keys: nodes,
            v1_keys,
        })
    }
}

impl Engine {
    /// Opens an incoming `WorkspaceKeyDeliveryV2`, verifies ALL `ChainedKey`
    /// entries on the defining `ReplaceWorkspaceKeyV2` (quarantining the key
    /// as poisoned on ANY mismatch), stores valid keys and recovers parent keys
    /// (including legacy v1 epoch keys on `ProtocolUpgrade`).
    pub(crate) fn receive_workspace_key(
        &mut self,
        workspace: Id,
        delivery: &WorkspaceKeyDeliveryV2,
    ) -> Result<bool, Error> {
        let Some(account) = crate::account::account_id(self.store())? else {
            return Ok(false);
        };
        let context = delivery.tbs.context;
        if context.recipient_account != account {
            return Ok(false);
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        let Some(wk_meta) = view
            .current_state()
            .workspace_keys
            .get(&context.workspace_key_id)
            .cloned()
        else {
            return Ok(false);
        };
        let Some(node) = view.dag().node(&wk_meta.entry_hash).cloned() else {
            return Ok(false);
        };
        let Some(sender_pk) = view.signer_public_key_v2(&delivery.tbs.signer) else {
            return Ok(false);
        };
        let connection = self.store().connection();
        let (Some(generation), Some(seed)) = (
            secrets::get_u32(connection, secrets::name::ENCRYPTION_GENERATION)?,
            secrets::get(connection, secrets::name::ENCRYPTION_SEED)?,
        ) else {
            return Ok(false);
        };
        if generation != context.encryption_generation {
            return Ok(false);
        }
        let decaps = kem::DecapsulationKey::from_seed(
            refmd_protocol::suite::KemSuite::MlKem1024HkdfSha384Aes256Gcm,
            &seed,
        )?;
        let key_id_ctx = WorkspaceKeyIdContext {
            workspace,
            auth_parents: node.auth_parents.clone(),
            key_parents: wk_meta.key_parents.clone(),
            author_certificate: node.author_certificate,
        };
        let Ok(wk_sym) =
            open_workspace_key_v2(delivery, &context, &key_id_ctx, &sender_pk, &decaps)
        else {
            return Ok(false);
        };
        let mut wk_bytes = Zeroizing::new([0u8; 32]);
        wk_bytes.copy_from_slice(wk_sym.as_slice());

        let verified = verify_key_chain_graph(
            context.workspace_key_id,
            wk_bytes,
            context.workspace_key_id,
            |cur_id| self.is_workspace_key_poisoned(workspace, *cur_id),
            |cur_id, cur_key| self.verify_workspace_key_chains(workspace, *cur_id, cur_key),
            Some,
        )?;
        match verified {
            VerifiedKeyGraph::Quarantine(tainted_ids) => {
                for id in tainted_ids {
                    self.mark_workspace_key_poisoned(workspace, id)?;
                }
                Ok(false)
            }
            VerifiedKeyGraph::Accept {
                v2_keys,
                v1_keys: verified_v1,
            } => {
                let already_had = self
                    .load_workspace_key(workspace, context.workspace_key_id)?
                    .is_some();
                for (parent_id, parent_key) in v2_keys {
                    self.store_workspace_key(workspace, parent_id, &parent_key)?;
                }
                for (epoch, parent_key) in verified_v1 {
                    let inserted = self.store().connection().execute(
                        "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                        params![workspace.0.to_vec(), epoch as i64, parent_key.as_slice()],
                    )?;
                    if inserted > 0 {
                        self.bump_name_generation();
                    }
                    let _ = self.recover_earlier_epochs(workspace, epoch, &parent_key);
                }
                Ok(!already_had)
            }
        }
    }

    /// Verifies every `ChainedKey` on the `AuthorizationEntryV2::ReplaceWorkspaceKey`
    /// that defined `key_id`. Returns `Err(())` if ANY chained key fails decryption
    /// or mismatches its committed parent `key_id` (triggering quarantine).
    fn verify_workspace_key_chains(
        &self,
        workspace: Id,
        key_id: Hash,
        key: &[u8; 32],
    ) -> Result<Vec<RecoveredParentKey>, ()> {
        let Some(view) = self.workspace(&workspace) else {
            return Err(());
        };
        let expects_parents = view
            .current_state()
            .workspace_keys
            .get(&key_id)
            .is_some_and(|wk| !wk.key_parents.is_empty());
        let Some(entry) = self.find_stored_auth_entry_for_key(workspace, key_id) else {
            return if expects_parents {
                Err(())
            } else {
                Ok(Vec::new())
            };
        };
        let OperationV2::ReplaceWorkspaceKey(op) = &entry.tbs.operation else {
            return Ok(Vec::new());
        };
        let mut recovered = Vec::new();
        for chained in &op.previous_keys {
            if chained.ciphertext.sender_certificate != entry.tbs.author_certificate {
                return Err(());
            }
            let chain_ctx = WorkspaceKeyChainContextV2 {
                workspace,
                new_key_id: key_id,
                parent_key_id: chained.key_id,
            };
            let parent_sym = unchain_workspace_key_v2(key, &chain_ctx, chained).map_err(|_| ())?;
            let mut parent_bytes = Zeroizing::new([0u8; 32]);
            parent_bytes.copy_from_slice(parent_sym.as_slice());

            let parent_meta = view
                .current_state()
                .workspace_keys
                .get(&chained.key_id)
                .ok_or(())?;
            if parent_meta.is_legacy_v1 {
                // Verify against the frozen legacy v1 epoch key_check!
                let legacy_epoch = view
                    .frozen_legacy_v1()
                    .and_then(|legacy| {
                        (0..=legacy.log().current().epoch()).find(|&ep| {
                            legacy.log().current().epoch_key_check(ep) == Some(&chained.key_id)
                        })
                    })
                    .ok_or(())?;
                let expected = workspace_key_check(
                    &WorkspaceEpoch {
                        workspace,
                        epoch: legacy_epoch,
                    },
                    &parent_bytes,
                );
                if expected != chained.key_id {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, Some(legacy_epoch)));
            } else {
                let parent_node = view.dag().node(&parent_meta.entry_hash).ok_or(())?;
                let parent_ctx = WorkspaceKeyIdContext {
                    workspace,
                    auth_parents: parent_node.auth_parents.clone(),
                    key_parents: parent_meta.key_parents.clone(),
                    author_certificate: parent_node.author_certificate,
                };
                if workspace_key_id(&parent_ctx, &parent_bytes) != chained.key_id {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, None));
            }
        }
        Ok(recovered)
    }

    fn find_stored_auth_entry_for_key(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Option<AuthorizationEntryV2> {
        let mut stmt = self
            .store()
            .connection()
            .prepare(
                "SELECT object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 AND status = 1",
            )
            .ok()?;
        let rows = stmt
            .query_map(
                params![
                    workspace.0.to_vec(),
                    ObjectType::AuthorizationEntryV2.value() as i64
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .ok()?;
        for row in rows.flatten() {
            if let Ok(AnyObject::AuthorizationEntryV2(entry)) =
                decode::<Object>(&row).and_then(|o| o.parse())
                && matches!(
                    &entry.tbs.operation,
                    OperationV2::ReplaceWorkspaceKey(r) if r.key_id == key_id
                )
            {
                return Some(entry);
            }
        }
        None
    }

    /// Unwraps v2 resource keys from an admitted `ResourceKeysV2` batch,
    /// verifying all `ChainedKey` parents and quarantining any poisoned key.
    pub(crate) fn receive_resource_keys(
        &mut self,
        workspace: Id,
        batch: &ResourceKeysV2,
    ) -> Result<Vec<Id>, Error> {
        let wk_id = batch.batch.tbs.workspace_key_id;
        let Some(wk) = self.load_workspace_key(workspace, wk_id)? else {
            return Ok(Vec::new());
        };
        let author_cert = batch.batch.tbs.signer.certificate;
        let mut resources = Vec::new();
        for item in &batch.items {
            let Ok(rk_sym) = item.unwrap_key(workspace, wk_id, &wk, &author_cert) else {
                // Corrupt ciphertext or commitment mismatch under a valid wk:
                // quarantine so the unreadable key cannot shadow honest parents.
                self.mark_resource_key_poisoned(workspace, item.resource, item.key_id)?;
                if let Some(view) = self.workspace_mut(&workspace) {
                    view.mark_resource_key_poisoned(&item.resource, item.key_id);
                }
                continue;
            };
            let mut rk_bytes = Zeroizing::new([0u8; 32]);
            rk_bytes.copy_from_slice(rk_sym.as_slice());

            let verified = verify_key_chain_graph(
                item.key_id,
                rk_bytes,
                (item.clone(), author_cert),
                |cur_id| self.is_resource_key_poisoned(workspace, item.resource, *cur_id),
                |(cur_item, cur_author), cur_key| {
                    self.verify_resource_key_chains(workspace, cur_item, cur_author, cur_key)
                },
                |parent_id| self.find_stored_resource_key_item(workspace, item.resource, parent_id),
            )?;
            match verified {
                VerifiedKeyGraph::Quarantine(tainted_ids) => {
                    for id in tainted_ids {
                        self.mark_resource_key_poisoned(workspace, item.resource, id)?;
                        if let Some(view) = self.workspace_mut(&workspace) {
                            view.mark_resource_key_poisoned(&item.resource, id);
                        }
                    }
                    continue;
                }
                VerifiedKeyGraph::Accept {
                    v2_keys,
                    v1_keys: verified_v1,
                } => {
                    for (parent_id, parent_key) in v2_keys {
                        self.store_resource_key(workspace, item.resource, parent_id, &parent_key)?;
                    }
                    for (ver, parent_key) in verified_v1 {
                        document::store_resource_key(
                            self.store().connection(),
                            workspace,
                            item.resource,
                            ver,
                            &parent_key,
                        )?;
                    }
                    resources.push(item.resource);
                }
            }
        }
        Ok(resources)
    }

    fn find_stored_resource_key_item(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Option<(ResourceKeyItemV2, Hash)> {
        let mut stmt = self
            .store()
            .connection()
            .prepare(
                "SELECT object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 AND status = 1",
            )
            .ok()?;
        let rows = stmt
            .query_map(
                params![
                    workspace.0.to_vec(),
                    ObjectType::ResourceKeysV2.value() as i64
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .ok()?;
        for row in rows.flatten() {
            if let Ok(AnyObject::ResourceKeysV2(batch)) =
                decode::<Object>(&row).and_then(|o| o.parse())
                && let Some(found) = batch
                    .items
                    .into_iter()
                    .find(|i| i.resource == resource && i.key_id == key_id)
            {
                return Some((found, batch.batch.tbs.signer.certificate));
            }
        }
        None
    }

    fn verify_resource_key_chains(
        &self,
        workspace: Id,
        item: &ResourceKeyItemV2,
        author_cert: &Hash,
        key: &[u8; 32],
    ) -> Result<Vec<RecoveredParentKey>, ()> {
        let Some(view) = self.workspace(&workspace) else {
            return Err(());
        };
        let mut recovered = Vec::new();
        for chained in &item.previous_keys {
            if chained.ciphertext.sender_certificate != *author_cert {
                return Err(());
            }
            let ctx = ResourceKeyChainContextV2 {
                workspace,
                resource: item.resource,
                new_key_id: item.key_id,
                parent_key_id: chained.key_id,
            };
            let parent_sym = unchain_resource_key_v2(key, &ctx, chained).map_err(|_| ())?;
            let mut parent_bytes = Zeroizing::new([0u8; 32]);
            parent_bytes.copy_from_slice(parent_sym.as_slice());

            if let Some(res_dag) = view.resource_keys_v2(&item.resource)
                && let Some(parent_node) = res_dag.node(&chained.key_id)
                && !parent_node.is_legacy_v1
            {
                let parent_ctx = ResourceKeyIdContext {
                    workspace,
                    resource: item.resource,
                    workspace_key_id: parent_node.workspace_key_id,
                    key_parents: parent_node.key_parents.clone(),
                    author_certificate: parent_node.author_certificate,
                };
                if refmd_protocol::federation::resource_key_id(&parent_ctx, &parent_bytes)
                    != chained.key_id
                {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, None));
            } else if let Some((ver, check)) = view
                .latest_legacy_resource_key_check(&item.resource)
                .filter(|(_, c)| *c == chained.key_id)
            {
                let expected = resource_key_check(
                    &ResourceVersion {
                        workspace,
                        resource: item.resource,
                        version: ver,
                    },
                    &parent_bytes,
                );
                if expected != check {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, Some(ver)));
            } else {
                return Err(());
            }
        }
        Ok(recovered)
    }
}
