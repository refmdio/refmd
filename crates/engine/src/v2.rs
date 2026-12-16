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

use refmd_protocol::authorization::{
    Permission, Permissions, PrivateSettings, RoleDefinition, WorkspaceSettings,
};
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

    /// Creates a native v2 workspace (`AuthorizationEntryV2::CreateWorkspace` +
    /// `WorkspaceKeyDeliveryV2`) and stores its key in `workspace_keys_v2`.
    pub(crate) fn create_workspace_v2(
        &mut self,
        workspace_name: &str,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let retention = self.retention();
        let (device, certificate, account, log) = self.identity()?;
        let encryption = log.usable_encryption_key().ok_or(Error::NoAccount)?.clone();
        let fingerprint = log.fingerprint();
        let account_sequence = log.sequence();
        let workspace = Id::random()?;
        let wk = random_key()?;
        let key_ctx = WorkspaceKeyIdContext {
            workspace,
            auth_parents: Vec::new(),
            key_parents: Vec::new(),
            author_certificate: certificate,
        };
        let key_id = workspace_key_id(&key_ctx, &wk);

        let submission =
            self.store_mut()
                .transaction(|transaction| -> Result<Submission, Error> {
                    let role_defs = [
                        ("Admin", Permissions::ALL),
                        (
                            "Editor",
                            Permissions::of(&[
                                Permission::Edit,
                                Permission::Delete,
                                Permission::Comment,
                                Permission::Share,
                                Permission::Export,
                            ]),
                        ),
                        ("Viewer", Permissions::NONE),
                    ];
                    let mut roles = Vec::with_capacity(role_defs.len());
                    for (name, permissions) in role_defs {
                        let salt = random_salt()?;
                        let role = derive_role_id(workspace, account, certificate, salt);
                        let enc_name = Self::seal_workspace_metadata_v2(
                            transaction,
                            workspace,
                            key_id,
                            &wk,
                            &certificate,
                            name.as_bytes(),
                        )?;
                        roles.push(RoleDefinitionV2 {
                            role,
                            salt,
                            name: enc_name,
                            permissions,
                        });
                    }
                    let private_settings = Self::seal_workspace_metadata_v2(
                        transaction,
                        workspace,
                        key_id,
                        &wk,
                        &certificate,
                        &encode(&PrivateSettings {
                            name: workspace_name.as_bytes().to_vec(),
                            recommended_plugins: Vec::new(),
                        }),
                    )?;
                    let entry_content = AuthorizationEntryContentV2 {
                        workspace,
                        parents: Vec::new(),
                        auth_parents: Vec::new(),
                        author_account: account,
                        author_account_sequence: account_sequence,
                        author_certificate: certificate,
                        created,
                        operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                            owner_fingerprint: fingerprint,
                            roles,
                            settings: WorkspaceSettingsV2 {
                                trash_retention_days: retention.trash_days.default,
                                history_retention_days: retention.history_days.default,
                                private_settings,
                            },
                            key_id,
                        }),
                    };
                    let entry = signed(
                        &device.signing,
                        sig_label::AUTHORIZATION_ENTRY_V2,
                        entry_content,
                    )?;
                    let entry_hash = authorization_entry_hash_v2(&entry);
                    let delivery = deliver_workspace_key_v2(
                        WorkspaceKeyContextV2 {
                            workspace,
                            workspace_key_id: key_id,
                            recipient_account: account,
                            encryption_generation: encryption.generation,
                        },
                        &wk,
                        &encryption.key,
                        SignerV2 {
                            authorization: AuthorizationRefV2 {
                                heads: vec![entry_hash],
                            },
                            account_sequence,
                            certificate,
                        },
                        &device.signing,
                    )?;
                    let submission = Submission {
                        objects: vec![
                            AnyObject::AuthorizationEntryV2(entry).to_object(),
                            AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object(),
                        ],
                    };
                    transaction.execute(
                        "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
                     VALUES (?1, ?2, ?3, 0)",
                        params![workspace.0.as_slice(), key_id.0.as_slice(), wk.as_slice()],
                    )?;
                    outbox::queue(
                        transaction,
                        Scope::Workspace(workspace),
                        &submission,
                        created,
                    )?;
                    Ok(submission)
                })?;
        let _ = submission;
        Ok(workspace)
    }

    /// Automatically upgrades an eligible legacy v1 workspace to v2 once a
    /// full device has caught up with the server and refreshed member account
    /// logs, without waiting for a manual user edit.
    ///
    /// Returns `Ok(true)` if a `ProtocolUpgrade` submission was queued to the
    /// outbox, or `Ok(false)` if the workspace is already v2, not eligible, or
    /// waiting on pending local changes / missing account logs.
    pub fn upgrade_workspace_if_ready(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        let eligible = can_auto_upgrade_workspace(AutoUpgradeInput {
            server_dag_v2: self.server_dag_v2(),
            is_full_device: self.is_full_device()?,
            has_outbox: self.has_outbox(Scope::Workspace(workspace))?,
            is_forked: self.refuse_if_forked(Some(workspace), None).is_err(),
            is_v2: view.is_v2(),
            deleted: view.current_state().deleted,
            needs_key_replacement: view.current_state().needs_key_replacement,
        });
        if !eligible {
            return Ok(false);
        }
        let upgraded = self.ensure_workspace_v2(workspace, created)?.is_some();
        Ok(upgraded)
    }

    /// Ensures a workspace is in v2 DAG mode when the server advertises `"dag_v2"`.
    ///
    /// - If already v2 (or has a queued v2 create/upgrade), returns its active v2
    ///   workspace key, or `Err(Error::NoWorkspace)` if the workspace is v2 and
    ///   this device holds no usable v2 key (NEVER falling back to legacy v1 writes).
    /// - If legacy v1, server advertises `"dag_v2"`, this device is a full device
    ///   with edit/manage permissions, no v1 auth entries are pending in the outbox,
    ///   and it holds the latest v1 epoch key, performs the one-way
    ///   `ReplaceWorkspaceKeyV2(ProtocolUpgrade)` ratchet after dry-running
    ///   `view.clone().apply(&submission)`.
    /// - Returns `Ok(None)` ONLY when the workspace is still legacy v1 and should
    ///   stay on legacy v1 writes.
    pub(crate) fn ensure_workspace_v2(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<Option<KeyPairV2>, Error> {
        let active = self.active_workspace_key_v2(workspace)?;
        let Some(view) = self.workspace(&workspace) else {
            return Ok(active);
        };
        let is_v2 = view.is_v2();
        let deleted = view.current_state().deleted;
        let server_dag_v2 = self.server_dag_v2();
        let is_full_device = self.is_full_device()?;
        let has_write_permission = self.permissions(workspace).is_some_and(|p| {
            p.contains(Permission::Edit) || p.contains(Permission::ManageWorkspace)
        });
        // Defer upgrade if there are pending legacy v1 auth entries in the
        // outbox so ProtocolUpgrade does not attach to a stale v1 tip.
        let has_pending_v1_auth = if active.is_none()
            && !is_v2
            && server_dag_v2
            && is_full_device
            && !deleted
            && has_write_permission
        {
            outbox::pending(self.store().connection(), Scope::Workspace(workspace))?
                .iter()
                .any(|queued| {
                    queued
                        .submission
                        .objects
                        .iter()
                        .any(|o| matches!(o.parse(), Ok(AnyObject::AuthorizationEntry(_))))
                })
        } else {
            false
        };
        match evaluate_v2_write_mode(V2WriteModeInput {
            has_active_v2_key: active.is_some(),
            is_v2,
            server_dag_v2,
            is_full_device,
            deleted,
            has_write_permission,
            has_pending_v1_auth,
        }) {
            V2WriteMode::UseActiveV2Key => return Ok(active),
            V2WriteMode::FailClosedNoV2Key => return Err(Error::NoWorkspace),
            V2WriteMode::RefuseDeleted => return Err(Error::Refused("workspace deleted")),
            V2WriteMode::StayLegacyV1 => return Ok(None),
            V2WriteMode::EligibleToUpgrade => {}
        }
        let Some(legacy) = view.legacy_v1_active() else {
            return Ok(None);
        };
        let v1_epoch = legacy.log().current().epoch();
        let Some(old_wk) = self.workspace_key(workspace, v1_epoch)? else {
            return Ok(None);
        };
        let Some(&old_key_check) = legacy.log().current().epoch_key_check(v1_epoch) else {
            return Ok(None);
        };
        let v1_tip = legacy.log().current().last_hash();
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view_snapshot = view.clone();

        // Collect all active members' current encryption keys. If any member's
        // account log is not yet available locally, defer the upgrade until sync.
        let mut recipients = Vec::new();
        for &member_id in view_snapshot.current_state().members.keys() {
            let Some(member_log) = view_snapshot
                .directory()
                .accounts
                .get(&member_id)
                .or_else(|| self.account_log(&member_id))
            else {
                return Ok(None);
            };
            let Some(enc) = member_log.usable_encryption_key() else {
                return Ok(None);
            };
            recipients.push((member_id, enc.clone()));
        }

        let new_wk = random_key()?;
        let auth_parents = vec![v1_tip];
        let key_parents = vec![old_key_check];
        let new_key_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace,
                auth_parents: auth_parents.clone(),
                key_parents: key_parents.clone(),
                author_certificate: certificate,
            },
            &new_wk,
        );

        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let chain_gen = counters::reserve(
                    transaction,
                    &key_chain_base_v2(workspace, new_key_id),
                    aead::KEY_CHAIN_V2.as_str(),
                    1,
                )?;
                let chained = chain_workspace_key_v2(
                    &new_wk,
                    &WorkspaceKeyChainContextV2 {
                        workspace,
                        new_key_id,
                        parent_key_id: old_key_check,
                    },
                    &old_wk,
                    &certificate,
                    chain_gen,
                )?;
                let entry_content = AuthorizationEntryContentV2 {
                    workspace,
                    parents: auth_parents.clone(),
                    auth_parents,
                    author_account: account,
                    author_account_sequence: account_sequence,
                    author_certificate: certificate,
                    created,
                    operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                        reason: KeyReplacementReasonV2::ProtocolUpgrade,
                        key_id: new_key_id,
                        key_parents,
                        previous_keys: vec![chained],
                        covered_accounts: Vec::new(),
                    }),
                };
                let entry = signed(
                    &device.signing,
                    sig_label::AUTHORIZATION_ENTRY_V2,
                    entry_content,
                )?;
                let entry_hash = authorization_entry_hash_v2(&entry);
                let mut objects = vec![AnyObject::AuthorizationEntryV2(entry).to_object()];
                let signer = SignerV2 {
                    authorization: AuthorizationRefV2 {
                        heads: vec![entry_hash],
                    },
                    account_sequence,
                    certificate,
                };
                for (member_id, enc) in &recipients {
                    let delivery = deliver_workspace_key_v2(
                        WorkspaceKeyContextV2 {
                            workspace,
                            workspace_key_id: new_key_id,
                            recipient_account: *member_id,
                            encryption_generation: enc.generation,
                        },
                        &new_wk,
                        &enc.key,
                        signer.clone(),
                        &device.signing,
                    )?;
                    objects.push(AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object());
                }
                let submission = Submission { objects };
                if let Err((_, rejection)) = view_snapshot.clone().apply(&submission) {
                    return Err(Error::Refused(rejection.reason()));
                }
                transaction.execute(
                    "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
                     VALUES (?1, ?2, ?3, 0)",
                    params![
                        workspace.0.as_slice(),
                        new_key_id.0.as_slice(),
                        new_wk.as_slice()
                    ],
                )?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &submission,
                    created,
                )?;
                Ok(())
            })?;

        Ok(Some((new_key_id, new_wk)))
    }

    /// Returns the active v2 `(resource_key_id, key)` for `resource`, creating
    /// a chained v2 `ResourceKeysV2` batch when:
    /// - a legacy v1 resource is edited for the first time in an upgraded v2
    ///   workspace, OR
    /// - `ResourceKeyDag::needs_new_version` indicates forward-secrecy rotation
    ///   is required (after link revocation, member removal, or device revocation).
    ///
    /// Fails closed if existing active parent keys are not held locally so this
    /// device never forges an unchained root key.
    pub(crate) fn ensure_resource_key_v2(
        &mut self,
        workspace: Id,
        resource: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        created: Timestamp,
    ) -> Result<KeyPairV2, Error> {
        let needs_rotation = self.workspace(&workspace).is_some_and(|view| {
            view.resource_keys_v2(&resource).is_some_and(|dag| {
                dag.needs_new_version(view.dag(), view.current_state(), resource)
            })
        });

        // 1. Check for a locally queued ResourceKeysV2 in outbox for the current `wk_id` first.
        let mut queued_rk = None;
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::ResourceKeysV2(batch)) = object.parse()
                    && batch.batch.tbs.workspace_key_id == wk_id
                {
                    for item in &batch.items {
                        if item.resource == resource {
                            queued_rk = Some(item.key_id);
                        }
                    }
                }
            }
        }
        if let Some(rk_id) = queued_rk
            && let Some(key) = self.load_resource_key_v2(workspace, resource, rk_id)?
        {
            return Ok((rk_id, key));
        }

        // 2. Reuse an active non-poisoned v2 key ONLY if forward-secrecy rotation
        //    is not required.
        if !needs_rotation && let Some(view) = self.workspace(&workspace) {
            for rk_id in view.active_resource_key_ids(&resource) {
                if let Some(key) = self.load_resource_key_v2(workspace, resource, rk_id)? {
                    return Ok((rk_id, key));
                }
            }
        }

        // 3. Mint a fresh v2 resource key chaining ALL active parent keys (v2
        //    and/or legacy v1). Fail closed if any active parent key is missing!
        let (device, signer) = self.content_signer_v2(workspace)?;
        let mut owned_parents: Vec<KeyPairV2> = Vec::new();
        if let Some(view) = self.workspace(&workspace) {
            let active_v2_ids = view.active_resource_key_ids(&resource);
            for &rk_id in &active_v2_ids {
                if view
                    .resource_keys_v2(&resource)
                    .and_then(|dag| dag.node(&rk_id))
                    .is_some_and(|node| node.is_legacy_v1)
                {
                    continue;
                }
                let Some(key) = self.load_resource_key_v2(workspace, resource, rk_id)? else {
                    return Err(Error::NoWorkspace);
                };
                owned_parents.push((rk_id, key));
            }
            if let Some((ver, check)) = view.latest_legacy_resource_key_check(&resource) {
                let legacy_is_active = active_v2_ids.contains(&check);
                if legacy_is_active && !owned_parents.iter().any(|(h, _)| *h == check) {
                    let Some(old_k) = document::resource_key(
                        self.store().connection(),
                        workspace,
                        resource,
                        ver,
                    )?
                    else {
                        return Err(Error::NoWorkspace);
                    };
                    owned_parents.push((check, Zeroizing::new(old_k)));
                }
            }
            // Never forge an empty-parent root for a resource that already has keys.
            if owned_parents.is_empty() && view.resource_keys_v2(&resource).is_some() {
                return Err(Error::NoWorkspace);
            }
        }
        let new_rk = random_key()?;
        let new_rk_id = self
            .store_mut()
            .transaction(|transaction| -> Result<Hash, Error> {
                let wrap_gen = counters::reserve(
                    transaction,
                    &resource_wrap_base_v2(workspace, wk_id),
                    aead::RESOURCE_KEY_V2.as_str(),
                    1,
                )?;
                let parents_vec: Vec<(Hash, &[u8; 32])> =
                    owned_parents.iter().map(|(h, k)| (*h, &**k)).collect();
                let chain_gen = if parents_vec.is_empty() {
                    0
                } else {
                    let mut sorted_parents: Vec<Hash> =
                        parents_vec.iter().map(|(h, _)| *h).collect();
                    sorted_parents.sort();
                    let temp_id = refmd_protocol::federation::resource_key_id(
                        &ResourceKeyIdContext {
                            workspace,
                            resource,
                            workspace_key_id: wk_id,
                            key_parents: sorted_parents,
                            author_certificate: signer.certificate,
                        },
                        &new_rk,
                    );
                    counters::reserve(
                        transaction,
                        &resource_chain_base_v2(workspace, resource, temp_id),
                        aead::RESOURCE_KEY_CHAIN_V2.as_str(),
                        parents_vec.len() as u32,
                    )?
                };
                let item = build_resource_key_item_v2(
                    workspace,
                    resource,
                    wk_id,
                    wk,
                    &new_rk,
                    &parents_vec,
                    &signer.certificate,
                    wrap_gen,
                    chain_gen,
                )?;
                let rk_id = item.key_id;
                let batch = ResourceKeysV2::sign(
                    workspace,
                    wk_id,
                    signer.clone(),
                    vec![item],
                    &device.signing,
                )?;
                transaction.execute(
                    "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
                     VALUES (?1, ?2, ?3, ?4, 0)",
                    params![
                        workspace.0.as_slice(),
                        resource.0.as_slice(),
                        rk_id.0.as_slice(),
                        new_rk.as_slice()
                    ],
                )?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![AnyObject::ResourceKeysV2(batch).to_object()],
                    },
                    created,
                )?;
                Ok(rk_id)
            })?;
        Ok((new_rk_id, new_rk))
    }

    /// Creates a document or folder in a v2 workspace (emits `ResourceKeysV2` + `UpdateBatchV2`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_document_v2(
        &mut self,
        workspace: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        title: &str,
        kind: &str,
        parent: Option<Id>,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let (device, signer) = self.content_signer_v2(workspace)?;
        let resource = Id::random()?;
        let new_rk = random_key()?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let wrap_gen = counters::reserve(
                    transaction,
                    &resource_wrap_base_v2(workspace, wk_id),
                    aead::RESOURCE_KEY_V2.as_str(),
                    1,
                )?;
                let item = build_resource_key_item_v2(
                    workspace,
                    resource,
                    wk_id,
                    wk,
                    &new_rk,
                    &[],
                    &signer.certificate,
                    wrap_gen,
                    0,
                )?;
                let rk_id = item.key_id;
                let keys_batch = ResourceKeysV2::sign(
                    workspace,
                    wk_id,
                    signer.clone(),
                    vec![item],
                    &device.signing,
                )?;

                let mut doc =
                    document::Document::new(crdt_peer(resource, &signer.certificate))?;
                doc.set_title(title)?;
                doc.set_meta("type", kind)?;
                if let Some(parent) = parent {
                    doc.set_meta("parent", parent.0.to_vec())?;
                }
                let updates = doc.take_update()?.expect("initial metadata");
                let sequence =
                    counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
                let mut base = b"update-v2:".to_vec();
                base.extend_from_slice(&workspace.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&rk_id.0);
                let generation =
                    counters::reserve(transaction, &base, aead::UPDATE_BATCH_V2.as_str(), 1)?;
                let header = ContentHeaderV2 {
                    workspace,
                    resource,
                    resource_key_id: rk_id,
                    signer: signer.clone(),
                    sequence,
                };
                let batch =
                    seal_update_batch_v2(header, &updates, &new_rk, &device.signing, generation)?;
                transaction.execute(
                    "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
                     VALUES (?1, ?2, ?3, ?4, 0)",
                    params![
                        workspace.0.as_slice(),
                        resource.0.as_slice(),
                        rk_id.0.as_slice(),
                        new_rk.as_slice()
                    ],
                )?;
                document::save(transaction, workspace, resource, &mut doc)?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![
                            AnyObject::ResourceKeysV2(keys_batch).to_object(),
                            AnyObject::UpdateBatchV2(batch).to_object(),
                        ],
                    },
                    created,
                )?;
                Ok(())
            })?;
        Ok(resource)
    }

    /// Returns an existing active non-poisoned native v2 resource key for
    /// `resource` when it can be reused directly without needing a workspace
    /// key (e.g., for resource-scoped restricted devices or when no rotation is
    /// required).
    pub(crate) fn reusable_resource_key_v2(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Option<KeyPairV2>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        if !view.is_v2() {
            return Ok(None);
        }
        let needs_rotation = view
            .resource_keys_v2(&resource)
            .is_some_and(|dag| dag.needs_new_version(view.dag(), view.current_state(), resource));
        if needs_rotation {
            return Ok(None);
        }
        for rk_id in view.active_resource_key_ids(&resource) {
            if view
                .resource_keys_v2(&resource)
                .and_then(|dag| dag.node(&rk_id))
                .is_some_and(|node| node.is_legacy_v1)
            {
                continue;
            }
            if let Some(key) = self.load_resource_key_v2(workspace, resource, rk_id)? {
                return Ok(Some((rk_id, key)));
            }
        }
        Ok(None)
    }

    /// Commits a pre-extracted CRDT update to a v2 workspace using an explicit
    /// `(rk_id, rk)` pair (allowing resource-scoped restricted devices to edit
    /// without holding a workspace key).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_document_v2_with_key(
        &mut self,
        workspace: Id,
        resource: Id,
        rk_id: Hash,
        rk: &[u8; 32],
        created: Timestamp,
        doc: &mut document::Document,
        updates: &[u8],
    ) -> Result<(), Error> {
        let (device, signer) = self.content_signer_v2(workspace)?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let sequence =
                    counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
                let mut base = b"update-v2:".to_vec();
                base.extend_from_slice(&workspace.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&rk_id.0);
                let generation =
                    counters::reserve(transaction, &base, aead::UPDATE_BATCH_V2.as_str(), 1)?;
                let header = ContentHeaderV2 {
                    workspace,
                    resource,
                    resource_key_id: rk_id,
                    signer: signer.clone(),
                    sequence,
                };
                let batch = seal_update_batch_v2(header, updates, rk, &device.signing, generation)?;
                document::save(transaction, workspace, resource, doc)?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![AnyObject::UpdateBatchV2(batch).to_object()],
                    },
                    created,
                )?;
                Ok(())
            })
    }

    /// Commits a pre-extracted CRDT update to a v2 workspace (lazily upgrading
    /// or rotating the resource key via `ensure_resource_key_v2` only after a
    /// non-empty update is confirmed, then emitting `UpdateBatchV2`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_document_v2_updates(
        &mut self,
        workspace: Id,
        resource: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        created: Timestamp,
        doc: &mut document::Document,
        updates: &[u8],
    ) -> Result<(), Error> {
        let (rk_id, rk) = self.ensure_resource_key_v2(workspace, resource, wk_id, wk, created)?;
        self.commit_document_v2_with_key(workspace, resource, rk_id, &rk, created, doc, updates)
    }

    /// Opens an incoming `WorkspaceKeyDeliveryV2`, verifies ALL `ChainedKey`
    /// entries on the defining `ReplaceWorkspaceKeyV2` (quarantining the key
    /// as poisoned on ANY mismatch), stores valid keys and recovers parent keys
    /// (including legacy v1 epoch keys on `ProtocolUpgrade`).
    pub(crate) fn receive_workspace_key_v2(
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

        // Verify the ENTIRE transitive parent graph in memory BEFORE storing
        // ANY key, propagating taint strictly backwards along `(child, parent)`
        // edges so a poisoned ancestor quarantines its descendants (including
        // `context.workspace_key_id`) without ever poisoning clean sibling
        // branches of a merge key.
        let mut nodes: Vec<KeyPairV2> = vec![(context.workspace_key_id, wk_bytes.clone())];
        let mut node_index: std::collections::BTreeMap<Hash, usize> =
            std::collections::BTreeMap::from([(context.workspace_key_id, 0)]);
        let mut locally_bad: Vec<bool> = vec![false];
        let mut edges: Vec<(usize, usize)> = Vec::new();
        let mut verified_v1: Vec<(u64, Zeroizing<[u8; 32]>)> = Vec::new();
        let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::from([0]);
        while let Some(cur_idx) = queue.pop_front() {
            let (cur_id, cur_key) = (nodes[cur_idx].0, nodes[cur_idx].1.clone());
            let already_poisoned = self.is_workspace_key_v2_poisoned(workspace, cur_id)?;
            let parents_result = if already_poisoned {
                Err(())
            } else {
                self.verify_workspace_key_chains_v2(workspace, cur_id, &cur_key)
            };
            match evaluate_chain_node(already_poisoned, parents_result.is_ok()) {
                ChainStepOutcome::QuarantineDescendants
                | ChainStepOutcome::QuarantineCurrentAndDescendants => {
                    locally_bad[cur_idx] = true;
                }
                ChainStepOutcome::Continue => {
                    let parents = parents_result.expect("verified when continuing");
                    for (parent_id, parent_key, legacy_epoch) in parents {
                        if let Some(epoch) = legacy_epoch {
                            verified_v1.push((epoch, parent_key));
                        } else {
                            let parent_idx = match node_index.get(&parent_id) {
                                Some(&idx) => idx,
                                None => {
                                    let idx = nodes.len();
                                    nodes.push((parent_id, parent_key));
                                    locally_bad.push(false);
                                    node_index.insert(parent_id, idx);
                                    queue.push_back(idx);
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
            for (idx, (id, _)) in nodes.iter().enumerate() {
                if tainted[idx] {
                    self.mark_workspace_key_v2_poisoned(workspace, *id)?;
                }
            }
            return Ok(false);
        }

        let already_had = self
            .load_workspace_key_v2(workspace, context.workspace_key_id)?
            .is_some();
        for (parent_id, parent_key) in nodes {
            self.store_workspace_key_v2(workspace, parent_id, &parent_key)?;
        }
        for (epoch, parent_key) in verified_v1 {
            self.store().connection().execute(
                "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                params![workspace.0.to_vec(), epoch as i64, parent_key.as_slice()],
            )?;
            let _ = self.recover_earlier_epochs(workspace, epoch, &parent_key);
        }
        Ok(!already_had)
    }

    fn is_workspace_key_v2_poisoned(&self, workspace: Id, key_id: Hash) -> Result<bool, Error> {
        let poisoned: Option<i64> =
            rusqlite::OptionalExtension::optional(self.store().connection().query_row(
                "SELECT poisoned FROM workspace_keys_v2 WHERE workspace = ?1 AND key_id = ?2",
                params![workspace.0.as_slice(), key_id.0.as_slice()],
                |row| row.get(0),
            ))?;
        Ok(poisoned == Some(1))
    }

    fn is_resource_key_v2_poisoned(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<bool, Error> {
        let poisoned: Option<i64> =
            rusqlite::OptionalExtension::optional(self.store().connection().query_row(
                "SELECT poisoned FROM resource_keys_v2
                 WHERE workspace = ?1 AND resource = ?2 AND key_id = ?3",
                params![
                    workspace.0.as_slice(),
                    resource.0.as_slice(),
                    key_id.0.as_slice()
                ],
                |row| row.get(0),
            ))?;
        Ok(poisoned == Some(1))
    }

    /// Verifies every `ChainedKey` on the `AuthorizationEntryV2::ReplaceWorkspaceKey`
    /// that defined `key_id`. Returns `Err(())` if ANY chained key fails decryption
    /// or mismatches its committed parent `key_id` (triggering quarantine).
    fn verify_workspace_key_chains_v2(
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
        let Some(entry) = self.find_stored_auth_entry_v2_for_key(workspace, key_id) else {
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

    fn find_stored_auth_entry_v2_for_key(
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
    pub(crate) fn receive_resource_keys_v2(
        &mut self,
        workspace: Id,
        batch: &ResourceKeysV2,
    ) -> Result<Vec<Id>, Error> {
        let wk_id = batch.batch.tbs.workspace_key_id;
        let Some(wk) = self.load_workspace_key_v2(workspace, wk_id)? else {
            return Ok(Vec::new());
        };
        let author_cert = batch.batch.tbs.signer.certificate;
        let mut resources = Vec::new();
        for item in &batch.items {
            let Ok(rk_sym) = item.unwrap_key(workspace, wk_id, &wk, &author_cert) else {
                // Corrupt ciphertext or commitment mismatch under a valid wk:
                // quarantine so the unreadable key cannot shadow honest parents.
                self.mark_resource_key_v2_poisoned(workspace, item.resource, item.key_id)?;
                if let Some(view) = self.workspace_mut(&workspace) {
                    view.mark_resource_key_poisoned(&item.resource, item.key_id);
                }
                continue;
            };
            let mut rk_bytes = Zeroizing::new([0u8; 32]);
            rk_bytes.copy_from_slice(rk_sym.as_slice());

            // Verify the ENTIRE transitive parent graph before storing any key,
            // propagating taint strictly backwards along `(child, parent)` edges
            // so clean sibling branches of a poisoned merge key are never
            // quarantined.
            let mut nodes: Vec<KeyPairV2> = vec![(item.key_id, rk_bytes.clone())];
            let mut node_index: std::collections::BTreeMap<Hash, usize> =
                std::collections::BTreeMap::from([(item.key_id, 0)]);
            let mut locally_bad: Vec<bool> = vec![false];
            let mut edges: Vec<(usize, usize)> = Vec::new();
            let mut verified_v1: Vec<(u64, Zeroizing<[u8; 32]>)> = Vec::new();
            let mut queue: std::collections::VecDeque<(usize, ResourceKeyItemV2, Hash)> =
                std::collections::VecDeque::from([(0, item.clone(), author_cert)]);
            while let Some((cur_idx, cur_item, cur_author)) = queue.pop_front() {
                let cur_key = nodes[cur_idx].1.clone();
                let already_poisoned =
                    self.is_resource_key_v2_poisoned(workspace, item.resource, cur_item.key_id)?;
                let parents_result = if already_poisoned {
                    Err(())
                } else {
                    self.verify_resource_key_chains_v2(workspace, &cur_item, &cur_author, &cur_key)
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
                                verified_v1.push((ver, parent_key));
                            } else {
                                let parent_idx = match node_index.get(&parent_id) {
                                    Some(&idx) => idx,
                                    None => {
                                        let idx = nodes.len();
                                        nodes.push((parent_id, parent_key));
                                        locally_bad.push(false);
                                        node_index.insert(parent_id, idx);
                                        if let Some((parent_item, parent_author)) = self
                                            .find_stored_resource_key_item_v2(
                                                workspace,
                                                item.resource,
                                                parent_id,
                                            )
                                        {
                                            queue.push_back((idx, parent_item, parent_author));
                                        } else if self.is_resource_key_v2_poisoned(
                                            workspace,
                                            item.resource,
                                            parent_id,
                                        )? {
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
                for (idx, (id, _)) in nodes.iter().enumerate() {
                    if tainted[idx] {
                        self.mark_resource_key_v2_poisoned(workspace, item.resource, *id)?;
                        if let Some(view) = self.workspace_mut(&workspace) {
                            view.mark_resource_key_poisoned(&item.resource, *id);
                        }
                    }
                }
                continue;
            }
            for (parent_id, parent_key) in nodes {
                self.store_resource_key_v2(workspace, item.resource, parent_id, &parent_key)?;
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
        Ok(resources)
    }

    fn find_stored_resource_key_item_v2(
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

    fn verify_resource_key_chains_v2(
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

    /// Imports an admitted v2 `UpdateBatchV2` from another sender.
    pub(crate) fn receive_update_batch_v2(
        &mut self,
        workspace: Id,
        batch: &UpdateBatchV2,
    ) -> Result<Read, Error> {
        let header = &batch.tbs.header;
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(Read::NeedsKey);
        };
        if header.signer.certificate == own_certificate {
            return Ok(Read::Unchanged);
        }
        let Some(key) =
            self.load_resource_key_v2(workspace, header.resource, header.resource_key_id)?
        else {
            return Ok(Read::NeedsKey);
        };
        let Some(signing_key) = self
            .workspace(&workspace)
            .and_then(|v| v.signer_public_key_v2(&header.signer))
        else {
            return Ok(Read::NeedsKey);
        };
        let plaintext = open_update_batch_v2(batch, &signing_key, &key)?;
        let peer = crdt_peer(header.resource, &header.signer.certificate);
        let mut doc = self.take_document(workspace, header.resource, &own_certificate)?;
        let imported = doc.import_from(&plaintext, peer);
        self.put_document(
            workspace,
            header.resource,
            doc,
            matches!(imported, Ok(true)),
        )?;
        Ok(if imported? {
            Read::Imported
        } else {
            Read::Unchanged
        })
    }

    /// Imports an admitted v2 `SnapshotV2`.
    pub(crate) fn receive_snapshot_v2(
        &mut self,
        workspace: Id,
        snapshot: &SnapshotV2,
    ) -> Result<Read, Error> {
        let header = &snapshot.tbs.header;
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(Read::NeedsKey);
        };
        if header.signer.certificate == own_certificate {
            return Ok(Read::Unchanged);
        }
        let Some(key) =
            self.load_resource_key_v2(workspace, header.resource, header.resource_key_id)?
        else {
            return Ok(Read::NeedsKey);
        };
        let Some(signing_key) = self
            .workspace(&workspace)
            .and_then(|v| v.signer_public_key_v2(&header.signer))
        else {
            return Ok(Read::NeedsKey);
        };
        let plaintext = open_snapshot_v2(snapshot, &signing_key, &key)?;
        let mut doc = self.take_document(workspace, header.resource, &own_certificate)?;
        let imported = doc.import_state(&plaintext);
        self.put_document(
            workspace,
            header.resource,
            doc,
            matches!(imported, Ok(true)),
        )?;
        Ok(if imported? {
            Read::Imported
        } else {
            Read::Unchanged
        })
    }

    /// High-availability key distribution for v2 workspaces: if any active
    /// member lacks a `WorkspaceKeyDeliveryV2` for the current active key and
    /// this full device holds the key, queues deliveries for them.
    pub fn deliver_missing_workspace_keys_v2(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<usize, Error> {
        if !self.is_full_device()? {
            return Ok(0);
        }
        let Some((wk_id, wk)) = self.active_workspace_key_v2(workspace)? else {
            return Ok(0);
        };
        let Some(view) = self.workspace(&workspace) else {
            return Ok(0);
        };
        if !view.is_v2() || view.current_state().deleted {
            return Ok(0);
        }
        // Scan already-accepted deliveries for `wk_id` to find who already has it.
        let mut delivered: BTreeSet<(Id, u32)> = BTreeSet::new();
        {
            let mut stmt = self.store().connection().prepare(
                "SELECT object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 AND status = ?3",
            )?;
            let rows = stmt.query_map(
                params![
                    workspace.0.to_vec(),
                    ObjectType::WorkspaceKeyDeliveryV2.value() as i64,
                    Status::Accepted as i64
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows.flatten() {
                if let Ok(AnyObject::WorkspaceKeyDeliveryV2(d)) =
                    decode::<Object>(&row).and_then(|o| o.parse())
                    && d.tbs.context.workspace_key_id == wk_id
                {
                    delivered.insert((
                        d.tbs.context.recipient_account,
                        d.tbs.context.encryption_generation,
                    ));
                }
            }
        }
        // Also deduplicate against pending deliveries already queued in outbox.
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::WorkspaceKeyDeliveryV2(d)) = object.parse()
                    && d.tbs.context.workspace_key_id == wk_id
                {
                    delivered.insert((
                        d.tbs.context.recipient_account,
                        d.tbs.context.encryption_generation,
                    ));
                }
            }
        }

        let mut missing = Vec::new();
        for &member_id in view.current_state().members.keys() {
            if let Some(member_log) = view
                .directory()
                .accounts
                .get(&member_id)
                .or_else(|| self.account_log(&member_id))
                && let Some(enc) = member_log.usable_encryption_key()
                && !delivered.contains(&(member_id, enc.generation))
            {
                missing.push((member_id, enc.clone()));
            }
        }
        if missing.is_empty() {
            return Ok(0);
        }

        let (device, signer) = self.content_signer_v2(workspace)?;
        let mut objects = Vec::with_capacity(missing.len());
        for (member_id, enc) in &missing {
            let delivery = deliver_workspace_key_v2(
                WorkspaceKeyContextV2 {
                    workspace,
                    workspace_key_id: wk_id,
                    recipient_account: *member_id,
                    encryption_generation: enc.generation,
                },
                &wk,
                &enc.key,
                signer.clone(),
                &device.signing,
            )?;
            objects.push(AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object());
        }
        let count = objects.len();
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        Ok(count)
    }

    /// Seals a v2 `SnapshotV2` for `resource` when the workspace is in v2 mode.
    pub(crate) fn queue_snapshot_v2(
        &mut self,
        workspace: Id,
        resource: Id,
        covers: Vec<Coverage>,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        if !view.is_v2() {
            return Ok(false);
        }
        let Some(rk_id) = view.active_resource_key_ids(&resource).into_iter().next() else {
            return Ok(false);
        };
        let Some(rk) = self.load_resource_key_v2(workspace, resource, rk_id)? else {
            return Ok(false);
        };
        let (device, signer) = self.content_signer_v2(workspace)?;
        let doc = document::load(
            self.store().connection(),
            workspace,
            resource,
            &signer.certificate,
        )?;
        let state = doc.snapshot()?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let sequence =
                    counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
                let mut base = b"snapshot-v2:".to_vec();
                base.extend_from_slice(&workspace.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&rk_id.0);
                let generation =
                    counters::reserve(transaction, &base, aead::SNAPSHOT_V2.as_str(), 1)?;
                let header = ContentHeaderV2 {
                    workspace,
                    resource,
                    resource_key_id: rk_id,
                    signer: signer.clone(),
                    sequence,
                };
                let snap =
                    seal_snapshot_v2(header, covers, &state, &rk, &device.signing, generation)?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![AnyObject::SnapshotV2(snap).to_object()],
                    },
                    created,
                )?;
                Ok(())
            })?;
        Ok(true)
    }

    /// Seals a v2 presence message (`PresenceMessageV2`) for a resource in a v2
    /// workspace.
    pub(crate) fn seal_presence_v2_bytes(
        &self,
        workspace: Id,
        resource: Id,
        rk_id: Hash,
        rk: &[u8; 32],
        certificate: &Hash,
        payload: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let mut base = b"presence-v2:".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&rk_id.0);
        let generation = counters::reserve(
            self.store().connection(),
            &base,
            aead::PRESENCE_V2.as_str(),
            1,
        )?;
        let msg = seal_presence_v2(
            PresenceContextV2 {
                workspace,
                resource,
                resource_key_id: rk_id,
            },
            payload,
            rk,
            certificate,
            generation,
        )?;
        Ok(encode(&msg))
    }

    /// Attempts to open a `PresenceMessageV2` frame using `resource_keys_v2`.
    pub(crate) fn try_open_presence_v2(
        &self,
        workspace: Id,
        resource: Id,
        bytes: &[u8],
    ) -> Result<Option<(Hash, Vec<u8>)>, Error> {
        let Ok(msg) = decode::<PresenceMessageV2>(bytes) else {
            return Ok(None);
        };
        if msg.context.workspace != workspace || msg.context.resource != resource {
            return Ok(None);
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        if !view
            .active_resource_key_ids(&resource)
            .contains(&msg.context.resource_key_id)
        {
            return Ok(None);
        }
        let Some(rk) =
            self.load_resource_key_v2(workspace, resource, msg.context.resource_key_id)?
        else {
            return Ok(None);
        };
        let plaintext = open_presence_v2(&msg, &rk)?;
        Ok(Some((
            msg.ciphertext.sender_certificate,
            plaintext.to_vec(),
        )))
    }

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
            crate::members::Intent::ChangeRole { role }
            | crate::members::Intent::DefineRole { role } => {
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

/// Suppresses unused import warnings for shared re-exports used across v1/v2 callers.
#[allow(dead_code)]
fn _keep_types(_: Option<(Permission, RoleDefinition, WorkspaceSettings)>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::KIND_MARKDOWN;
    use crate::members::Intent;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    fn fresh_engine() -> Engine {
        let key = DatabaseKey::generate().unwrap();
        Engine::open(Store::open_in_memory(&key).unwrap()).unwrap()
    }

    fn sync_account(server: &mut LocalServer, engine: &mut Engine, other: &mut Engine) {
        let account = other.account().unwrap().unwrap();
        for record in server.account_records(account) {
            engine.add_account_record(account, &record).unwrap();
        }
    }

    #[test]
    fn server_info_parses_dag_v2_capability_and_client_advertises_it() {
        assert!(crate::channel_wire::CLIENT_CAPABILITIES.contains(&"dag_v2"));
        let read_only = serde_json::json!({
            "capabilities": ["dag_v2_read"],
            "federation_enabled": false,
            "server_name": "app.refmd.io"
        });
        let info = crate::channel_wire::parse_server_info(&read_only);
        assert!(!info.dag_v2);
        assert!(!info.federation_enabled);
        assert_eq!(info.server_name.as_deref(), Some("app.refmd.io"));

        let writable = serde_json::json!({
            "capabilities": ["dag_v2", "dag_v2_read"],
            "federation_enabled": true,
            "server_name": "app.refmd.io"
        });
        let info = crate::channel_wire::parse_server_info(&writable);
        assert!(info.dag_v2);
        assert!(info.federation_enabled);
    }

    #[test]
    fn native_v2_workspace_lifecycle_collaboration_presence_and_removal() {
        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let mut bob = fresh_engine();

        alice.create_account(1).unwrap();
        bob.create_account(1).unwrap();
        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        sync_account(&mut server, &mut alice, &mut bob);
        sync_account(&mut server, &mut bob, &mut alice);

        let workspace = alice.create_workspace("Notes V2", 2).unwrap();
        server.sync(&mut alice).unwrap();

        let view = alice.workspace(&workspace).unwrap();
        assert!(
            view.is_v2(),
            "workspace created with server_dag_v2 must be v2"
        );
        assert_eq!(alice.workspace_name(workspace).as_deref(), Some("Notes V2"));

        let roles = alice.roles(workspace).unwrap();
        let editor = roles
            .iter()
            .find(|(_, name, _)| name == "Editor")
            .expect("default Editor role")
            .0;

        let doc = alice
            .create_document(workspace, "Spec", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, doc, "Hello v2 DAG", 4)
            .unwrap();
        server.sync(&mut alice).unwrap();

        // Add Bob and verify full v2 collaboration + presence v2.
        let bob_id = bob.account().unwrap().unwrap();
        let bob_log = alice.account_log(&bob_id).unwrap().clone();
        alice.add_member(workspace, &bob_log, editor, 5).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut bob).unwrap();

        assert!(bob.workspace(&workspace).unwrap().is_v2());
        assert_eq!(bob.workspace_name(workspace).as_deref(), Some("Notes V2"));
        assert_eq!(bob.document_text(workspace, doc).unwrap(), "Hello v2 DAG");

        // Presence v2 round-trip.
        let mut gens = crate::presence::Generations::default();
        let frame = alice
            .seal_presence(workspace, doc, 0, 5, 100, &mut gens)
            .unwrap();
        let peer = bob.open_presence(workspace, doc, &frame).unwrap();
        assert_eq!(peer.anchor, 0);
        assert_eq!(peer.head, 5);

        // Bob edits, Alice receives.
        bob.set_document_text(workspace, doc, "Hello v2 DAG from Bob", 6)
            .unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(
            alice.document_text(workspace, doc).unwrap(),
            "Hello v2 DAG from Bob"
        );

        // Alice removes Bob; keys rotate and Bob forgets the workspace.
        alice
            .change_members(workspace, Intent::RemoveMember { account: bob_id }, 7)
            .unwrap();
        server.sync(&mut alice).unwrap();
        alice
            .set_document_text(workspace, doc, "Post-removal secret", 8)
            .unwrap();
        server.sync(&mut alice).unwrap();
        let changes = server.sync(&mut bob).unwrap();
        assert!(changes.removed.contains(&workspace));
        assert!(bob.workspace(&workspace).is_none());
    }

    #[test]
    fn v1_workspace_upgrades_automatically_on_first_write_and_new_member_recovers_history() {
        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let mut bob = fresh_engine();

        alice.create_account(1).unwrap();
        bob.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        sync_account(&mut server, &mut alice, &mut bob);
        sync_account(&mut server, &mut bob, &mut alice);

        // Start in legacy v1 mode (server_dag_v2 = false).
        assert!(!alice.server_dag_v2());
        let workspace = alice.create_workspace("Legacy WS", 2).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(!alice.workspace(&workspace).unwrap().is_v2());

        let doc = alice
            .create_document(workspace, "Legacy Doc", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, doc, "v1 content", 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert!(!alice.workspace(&workspace).unwrap().is_v2());

        // Server enables dag_v2 writes: Alice's next edit automatically triggers
        // one-way ReplaceWorkspaceKeyV2(ProtocolUpgrade) + lazy ResourceKeysV2!
        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();

        alice
            .set_document_text(workspace, doc, "v1 content -> upgraded to v2", 5)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert!(
            alice.workspace(&workspace).unwrap().is_v2(),
            "first write after server advertises dag_v2 must upgrade workspace"
        );
        assert_eq!(
            alice.workspace_name(workspace).as_deref(),
            Some("Legacy WS")
        );

        // Add Bob AFTER upgrade: Bob receives ONLY the v2 workspace key delivery
        // and must recover the legacy v1 workspace & resource keys via ChainedKey!
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let bob_id = bob.account().unwrap().unwrap();
        let bob_log = alice.account_log(&bob_id).unwrap().clone();
        alice.add_member(workspace, &bob_log, editor, 6).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut bob).unwrap();

        assert!(bob.workspace(&workspace).unwrap().is_v2());
        assert_eq!(bob.workspace_name(workspace).as_deref(), Some("Legacy WS"));
        assert_eq!(
            bob.document_text(workspace, doc).unwrap(),
            "v1 content -> upgraded to v2"
        );

        // Bob can now create a new v2 document and Alice reads it.
        let doc2 = bob
            .create_document(workspace, "Post-Upgrade Doc", KIND_MARKDOWN, None, 7)
            .unwrap();
        bob.set_document_text(workspace, doc2, "Native v2 note", 8)
            .unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(
            alice.document_text(workspace, doc2).unwrap(),
            "Native v2 note"
        );
    }

    #[test]
    fn high_availability_key_delivery_supplies_key_after_accept_invite() {
        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let mut bob = fresh_engine();

        alice.create_account(1).unwrap();
        bob.create_account(1).unwrap();
        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        sync_account(&mut server, &mut alice, &mut bob);
        sync_account(&mut server, &mut bob, &mut alice);

        let workspace = alice.create_workspace("Federated Team", 2).unwrap();
        server.sync(&mut alice).unwrap();

        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let bob_id = bob.account().unwrap().unwrap();
        let bob_log = alice.account_log(&bob_id).unwrap().clone();

        // Stage 1: Alice signs off-DAG FederatedInvite.
        let auth_ref = alice.workspace(&workspace).unwrap().dag().current_heads();
        let invite = alice
            .create_federated_invite(
                workspace,
                bob_id,
                &bob_log,
                None,
                editor,
                "Federated Team",
                auth_ref.clone(),
                1_000_000,
                3,
            )
            .unwrap();
        // Stage 2: Bob accepts the invite (no WorkspaceKeyDeliveryV2 yet!).
        let accept_entry = bob
            .accept_federated_invite_entry(&invite, auth_ref.heads.clone(), auth_ref.heads, 4)
            .unwrap();
        let accept_sub = Submission {
            objects: vec![AnyObject::AuthorizationEntryV2(accept_entry).to_object()],
        };
        assert!(server.submit(Scope::Workspace(workspace), &accept_sub));

        // Alice syncs, learns Bob joined via AcceptInvite, runs maintenance ->
        // high-availability deliver_missing_workspace_keys_v2 queues key delivery.
        server.sync(&mut alice).unwrap();
        alice.maintain_workspace(workspace, 5).unwrap();
        server.sync(&mut alice).unwrap();

        // Bob syncs and can now decrypt the workspace name.
        server.sync(&mut bob).unwrap();
        server.sync(&mut bob).unwrap();
        assert_eq!(
            bob.workspace_name(workspace).as_deref(),
            Some("Federated Team")
        );
    }

    #[test]
    fn poisoned_chained_key_is_quarantined_and_multi_hop_chain_recovers_root_key() {
        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let mut bob = fresh_engine();

        alice.create_account(1).unwrap();
        bob.create_account(1).unwrap();
        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        sync_account(&mut server, &mut alice, &mut bob);
        sync_account(&mut server, &mut bob, &mut alice);

        let workspace = alice.create_workspace("Multi-Hop V2", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let wk0_id = *alice
            .workspace(&workspace)
            .unwrap()
            .current_state()
            .active_workspace_keys
            .iter()
            .next()
            .unwrap();

        // Two manual rotations: wk0 -> wk1 -> wk2.
        alice
            .change_members(
                workspace,
                Intent::ReplaceKeys {
                    reason: refmd_protocol::authorization::KeyReplacementReason::Manual,
                },
                3,
            )
            .unwrap();
        server.sync(&mut alice).unwrap();
        alice
            .change_members(
                workspace,
                Intent::ReplaceKeys {
                    reason: refmd_protocol::authorization::KeyReplacementReason::Manual,
                },
                4,
            )
            .unwrap();
        server.sync(&mut alice).unwrap();

        // Now add Bob at wk2; Bob must transitively recover wk1 AND wk0 to decrypt
        // the workspace name (which was encrypted under wk0!).
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let bob_id = bob.account().unwrap().unwrap();
        let bob_log = alice.account_log(&bob_id).unwrap().clone();
        alice.add_member(workspace, &bob_log, editor, 5).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut bob).unwrap();

        assert!(
            bob.load_workspace_key_v2(workspace, wk0_id)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            bob.workspace_name(workspace).as_deref(),
            Some("Multi-Hop V2")
        );

        // Now craft a ReplaceWorkspaceKeyV2 with a tampered ChainedKey (wrong parent key bytes)
        // and verify Bob quarantines the poisoned key instead of trusting it!
        let (device, cert, alice_id, alog) = alice.identity().unwrap();
        let alog_seq = alog.sequence();
        let view = alice.workspace(&workspace).unwrap().clone();
        let parents = view.dag().current_heads().heads;
        let wk2_id = *view
            .current_state()
            .active_workspace_keys
            .iter()
            .next()
            .unwrap();
        let bad_wk = random_key().unwrap();
        let bad_key_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace,
                auth_parents: parents.clone(),
                key_parents: vec![wk2_id],
                author_certificate: cert,
            },
            &bad_wk,
        );
        // Encrypt garbage [0xAA; 32] instead of real wk2!
        let poisoned_chain = chain_workspace_key_v2(
            &bad_wk,
            &WorkspaceKeyChainContextV2 {
                workspace,
                new_key_id: bad_key_id,
                parent_key_id: wk2_id,
            },
            &[0xAA; 32],
            &cert,
            99,
        )
        .unwrap();
        let bad_entry: AuthorizationEntryV2 = signed(
            &device.signing,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: parents.clone(),
                auth_parents: parents,
                created: 10,
                author_account: alice_id,
                author_certificate: cert,
                author_account_sequence: alog_seq,
                operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::Manual,
                    key_id: bad_key_id,
                    key_parents: vec![wk2_id],
                    covered_accounts: Vec::new(),
                    previous_keys: vec![poisoned_chain],
                }),
            },
        )
        .unwrap();
        let bad_h = authorization_entry_hash_v2(&bad_entry);
        let bob_enc = bob_log.usable_encryption_key().unwrap();
        let bad_delivery = deliver_workspace_key_v2(
            WorkspaceKeyContextV2 {
                workspace,
                workspace_key_id: bad_key_id,
                recipient_account: bob_id,
                encryption_generation: bob_enc.generation,
            },
            &bad_wk,
            &bob_enc.key,
            SignerV2 {
                certificate: cert,
                account_sequence: alog_seq,
                authorization: AuthorizationRefV2 { heads: vec![bad_h] },
            },
            &device.signing,
        )
        .unwrap();
        assert!(server.submit(
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![
                    AnyObject::AuthorizationEntryV2(bad_entry).to_object(),
                    AnyObject::WorkspaceKeyDeliveryV2(bad_delivery).to_object(),
                ],
            },
        ));
        server.sync(&mut bob).unwrap();
        // Poisoned key MUST be quarantined (load_workspace_key_v2 returns None)!
        assert!(
            bob.load_workspace_key_v2(workspace, bad_key_id)
                .unwrap()
                .is_none(),
            "poisoned workspace key must be quarantined and never returned as usable"
        );

        // 2-hop transitive quarantine test: craft wk_child validly chaining to
        // poisoned `bad_key_id`, deliver ONLY `wk_child` to a fresh member (Carol)
        // who hasn't seen `bad_delivery`, and verify Carol quarantines BOTH!
        let mut carol = fresh_engine();
        carol.create_account(1).unwrap();
        carol.set_server_dag_v2(true).unwrap();
        server.sync(&mut carol).unwrap();
        sync_account(&mut server, &mut alice, &mut carol);
        sync_account(&mut server, &mut carol, &mut alice);
        let carol_id = carol.account().unwrap().unwrap();
        let carol_log = alice.account_log(&carol_id).unwrap().clone();
        let carol_enc = carol_log.usable_encryption_key().unwrap();

        let child_wk = random_key().unwrap();
        let child_key_id = workspace_key_id(
            &WorkspaceKeyIdContext {
                workspace,
                auth_parents: vec![bad_h],
                key_parents: vec![bad_key_id],
                author_certificate: cert,
            },
            &child_wk,
        );
        let valid_chain_to_bad = chain_workspace_key_v2(
            &child_wk,
            &WorkspaceKeyChainContextV2 {
                workspace,
                new_key_id: child_key_id,
                parent_key_id: bad_key_id,
            },
            &bad_wk,
            &cert,
            100,
        )
        .unwrap();
        let add_carol: AuthorizationEntryV2 = signed(
            &device.signing,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: vec![bad_h],
                auth_parents: vec![bad_h],
                created: 11,
                author_account: alice_id,
                author_certificate: cert,
                author_account_sequence: alog_seq,
                operation: OperationV2::AddMember(refmd_protocol::federation::AddMemberV2 {
                    account: carol_id,
                    identity_fingerprint: carol_log.fingerprint(),
                    role: editor,
                    home_server: None,
                    address: None,
                }),
            },
        )
        .unwrap();
        let add_carol_h = authorization_entry_hash_v2(&add_carol);
        let child_entry: AuthorizationEntryV2 = signed(
            &device.signing,
            sig_label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: vec![add_carol_h],
                auth_parents: vec![bad_h],
                created: 12,
                author_account: alice_id,
                author_certificate: cert,
                author_account_sequence: alog_seq,
                operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                    reason: KeyReplacementReasonV2::Manual,
                    key_id: child_key_id,
                    key_parents: vec![bad_key_id],
                    covered_accounts: Vec::new(),
                    previous_keys: vec![valid_chain_to_bad],
                }),
            },
        )
        .unwrap();
        let child_h = authorization_entry_hash_v2(&child_entry);
        let child_delivery = deliver_workspace_key_v2(
            WorkspaceKeyContextV2 {
                workspace,
                workspace_key_id: child_key_id,
                recipient_account: carol_id,
                encryption_generation: carol_enc.generation,
            },
            &child_wk,
            &carol_enc.key,
            SignerV2 {
                certificate: cert,
                account_sequence: alog_seq,
                authorization: AuthorizationRefV2 {
                    heads: vec![child_h],
                },
            },
            &device.signing,
        )
        .unwrap();
        assert!(server.submit(
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![
                    AnyObject::AuthorizationEntryV2(add_carol).to_object(),
                    AnyObject::AuthorizationEntryV2(child_entry).to_object(),
                    AnyObject::WorkspaceKeyDeliveryV2(child_delivery).to_object(),
                ],
            },
        ));
        server.sync(&mut carol).unwrap();
        assert!(
            carol
                .load_workspace_key_v2(workspace, child_key_id)
                .unwrap()
                .is_none(),
            "2-hop descendant of poisoned key must be quarantined"
        );
        assert!(
            carol
                .load_workspace_key_v2(workspace, bad_key_id)
                .unwrap()
                .is_none(),
            "poisoned parent recovered via 2-hop chain must also be quarantined"
        );
    }

    #[test]
    fn noop_edit_and_viewer_do_not_trigger_v1_to_v2_upgrade() {
        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let mut viewer = fresh_engine();

        alice.create_account(1).unwrap();
        viewer.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut viewer).unwrap();
        sync_account(&mut server, &mut alice, &mut viewer);
        sync_account(&mut server, &mut viewer, &mut alice);

        let workspace = alice.create_workspace("Noop Check", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let viewer_role = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Viewer")
            .unwrap()
            .0;
        let viewer_id = viewer.account().unwrap().unwrap();
        let viewer_log = alice.account_log(&viewer_id).unwrap().clone();
        alice
            .add_member(workspace, &viewer_log, viewer_role, 3)
            .unwrap();
        let doc = alice
            .create_document(workspace, "Doc", KIND_MARKDOWN, None, 4)
            .unwrap();
        alice.set_document_text(workspace, doc, "same", 5).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut viewer).unwrap();
        server.sync(&mut viewer).unwrap();

        alice.set_server_dag_v2(true).unwrap();
        viewer.set_server_dag_v2(true).unwrap();

        // No-op edit by owner must NOT trigger ProtocolUpgrade!
        alice.set_document_text(workspace, doc, "same", 6).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(!alice.workspace(&workspace).unwrap().is_v2());

        // Viewer attempting upgrade must NOT trigger ProtocolUpgrade!
        assert!(viewer.ensure_workspace_v2(workspace, 7).unwrap().is_none());
        server.sync(&mut viewer).unwrap();
        assert!(!viewer.workspace(&workspace).unwrap().is_v2());
    }

    #[test]
    fn v2_workspace_signs_and_verifies_server_requests_and_invitations() {
        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        alice.set_server_dag_v2(true).unwrap();
        let alice_account = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();

        let workspace = alice.create_workspace("Signed Ops", 2).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.workspace(&workspace).unwrap().is_v2());

        let doc = alice
            .create_document(workspace, "Note", KIND_MARKDOWN, None, 3)
            .unwrap();
        server.sync(&mut alice).unwrap();

        let now = 10_000;
        let trash_req = alice
            .sign_server_request(
                workspace,
                doc,
                refmd_protocol::sync::ServerOperation::Trash,
                None,
                now,
            )
            .unwrap();
        let accepted_account = alice
            .workspace(&workspace)
            .unwrap()
            .accept_server_request(&trash_req, now)
            .unwrap();
        assert_eq!(accepted_account, alice_account);

        let pub_hash = refmd_protocol::wire::Hash([0xAB; 48]);
        let publish_req = alice
            .sign_server_request(
                workspace,
                doc,
                refmd_protocol::sync::ServerOperation::Publish,
                Some(pub_hash),
                now,
            )
            .unwrap();
        assert_eq!(
            alice
                .workspace(&workspace)
                .unwrap()
                .accept_server_request(&publish_req, now)
                .unwrap(),
            alice_account
        );

        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let invite = alice
            .sign_invitation(workspace, "Bob@Example.com", editor, now)
            .unwrap();
        let grant = alice
            .workspace(&workspace)
            .unwrap()
            .accept_invitation(&invite, "bob@example.com", now)
            .unwrap();
        assert_eq!(grant.inviter, alice_account);
        assert_eq!(grant.role, editor);

        // Also verify an upgraded v1 -> v2 workspace across ProtocolUpgrade.
        alice.set_server_dag_v2(false).unwrap();
        let legacy_ws = alice.create_workspace("Upgraded Ops", 20).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(!alice.workspace(&legacy_ws).unwrap().is_v2());
        let legacy_doc = alice
            .create_document(legacy_ws, "Before Upgrade", KIND_MARKDOWN, None, 21)
            .unwrap();
        server.sync(&mut alice).unwrap();

        alice.set_server_dag_v2(true).unwrap();
        alice
            .set_document_text(legacy_ws, legacy_doc, "after upgrade", 22)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.workspace(&legacy_ws).unwrap().is_v2());

        let upgraded_trash = alice
            .sign_server_request(
                legacy_ws,
                legacy_doc,
                refmd_protocol::sync::ServerOperation::Trash,
                None,
                now,
            )
            .unwrap();
        assert_eq!(
            alice
                .workspace(&legacy_ws)
                .unwrap()
                .accept_server_request(&upgraded_trash, now)
                .unwrap(),
            alice_account
        );
        let upgraded_editor = alice
            .roles(legacy_ws)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let upgraded_invite = alice
            .sign_invitation(legacy_ws, "carol@example.com", upgraded_editor, now)
            .unwrap();
        let upgraded_grant = alice
            .workspace(&legacy_ws)
            .unwrap()
            .accept_invitation(&upgraded_invite, "carol@example.com", now)
            .unwrap();
        assert_eq!(upgraded_grant.inviter, alice_account);
        assert_eq!(upgraded_grant.role, upgraded_editor);
    }

    fn join_guest(
        server: &mut LocalServer,
        member: &Engine,
        workspace: Id,
        link: Id,
    ) -> crate::guest::GuestEngine {
        use refmd_protocol::keys::{GuestCertificate, ShareLinkUrl};
        let url = member
            .share_link_url(workspace, link, "refmd.example")
            .unwrap()
            .unwrap();
        let parsed = ShareLinkUrl::parse(&url).unwrap();
        let secret = crate::guest::LinkSecret::new(parsed.workspace, parsed.link, *parsed.secret);
        let state = member.workspace(&workspace).unwrap().current_state();
        let shared = &state.links[&link];
        let guest = crate::guest::GuestEngine::create(
            Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap(),
            &secret,
            shared.level,
            shared.expires,
        )
        .unwrap();
        let certificate: GuestCertificate = decode(&guest.certificate_bytes()).unwrap();
        assert!(server.submit(
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![AnyObject::GuestCertificate(certificate).to_object()],
            },
        ));
        guest
    }

    fn catch_up_guest(server: &LocalServer, guest: &mut crate::guest::GuestEngine) {
        let batch = server.guest_batch(
            guest.workspace(),
            guest.link(),
            guest.certificate_hash(),
            guest.cursor().unwrap(),
        );
        guest.ingest(&batch).unwrap();
        for _ in 0..4 {
            let mut accounts = guest.missing_accounts().unwrap();
            accounts.extend(
                guest
                    .principal_record_counts()
                    .into_iter()
                    .map(|(id, _)| id),
            );
            for account in accounts {
                for record in server.account_records(account) {
                    guest.add_account_record(&record).unwrap();
                }
            }
            guest.retry_pending().unwrap();
        }
    }

    fn flush_guest(server: &mut LocalServer, guest: &crate::guest::GuestEngine) {
        let scope = Scope::Workspace(guest.workspace());
        for item in outbox::pending(guest.store().connection(), scope).unwrap() {
            assert!(server.submit(scope, &item.submission), "the server refused");
            outbox::remove(guest.store().connection(), item.id).unwrap();
        }
    }

    #[test]
    fn native_v2_attachments_comments_notifications_names_audit_links_and_guests() {
        use crate::document::KIND_FOLDER;
        use crate::links::LinkOptions;
        use refmd_protocol::authorization::ShareLevel;

        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let mut bob = fresh_engine();
        let alice_id = alice.create_account(1).unwrap().account;
        let bob_id = bob.create_account(1).unwrap().account;
        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let workspace = alice.create_workspace("V2 Full", 2).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.workspace(&workspace).unwrap().is_v2());

        // Member addition with attested email + MemberProfileV2 display names.
        for rec in server.account_records(bob_id) {
            alice.add_account_record(bob_id, &rec).unwrap();
        }
        alice
            .remember_member_email(bob_id, "bob@example.com")
            .unwrap();
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        alice
            .change_members(
                workspace,
                crate::members::Intent::AddMember {
                    account: bob_id,
                    role: editor,
                },
                3,
            )
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        // Verify missing_accounts picks up AuthorizationEntryV2 author.
        assert_eq!(
            alice.attested_address(bob_id).map(|a| a.address),
            Some("bob@example.com".to_owned())
        );

        bob.set_display_name("Bob Builder", 4).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.person_name(bob_id).as_deref(), Some("Bob Builder"));

        // Audit key setup on native v2.
        assert!(alice.maintain_audit(workspace, 5).unwrap());
        server.sync(&mut alice).unwrap();

        // Create folder & document inside v2 workspace.
        let folder = alice
            .create_document(workspace, "Shared", KIND_FOLDER, None, 6)
            .unwrap();
        let doc = alice
            .create_document(workspace, "Spec", KIND_MARKDOWN, Some(folder), 7)
            .unwrap();
        alice
            .set_document_text(workspace, doc, "Hello v2", 8)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        assert_eq!(bob.document_text(workspace, doc).unwrap(), "Hello v2");

        // Attachments (v2): Alice uploads, Bob downloads & decrypts.
        let payload = b"encrypted attachment bytes for v2";
        let attachment = alice.add_attachment(workspace, doc, payload, 9).unwrap();
        let pending = alice.pending_chunks().unwrap();
        assert_eq!(pending.len(), 1);
        let chunk_bytes = pending[0].bytes.clone();
        alice.chunk_uploaded(workspace, attachment, 0, 10).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        assert_eq!(bob.missing_chunks(workspace, attachment).unwrap(), vec![0]);
        bob.store_downloaded_chunk(workspace, attachment, 0, &chunk_bytes, 11)
            .unwrap();
        assert_eq!(
            bob.attachment_data(workspace, attachment)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(payload.as_slice())
        );

        // Comments & Notifications (v2): Alice mentions Bob, Bob replies, Alice resolves.
        let c1 = alice
            .post_comment(
                workspace,
                doc,
                None,
                Some(0..5),
                "Hey @bob@example.com look",
                12,
            )
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        let bob_threads = bob.comments(workspace, doc).unwrap();
        assert_eq!(bob_threads.len(), 1);
        assert_eq!(bob_threads[0].comments[0].text, "Hey @bob@example.com look");
        let bob_notifs = bob.notifications().unwrap();
        assert!(
            bob_notifs
                .iter()
                .any(|n| n.account == Some(alice_id) && n.comment == Some(c1))
        );

        let c2 = bob
            .post_comment(workspace, doc, Some(c1), None, "Looks great!", 13)
            .unwrap();
        bob.edit_comment(workspace, doc, c2, "Looks awesome!", 14)
            .unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut alice).unwrap();
        alice.resolve_thread(workspace, doc, c1, true, 15).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        let threads = alice.comments(workspace, doc).unwrap();
        assert!(threads[0].resolved);
        assert_eq!(threads[0].comments.len(), 2);
        assert_eq!(threads[0].comments[1].text, "Looks awesome!");

        // Audit log (v2): contains AuthorizationEntryV2 + encrypted AuditEntryV2 items.
        let audit = alice.audit_log(workspace).unwrap();
        assert!(
            audit
                .items
                .iter()
                .any(|item| matches!(item.action, crate::audit::AuditAction::Resource(ref op) if *op == refmd_protocol::content::AuditOperation::Create))
        );
        assert!(
            audit
                .items
                .iter()
                .any(|item| matches!(item.action, crate::audit::AuditAction::AddedMember { account, .. } if account == bob_id))
        );

        // Share link & Guest Engine (v2): create link with invitee name, join guest,
        // read, edit, comment, attach, set display name, exchange presence, wrap new doc, revoke!
        let link = alice
            .create_share_link_with(
                workspace,
                folder,
                ShareLevel::Edit,
                LinkOptions {
                    invitee_name: Some("Guest Ada".to_owned()),
                    ..LinkOptions::default()
                },
                16,
            )
            .unwrap();
        server.sync(&mut alice).unwrap();
        let links = alice.share_links(workspace).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].invitee_name.as_deref(), Some("Guest Ada"));

        let mut guest = join_guest(&mut server, &alice, workspace, link);
        catch_up_guest(&server, &mut guest);
        assert!(guest.anchored());
        assert_eq!(guest.shared_resource(), Some(folder));
        assert_eq!(guest.document_text(doc).unwrap(), "Hello v2");

        // Guest edits doc, sets display name, posts comment, adds attachment.
        assert!(
            guest
                .set_document_text(doc, "Hello v2 from Ada", 17)
                .unwrap()
        );
        guest.set_display_name("Ada", 18).unwrap();
        let guest_comment = guest
            .post_comment(doc, Some(c1), None, "Guest reply", 19)
            .unwrap();
        let guest_att = guest.add_attachment(doc, b"guest bytes", 20).unwrap();
        let guest_chunks = guest.pending_chunks().unwrap();
        assert_eq!(guest_chunks.len(), 1);
        let guest_chunk_bytes = guest_chunks[0].bytes.clone();
        guest.chunk_uploaded(guest_att, 0, 21).unwrap();
        flush_guest(&mut server, &guest);
        server.sync(&mut alice).unwrap();
        catch_up_guest(&server, &mut guest);

        assert_eq!(
            alice.document_text(workspace, doc).unwrap(),
            "Hello v2 from Ada"
        );
        assert_eq!(
            alice
                .guest_name(workspace, &guest.certificate_hash())
                .as_deref(),
            Some("Ada")
        );
        assert_eq!(
            guest
                .guest_names()
                .unwrap()
                .get(&guest.certificate_hash())
                .map(String::as_str),
            Some("Ada")
        );
        let threads_after_guest = alice.comments(workspace, doc).unwrap();
        assert!(
            threads_after_guest[0]
                .comments
                .iter()
                .any(|c| c.comment == guest_comment && c.text == "Guest reply")
        );
        alice
            .store_downloaded_chunk(workspace, guest_att, 0, &guest_chunk_bytes, 22)
            .unwrap();
        assert_eq!(
            alice
                .attachment_data(workspace, guest_att)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(b"guest bytes".as_slice())
        );

        // Presence v2 between member and guest.
        let mut alice_gen = crate::presence::Generations::default();
        let sealed_a = alice
            .seal_presence(workspace, doc, 0, 5, 23, &mut alice_gen)
            .unwrap();
        let peer_from_a = guest.open_presence(doc, &sealed_a).unwrap();
        assert_eq!((peer_from_a.anchor, peer_from_a.head), (0, 5));
        let mut guest_gen = crate::presence::Generations::default();
        let sealed_g = guest.seal_presence(doc, 6, 6, 24, &mut guest_gen).unwrap();
        let peer_from_g = alice.open_presence(workspace, doc, &sealed_g).unwrap();
        assert_eq!(
            peer_from_g.sender,
            crate::presence::Sender::Guest {
                name: Some("Ada".to_owned())
            }
        );

        // New document created in shared folder wraps automatically for covering link.
        let notes = alice
            .create_document(workspace, "Notes", KIND_MARKDOWN, Some(folder), 25)
            .unwrap();
        alice
            .set_document_text(workspace, notes, "More v2", 26)
            .unwrap();
        server.sync(&mut alice).unwrap();
        catch_up_guest(&server, &mut guest);
        assert_eq!(guest.document_text(notes).unwrap(), "More v2");

        // Document created by Bob in shared folder gets wrapped by Alice via wrap_uncovered.
        let bob_doc = bob
            .create_document(workspace, "BobDoc", KIND_MARKDOWN, Some(folder), 27)
            .unwrap();
        bob.set_document_text(workspace, bob_doc, "From Bob", 28)
            .unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.wrap_uncovered(workspace, 29).unwrap());
        server.sync(&mut alice).unwrap();
        catch_up_guest(&server, &mut guest);
        assert_eq!(guest.document_text(bob_doc).unwrap(), "From Bob");

        // Revoking share link rotates v2 resource keys and blocks guest edits.
        alice.revoke_share_link(workspace, link, 30).unwrap();
        server.sync(&mut alice).unwrap();
        catch_up_guest(&server, &mut guest);
        assert!(guest.revoked());
        assert!(guest.set_document_text(doc, "Late edit", 31).is_err());
    }

    #[test]
    fn upgraded_v1_to_v2_preserves_attachments_comments_names_audit_and_links() {
        use refmd_protocol::authorization::ShareLevel;

        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        alice.create_account(1).unwrap();
        alice.set_server_dag_v2(false).unwrap();
        server.sync(&mut alice).unwrap();

        let workspace = alice.create_workspace("Upgraded Full", 2).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(!alice.workspace(&workspace).unwrap().is_v2());

        let doc = alice
            .create_document(workspace, "LegacyDoc", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, doc, "v1 text", 4)
            .unwrap();
        let att_v1 = alice.add_attachment(workspace, doc, b"v1 file", 5).unwrap();
        let v1_chunk = alice.pending_chunks().unwrap()[0].bytes.clone();
        alice.chunk_uploaded(workspace, att_v1, 0, 6).unwrap();
        let c_v1 = alice
            .post_comment(workspace, doc, None, Some(0..2), "v1 comment", 7)
            .unwrap();
        server.sync(&mut alice).unwrap();

        // Upgrade workspace from v1 -> v2 on write!
        alice.set_server_dag_v2(true).unwrap();
        alice
            .set_document_text(workspace, doc, "v1 text + v2 edit", 8)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.workspace(&workspace).unwrap().is_v2());

        // Add v2 attachment + v2 comment reply + share link on upgraded doc.
        let att_v2 = alice.add_attachment(workspace, doc, b"v2 file", 9).unwrap();
        alice.chunk_uploaded(workspace, att_v2, 0, 10).unwrap();
        alice
            .post_comment(workspace, doc, Some(c_v1), None, "v2 reply", 11)
            .unwrap();
        let link = alice
            .create_share_link(workspace, doc, ShareLevel::Edit, None, 12)
            .unwrap();
        server.sync(&mut alice).unwrap();

        // Both v1 and v2 attachments & comments remain readable!
        assert_eq!(
            alice
                .attachment_data(workspace, att_v1)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(b"v1 file".as_slice())
        );
        assert_eq!(
            alice
                .attachment_data(workspace, att_v2)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(b"v2 file".as_slice())
        );
        let threads = alice.comments(workspace, doc).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].comments.len(), 2);
        assert_eq!(threads[0].comments[0].text, "v1 comment");
        assert_eq!(threads[0].comments[1].text, "v2 reply");

        // Guest joining upgraded v1->v2 doc unchains v1 parent via ResourceKeyExcerptV2
        // and reads BOTH legacy v1 content/attachments/comments and new v2 content!
        let mut guest = join_guest(&mut server, &alice, workspace, link);
        catch_up_guest(&server, &mut guest);
        assert!(guest.anchored());
        assert_eq!(guest.document_text(doc).unwrap(), "v1 text + v2 edit");
        guest
            .store_downloaded_chunk(att_v1, 0, &v1_chunk, 13)
            .unwrap();
        assert_eq!(
            guest
                .attachment_data(att_v1)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(b"v1 file".as_slice())
        );
        let guest_threads = guest.comments(doc).unwrap();
        assert_eq!(guest_threads.len(), 1);
        assert_eq!(guest_threads[0].comments.len(), 2);
    }

    #[test]
    fn restricted_device_receives_scoped_v2_keys_and_edits() {
        use crate::enrollment::{DeviceAccess, Enrolling};
        use refmd_protocol::account::ScopeEntry;
        use refmd_protocol::authorization::{Permission, Permissions};

        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let account = alice.create_account(1).unwrap().account;
        alice.set_server_dag_v2(true).unwrap();
        server.sync(&mut alice).unwrap();

        let ws = alice.create_workspace("Bot V2", 2).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.workspace(&ws).unwrap().is_v2());
        let doc = alice
            .create_document(ws, "BotDoc", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice.set_document_text(ws, doc, "Initial v2", 4).unwrap();
        server.sync(&mut alice).unwrap();

        let mut bot = fresh_engine();
        bot.prepare_device(account).unwrap();
        bot.set_server_dag_v2(true).unwrap();
        server.sync(&mut bot).unwrap();
        bot.request_enrollment("Automation", 100).unwrap();
        server.sync(&mut bot).unwrap();
        server.sync(&mut alice).unwrap();
        alice.answer_enrollment_requests(100).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bot).unwrap();
        let emoji = match bot.enrollment_progress(100).unwrap() {
            Enrolling::Compare { emoji } => emoji,
            other => panic!("expected Compare, got {other:?}"),
        };
        server.sync(&mut bot).unwrap();
        server.sync(&mut alice).unwrap();
        let request = alice
            .enrollment_prompts(100)
            .unwrap()
            .pop()
            .expect("prompt")
            .request;
        let scope = vec![ScopeEntry {
            workspace: ws,
            resource: None,
            permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
        }];
        alice
            .approve_enrollment(request, &emoji, DeviceAccess::Limited(scope), 101)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bot).unwrap();
        assert_eq!(bot.enrollment_progress(102).unwrap(), Enrolling::Enrolled);
        assert!(bot.is_restricted_device().unwrap());
        alice.deliver_scoped_keys(103).unwrap();
        server.sync(&mut alice).unwrap();

        server.sync(&mut bot).unwrap();
        let mut changes = crate::Changes::default();
        assert!(bot.receive_scoped_keys(&mut changes).unwrap());
        assert_eq!(bot.document_text(ws, doc).unwrap(), "Initial v2");

        bot.set_document_text(ws, doc, "Edited by bot v2", 10)
            .unwrap();
        server.sync(&mut bot).unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(alice.document_text(ws, doc).unwrap(), "Edited by bot v2");

        // Resource-scoped restricted device holds ONLY `resource_keys_v2` (no
        // workspace key) and can still read, edit, and attach files on `doc`.
        let mut doc_bot = fresh_engine();
        doc_bot.prepare_device(account).unwrap();
        doc_bot.set_server_dag_v2(true).unwrap();
        server.sync(&mut doc_bot).unwrap();
        doc_bot.request_enrollment("DocBot", 200).unwrap();
        server.sync(&mut doc_bot).unwrap();
        server.sync(&mut alice).unwrap();
        alice.answer_enrollment_requests(200).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut doc_bot).unwrap();
        let emoji2 = match doc_bot.enrollment_progress(200).unwrap() {
            Enrolling::Compare { emoji } => emoji,
            other => panic!("expected Compare, got {other:?}"),
        };
        server.sync(&mut doc_bot).unwrap();
        server.sync(&mut alice).unwrap();
        let req2 = alice
            .enrollment_prompts(200)
            .unwrap()
            .pop()
            .expect("prompt")
            .request;
        let doc_scope = vec![ScopeEntry {
            workspace: ws,
            resource: Some(doc),
            permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
        }];
        alice
            .approve_enrollment(req2, &emoji2, DeviceAccess::Limited(doc_scope), 201)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut doc_bot).unwrap();
        assert_eq!(
            doc_bot.enrollment_progress(202).unwrap(),
            Enrolling::Enrolled
        );
        alice.deliver_scoped_keys(203).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut doc_bot).unwrap();
        let mut changes2 = crate::Changes::default();
        assert!(doc_bot.receive_scoped_keys(&mut changes2).unwrap());
        assert!(doc_bot.active_workspace_key_v2(ws).unwrap().is_none());
        assert_eq!(doc_bot.document_text(ws, doc).unwrap(), "Edited by bot v2");

        doc_bot
            .set_document_text(ws, doc, "Edited by resource-scoped bot v2", 204)
            .unwrap();
        let att = doc_bot
            .add_attachment(ws, doc, b"scoped-bot-bytes", 205)
            .unwrap();
        let chunk = doc_bot.pending_chunks().unwrap()[0].bytes.clone();
        doc_bot.chunk_uploaded(ws, att, 0, 206).unwrap();
        server.sync(&mut doc_bot).unwrap();
        server.sync(&mut alice).unwrap();
        assert_eq!(
            alice.document_text(ws, doc).unwrap(),
            "Edited by resource-scoped bot v2"
        );
        alice
            .store_downloaded_chunk(ws, att, 0, &chunk, 207)
            .unwrap();
        assert_eq!(
            alice
                .attachment_data(ws, att)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(b"scoped-bot-bytes".as_slice())
        );
    }

    #[test]
    fn upgrade_workspace_if_ready_upgrades_on_sync_and_clears_concurrent_race() {
        let mut server = LocalServer::default();
        let mut alice = fresh_engine();
        let mut bob = fresh_engine();
        alice.create_account(1).unwrap();
        let bob_id = bob.create_account(1).unwrap().account;
        alice.set_server_dag_v2(false).unwrap();
        bob.set_server_dag_v2(false).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let ws = alice.create_workspace("Auto Upgrade", 2).unwrap();
        server.sync(&mut alice).unwrap();
        for rec in server.account_records(bob_id) {
            alice.add_account_record(bob_id, &rec).unwrap();
        }
        let editor = alice
            .roles(ws)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        alice
            .change_members(
                ws,
                Intent::AddMember {
                    account: bob_id,
                    role: editor,
                },
                3,
            )
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        assert!(!alice.workspace(&ws).unwrap().is_v2());
        assert!(!bob.workspace(&ws).unwrap().is_v2());

        // Server advertises dag_v2; both devices queue ProtocolUpgrade on sync.
        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();
        assert!(alice.upgrade_workspace_if_ready(ws, 4).unwrap());
        assert!(bob.upgrade_workspace_if_ready(ws, 4).unwrap());

        // Alice wins the race; Bob catches up and rebuild_stale silently drops
        // Bob's now-redundant ProtocolUpgrade submission.
        server.sync(&mut alice).unwrap();
        assert!(alice.workspace(&ws).unwrap().is_v2());
        assert!(!alice.upgrade_workspace_if_ready(ws, 5).unwrap());

        server.catch_up(&mut bob, Scope::Workspace(ws)).unwrap();
        assert!(bob.workspace(&ws).unwrap().is_v2());
        let rebuilt = bob.rebuild_stale(ws, 6).unwrap();
        assert_eq!(rebuilt, vec![crate::Rebuilt::AlreadyStored]);
        assert!(!bob.has_outbox(Scope::Workspace(ws)).unwrap());
        assert!(bob.active_workspace_key_v2(ws).unwrap().is_some());
    }
}
