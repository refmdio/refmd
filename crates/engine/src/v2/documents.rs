//! Document creation, resource key minting, and v2 update commits.

use super::*;

impl Engine {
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
}
