//! Snapshots of documents (sync, section 8.2; key hierarchy, section 6.2):
//! writing one when enough changes accumulated since the last, and taking
//! one in as the base of a document instead of the changes it covers.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::acceptance::covers;
use refmd_protocol::authorization::Permission;
use refmd_protocol::content::{Coverage, Snapshot, UpdateBatch};
use refmd_protocol::federation::{
    ContentHeaderV2, SnapshotV2, UpdateBatchV2, open_snapshot_v2, seal_snapshot_v2,
};
use refmd_protocol::keys::crdt_peer;
use refmd_protocol::sync::{AnyObject, Object, ObjectType, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Hash, Id, Timestamp, decode};
use rusqlite::{OptionalExtension, params};

use crate::engine::{Read, Unread};
use crate::{Engine, Error, Scope, counters, document, outbox};

/// A snapshot is written once this many update batches, or this many bytes
/// of them, accumulated since the last snapshot; each device waits for up to
/// `SPREAD` more batches, chosen from its peer identifier, so that editors of
/// one document rarely write snapshots of the same changes.
const BATCHES: u64 = 100;
const SPREAD: u64 = 50;
const BYTES: u64 = 256 * 1024;

/// A batch of objects defers reading the update batches of a resource that a
/// later snapshot in the same batch covers, if the document is not stored
/// yet or at least this many of them would be skipped.
const DEFER_AT_LEAST: usize = 20;

/// Whether a v2 snapshot covers a v2 content header.
fn covers_v2(snapshot: &SnapshotV2, header: &ContentHeaderV2) -> bool {
    header.workspace == snapshot.tbs.header.workspace
        && header.resource == snapshot.tbs.header.resource
        && snapshot.tbs.covers.iter().any(|coverage| {
            coverage.sender_certificate == header.signer.certificate
                && header.sequence <= coverage.last_sequence
        })
}

/// The update batches of one resource set aside while a batch of objects is
/// taken in, for a snapshot later in it.
#[derive(Default)]
pub(crate) struct Deferred {
    /// The position of the last legacy v1 snapshot of each resource in the batch.
    pub snapshots: BTreeMap<(Id, Id), u64>,
    /// The legacy v1 update batches set aside, with their positions.
    pub batches: BTreeMap<(Id, Id), Vec<(u64, UpdateBatch)>>,
    /// The position of the last v2 snapshot of each resource in the batch.
    pub snapshots_v2: BTreeMap<(Id, Id), u64>,
    /// The v2 update batches set aside, with their positions.
    pub batches_v2: BTreeMap<(Id, Id), Vec<(u64, UpdateBatchV2)>>,
}

impl Engine {
    /// Decides, before a batch of objects of `workspace` is evaluated, for
    /// which resources the update batches that a later snapshot covers are
    /// set aside (for both legacy v1 and v2 content objects).
    #[allow(clippy::type_complexity)]
    pub(crate) fn plan_deferral(
        &self,
        workspace: Id,
        objects: &[refmd_protocol::sync::StoredObject],
    ) -> Result<(BTreeMap<(Id, Id), u64>, BTreeMap<(Id, Id), u64>), Error> {
        const SNAPSHOT: u16 = ObjectType::Snapshot.value();
        const UPDATE_BATCH: u16 = ObjectType::UpdateBatch.value();
        const SNAPSHOT_V2: u16 = ObjectType::SnapshotV2.value();
        const UPDATE_BATCH_V2: u16 = ObjectType::UpdateBatchV2.value();

        let mut last_snapshot: BTreeMap<Id, (u64, Snapshot)> = BTreeMap::new();
        let mut last_snapshot_v2: BTreeMap<Id, (u64, SnapshotV2)> = BTreeMap::new();
        for stored in objects {
            let kind = stored.object.object_type.value();
            if kind == SNAPSHOT {
                if let Ok(AnyObject::Snapshot(snapshot)) = stored.object.parse()
                    && snapshot.tbs.header.workspace == workspace
                {
                    last_snapshot.insert(snapshot.tbs.header.resource, (stored.position, snapshot));
                }
            } else if kind == SNAPSHOT_V2
                && let Ok(AnyObject::SnapshotV2(snapshot)) = stored.object.parse()
                && snapshot.tbs.header.workspace == workspace
            {
                last_snapshot_v2.insert(snapshot.tbs.header.resource, (stored.position, snapshot));
            }
        }

        let mut plan = BTreeMap::new();
        for (resource, (position, snapshot)) in last_snapshot {
            let covered = objects
                .iter()
                .filter(|stored| {
                    stored.position < position && stored.object.object_type.value() == UPDATE_BATCH
                })
                .filter(|stored| match stored.object.parse() {
                    Ok(AnyObject::UpdateBatch(batch)) => {
                        batch.tbs.header.resource == resource
                            && covers(&snapshot, &batch.tbs.header)
                    }
                    _ => false,
                })
                .count();
            if covered > 0
                && (covered >= DEFER_AT_LEAST
                    || !document::is_stored(self.store().connection(), workspace, resource)?)
            {
                plan.insert((workspace, resource), position);
            }
        }

        let mut plan_v2 = BTreeMap::new();
        for (resource, (position, snapshot)) in last_snapshot_v2 {
            let covered = objects
                .iter()
                .filter(|stored| {
                    stored.position < position
                        && stored.object.object_type.value() == UPDATE_BATCH_V2
                })
                .filter(|stored| match stored.object.parse() {
                    Ok(AnyObject::UpdateBatchV2(batch)) => {
                        batch.tbs.header.resource == resource
                            && covers_v2(&snapshot, &batch.tbs.header)
                    }
                    _ => false,
                })
                .count();
            if covered > 0
                && (covered >= DEFER_AT_LEAST
                    || !document::is_stored(self.store().connection(), workspace, resource)?)
            {
                plan_v2.insert((workspace, resource), position);
            }
        }
        Ok((plan, plan_v2))
    }

    /// Sets an accepted legacy v1 update batch aside if a later snapshot of
    /// the batch being taken in may cover it. Returns whether it did.
    pub(crate) fn defer_update(
        &mut self,
        workspace: Id,
        position: u64,
        batch: &UpdateBatch,
    ) -> bool {
        let key = (workspace, batch.tbs.header.resource);
        match self.deferred.snapshots.get(&key) {
            Some(snapshot) if position < *snapshot => {
                self.deferred
                    .batches
                    .entry(key)
                    .or_default()
                    .push((position, batch.clone()));
                true
            }
            _ => false,
        }
    }

    /// Sets an accepted v2 update batch aside if a later `SnapshotV2` of the
    /// batch being taken in may cover it. Returns whether it did.
    pub(crate) fn defer_update_v2(
        &mut self,
        workspace: Id,
        position: u64,
        batch: &UpdateBatchV2,
    ) -> bool {
        let key = (workspace, batch.tbs.header.resource);
        match self.deferred.snapshots_v2.get(&key) {
            Some(snapshot) if position < *snapshot => {
                self.deferred
                    .batches_v2
                    .entry(key)
                    .or_default()
                    .push((position, batch.clone()));
                true
            }
            _ => false,
        }
    }

    /// Takes in an accepted snapshot of another sender: its state is merged
    /// into the document, and any v2 update batches set aside for it are read
    /// unless this snapshot was successfully decrypted and imported and covers
    /// them.
    pub(crate) fn receive_snapshot(
        &mut self,
        workspace: Id,
        snapshot: &SnapshotV2,
    ) -> Result<Read, Error> {
        let header = &snapshot.tbs.header;
        let target = (workspace, header.resource);
        let result = self.import_snapshot_v2(workspace, snapshot);
        let set_aside = self.deferred.batches_v2.remove(&target).unwrap_or_default();
        let imported = matches!(result, Ok(Read::Imported) | Ok(Read::Unchanged));
        for (position, batch) in set_aside {
            if imported && covers_v2(snapshot, &batch.tbs.header) {
                continue;
            }
            self.read_set_aside_v2(workspace, position, &batch)?;
        }
        result
    }

    fn import_snapshot_v2(&mut self, workspace: Id, snapshot: &SnapshotV2) -> Result<Read, Error> {
        let header = &snapshot.tbs.header;
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(Read::NeedsKey);
        };
        if header.signer.certificate == own_certificate {
            return Ok(Read::Unchanged);
        }
        let Some(key) =
            self.load_resource_key(workspace, header.resource, header.resource_key_id)?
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
        let meta = loro::LoroDoc::decode_import_blob_meta(&plaintext, true)
            .map_err(|_| Error::Internal("snapshot"))?;
        if !matches!(
            meta.mode,
            loro::EncodedBlobMode::Snapshot | loro::EncodedBlobMode::ShallowSnapshot
        ) {
            return Err(Error::Internal("snapshot"));
        }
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

    /// Takes in a legacy snapshot of another sender: its state is merged
    /// into the document, and the update batches set aside for it are read
    /// unless it covers them.
    pub(crate) fn receive_legacy_snapshot(
        &mut self,
        workspace: Id,
        snapshot: &Snapshot,
    ) -> Result<Read, Error> {
        let header = &snapshot.tbs.header;
        let target = (workspace, header.resource);
        let result = self.import_snapshot(workspace, snapshot);
        let set_aside = self.deferred.batches.remove(&target).unwrap_or_default();
        let imported = matches!(result, Ok(Read::Imported) | Ok(Read::Unchanged));
        for (position, batch) in set_aside {
            if imported && covers(snapshot, &batch.tbs.header) {
                continue;
            }
            self.read_set_aside(workspace, position, &batch)?;
        }
        result
    }

    fn import_snapshot(&mut self, workspace: Id, snapshot: &Snapshot) -> Result<Read, Error> {
        let header = &snapshot.tbs.header;
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(Read::NeedsKey);
        };
        // This device wrote it from the state it holds.
        if header.signer.certificate == own_certificate {
            return Ok(Read::Unchanged);
        }
        let Some(key) = document::resource_key(
            self.store().connection(),
            workspace,
            header.resource,
            header.key_version,
        )?
        else {
            return Ok(Read::NeedsKey);
        };
        let Some(legacy) = self
            .workspace(&workspace)
            .and_then(|view| view.frozen_legacy_v1())
        else {
            return Ok(Read::NeedsKey);
        };
        let context = refmd_protocol::acceptance::Context::new(legacy.log(), legacy.directory());
        let signing_key = context
            .signer(&header.signer)
            .map_err(|_| Error::Internal("signer"))?
            .signing_key
            .clone();
        let mut document = self.take_document(workspace, header.resource, &own_certificate)?;
        let imported =
            document::import_snapshot_unsaved(&mut document, snapshot, &signing_key, &key);
        self.put_document(
            workspace,
            header.resource,
            document,
            matches!(imported, Ok(true)),
        )?;
        Ok(if imported? {
            Read::Imported
        } else {
            Read::Unchanged
        })
    }

    /// Reads an update batch that was set aside, and records the result.
    fn read_set_aside(
        &mut self,
        workspace: Id,
        position: u64,
        batch: &UpdateBatch,
    ) -> Result<(), Error> {
        let unread = match self.receive_legacy_update_batch(workspace, batch) {
            Ok(Read::NeedsKey) => Unread::NeedsKey,
            Ok(_) => Unread::No,
            Err(Error::Store(error)) => return Err(Error::Store(error)),
            Err(_) => Unread::Unreadable,
        };
        if unread != Unread::No {
            self.store().connection().execute(
                "UPDATE objects SET unread = ?1,
                   reason = CASE WHEN ?1 = 2 THEN 'unreadable' ELSE reason END
                 WHERE scope_kind = 1 AND scope_id = ?2 AND position = ?3",
                params![unread as i64, workspace.0.to_vec(), position as i64],
            )?;
        }
        Ok(())
    }

    /// Reads a v2 update batch that was set aside, and records the result.
    fn read_set_aside_v2(
        &mut self,
        workspace: Id,
        position: u64,
        batch: &UpdateBatchV2,
    ) -> Result<(), Error> {
        let unread = match self.receive_update_batch(workspace, batch) {
            Ok(Read::NeedsKey) => Unread::NeedsKey,
            Ok(_) => Unread::No,
            Err(Error::Store(error)) => return Err(Error::Store(error)),
            Err(_) => Unread::Unreadable,
        };
        if unread != Unread::No {
            self.store().connection().execute(
                "UPDATE objects SET unread = ?1,
                   reason = CASE WHEN ?1 = 2 THEN 'unreadable' ELSE reason END
                 WHERE scope_kind = 1 AND scope_id = ?2 AND position = ?3",
                params![unread as i64, workspace.0.to_vec(), position as i64],
            )?;
        }
        Ok(())
    }

    /// Reads the update batches still set aside at the end of a batch of
    /// objects, whose snapshot was not accepted.
    pub(crate) fn read_all_set_aside(&mut self) -> Result<(), Error> {
        let set_aside = std::mem::take(&mut self.deferred.batches);
        for ((workspace, _), batches) in set_aside {
            for (position, batch) in batches {
                self.read_set_aside(workspace, position, &batch)?;
            }
        }
        let set_aside_v2 = std::mem::take(&mut self.deferred.batches_v2);
        for ((workspace, _), batches) in set_aside_v2 {
            for (position, batch) in batches {
                self.read_set_aside_v2(workspace, position, &batch)?;
            }
        }
        Ok(())
    }

    /// Writes snapshots of the documents in `candidates` for which enough
    /// changes accumulated since the last snapshot (sync, section 8.2).
    /// Returns how many it queued.
    pub(crate) fn write_due_snapshots(
        &mut self,
        candidates: BTreeSet<(Id, Id)>,
        created: Timestamp,
    ) -> Result<usize, Error> {
        let mut written = 0;
        for (workspace, resource) in candidates {
            if self.write_snapshot_if_due(workspace, resource, created)? {
                written += 1;
            }
        }
        Ok(written)
    }

    fn write_snapshot_if_due(
        &mut self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(false);
        };
        if !self
            .permissions(workspace)
            .is_some_and(|permissions| permissions.contains(Permission::Edit))
        {
            self.healing_snapshots.remove(&(workspace, resource));
            return Ok(false);
        }
        // Changes of this device still to be sent would be in the state but
        // not in the coverage.
        if self.has_outbox(Scope::Workspace(workspace))? {
            return Ok(false);
        }
        let connection = self.store().connection();
        if !document::is_stored(connection, workspace, resource)? {
            self.healing_snapshots.remove(&(workspace, resource));
            return Ok(false);
        }
        let key = params![
            workspace.0.to_vec(),
            resource.0.to_vec(),
            ObjectType::UpdateBatch.value() as i64,
            ObjectType::UpdateBatchV2.value() as i64,
            ObjectType::Snapshot.value() as i64,
            ObjectType::SnapshotV2.value() as i64,
        ];
        let (batches, bytes): (u64, u64) = connection.query_row(
            "SELECT count(*), coalesce(sum(length(object)), 0)
             FROM objects INDEXED BY objects_by_resource_type_pos
             WHERE scope_id = ?1 AND resource = ?2 AND scope_kind = 1
               AND object_type IN (?3, ?4) AND status = 1
               AND position > coalesce((SELECT max(position)
                 FROM objects INDEXED BY objects_by_resource_type_pos
                 WHERE scope_id = ?1 AND resource = ?2 AND scope_kind = 1
                   AND object_type IN (?5, ?6) AND status = 1), 0)",
            key,
            |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as u64)),
        )?;
        let healing = self.healing_snapshots.contains(&(workspace, resource));
        let spread = crdt_peer(resource, &own_certificate) % SPREAD;
        if !healing && batches < BATCHES + spread && bytes < BYTES {
            return Ok(false);
        }
        let Some(covers) = self.coverage(workspace, resource, &own_certificate)? else {
            return Ok(false);
        };
        let Some(view) = self.workspace(&workspace) else {
            self.healing_snapshots.remove(&(workspace, resource));
            return Ok(false);
        };
        if !view.is_v2() {
            self.healing_snapshots.remove(&(workspace, resource));
            return Ok(false);
        }
        let Some(rk_id) = view.active_resource_key_ids(&resource).into_iter().next() else {
            return Ok(false);
        };
        let Some(rk) = self.load_resource_key(workspace, resource, rk_id)? else {
            return Ok(false);
        };
        let (device, signer) = self.content_signer(workspace)?;
        let doc = document::load(
            self.store().connection(),
            workspace,
            resource,
            &signer.certificate,
        )?;
        let state = doc.snapshot()?;
        // Skip snapshot emission if the encrypted SnapshotV2 + Submission
        // framing would exceed the 8 MiB wire structure ceiling (avoiding
        // Writer::opaque panics and server decode rejections on bloated docs).
        let estimated_wire_bytes = state
            .len()
            .saturating_add(covers.len().saturating_mul(64))
            .saturating_add(32 * 1024);
        if estimated_wire_bytes > refmd_protocol::wire::codec::MAX_STRUCTURE_SIZE {
            self.healing_snapshots.remove(&(workspace, resource));
            return Ok(false);
        }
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
        self.healing_snapshots.remove(&(workspace, resource));
        Ok(true)
    }

    /// The changes of each sender that the stored state of a document holds,
    /// as the coverage of a snapshot of it: for each signer, the last header
    /// sequence number up to which every accepted update batch was read or
    /// is covered by a snapshot read before. `None` while changes of this
    /// device have not come back from the server.
    fn coverage(
        &self,
        workspace: Id,
        resource: Id,
        own_certificate: &Hash,
    ) -> Result<Option<Vec<Coverage>>, Error> {
        let connection = self.store().connection();
        let mut statement = connection.prepare(
            "SELECT object_type, status, unread, object
             FROM objects INDEXED BY objects_by_resource_type_pos
             WHERE scope_id = ?1 AND resource = ?2 AND scope_kind = 1
               AND object_type IN (?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        let rows = statement.query_map(
            params![
                workspace.0.to_vec(),
                resource.0.to_vec(),
                ObjectType::UpdateBatch.value() as i64,
                ObjectType::Snapshot.value() as i64,
                ObjectType::AttachmentManifest.value() as i64,
                ObjectType::CommentEvent.value() as i64,
                ObjectType::UpdateBatchV2.value() as i64,
                ObjectType::SnapshotV2.value() as i64,
                ObjectType::AttachmentManifestV2.value() as i64,
                ObjectType::CommentEventV2.value() as i64,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            },
        )?;
        let mut base: BTreeMap<Hash, u64> = BTreeMap::new();
        let mut batches: BTreeMap<Hash, Vec<(u64, bool)>> = BTreeMap::new();
        let mut own_last = None;
        for row in rows {
            let (object_type, status, unread, bytes) = row?;
            let Ok(object) = decode::<Object>(&bytes) else {
                continue;
            };
            let (sender_cert, sequence) = match object.parse() {
                Ok(AnyObject::UpdateBatch(batch)) => (
                    batch.tbs.header.signer.certificate,
                    batch.tbs.header.sequence,
                ),
                Ok(AnyObject::UpdateBatchV2(batch)) => (
                    batch.tbs.header.signer.certificate,
                    batch.tbs.header.sequence,
                ),
                Ok(AnyObject::Snapshot(snapshot)) => {
                    if status == 1 && unread == 0 {
                        for coverage in &snapshot.tbs.covers {
                            let last = base.entry(coverage.sender_certificate).or_insert(0);
                            *last = (*last).max(coverage.last_sequence);
                        }
                    }
                    (
                        snapshot.tbs.header.signer.certificate,
                        snapshot.tbs.header.sequence,
                    )
                }
                Ok(AnyObject::SnapshotV2(snapshot)) => {
                    if status == 1 && unread == 0 {
                        for coverage in &snapshot.tbs.covers {
                            let last = base.entry(coverage.sender_certificate).or_insert(0);
                            *last = (*last).max(coverage.last_sequence);
                        }
                    }
                    (
                        snapshot.tbs.header.signer.certificate,
                        snapshot.tbs.header.sequence,
                    )
                }
                Ok(AnyObject::AttachmentManifest(manifest)) => (
                    manifest.tbs.header.signer.certificate,
                    manifest.tbs.header.sequence,
                ),
                Ok(AnyObject::AttachmentManifestV2(manifest)) => (
                    manifest.tbs.header.signer.certificate,
                    manifest.tbs.header.sequence,
                ),
                Ok(AnyObject::CommentEvent(event)) => (
                    event.tbs.header.signer.certificate,
                    event.tbs.header.sequence,
                ),
                Ok(AnyObject::CommentEventV2(event)) => (
                    event.tbs.header.signer.certificate,
                    event.tbs.header.sequence,
                ),
                _ => continue,
            };
            if sender_cert == *own_certificate {
                own_last = own_last.max(Some(sequence));
            }
            if object_type == ObjectType::UpdateBatch.value() as i64
                || object_type == ObjectType::UpdateBatchV2.value() as i64
            {
                batches
                    .entry(sender_cert)
                    .or_default()
                    .push((sequence, status == 1 && unread == 0));
            }
        }
        // Every header sequence number this device allocated for the
        // resource has come back.
        let next: Option<i64> = connection
            .query_row(
                "SELECT next FROM header_sequences WHERE workspace = ?1 AND resource = ?2",
                params![workspace.0.to_vec(), resource.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        if next.map(|next| next as u64) != own_last.map(|last| last + 1) {
            return Ok(None);
        }
        let mut covers: BTreeMap<Hash, u64> = base.clone();
        for (certificate, mut sequences) in batches {
            sequences.sort_unstable();
            let floor = base.get(&certificate).copied();
            let mut last = floor;
            for (sequence, read) in sequences {
                if floor.is_some_and(|floor| sequence <= floor) {
                    continue;
                }
                if !read {
                    break;
                }
                last = Some(sequence);
            }
            if let Some(last) = last {
                covers.insert(certificate, last);
            }
        }
        Ok(Some(
            covers
                .into_iter()
                .map(|(sender_certificate, last_sequence)| Coverage {
                    sender_certificate,
                    last_sequence,
                })
                .collect(),
        ))
    }
}

#[cfg(test)]
#[path = "snapshots_tests.rs"]
mod tests;
