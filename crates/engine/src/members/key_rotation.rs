//! Workspace and resource key rotation, epoch chain recovery, and re-reading
//! previously unreadable objects once keys arrive (key hierarchy, section 5).

use refmd_protocol::authorization::Operation;
use refmd_protocol::keys::{
    NewResourceKey, NewResourceKeys, WorkspaceEpoch, random_key, workspace_key_check,
};
use refmd_protocol::sync::AnyObject;
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Id, Signer};
use rusqlite::params;
use zeroize::Zeroizing;

use super::KeyedVersion;
use crate::{Engine, Error, counters, document};

impl Engine {
    /// A batch with a new version of each of `current`'s keys, wrapped under
    /// the workspace key of `epoch`.
    pub(crate) fn new_key_versions(
        &self,
        workspace: Id,
        current: &[KeyedVersion],
        epoch: u64,
        workspace_key: &[u8; 32],
        signer: Signer,
        device: &crate::account::DeviceKeys,
    ) -> Result<Option<(refmd_protocol::sync::Object, Vec<KeyedVersion>)>, Error> {
        if current.is_empty() {
            return Ok(None);
        }
        let mut fresh = Vec::new();
        for (resource, version, old) in current {
            fresh.push((*resource, version + 1, random_key()?, old.clone()));
        }
        let wrap_generation = counters::reserve(
            self.store().connection(),
            &document::key_base(b"workspace", workspace, epoch),
            aead::RESOURCE_KEY.as_str(),
            fresh.len() as u32,
        )?;
        let batch = NewResourceKeys {
            workspace,
            epoch,
            workspace_key,
            signer,
            keys: fresh
                .iter()
                .map(|(resource, version, key, old)| NewResourceKey {
                    resource: *resource,
                    version: *version,
                    key,
                    previous: Some(old),
                })
                .collect(),
            wrap_generation,
            chain_generation: 0,
        }
        .sign(&device.signing)?;
        Ok(Some((
            AnyObject::ResourceKeys(batch).to_object(),
            fresh
                .into_iter()
                .map(|(resource, version, key, _)| (resource, version, Zeroizing::new(*key)))
                .collect(),
        )))
    }

    /// Reads again the accepted resource key batches and updates of a
    /// workspace after a new workspace key arrived, for those that arrived
    /// before it.
    pub(crate) fn reread_with_new_key(
        &mut self,
        workspace: Id,
        changes: &mut crate::Changes,
    ) -> Result<(), Error> {
        // Only what could not be read for lack of a key is read again: key
        // batches of epochs whose key was missing, and update batches of
        // resource versions whose key was missing.
        let mut objects = Vec::new();
        {
            let mut statement = self.store().connection().prepare(
                "SELECT position, object FROM objects INDEXED BY objects_unread
                 WHERE scope_id = ?1 AND unread = 1 AND scope_kind = 1 ORDER BY position",
            )?;
            let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            for row in rows {
                let (position, bytes) = row?;
                if let Ok(object) =
                    refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&bytes)
                {
                    objects.push((position, object));
                }
            }
        }
        if objects.is_empty() {
            return Ok(());
        }
        // Process ResourceKeys / ResourceKeysV2 BEFORE Snapshots and
        // UpdateBatches so chained parent keys recovered from higher-position
        // key batches immediately unlock lower-position updates in one pass.
        objects.sort_by_key(|(pos, obj)| {
            let is_keys = matches!(
                obj.object_type,
                refmd_protocol::sync::ObjectType::ResourceKeys
                    | refmd_protocol::sync::ObjectType::ResourceKeysV2
            );
            (u8::from(!is_keys), *pos)
        });
        self.in_batch(|engine| {
            for (position, object) in objects {
                let unread = match object.parse() {
                    Ok(AnyObject::ResourceKeys(keys)) => {
                        if engine
                            .workspace_key(workspace, keys.batch.tbs.epoch)?
                            .is_none()
                        {
                            continue;
                        }
                        for resource in engine.receive_resource_keys(workspace, &keys)? {
                            changes.documents.insert((workspace, resource));
                        }
                        crate::engine::Unread::No
                    }
                    Ok(AnyObject::ResourceKeysV2(keys)) => {
                        if engine
                            .load_workspace_key_v2(workspace, keys.batch.tbs.workspace_key_id)?
                            .is_none()
                        {
                            continue;
                        }
                        for resource in engine.receive_resource_keys_v2(workspace, &keys)? {
                            changes.documents.insert((workspace, resource));
                        }
                        crate::engine::Unread::No
                    }
                    Ok(AnyObject::Snapshot(snapshot)) => {
                        match engine.receive_snapshot(workspace, &snapshot) {
                            Ok(crate::engine::Read::NeedsKey) => continue,
                            Ok(crate::engine::Read::Imported) => {
                                changes
                                    .documents
                                    .insert((workspace, snapshot.tbs.header.resource));
                                crate::engine::Unread::No
                            }
                            Ok(crate::engine::Read::Unchanged) => crate::engine::Unread::No,
                            Err(Error::Store(error)) => return Err(Error::Store(error)),
                            Err(_) => crate::engine::Unread::Unreadable,
                        }
                    }
                    Ok(AnyObject::SnapshotV2(snapshot)) => {
                        match engine.receive_snapshot_v2(workspace, &snapshot) {
                            Ok(crate::engine::Read::NeedsKey) => continue,
                            Ok(crate::engine::Read::Imported) => {
                                changes
                                    .documents
                                    .insert((workspace, snapshot.tbs.header.resource));
                                crate::engine::Unread::No
                            }
                            Ok(crate::engine::Read::Unchanged) => crate::engine::Unread::No,
                            Err(Error::Store(error)) => return Err(Error::Store(error)),
                            Err(_) => crate::engine::Unread::Unreadable,
                        }
                    }
                    Ok(AnyObject::UpdateBatch(batch)) => {
                        match engine.receive_update_batch(workspace, &batch) {
                            Ok(crate::engine::Read::NeedsKey) => continue,
                            Ok(crate::engine::Read::Imported) => {
                                changes
                                    .documents
                                    .insert((workspace, batch.tbs.header.resource));
                                crate::engine::Unread::No
                            }
                            Ok(crate::engine::Read::Unchanged) => crate::engine::Unread::No,
                            Err(Error::Store(error)) => return Err(Error::Store(error)),
                            Err(_) => crate::engine::Unread::Unreadable,
                        }
                    }
                    Ok(AnyObject::UpdateBatchV2(batch)) => {
                        match engine.receive_update_batch_v2(workspace, &batch) {
                            Ok(crate::engine::Read::NeedsKey) => continue,
                            Ok(crate::engine::Read::Imported) => {
                                changes
                                    .documents
                                    .insert((workspace, batch.tbs.header.resource));
                                crate::engine::Unread::No
                            }
                            Ok(crate::engine::Read::Unchanged) => crate::engine::Unread::No,
                            Err(Error::Store(error)) => return Err(Error::Store(error)),
                            Err(_) => crate::engine::Unread::Unreadable,
                        }
                    }
                    _ => crate::engine::Unread::No,
                };
                engine.store().connection().execute(
                    "UPDATE objects SET unread = ?1,
                       reason = CASE WHEN ?1 = 2 THEN 'unreadable' ELSE reason END
                     WHERE scope_kind = 1 AND scope_id = ?2 AND position = ?3",
                    params![unread as i64, workspace.0.to_vec(), position],
                )?;
            }
            Ok(())
        })
    }

    /// Opens again the accepted workspace key deliveries of a workspace, for
    /// a device that could not open them when they arrived.
    pub(crate) fn reread_deliveries(
        &mut self,
        workspace: Id,
        changes: &mut crate::Changes,
    ) -> Result<(), Error> {
        let mut deliveries_v1 = Vec::new();
        let mut deliveries_v2 = Vec::new();
        {
            let mut statement = self.store().connection().prepare(
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 AND object_type IN (?2, ?3) AND status = ?4 ORDER BY position",
            )?;
            let rows = statement.query_map(
                params![
                    workspace.0.to_vec(),
                    refmd_protocol::sync::ObjectType::WorkspaceKeyDelivery.value() as i64,
                    refmd_protocol::sync::ObjectType::WorkspaceKeyDeliveryV2.value() as i64,
                    crate::engine::Status::Accepted as i64,
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows {
                if let Ok(object) =
                    refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&row?)
                {
                    match object.parse() {
                        Ok(AnyObject::WorkspaceKeyDelivery(delivery)) => {
                            deliveries_v1.push(delivery);
                        }
                        Ok(AnyObject::WorkspaceKeyDeliveryV2(delivery)) => {
                            deliveries_v2.push(delivery);
                        }
                        _ => {}
                    }
                }
            }
        }
        let mut received = false;
        for delivery in deliveries_v1 {
            received |= self.receive_workspace_key(workspace, &delivery)?;
        }
        for delivery in deliveries_v2 {
            received |= self.receive_workspace_key_v2(workspace, &delivery)?;
        }
        if received {
            changes.workspaces.insert(workspace);
            self.reread_with_new_key(workspace, changes)?;
        }
        Ok(())
    }

    /// Recovers the keys of the epochs before `epoch` from the chain that each
    /// key replacement carries (key hierarchy, section 5.1), so that a member
    /// added after a replacement reads what earlier epochs protect.
    pub(crate) fn recover_earlier_epochs(
        &self,
        workspace: Id,
        epoch: u64,
        key: &[u8; 32],
    ) -> Result<(), Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(());
        };
        let mut chained = std::collections::BTreeMap::new();
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2",
        )?;
        let rows = statement.query_map(
            params![
                workspace.0.to_vec(),
                refmd_protocol::sync::ObjectType::AuthorizationEntry.value() as i64,
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        for row in rows {
            let Ok(object) = refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&row?)
            else {
                continue;
            };
            if let Ok(AnyObject::AuthorizationEntry(entry)) = object.parse()
                && let Operation::ReplaceWorkspaceKey(replacement) = &entry.tbs.operation
            {
                chained.insert(replacement.epoch, replacement.previous_key.clone());
            }
        }
        let mut current = Zeroizing::new(*key);
        let mut epoch = epoch;
        while epoch > 0 {
            let Some(previous) = chained.get(&epoch) else {
                break;
            };
            let context = WorkspaceEpoch { workspace, epoch };
            let Ok(earlier) =
                refmd_protocol::keys::unchain_workspace_key(&current, &context, previous)
            else {
                break;
            };
            let earlier: [u8; 32] = *earlier;
            let check = view
                .frozen_legacy_v1()
                .and_then(|legacy| legacy.log().current().epoch_key_check(epoch - 1));
            let expected = workspace_key_check(
                &WorkspaceEpoch {
                    workspace,
                    epoch: epoch - 1,
                },
                &earlier,
            );
            if check != Some(&expected) {
                break;
            }
            connection.execute(
                "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                params![workspace.0.to_vec(), (epoch - 1) as i64, earlier.to_vec()],
            )?;
            current = Zeroizing::new(earlier);
            epoch -= 1;
        }
        Ok(())
    }

    /// The latest version of every resource key of a workspace held on this
    /// device: the verified version, or for a resource whose keys the server
    /// has not returned yet, the version created here.
    pub(crate) fn resource_key_heads(&self, workspace: Id) -> Result<Vec<KeyedVersion>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let mut statement = self.store().connection().prepare(
            "SELECT resource, max(version) FROM resource_keys WHERE workspace = ?1 GROUP BY resource",
        )?;
        let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut heads = Vec::new();
        for row in rows {
            let (resource, local) = row?;
            let Ok(resource) = resource.try_into().map(Id) else {
                continue;
            };
            let version = match view
                .frozen_legacy_v1()
                .and_then(|legacy| legacy.resource_keys(&resource))
            {
                Some(versions) => match versions.versions.iter().map(|v| v.version).max() {
                    Some(version) => version,
                    None => continue,
                },
                None => local as u64,
            };
            if let Some(key) =
                document::resource_key(self.store().connection(), workspace, resource, version)?
            {
                heads.push((resource, version, Zeroizing::new(key)));
            }
        }
        Ok(heads)
    }
}
