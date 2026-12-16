//! Receiving v2 keys, updates, snapshots, presence, and high-availability key delivery.

use super::*;

impl Engine {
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

        let verified = verify_key_chain_graph(
            context.workspace_key_id,
            wk_bytes,
            context.workspace_key_id,
            |cur_id| self.is_workspace_key_v2_poisoned(workspace, *cur_id),
            |cur_id, cur_key| self.verify_workspace_key_chains_v2(workspace, *cur_id, cur_key),
            Some,
        )?;
        match verified {
            VerifiedKeyGraph::Quarantine(tainted_ids) => {
                for id in tainted_ids {
                    self.mark_workspace_key_v2_poisoned(workspace, id)?;
                }
                Ok(false)
            }
            VerifiedKeyGraph::Accept {
                v2_keys,
                v1_keys: verified_v1,
            } => {
                let already_had = self
                    .load_workspace_key_v2(workspace, context.workspace_key_id)?
                    .is_some();
                for (parent_id, parent_key) in v2_keys {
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
        }
    }

    pub(super) fn is_workspace_key_v2_poisoned(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<bool, Error> {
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

            let verified = verify_key_chain_graph(
                item.key_id,
                rk_bytes,
                (item.clone(), author_cert),
                |cur_id| self.is_resource_key_v2_poisoned(workspace, item.resource, *cur_id),
                |(cur_item, cur_author), cur_key| {
                    self.verify_resource_key_chains_v2(workspace, cur_item, cur_author, cur_key)
                },
                |parent_id| {
                    self.find_stored_resource_key_item_v2(workspace, item.resource, parent_id)
                },
            )?;
            match verified {
                VerifiedKeyGraph::Quarantine(tainted_ids) => {
                    for id in tainted_ids {
                        self.mark_resource_key_v2_poisoned(workspace, item.resource, id)?;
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
                        self.store_resource_key_v2(
                            workspace,
                            item.resource,
                            parent_id,
                            &parent_key,
                        )?;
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
}
