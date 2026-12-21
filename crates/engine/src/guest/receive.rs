//! Resource key reception, parent-chain recovery, and content replay for guests.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::acceptance::{Context, Verified};
use refmd_protocol::federation::{
    FederatedWorkspaceView, GuestKeyContextV2, ResourceKeyIdContext, open_guest_delivery_v2,
    open_snapshot_v2, open_update_batch_v2, resource_key_id, unwrap_link_key_v2_verified,
};
use refmd_protocol::keys::{crdt_peer, open_guest_keys, resource_key_check};
use refmd_protocol::sync::{AnyObject, Object, ObjectType, WorkspaceView};
use refmd_protocol::wire::{Hash, Id};
use rusqlite::Connection;
use zeroize::Zeroizing;

use super::GuestEngine;
use crate::engine::Status;
use crate::{Changes, Error, document};

impl GuestEngine {
    /// Unwraps the keys of the link's resources from the link keys of this
    /// link and opens the key deliveries addressed to this guest, checking
    /// each key against its accepted key item; then reads the changes of
    /// resources whose keys arrived.
    pub(super) fn receive_keys(&mut self) -> Result<Changes, Error> {
        let Some(view) = &self.view else {
            return Ok(Changes::default());
        };
        let mut received: BTreeSet<Id> = BTreeSet::new();
        let mut anchored = self.anchored;

        if let Some(legacy) = view.frozen_legacy_v1() {
            self.receive_legacy_keys(legacy, &mut received, &mut anchored)?;
        }

        if view.is_v2() {
            self.receive_v2_keys(view, &mut received, &mut anchored)?;
        }

        // Recover earlier legacy v1 key versions after v2 unchaining has
        // populated boundary legacy v1 keys and anchored the view.
        if anchored && let Some(legacy) = view.frozen_legacy_v1() {
            self.recover_legacy_excerpt_keys(legacy, &mut received)?;
        }

        let mut changes = Changes::default();
        if anchored && !self.anchored {
            changes.workspaces.insert(self.workspace);
        }
        self.anchored = anchored;
        if !received.is_empty() {
            self.replay_received_documents(received, &mut changes)?;
        }
        Ok(changes)
    }

    fn receive_legacy_keys(
        &self,
        legacy: &WorkspaceView,
        received: &mut BTreeSet<Id>,
        anchored: &mut bool,
    ) -> Result<(), Error> {
        let connection = self.store.connection();
        let key_check = |resource: Id, version: u64| {
            legacy
                .resource_keys(&resource)?
                .version(version)
                .map(|version| version.key_check)
        };
        let mut store = |resource: Id, version: u64, key: &[u8; 32]| -> Result<(), Error> {
            if document::resource_key(connection, self.workspace, resource, version)?.is_none() {
                document::store_resource_key(connection, self.workspace, resource, version, key)?;
                received.insert(resource);
            }
            Ok(())
        };

        for (_, object) in
            self.objects_with_status(Status::Accepted, Some(ObjectType::LinkKeys.value()))?
        {
            let Ok(AnyObject::LinkKeys(record)) = object.parse() else {
                continue;
            };
            if record.tbs.link != self.link {
                continue;
            }
            for item in &record.tbs.items {
                if let Some(check) = key_check(item.resource, item.version)
                    && let Ok(key) = item.unwrap_key(self.workspace, &self.wrapping_key, &check)
                {
                    *anchored = true;
                    store(item.resource, item.version, &key)?;
                }
            }
        }

        // Deliveries are trusted only in a view anchored by the link secret.
        if !*anchored {
            return Ok(());
        }
        let context = Context::new(legacy.log(), legacy.directory());
        for (_, object) in
            self.objects_with_status(Status::Accepted, Some(ObjectType::GuestKeyDelivery.value()))?
        {
            let Ok(AnyObject::GuestKeyDelivery(delivery)) = object.parse() else {
                continue;
            };
            if delivery.tbs.context.guest_certificate != self.certificate_hash {
                continue;
            }
            let Ok(signer) = context.signer(&delivery.tbs.signer) else {
                continue;
            };
            if let Ok(keys) =
                open_guest_keys(&delivery, signer.signing_key, &self.encryption, key_check)
            {
                for item in &keys.items {
                    store(item.resource, item.version, &item.key)?;
                }
            }
        }
        Ok(())
    }

    fn receive_v2_keys(
        &self,
        view: &FederatedWorkspaceView,
        received: &mut BTreeSet<Id>,
        anchored: &mut bool,
    ) -> Result<(), Error> {
        let connection = self.store.connection();
        for (_, object) in
            self.objects_with_status(Status::Accepted, Some(ObjectType::LinkKeysV2.value()))?
        {
            let Ok(AnyObject::LinkKeysV2(record)) = object.parse() else {
                continue;
            };
            if record.tbs.link != self.link {
                continue;
            }
            for item in &record.tbs.items {
                if let Some(ctx) =
                    self.v2_resource_key_id_ctx(view, item.resource, item.resource_key_id)
                    && let Ok(key) = unwrap_link_key_v2_verified(
                        self.workspace,
                        self.link,
                        item,
                        &self.wrapping_key,
                        &ctx,
                    )
                {
                    *anchored = true;
                    store_v2_key(
                        connection,
                        self.workspace,
                        received,
                        item.resource,
                        item.resource_key_id,
                        &key,
                    )?;
                }
            }
        }

        if !*anchored {
            return Ok(());
        }

        let expected = GuestKeyContextV2 {
            workspace: self.workspace,
            link: self.link,
            guest_certificate: self.certificate_hash,
        };
        for (_, object) in self.objects_with_status(
            Status::Accepted,
            Some(ObjectType::GuestKeyDeliveryV2.value()),
        )? {
            let Ok(AnyObject::GuestKeyDeliveryV2(delivery)) = object.parse() else {
                continue;
            };
            if delivery.tbs.context != expected {
                continue;
            }
            let Some(sender_key) = view.signer_public_key_v2(&delivery.tbs.signer) else {
                continue;
            };
            if let Ok(keys) =
                open_guest_delivery_v2(&delivery, &expected, &sender_key, &self.encryption)
            {
                for item in &keys.items {
                    if let Some(ctx) =
                        self.v2_resource_key_id_ctx(view, item.resource, item.resource_key_id)
                        && resource_key_id(&ctx, &item.key) == item.resource_key_id
                    {
                        store_v2_key(
                            connection,
                            self.workspace,
                            received,
                            item.resource,
                            item.resource_key_id,
                            &item.key,
                        )?;
                    }
                }
            }
        }

        self.recover_v2_excerpt_keys(view, received)
    }

    fn v2_resource_key_id_ctx(
        &self,
        view: &FederatedWorkspaceView,
        resource: Id,
        key_id: Hash,
    ) -> Option<ResourceKeyIdContext> {
        let node = view.resource_keys_v2(&resource)?.node(&key_id)?;
        if node.is_legacy_v1 {
            return None;
        }
        Some(ResourceKeyIdContext {
            workspace: self.workspace,
            resource,
            workspace_key_id: node.workspace_key_id,
            key_parents: node.key_parents.clone(),
            author_certificate: node.author_certificate,
        })
    }

    /// Recovers earlier parent keys (v2 and boundary legacy v1) from accepted
    /// `ResourceKeyExcerptV2` chains.
    fn recover_v2_excerpt_keys(
        &self,
        view: &FederatedWorkspaceView,
        received: &mut BTreeSet<Id>,
    ) -> Result<(), Error> {
        let connection = self.store.connection();
        let excerpts: Vec<_> = self
            .objects_with_status(
                Status::Accepted,
                Some(ObjectType::ResourceKeyExcerptV2.value()),
            )?
            .into_iter()
            .filter_map(|(_, object)| match object.parse() {
                Ok(AnyObject::ResourceKeyExcerptV2(excerpt)) => Some(excerpt),
                _ => None,
            })
            .collect();
        loop {
            let mut progress = false;
            for excerpt in &excerpts {
                let item = &excerpt.item;
                if item.previous_keys.is_empty() {
                    continue;
                }
                let Some(child_key) = crate::federation::load_resource_key_in(
                    connection,
                    self.workspace,
                    item.resource,
                    item.key_id,
                )?
                else {
                    continue;
                };
                let Some(dag) = view.resource_keys_v2(&item.resource) else {
                    continue;
                };
                for chained in &item.previous_keys {
                    let Some(parent_node) = dag.node(&chained.key_id) else {
                        continue;
                    };
                    if parent_node.is_legacy_v1 {
                        if self.unchain_legacy_parent_from_v2(
                            view,
                            item,
                            &child_key,
                            chained.key_id,
                            received,
                        )? {
                            progress = true;
                        }
                    } else if crate::federation::load_resource_key_in(
                        connection,
                        self.workspace,
                        item.resource,
                        chained.key_id,
                    )?
                    .is_none()
                        && let Some(parent_ctx) =
                            self.v2_resource_key_id_ctx(view, item.resource, chained.key_id)
                        && let Ok(parent_key) =
                            item.unchain_parent(self.workspace, &child_key, chained.key_id)
                        && resource_key_id(&parent_ctx, &parent_key) == chained.key_id
                    {
                        store_v2_key(
                            connection,
                            self.workspace,
                            received,
                            item.resource,
                            chained.key_id,
                            &parent_key,
                        )?;
                        progress = true;
                    }
                }
            }
            if !progress {
                break;
            }
        }
        Ok(())
    }

    fn unchain_legacy_parent_from_v2(
        &self,
        view: &FederatedWorkspaceView,
        item: &refmd_protocol::federation::ResourceKeyItemV2,
        child_key: &[u8; 32],
        parent_key_id: Hash,
        received: &mut BTreeSet<Id>,
    ) -> Result<bool, Error> {
        let connection = self.store.connection();
        let Some(legacy) = view.frozen_legacy_v1() else {
            return Ok(false);
        };
        let Some(legacy_ver) = legacy.resource_keys(&item.resource).and_then(|v| {
            v.versions
                .iter()
                .find(|entry| entry.key_check == parent_key_id)
                .map(|entry| entry.version)
        }) else {
            return Ok(false);
        };
        if document::resource_key(connection, self.workspace, item.resource, legacy_ver)?.is_some()
        {
            return Ok(false);
        }
        if let Ok(parent_key) = item.unchain_parent(self.workspace, child_key, parent_key_id)
            && resource_key_check(
                &document::version(self.workspace, item.resource, legacy_ver),
                &parent_key,
            ) == parent_key_id
        {
            document::store_resource_key(
                connection,
                self.workspace,
                item.resource,
                legacy_ver,
                &parent_key,
            )?;
            received.insert(item.resource);
            return Ok(true);
        }
        Ok(false)
    }

    fn recover_legacy_excerpt_keys(
        &self,
        legacy: &WorkspaceView,
        received: &mut BTreeSet<Id>,
    ) -> Result<(), Error> {
        let key_check = |resource: Id, version: u64| {
            legacy
                .resource_keys(&resource)?
                .version(version)
                .map(|version| version.key_check)
        };
        let excerpts: Vec<_> = self
            .objects_with_status(
                Status::Accepted,
                Some(ObjectType::ResourceKeyExcerpt.value()),
            )?
            .into_iter()
            .filter_map(|(_, object)| match object.parse() {
                Ok(AnyObject::ResourceKeyExcerpt(excerpt)) => Some(excerpt),
                _ => None,
            })
            .collect();
        received.extend(document::recover_earlier_versions(
            self.store.connection(),
            self.workspace,
            excerpts.iter().map(|excerpt| &excerpt.item),
            key_check,
        )?);
        Ok(())
    }

    fn replay_received_documents(
        &mut self,
        received: BTreeSet<Id>,
        changes: &mut Changes,
    ) -> Result<(), Error> {
        let mut per_resource = Vec::with_capacity(received.len());
        for resource in received {
            per_resource.push((resource, self.content_objects(resource)?));
        }
        let workspace = self.workspace;
        let certificate_hash = self.certificate_hash;
        let view = self.view.as_ref();
        self.store.transaction(|transaction| -> Result<(), Error> {
            let Some(view) = view else {
                return Ok(());
            };
            let legacy_ctx = view
                .frozen_legacy_v1()
                .map(|legacy| Context::new(legacy.log(), legacy.directory()));
            for (resource, objects) in &per_resource {
                let changed = replay_resource_content(
                    transaction,
                    workspace,
                    *resource,
                    certificate_hash,
                    view,
                    legacy_ctx.as_ref(),
                    objects,
                )?;
                let _ = changed;
                changes.documents.insert((workspace, *resource));
            }
            Ok(())
        })
    }
}

fn store_v2_key(
    connection: &Connection,
    workspace: Id,
    received: &mut BTreeSet<Id>,
    resource: Id,
    key_id: Hash,
    key: &[u8; 32],
) -> Result<(), Error> {
    if crate::federation::load_resource_key_in(connection, workspace, resource, key_id)?.is_none() {
        crate::federation::store_resource_key_in(connection, workspace, resource, key_id, key)?;
        received.insert(resource);
    }
    Ok(())
}

fn replay_resource_content(
    transaction: &Connection,
    workspace: Id,
    resource: Id,
    certificate_hash: Hash,
    view: &FederatedWorkspaceView,
    legacy_ctx: Option<&Context<'_, Verified>>,
    objects: &[(u64, Object)],
) -> Result<bool, Error> {
    let mut document = document::load(transaction, workspace, resource, &certificate_hash)?;
    let mut changed = false;
    let mut key_cache: BTreeMap<u64, Option<[u8; 32]>> = BTreeMap::new();
    let mut key_cache_v2: BTreeMap<Hash, Option<Zeroizing<[u8; 32]>>> = BTreeMap::new();

    for (_, object) in objects {
        match object.parse() {
            Ok(AnyObject::UpdateBatch(batch)) => {
                let header = &batch.tbs.header;
                if header.signer.certificate == certificate_hash {
                    continue;
                }
                let key = load_cached_legacy_key(
                    transaction,
                    workspace,
                    header.resource,
                    header.key_version,
                    &mut key_cache,
                )?;
                let (Some(key), Some(context)) = (key, legacy_ctx) else {
                    continue;
                };
                let Ok(signer) = context.signer(&header.signer) else {
                    continue;
                };
                if let Ok(true) =
                    document::import_unsaved(&mut document, &batch, signer.signing_key, &key)
                {
                    changed = true;
                }
            }
            Ok(AnyObject::Snapshot(snapshot)) => {
                let header = &snapshot.tbs.header;
                if header.signer.certificate == certificate_hash {
                    continue;
                }
                let key = load_cached_legacy_key(
                    transaction,
                    workspace,
                    header.resource,
                    header.key_version,
                    &mut key_cache,
                )?;
                let (Some(key), Some(context)) = (key, legacy_ctx) else {
                    continue;
                };
                let Ok(signer) = context.signer(&header.signer) else {
                    continue;
                };
                if let Ok(true) = document::import_snapshot_unsaved(
                    &mut document,
                    &snapshot,
                    signer.signing_key,
                    &key,
                ) {
                    changed = true;
                }
            }
            Ok(AnyObject::UpdateBatchV2(batch)) => {
                let header = &batch.tbs.header;
                if header.signer.certificate == certificate_hash {
                    continue;
                }
                let Some(key) = load_cached_v2_key(
                    transaction,
                    workspace,
                    header.resource,
                    header.resource_key_id,
                    &mut key_cache_v2,
                )?
                else {
                    continue;
                };
                let Some(signing_key) = view.signer_public_key_v2(&header.signer) else {
                    continue;
                };
                if let Ok(update) = open_update_batch_v2(&batch, &signing_key, &key)
                    && document
                        .import_from(
                            &update,
                            crdt_peer(header.resource, &header.signer.certificate),
                        )
                        .unwrap_or(false)
                {
                    changed = true;
                }
            }
            Ok(AnyObject::SnapshotV2(snapshot)) => {
                let header = &snapshot.tbs.header;
                if header.signer.certificate == certificate_hash {
                    continue;
                }
                let Some(key) = load_cached_v2_key(
                    transaction,
                    workspace,
                    header.resource,
                    header.resource_key_id,
                    &mut key_cache_v2,
                )?
                else {
                    continue;
                };
                let Some(signing_key) = view.signer_public_key_v2(&header.signer) else {
                    continue;
                };
                if let Ok(state) = open_snapshot_v2(&snapshot, &signing_key, &key)
                    && document
                        .import_from(
                            &state,
                            crdt_peer(header.resource, &header.signer.certificate),
                        )
                        .unwrap_or(false)
                {
                    changed = true;
                }
            }
            _ => {}
        }
    }
    if changed {
        document::save(transaction, workspace, resource, &mut document)?;
    }
    Ok(changed)
}

fn load_cached_legacy_key(
    transaction: &Connection,
    workspace: Id,
    resource: Id,
    version: u64,
    cache: &mut BTreeMap<u64, Option<[u8; 32]>>,
) -> Result<Option<[u8; 32]>, Error> {
    if let Some(cached) = cache.get(&version) {
        return Ok(*cached);
    }
    let loaded = document::resource_key(transaction, workspace, resource, version)?;
    cache.insert(version, loaded);
    Ok(loaded)
}

fn load_cached_v2_key(
    transaction: &Connection,
    workspace: Id,
    resource: Id,
    key_id: Hash,
    cache: &mut BTreeMap<Hash, Option<Zeroizing<[u8; 32]>>>,
) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
    if let Some(cached) = cache.get(&key_id) {
        return Ok(cached.clone());
    }
    let loaded = crate::federation::load_resource_key_in(transaction, workspace, resource, key_id)?;
    cache.insert(key_id, loaded.clone());
    Ok(loaded)
}
