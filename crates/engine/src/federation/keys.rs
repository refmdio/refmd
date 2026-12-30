//! Content-addressed v2 key storage, quarantine, metadata sealing, and
//! high-availability key distribution.

use std::collections::BTreeSet;

use refmd_protocol::federation::{
    AuthorizationRefV2, EncryptedMetadataV2, OperationV2, ResolvedMetadata, SignerV2,
    WorkspaceKeyContextId, WorkspaceKeyContextV2, authorization_entry_hash_v2,
    deliver_workspace_key_v2, workspace_metadata_key_v2,
};
use refmd_protocol::policy::can_use_workspace_key_v2;
use refmd_protocol::sync::{AnyObject, Object, ObjectType, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::ops::{decrypt_v2, encrypt_v2};
use refmd_protocol::wire::{Hash, Id, Timestamp, decode};
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use super::{KeyPair, metadata_base};
use crate::engine::Status;
use crate::{Engine, Error, Scope, counters, outbox};

/// Loads a non-poisoned v2 resource key from a SQLite connection (shared by
/// member and guest engines).
pub(crate) fn load_resource_key_in(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    key_id: Hash,
) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
    let raw: Option<Vec<u8>> = connection
        .query_row(
            "SELECT key FROM resource_keys_v2
             WHERE workspace = ?1 AND resource = ?2 AND key_id = ?3 AND poisoned = 0",
            params![
                workspace.0.as_slice(),
                resource.0.as_slice(),
                key_id.0.as_slice()
            ],
            |row| row.get(0),
        )
        .optional()?;
    match raw {
        Some(bytes) if bytes.len() == 32 => {
            let mut arr = Zeroizing::new([0u8; 32]);
            arr.copy_from_slice(&bytes);
            Ok(Some(arr))
        }
        _ => Ok(None),
    }
}

/// Stores a v2 resource key in a SQLite connection (shared by member and guest
/// engines).
pub(crate) fn store_resource_key_in(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    key_id: Hash,
    key: &[u8; 32],
) -> Result<(), Error> {
    connection.execute(
        "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
         VALUES (?1, ?2, ?3, ?4, 0)",
        params![
            workspace.0.as_slice(),
            resource.0.as_slice(),
            key_id.0.as_slice(),
            key.as_slice()
        ],
    )?;
    Ok(())
}

impl Engine {
    /// Stores a content-addressed v2 workspace key.
    pub(crate) fn store_workspace_key(
        &mut self,
        workspace: Id,
        key_id: Hash,
        key: &[u8; 32],
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
             VALUES (?1, ?2, ?3, 0)",
            params![workspace.0.as_slice(), key_id.0.as_slice(), key.as_slice()],
        )?;
        self.bump_name_generation();
        Ok(())
    }

    /// Loads a non-poisoned v2 workspace key for encryption/redistribution.
    /// Poisoned keys are quarantined and return `Ok(None)`.
    pub fn load_workspace_key(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
        let raw: Option<Vec<u8>> = self
            .store()
            .connection()
            .query_row(
                "SELECT key FROM workspace_keys_v2
                 WHERE workspace = ?1 AND key_id = ?2 AND poisoned = 0",
                params![workspace.0.as_slice(), key_id.0.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(bytes) if bytes.len() == 32 => {
                let mut arr = Zeroizing::new([0u8; 32]);
                arr.copy_from_slice(&bytes);
                Ok(Some(arr))
            }
            _ => Ok(None),
        }
    }

    /// Quarantines a v2 workspace key whose `ChainedKey` verification failed
    /// so it will never be used for encryption or redistributed to peers.
    /// Upserts a tombstone row even if the key was not previously stored,
    /// preventing any subsequent `store_workspace_key` call from un-poisoning it.
    pub(crate) fn mark_workspace_key_poisoned(
        &mut self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
             VALUES (?1, ?2, X'', 1)
             ON CONFLICT (workspace, key_id) DO UPDATE SET poisoned = 1, key = X''",
            params![workspace.0.as_slice(), key_id.0.as_slice()],
        )?;
        self.bump_name_generation();
        Ok(())
    }

    /// Stores a content-addressed v2 resource key.
    pub(crate) fn store_resource_key(
        &mut self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
        key: &[u8; 32],
    ) -> Result<(), Error> {
        store_resource_key_in(
            self.store_mut().connection(),
            workspace,
            resource,
            key_id,
            key,
        )
    }

    /// Loads a non-poisoned v2 resource key for encryption/redistribution.
    pub(crate) fn load_resource_key(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
        load_resource_key_in(self.store().connection(), workspace, resource, key_id)
    }

    /// Quarantines a poisoned v2 resource key.
    /// Upserts a tombstone row even if the key was not previously stored, and
    /// immediately updates the in-memory workspace view so active key selection
    /// and any subsequent checkpoint exclude it right away.
    pub(crate) fn mark_resource_key_poisoned(
        &mut self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
             VALUES (?1, ?2, ?3, X'', 1)
             ON CONFLICT (workspace, resource, key_id) DO UPDATE SET poisoned = 1, key = X''",
            params![
                workspace.0.as_slice(),
                resource.0.as_slice(),
                key_id.0.as_slice()
            ],
        )?;
        if let Some(view) = self.workspace_mut(&workspace) {
            view.mark_resource_key_poisoned(&resource, key_id);
        }
        Ok(())
    }

    pub(crate) fn is_workspace_key_poisoned(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<bool, Error> {
        let poisoned: Option<i64> = self
            .store()
            .connection()
            .query_row(
                "SELECT poisoned FROM workspace_keys_v2 WHERE workspace = ?1 AND key_id = ?2",
                params![workspace.0.as_slice(), key_id.0.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(poisoned == Some(1))
    }

    pub(super) fn is_resource_key_poisoned(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<bool, Error> {
        let poisoned: Option<i64> = self
            .store()
            .connection()
            .query_row(
                "SELECT poisoned FROM resource_keys_v2
                 WHERE workspace = ?1 AND resource = ?2 AND key_id = ?3",
                params![
                    workspace.0.as_slice(),
                    resource.0.as_slice(),
                    key_id.0.as_slice()
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(poisoned == Some(1))
    }

    /// Decrypts either legacy v1 or v2 resolved workspace metadata.
    pub(crate) fn decrypt_resolved_metadata(
        &self,
        workspace: Id,
        metadata: &ResolvedMetadata,
    ) -> Result<Vec<u8>, Error> {
        match metadata {
            ResolvedMetadata::V1(m) => self.decrypt_legacy_workspace_metadata(workspace, m),
            ResolvedMetadata::V2(m) => self.decrypt_workspace_metadata(workspace, m),
        }
    }

    /// Decrypts v2 workspace metadata using its content-addressed `workspace_key_id`.
    pub(crate) fn decrypt_workspace_metadata(
        &self,
        workspace: Id,
        metadata: &EncryptedMetadataV2,
    ) -> Result<Vec<u8>, Error> {
        let key = self
            .load_workspace_key(workspace, metadata.workspace_key_id)?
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
    pub(crate) fn seal_workspace_metadata(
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
            &metadata_base(workspace, key_id),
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
    pub(crate) fn content_signer(
        &self,
        workspace: Id,
    ) -> Result<(crate::account::DeviceKeys, SignerV2), Error> {
        let (keys, certificate, _account, log) = self.identity()?;
        let authorization = if let Some(pending_head) = self.pending_auth_head(workspace)? {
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

    /// Whether this device has a locally queued `CreateWorkspace` authorization
    /// entry for `workspace` awaiting server acknowledgement.
    pub(crate) fn has_pending_workspace_creation(&self, workspace: Id) -> Result<bool, Error> {
        for queued in
            outbox::pending_control(self.store().connection(), Scope::Workspace(workspace))?
        {
            for object in &queued.submission.objects {
                match object.parse() {
                    Ok(AnyObject::AuthorizationEntryV2(entry))
                        if entry.tbs.workspace == workspace
                            && matches!(entry.tbs.operation, OperationV2::CreateWorkspace(_)) =>
                    {
                        return Ok(true);
                    }
                    Ok(AnyObject::AuthorizationEntry(entry))
                        if entry.tbs.workspace == workspace
                            && matches!(
                                entry.tbs.operation,
                                refmd_protocol::authorization::Operation::CreateWorkspace(_)
                            ) =>
                    {
                        return Ok(true);
                    }
                    _ => {}
                }
            }
        }
        Ok(false)
    }

    /// Looks for a locally queued v2 creation or upgrade entry in the outbox so
    /// immediate follow-up writes before sync reference its hash and key.
    pub(crate) fn pending_auth_head(&self, workspace: Id) -> Result<Option<Hash>, Error> {
        let mut latest = None;
        for queued in
            outbox::pending_control(self.store().connection(), Scope::Workspace(workspace))?
        {
            for object in &queued.submission.objects {
                if object.object_type == ObjectType::AuthorizationEntryV2
                    && let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse()
                {
                    latest = Some(authorization_entry_hash_v2(&entry));
                }
            }
        }
        Ok(latest)
    }

    /// Returns the active v2 `(key_id, key)` for `workspace`, checking locally
    /// queued v2 creation/upgrade entries first if not yet confirmed by server.
    pub(crate) fn active_workspace_key(&self, workspace: Id) -> Result<Option<KeyPair>, Error> {
        // Prefer a locally queued v2 workspace key (creation or upgrade in outbox).
        let mut queued_key_id = None;
        for queued in
            outbox::pending_control(self.store().connection(), Scope::Workspace(workspace))?
        {
            for object in &queued.submission.objects {
                if object.object_type == ObjectType::AuthorizationEntryV2
                    && let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse()
                {
                    match &entry.tbs.operation {
                        OperationV2::CreateWorkspace(c) => queued_key_id = Some(c.key_id),
                        OperationV2::ReplaceWorkspaceKey(r) => queued_key_id = Some(r.key_id),
                        _ => {}
                    }
                }
            }
        }
        if let Some(key_id) = queued_key_id
            && let Some(key) = self.load_workspace_key(workspace, key_id)?
        {
            return Ok(Some((key_id, key)));
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        if !view.is_v2() {
            return Ok(None);
        }
        let mut best: Option<KeyPair> = None;
        for &key_id in &view.current_state().active_workspace_keys {
            let is_legacy = view
                .current_state()
                .workspace_keys
                .get(&key_id)
                .is_none_or(|meta| meta.is_legacy_v1);
            let is_poisoned = self.is_workspace_key_poisoned(workspace, key_id)?;
            if can_use_workspace_key_v2(is_poisoned, is_legacy)
                && let Some(key) = self.load_workspace_key(workspace, key_id)?
            {
                best = Some(match best {
                    None => (key_id, key),
                    Some((cur_id, cur_key)) => {
                        if refmd_protocol::policy::select_dominant_key_id(&cur_id, &key_id)
                            == key_id
                        {
                            (key_id, key)
                        } else {
                            (cur_id, cur_key)
                        }
                    }
                });
            }
        }
        Ok(best)
    }

    /// High-availability key distribution for v2 workspaces: if any active
    /// member lacks a `WorkspaceKeyDeliveryV2` for the current active key and
    /// this full device holds the key, queues deliveries for them.
    pub(crate) fn deliver_missing_workspace_keys(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<usize, Error> {
        if !self.is_full_device()? {
            return Ok(0);
        }
        if self.refuse_if_forked(Some(workspace), None).is_err() {
            return Ok(0);
        }
        let Some((wk_id, wk)) = self.active_workspace_key(workspace)? else {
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
        for queued in
            outbox::pending_control(self.store().connection(), Scope::Workspace(workspace))?
        {
            for object in &queued.submission.objects {
                if object.object_type == ObjectType::WorkspaceKeyDeliveryV2
                    && let Ok(AnyObject::WorkspaceKeyDeliveryV2(d)) = object.parse()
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
            if self.is_forked(Scope::Account(member_id))? {
                continue;
            }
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

        let (device, signer) = self.content_signer(workspace)?;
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
}
