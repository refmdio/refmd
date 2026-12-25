//! Read-only key recovery and unread-object replay when new workspace or
//! resource keys arrive.

use refmd_protocol::authorization::Operation;
use refmd_protocol::keys::{WorkspaceEpoch, workspace_key_check};
use refmd_protocol::sync::AnyObject;
use refmd_protocol::wire::Id;
use rusqlite::params;
use zeroize::Zeroizing;

use crate::{Engine, Error};

impl Engine {
    /// Reads again the accepted resource key batches and updates of a
    /// workspace after a new workspace key arrived, for those that arrived
    /// before it.
    pub(crate) fn reread_with_new_key(
        &mut self,
        workspace: Id,
        changes: &mut crate::Changes,
    ) -> Result<(), Error> {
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
        let content_for_deferral: Vec<refmd_protocol::sync::StoredObject> = objects
            .iter()
            .filter(|(_, obj)| {
                !matches!(
                    obj.object_type,
                    refmd_protocol::sync::ObjectType::ResourceKeys
                        | refmd_protocol::sync::ObjectType::ResourceKeysV2
                )
            })
            .map(|(pos, obj)| refmd_protocol::sync::StoredObject {
                position: *pos as u64,
                stored: 0,
                object: obj.clone(),
            })
            .collect();
        self.in_batch(|engine| {
            let saved_deferred = std::mem::take(&mut engine.deferred);
            let result = (|| -> Result<(), Error> {
                let (v1_plan, v2_plan) = engine.plan_deferral(workspace, &content_for_deferral)?;
                engine.deferred.snapshots = v1_plan;
                engine.deferred.snapshots_v2 = v2_plan;
                for (position, object) in objects {
                    let unread = match object.parse() {
                        Ok(AnyObject::ResourceKeys(keys)) => {
                            if engine
                                .workspace_key(workspace, keys.batch.tbs.epoch)?
                                .is_none()
                            {
                                continue;
                            }
                            for resource in engine.receive_legacy_resource_keys(workspace, &keys)? {
                                changes.documents.insert((workspace, resource));
                            }
                            crate::engine::Unread::No
                        }
                        Ok(AnyObject::ResourceKeysV2(keys)) => {
                            if engine
                                .load_workspace_key(workspace, keys.batch.tbs.workspace_key_id)?
                                .is_none()
                            {
                                continue;
                            }
                            for resource in engine.receive_resource_keys(workspace, &keys)? {
                                changes.documents.insert((workspace, resource));
                            }
                            crate::engine::Unread::No
                        }
                        Ok(AnyObject::Snapshot(snapshot)) => {
                            match engine.receive_legacy_snapshot(workspace, &snapshot) {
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
                        Ok(AnyObject::UpdateBatch(batch)) => {
                            if engine.defer_update(workspace, position as u64, &batch) {
                                changes
                                    .documents
                                    .insert((workspace, batch.tbs.header.resource));
                                crate::engine::Unread::No
                            } else {
                                match engine.receive_legacy_update_batch(workspace, &batch) {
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
                        }
                        Ok(AnyObject::UpdateBatchV2(batch)) => {
                            if engine.defer_update_v2(workspace, position as u64, &batch) {
                                changes
                                    .documents
                                    .insert((workspace, batch.tbs.header.resource));
                                crate::engine::Unread::No
                            } else {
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
                engine.read_all_set_aside()?;
                Ok(())
            })();
            engine.deferred = saved_deferred;
            result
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
            let mut statement = self.store().connection().prepare_cached(
                "SELECT position, part, object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1
                   AND object_type IN (?2, ?3) AND status = ?4",
            )?;
            let rows = statement.query_map(
                params![
                    workspace.0.as_slice(),
                    refmd_protocol::sync::ObjectType::WorkspaceKeyDelivery.value() as i64,
                    refmd_protocol::sync::ObjectType::WorkspaceKeyDeliveryV2.value() as i64,
                    crate::engine::Status::Accepted as i64,
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )?;
            let mut raw_rows = Vec::new();
            for row in rows {
                raw_rows.push(row?);
            }
            raw_rows.sort_by_key(|(pos, part, _)| (*pos, *part));
            for (_, _, bytes) in raw_rows {
                if let Ok(object) =
                    refmd_protocol::wire::decode::<refmd_protocol::sync::Object>(&bytes)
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
            received |= self.receive_legacy_workspace_key(workspace, &delivery)?;
        }
        for delivery in deliveries_v2 {
            received |= self.receive_workspace_key(workspace, &delivery)?;
        }
        if received {
            changes.workspaces.insert(workspace);
            self.reread_with_new_key(workspace, changes)?;
        }
        Ok(())
    }

    /// Recovers the keys of legacy v1 epochs before `epoch` from the chain that
    /// each key replacement carries (read-only historical decryption).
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
            let inserted = connection.execute(
                "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                params![workspace.0.to_vec(), (epoch - 1) as i64, earlier.to_vec()],
            )?;
            if inserted > 0 {
                self.bump_name_generation();
            }
            current = Zeroizing::new(earlier);
            epoch -= 1;
        }
        Ok(())
    }
}
