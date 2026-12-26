//! Ingestion, view admission, and document update/snapshot import for guests.

use refmd_protocol::acceptance::Context;
use refmd_protocol::federation::{FederatedWorkspaceView, open_snapshot_v2, open_update_batch_v2};
use refmd_protocol::keys::crdt_peer;
use refmd_protocol::sync::{AnyObject, Object, ObjectBatch, Submission};
use refmd_protocol::wire::encode;
use rusqlite::params;

use super::GuestEngine;
use super::attachments::content_resource;
use crate::engine::Status;
use crate::{Changes, Error, Scope, document};

impl GuestEngine {
    /// Stores and evaluates the objects of a batch from the link channel.
    pub fn ingest(&mut self, batch: &ObjectBatch) -> Result<Changes, Error> {
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut changes = Changes::default();
        // Excerpts of one key batch share its position; each is a part.
        let mut previous: Option<(u64, i64)> = None;
        let mut rows = Vec::with_capacity(batch.objects.len());
        let mut max_position: Option<u64> = None;
        for stored in &batch.objects {
            let part = match previous {
                Some((position, part)) if position == stored.position => part + 1,
                _ => 0,
            };
            previous = Some((stored.position, part));
            let status = self.evaluate(&stored.object, &mut changes)?;
            let resource = content_resource(&stored.object);
            max_position = Some(max_position.map_or(stored.position, |m| m.max(stored.position)));
            rows.push((stored, part, status, resource));
        }
        if !rows.is_empty() {
            self.store.transaction(|transaction| -> Result<(), Error> {
                let mut insert_obj = transaction.prepare_cached(
                    "INSERT OR IGNORE INTO objects (scope_kind, scope_id, position, part, object_type, object, stored_at, resource, status)
                     VALUES (?1, ?2, ?3, ?9, ?4, ?5, ?6, ?7, ?8)",
                )?;
                for (stored, part, status, resource) in rows {
                    insert_obj.execute(params![
                        kind,
                        id.to_vec(),
                        stored.position as i64,
                        stored.object.object_type.value(),
                        encode(&stored.object),
                        stored.stored as i64,
                        resource.map(|resource| resource.0.to_vec()),
                        status as i64,
                        part
                    ])?;
                }
                if let Some(pos) = max_position {
                    transaction.execute(
                        "INSERT INTO cursors (scope_kind, scope_id, position) VALUES (?1, ?2, ?3)
                         ON CONFLICT (scope_kind, scope_id) DO UPDATE SET position = max(position, excluded.position)",
                        params![kind, id.to_vec(), pos as i64],
                    )?;
                }
                Ok(())
            })?;
        }
        let min_advance =
            (!batch.caught_up).then_some(crate::engine::bootstrap::INGEST_CHECKPOINT_INTERVAL);
        self.maybe_save_checkpoint(min_advance)?;
        changes.extend(self.receive_keys()?);
        Ok(changes)
    }

    /// Admits one object to the view, creating the view from the first
    /// authorization entry. Returns whether it was admitted.
    pub(super) fn admit(&mut self, object: &Object) -> bool {
        match &mut self.view {
            Some(view) => view
                .apply(&Submission {
                    objects: vec![object.clone()],
                })
                .is_ok(),
            None => match object.parse() {
                // The log is the link's workspace's, whose identifier the
                // link names.
                Ok(AnyObject::AuthorizationEntry(entry))
                    if entry.tbs.workspace == self.workspace =>
                {
                    match FederatedWorkspaceView::create_legacy_v1(&entry, self.accounts.clone()) {
                        Ok(view) => {
                            self.view = Some(view.for_guest());
                            true
                        }
                        Err(_) => false,
                    }
                }
                Ok(AnyObject::AuthorizationEntryV2(entry))
                    if entry.tbs.workspace == self.workspace =>
                {
                    match FederatedWorkspaceView::create_v2(&entry, self.accounts.clone()) {
                        Ok(view) => {
                            self.view = Some(view.for_guest());
                            true
                        }
                        Err(_) => false,
                    }
                }
                _ => false,
            },
        }
    }

    pub(super) fn evaluate(
        &mut self,
        object: &Object,
        changes: &mut Changes,
    ) -> Result<Status, Error> {
        if self.view.is_none() {
            match object.parse() {
                Ok(AnyObject::AuthorizationEntry(entry))
                    if entry.tbs.workspace != self.workspace =>
                {
                    return Ok(Status::Rejected);
                }
                Ok(AnyObject::AuthorizationEntryV2(entry))
                    if entry.tbs.workspace != self.workspace =>
                {
                    return Ok(Status::Rejected);
                }
                _ => {}
            }
        }
        if !self.admit(object) {
            return Ok(Status::Pending);
        }
        match object.parse() {
            Ok(
                AnyObject::AuthorizationEntry(_)
                | AnyObject::AuthorizationEntryV2(_)
                | AnyObject::GuestProfile(_)
                | AnyObject::GuestProfileV2(_),
            ) => {
                changes.workspaces.insert(self.workspace);
            }
            // A change that does not open is set aside; later ones are still
            // read.
            Ok(AnyObject::UpdateBatch(batch)) => match self.import_legacy(&batch) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, batch.tbs.header.resource));
                }
                Ok(false) => {}
                Err(_) => return Ok(Status::Rejected),
            },
            Ok(AnyObject::UpdateBatchV2(batch)) => match self.import(&batch) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, batch.tbs.header.resource));
                }
                Ok(false) => {}
                Err(_) => return Ok(Status::Rejected),
            },
            Ok(AnyObject::Snapshot(snapshot)) => match self.import_legacy_snapshot(&snapshot) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, snapshot.tbs.header.resource));
                }
                Ok(false) => {}
                Err(_) => return Ok(Status::Rejected),
            },
            Ok(AnyObject::SnapshotV2(snapshot)) => match self.import_snapshot(&snapshot) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, snapshot.tbs.header.resource));
                }
                Ok(false) => {}
                Err(_) => return Ok(Status::Rejected),
            },
            _ => {}
        }
        Ok(Status::Accepted)
    }

    /// Imports an accepted update batch of another signer, if the key of its
    /// version is held.
    fn import_legacy(&self, batch: &refmd_protocol::content::UpdateBatch) -> Result<bool, Error> {
        let header = &batch.tbs.header;
        if header.signer.certificate == self.certificate_hash {
            return Ok(false);
        }
        let connection = self.store.connection();
        let Some(key) = document::resource_key(
            connection,
            self.workspace,
            header.resource,
            header.key_version,
        )?
        else {
            return Ok(false);
        };
        let Some(legacy) = self.view.as_ref().and_then(|v| v.frozen_legacy_v1()) else {
            return Ok(false);
        };
        let Ok(signer) = Context::new(legacy.log(), legacy.directory()).signer(&header.signer)
        else {
            return Ok(false);
        };
        let signing_key = signer.signing_key.clone();
        let mut document = document::load(
            connection,
            self.workspace,
            header.resource,
            &self.certificate_hash,
        )?;
        document::import(connection, &mut document, batch, &signing_key, &key)
    }

    fn import(&self, batch: &refmd_protocol::federation::UpdateBatchV2) -> Result<bool, Error> {
        let header = &batch.tbs.header;
        if header.signer.certificate == self.certificate_hash {
            return Ok(false);
        }
        let connection = self.store.connection();
        let Some(key) = crate::federation::load_resource_key_in(
            connection,
            self.workspace,
            header.resource,
            header.resource_key_id,
        )?
        else {
            return Ok(false);
        };
        let Some(view) = &self.view else {
            return Ok(false);
        };
        let Some(signing_key) = view.signer_public_key_v2(&header.signer) else {
            return Ok(false);
        };
        let update = open_update_batch_v2(batch, &signing_key, &key)?;
        let mut document = document::load(
            connection,
            self.workspace,
            header.resource,
            &self.certificate_hash,
        )?;
        let changed = document.import_from(
            &update,
            crdt_peer(header.resource, &header.signer.certificate),
        )?;
        if changed {
            document::save(connection, self.workspace, header.resource, &mut document)?;
        }
        Ok(changed)
    }

    fn import_legacy_snapshot(
        &self,
        snapshot: &refmd_protocol::content::Snapshot,
    ) -> Result<bool, Error> {
        let header = &snapshot.tbs.header;
        if header.signer.certificate == self.certificate_hash {
            return Ok(false);
        }
        let connection = self.store.connection();
        let Some(key) = document::resource_key(
            connection,
            self.workspace,
            header.resource,
            header.key_version,
        )?
        else {
            return Ok(false);
        };
        let Some(legacy) = self.view.as_ref().and_then(|v| v.frozen_legacy_v1()) else {
            return Ok(false);
        };
        let Ok(signer) = Context::new(legacy.log(), legacy.directory()).signer(&header.signer)
        else {
            return Ok(false);
        };
        let signing_key = signer.signing_key.clone();
        let mut document = document::load(
            connection,
            self.workspace,
            header.resource,
            &self.certificate_hash,
        )?;
        let changed =
            document::import_snapshot_unsaved(&mut document, snapshot, &signing_key, &key)?;
        if changed {
            document::save(connection, self.workspace, header.resource, &mut document)?;
        }
        Ok(changed)
    }

    fn import_snapshot(
        &self,
        snapshot: &refmd_protocol::federation::SnapshotV2,
    ) -> Result<bool, Error> {
        let header = &snapshot.tbs.header;
        if header.signer.certificate == self.certificate_hash {
            return Ok(false);
        }
        let connection = self.store.connection();
        let Some(key) = crate::federation::load_resource_key_in(
            connection,
            self.workspace,
            header.resource,
            header.resource_key_id,
        )?
        else {
            return Ok(false);
        };
        let Some(view) = &self.view else {
            return Ok(false);
        };
        let Some(signing_key) = view.signer_public_key_v2(&header.signer) else {
            return Ok(false);
        };
        let state = open_snapshot_v2(snapshot, &signing_key, &key)?;
        let mut document = document::load(
            connection,
            self.workspace,
            header.resource,
            &self.certificate_hash,
        )?;
        let changed = document.import_from(
            &state,
            crdt_peer(header.resource, &header.signer.certificate),
        )?;
        if changed {
            document::save(connection, self.workspace, header.resource, &mut document)?;
        }
        Ok(changed)
    }
}
