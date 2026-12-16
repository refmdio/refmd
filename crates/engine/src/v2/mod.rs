//! Unified v2 Content-Addressed Key DAG client operations:
//! - Server `"dag_v2"` capability tracking
//! - v2 metadata encryption/decryption (unified with frozen legacy v1 metadata)
//! - v2 workspace & resource key reception with `ChainedKey` verification and
//!   poisoned-key quarantine
//! - v2 `UpdateBatchV2` / `SnapshotV2` reception and emission
//! - Native v2 workspace creation and automatic one-way v1 → v2 `ProtocolUpgrade`
//!   ratchet on first write when the server advertises `"dag_v2"`
//! - Lazy per-resource v1 → v2 `ResourceKeysV2` chaining on first edit
//! - High-availability `WorkspaceKeyDeliveryV2` delivery to newly joined members

use std::collections::BTreeSet;

use refmd_protocol::authorization::{Permission, Permissions, PrivateSettings};
use refmd_protocol::content::Coverage;
use refmd_protocol::federation::{
    AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2, ContentHeaderV2,
    CreateWorkspaceV2, EncryptedMetadataV2, KeyReplacementReasonV2, OperationV2, PresenceContextV2,
    PresenceMessageV2, ReplaceWorkspaceKeyV2, ResolvedMetadata, ResourceKeyChainContextV2,
    ResourceKeyIdContext, ResourceKeyItemV2, ResourceKeysV2, RoleDefinitionV2, SignerV2,
    SnapshotV2, UpdateBatchV2, WorkspaceKeyChainContextV2, WorkspaceKeyContextId,
    WorkspaceKeyContextV2, WorkspaceKeyDeliveryV2, WorkspaceKeyIdContext, WorkspaceSettingsV2,
    authorization_entry_hash_v2, build_resource_key_item_v2, chain_workspace_key_v2,
    deliver_workspace_key_v2, derive_role_id, open_presence_v2, open_snapshot_v2,
    open_update_batch_v2, open_workspace_key_v2, seal_presence_v2, seal_snapshot_v2,
    seal_update_batch_v2, unchain_resource_key_v2, unchain_workspace_key_v2, workspace_key_id,
    workspace_metadata_key_v2,
};
use refmd_protocol::keys::{
    ResourceVersion, WorkspaceEpoch, crdt_peer, resource_key_check, workspace_key_check,
};
use refmd_protocol::policy::{
    AutoUpgradeInput, ChainFinalDecision, ChainStepOutcome, V2WriteMode, V2WriteModeInput,
    can_auto_upgrade_workspace, can_use_workspace_key_v2, compute_tainted_nodes,
    evaluate_chain_node, evaluate_v2_write_mode, finalize_key_chain,
};
use refmd_protocol::suite::kem;
use refmd_protocol::sync::{AnyObject, Object, ObjectType, Submission};
use refmd_protocol::wire::label::{aead, signature as sig_label};
use refmd_protocol::wire::ops::{decrypt_v2, encrypt_v2, signed};
use refmd_protocol::wire::{Hash, Id, Timestamp, decode, encode};
use rusqlite::{Connection, params};
use zeroize::Zeroizing;

use crate::engine::{Read, Status};
use crate::{Engine, Error, Scope, counters, document, outbox, secrets};

const SERVER_DAG_V2_SETTING: &str = "server.dag_v2";

type KeyPairV2 = (Hash, Zeroizing<[u8; 32]>);
type RecoveredParentKey = (Hash, Zeroizing<[u8; 32]>, Option<u64>);
type ResourceKeyHeadsV2 = Vec<(Id, Vec<KeyPairV2>)>;

enum VerifiedKeyGraph {
    Quarantine(Vec<Hash>),
    Accept {
        v2_keys: Vec<KeyPairV2>,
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
    let mut nodes: Vec<KeyPairV2> = vec![(root_id, root_key)];
    let mut node_index: std::collections::BTreeMap<Hash, usize> =
        std::collections::BTreeMap::from([(root_id, 0)]);
    let mut locally_bad: Vec<bool> = vec![false];
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut v1_keys: Vec<(u64, Zeroizing<[u8; 32]>)> = Vec::new();
    let mut queue: std::collections::VecDeque<(usize, C)> =
        std::collections::VecDeque::from([(0, root_context)]);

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

/// Derives the sender-counter base name for v2 workspace metadata.
pub(crate) fn metadata_base_v2(workspace: Id, key_id: Hash) -> Vec<u8> {
    let mut base = b"workspace-metadata-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&key_id.0);
    base
}

fn key_chain_base_v2(workspace: Id, key_id: Hash) -> Vec<u8> {
    let mut base = b"key-chain-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&key_id.0);
    base
}

fn resource_wrap_base_v2(workspace: Id, wk_id: Hash) -> Vec<u8> {
    let mut base = b"resource-key-wrap-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&wk_id.0);
    base
}

fn link_wrap_base_v2(workspace: Id, link: Id) -> Vec<u8> {
    let mut base = b"link-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&link.0);
    base
}

fn resource_chain_base_v2(workspace: Id, resource: Id, rk_id: Hash) -> Vec<u8> {
    let mut base = b"resource-key-chain-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&resource.0);
    base.extend_from_slice(&rk_id.0);
    base
}

fn random_key() -> Result<Zeroizing<[u8; 32]>, Error> {
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::fill(key.as_mut()).map_err(|_| Error::Internal("random"))?;
    Ok(key)
}

fn random_salt() -> Result<[u8; 16], Error> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| Error::Internal("random"))?;
    Ok(salt)
}

mod documents;
mod members;
mod receive;
#[cfg(test)]
mod tests;
mod workspace;

impl Engine {
    /// Persists whether the connected server advertises `"dag_v2"` write support.
    pub fn set_server_dag_v2(&self, enabled: bool) -> Result<(), Error> {
        let val = if enabled { &[1u8][..] } else { &[0u8][..] };
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![SERVER_DAG_V2_SETTING, val],
        )?;
        Ok(())
    }

    /// Whether the connected server currently accepts v2 DAG writes.
    pub fn server_dag_v2(&self) -> bool {
        let raw: Option<Vec<u8>> = self
            .store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [SERVER_DAG_V2_SETTING],
                |row| row.get(0),
            )
            .ok();
        matches!(raw.as_deref(), Some([1]))
    }

    /// Decrypts either legacy v1 or v2 resolved workspace metadata.
    pub(crate) fn decrypt_resolved_metadata(
        &self,
        workspace: Id,
        metadata: &ResolvedMetadata,
    ) -> Result<Vec<u8>, Error> {
        match metadata {
            ResolvedMetadata::V1(m) => self.decrypt_workspace_metadata(workspace, m),
            ResolvedMetadata::V2(m) => self.decrypt_workspace_metadata_v2(workspace, m),
        }
    }

    /// Decrypts v2 workspace metadata using its content-addressed `workspace_key_id`.
    pub(crate) fn decrypt_workspace_metadata_v2(
        &self,
        workspace: Id,
        metadata: &EncryptedMetadataV2,
    ) -> Result<Vec<u8>, Error> {
        let key = self
            .load_workspace_key_v2(workspace, metadata.workspace_key_id)?
            .ok_or(Error::NoWorkspace)?;
        let ctx = WorkspaceKeyContextId {
            workspace,
            workspace_key_id: metadata.workspace_key_id,
        };
        let meta_key = workspace_metadata_key_v2(key.as_slice(), &ctx)?;
        Ok(decrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &ctx,
            &metadata.ciphertext,
        )?
        .to_vec())
    }

    /// Encrypts workspace metadata under a v2 workspace key.
    pub(crate) fn seal_workspace_metadata_v2(
        transaction: &Connection,
        workspace: Id,
        key_id: Hash,
        workspace_key: &[u8; 32],
        certificate: &Hash,
        plaintext: &[u8],
    ) -> Result<EncryptedMetadataV2, Error> {
        let ctx = WorkspaceKeyContextId {
            workspace,
            workspace_key_id: key_id,
        };
        let meta_key = workspace_metadata_key_v2(workspace_key, &ctx)?;
        let generation = counters::reserve(
            transaction,
            &metadata_base_v2(workspace, key_id),
            aead::WORKSPACE_METADATA_V2.as_str(),
            1,
        )?;
        let ciphertext = encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &ctx,
            plaintext,
            certificate,
            generation,
        )?;
        Ok(EncryptedMetadataV2 {
            workspace_key_id: key_id,
            ciphertext,
        })
    }

    /// Returns this device's v2 signer anchored to the workspace's current DAG
    /// heads (or a pending local creation/upgrade entry in the outbox).
    pub(crate) fn content_signer_v2(
        &self,
        workspace: Id,
    ) -> Result<(crate::account::DeviceKeys, SignerV2), Error> {
        let (keys, certificate, _account, log) = self.identity()?;
        let authorization = if let Some(pending_head) = self.pending_v2_auth_head(workspace)? {
            AuthorizationRefV2 {
                heads: vec![pending_head],
            }
        } else if let Some(view) = self.workspace(&workspace) {
            view.dag().current_heads()
        } else {
            return Err(Error::NoWorkspace);
        };
        let signer = SignerV2 {
            authorization,
            account_sequence: log.sequence(),
            certificate,
        };
        Ok((keys, signer))
    }

    /// Looks for a locally queued v2 creation or upgrade entry in the outbox so
    /// immediate follow-up writes before sync reference its hash and key.
    pub(crate) fn pending_v2_auth_head(&self, workspace: Id) -> Result<Option<Hash>, Error> {
        let mut latest = None;
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse() {
                    latest = Some(authorization_entry_hash_v2(&entry));
                }
            }
        }
        Ok(latest)
    }

    /// Returns the active v2 `(key_id, key)` for `workspace`, checking locally
    /// queued v2 creation/upgrade entries first if not yet confirmed by server.
    pub(crate) fn active_workspace_key_v2(
        &self,
        workspace: Id,
    ) -> Result<Option<KeyPairV2>, Error> {
        // Prefer a locally queued v2 workspace key (creation or upgrade in outbox).
        let mut queued_key_id = None;
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse() {
                    match &entry.tbs.operation {
                        OperationV2::CreateWorkspace(c) => queued_key_id = Some(c.key_id),
                        OperationV2::ReplaceWorkspaceKey(r) => queued_key_id = Some(r.key_id),
                        _ => {}
                    }
                }
            }
        }
        if let Some(key_id) = queued_key_id
            && let Some(key) = self.load_workspace_key_v2(workspace, key_id)?
        {
            return Ok(Some((key_id, key)));
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        if !view.is_v2() {
            return Ok(None);
        }
        for &key_id in &view.current_state().active_workspace_keys {
            let is_legacy = view
                .current_state()
                .workspace_keys
                .get(&key_id)
                .is_none_or(|meta| meta.is_legacy_v1);
            let is_poisoned = self.is_workspace_key_v2_poisoned(workspace, key_id)?;
            if can_use_workspace_key_v2(is_poisoned, is_legacy)
                && let Some(key) = self.load_workspace_key_v2(workspace, key_id)?
            {
                return Ok(Some((key_id, key)));
            }
        }
        Ok(None)
    }
}
