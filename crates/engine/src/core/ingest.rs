use refmd_protocol::account::{AccountLog, AccountRecord};
use refmd_protocol::federation::{FederatedWorkspaceView, OperationV2};
use refmd_protocol::keys::open_workspace_key;
use refmd_protocol::sync::{AnyObject, ObjectBatch, Rejection, Submission};
use refmd_protocol::wire::{Id, Timestamp, encode};
use rusqlite::params;

use crate::account;
use crate::secrets::{self, name};
use crate::{Error, Scope};

use super::{Changes, Engine, Evaluation, Read, SKIPPED_OBJECTS, Status, Unread, store_record};

impl Engine {
    /// Evaluates one stored object of a scope again.
    pub(crate) fn evaluate_scope_object(
        &mut self,
        scope: Scope,
        position: u64,
        object: &refmd_protocol::sync::Object,
        changes: &mut Changes,
    ) -> Result<Evaluation, Error> {
        match scope {
            Scope::Account(account) => self.evaluate_account_object(account, object, changes),
            Scope::Workspace(workspace) => {
                self.evaluate_workspace_object(workspace, position, object, changes)
            }
        }
    }

    /// Stores and evaluates the objects of a batch received from the server
    /// for `scope`, then advances the scope's cursor (sync, section 4.1), and
    /// reports what changed.
    ///
    /// The batch is stored in one transaction, and a document that several of
    /// its update batches change is loaded and stored once. An object whose
    /// content cannot be read is recorded as such and the rest of the batch
    /// is taken in; only a failure of the local store fails the batch, which
    /// then leaves nothing stored and the cursor where it was.
    pub fn ingest(&mut self, scope: Scope, batch: &ObjectBatch) -> Result<Changes, Error> {
        self.ingest_with_checkpoint(scope, batch, true, false)
    }

    fn ingest_with_checkpoint(
        &mut self,
        scope: Scope,
        batch: &ObjectBatch,
        save_checkpoint: bool,
        live_after_catchup: bool,
    ) -> Result<Changes, Error> {
        let mut changes =
            self.in_batch(|engine| engine.take_in(scope, &batch.objects, true, true))?;
        changes.extend(std::mem::take(&mut self.acknowledged));
        // Once the scope has caught up, its latest state is the server's:
        // a workspace this device lost is deleted (storage, section 7).
        if batch.caught_up {
            let at = self.batch_clock;
            changes.extend(self.forget_lost(scope, at)?);
        }
        if save_checkpoint && let Scope::Workspace(workspace) = scope {
            self.maybe_save_workspace_checkpoint_on_ingest(
                workspace,
                batch.caught_up,
                live_after_catchup,
            )?;
        }
        Ok(changes)
    }

    /// Takes in a batch the server pushed as it arrived: the objects this
    /// client knows are ingested, and those of a type it does not know, as
    /// from a newer server, are skipped without failing the batch. Their
    /// positions still move the scope's cursor, so that they are not
    /// delivered again, and the device setting `skipped-objects` counts them.
    /// Returns the changes and how many objects were skipped.
    #[cfg(test)]
    pub(crate) fn ingest_bytes(
        &mut self,
        scope: Scope,
        bytes: &[u8],
    ) -> Result<(Changes, usize), Error> {
        let (batch, skipped) = super::decode_batch(bytes)?;
        self.ingest_decoded_batch(scope, &batch, &skipped)
    }

    /// Ingests a batch already decoded by [`decode_batch`], advancing cursors
    /// and recording skipped unknown-type objects without decoding a second
    /// time.
    #[cfg(test)]
    pub(crate) fn ingest_decoded_batch(
        &mut self,
        scope: Scope,
        batch: &ObjectBatch,
        skipped: &[(u64, u16)],
    ) -> Result<(Changes, usize), Error> {
        self.ingest_channel_batch(scope, batch, skipped, false)
    }

    /// Ingests a channel batch already decoded by [`decode_batch`], throttling
    /// `workspace_checkpoints` rewrites across live post-catch-up broadcasts
    /// once a baseline checkpoint exists.
    pub(crate) fn ingest_channel_batch(
        &mut self,
        scope: Scope,
        batch: &ObjectBatch,
        skipped: &[(u64, u16)],
        live_after_catchup: bool,
    ) -> Result<(Changes, usize), Error> {
        let changes =
            self.ingest_with_checkpoint(scope, batch, skipped.is_empty(), live_after_catchup)?;
        if let Some(last) = skipped.iter().map(|(position, _)| *position).max() {
            let (kind, id) = scope.key();
            let connection = self.store.connection();
            connection.execute(
                "INSERT INTO cursors (scope_kind, scope_id, position) VALUES (?1, ?2, ?3)
                 ON CONFLICT (scope_kind, scope_id)
                 DO UPDATE SET position = max(position, excluded.position)",
                params![kind, id.to_vec(), last as i64],
            )?;
            let count = self
                .device_setting(SKIPPED_OBJECTS)?
                .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
                .map_or(0, u64::from_be_bytes);
            self.set_device_setting(
                SKIPPED_OBJECTS,
                Some(&(count + skipped.len() as u64).to_be_bytes()),
            )?;
            if let Scope::Workspace(workspace) = scope {
                self.maybe_save_workspace_checkpoint_on_ingest(
                    workspace,
                    batch.caught_up,
                    live_after_catchup,
                )?;
            }
        }
        Ok((changes, skipped.len()))
    }

    /// Runs post-ingest background maintenance for an active workspace:
    /// pending key replacements, share notifications, display name publishing,
    /// wrapping newly added documents for shared folders, and audit-key upkeep.
    pub(crate) fn maintain_workspace(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.replace_pending_keys(workspace, created)?;
        self.deliver_missing_workspace_keys(workspace, created)?;
        self.send_share_notifications(workspace, created)?;
        self.publish_display_name(workspace, created)?;
        self.wrap_uncovered(workspace, created)?;
        self.maintain_audit(workspace, created)?;
        Ok(())
    }

    /// Stores and evaluates objects of one resource of a workspace that the
    /// server returned for a resource request (sync, section 4.3), without
    /// moving the scope's cursor: the catch-up still delivers what lies
    /// before them, and skips them when it reaches them.
    pub(crate) fn take_in_resource(
        &mut self,
        workspace: Id,
        objects: &[refmd_protocol::sync::StoredObject],
    ) -> Result<Changes, Error> {
        self.in_batch(|engine| engine.take_in(Scope::Workspace(workspace), objects, false, true))
    }

    /// Records that the server stored a queued submission at `positions`
    /// (sync, section 6): its objects are taken in at those positions,
    /// without moving the scope's cursor, and it leaves the outbox, in one
    /// transaction. What this device wrote therefore never disappears
    /// between the server's answer and the next catch-up, which skips these
    /// objects when it reaches them. Without one position per object, the
    /// submission only leaves the outbox and the catch-up brings it.
    pub(crate) fn acknowledge(
        &mut self,
        item: &crate::outbox::Queued,
        positions: &[u64],
    ) -> Result<Changes, Error> {
        if positions.len() != item.submission.objects.len() {
            crate::outbox::remove(self.store().connection(), item.id)?;
            return Ok(Changes::default());
        }
        let stored = self.batch_clock.max(item.created);
        let objects: Vec<refmd_protocol::sync::StoredObject> = item
            .submission
            .objects
            .iter()
            .zip(positions)
            .map(|(object, position)| refmd_protocol::sync::StoredObject {
                position: *position,
                stored,
                object: object.clone(),
            })
            .collect();
        let scope = item.scope;
        let id = item.id;
        let mut changes = self.in_batch(|engine| {
            let changes = engine.take_in(scope, &objects, false, false)?;
            crate::outbox::remove(engine.store().connection(), id)?;
            Ok(changes)
        })?;
        changes.extend(self.forget_lost(scope, stored)?);
        self.acknowledged.extend(changes.clone());
        Ok(changes)
    }

    fn take_in(
        &mut self,
        scope: Scope,
        objects: &[refmd_protocol::sync::StoredObject],
        advance: bool,
        authoritative: bool,
    ) -> Result<Changes, Error> {
        let (kind, id) = scope.key();
        {
            let engine = self;
            let mut changes = Changes::default();
            let mut last = None;
            if let Scope::Workspace(workspace) = scope {
                let (v1, v2) = engine.plan_deferral(workspace, objects)?;
                engine.deferred.snapshots = v1;
                engine.deferred.snapshots_v2 = v2;
            }
            for stored in objects {
                if authoritative {
                    engine.batch_clock = engine.batch_clock.max(stored.stored);
                }
                last = last.max(Some(stored.position));
                let known = engine
                    .store
                    .connection()
                    .prepare_cached(
                        "SELECT 1 FROM objects WHERE scope_kind = ?1 AND scope_id = ?2 AND position = ?3",
                    )?
                    .exists(params![kind, id.to_vec(), stored.position as i64])?;
                // An object delivered again, for example by catch-up after
                // `acknowledge` or by a resource request, was already evaluated;
                // when `authoritative`, replace any provisional `stored_at`
                // written by `acknowledge` with the server's `stored` timestamp.
                if known {
                    if authoritative {
                        engine
                            .store
                            .connection()
                            .prepare_cached(
                                "UPDATE objects SET stored_at = ?1
                                 WHERE scope_kind = ?2 AND scope_id = ?3 AND position = ?4
                                   AND stored_at != ?1",
                            )?
                            .execute(params![
                                stored.stored as i64,
                                kind,
                                id.to_vec(),
                                stored.position as i64
                            ])?;
                    }
                    continue;
                }
                let evaluation = match scope {
                    Scope::Account(account) => {
                        engine.evaluate_account_object(account, &stored.object, &mut changes)?
                    }
                    Scope::Workspace(workspace) => engine.evaluate_workspace_object(
                        workspace,
                        stored.position,
                        &stored.object,
                        &mut changes,
                    )?,
                };
                engine
                    .store
                    .connection()
                    .prepare_cached(
                        "INSERT OR IGNORE INTO objects
                           (scope_kind, scope_id, position, object_type, object, stored_at,
                            resource, status, reason, unread)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    )?
                    .execute(params![
                        kind,
                        id.to_vec(),
                        stored.position as i64,
                        stored.object.object_type.value(),
                        encode(&stored.object),
                        stored.stored as i64,
                        object_resource(&stored.object).map(|resource| resource.0.to_vec()),
                        evaluation.status as i64,
                        evaluation.reason,
                        evaluation.unread as i64
                    ])?;
            }
            // Update batches set aside for a snapshot that was not accepted.
            engine.read_all_set_aside()?;
            engine.deferred.snapshots.clear();
            engine.deferred.snapshots_v2.clear();
            if let Some(last) = last.filter(|_| advance) {
                engine.store.connection().execute(
                    "INSERT INTO cursors (scope_kind, scope_id, position) VALUES (?1, ?2, ?3)
                     ON CONFLICT (scope_kind, scope_id) DO UPDATE SET position = max(position, excluded.position)",
                    params![kind, id.to_vec(), last as i64],
                )?;
            }
            Ok(changes)
        }
    }

    fn evaluate_account_object(
        &mut self,
        account: Id,
        object: &refmd_protocol::sync::Object,
        changes: &mut Changes,
    ) -> Result<Evaluation, Error> {
        match object.parse() {
            Ok(AnyObject::AccountRecord(record)) => {
                if let Some(evidence) = self.account_fork_evidence(account, &record)? {
                    self.record_fork(Scope::Account(account), &evidence)?;
                    changes.forks.insert(Scope::Account(account));
                    return Ok(Evaluation::rejected("conflict"));
                }
                let before = self.accounts.get(&account).map(AccountLog::sequence);
                let status = self.add_account_record(account, &record)?;
                if self.accounts.get(&account).map(AccountLog::sequence) != before {
                    changes.accounts.insert(account);
                }
                Ok(match status {
                    Status::Rejected => Evaluation::rejected("invalid"),
                    _ => Evaluation::ACCEPTED,
                })
            }
            Ok(AnyObject::AccountPreferences(prefs)) => {
                if self.apply_account_preferences(account, &prefs)? {
                    changes.account_messages = true;
                }
                Ok(Evaluation::ACCEPTED)
            }
            Ok(_) => {
                changes.account_messages = true;
                Ok(Evaluation::ACCEPTED)
            }
            Err(_) => Ok(Evaluation::rejected("invalid")),
        }
    }

    /// Adds a record of an account log, verifying it against the records
    /// held.
    pub fn add_account_record(
        &mut self,
        account: Id,
        record: &AccountRecord,
    ) -> Result<Status, Error> {
        if record.tbs.account != account {
            return Ok(Status::Rejected);
        }
        let result = match self.accounts.get_mut(&account) {
            None => AccountLog::first(record).map(|log| {
                self.accounts.insert(account, log);
            }),
            Some(log) if record.tbs.sequence <= log.sequence() => {
                // Another record at a known sequence number is a fork.
                return Ok(match self.account_fork_evidence(account, record)? {
                    Some(evidence) => {
                        self.record_fork(Scope::Account(account), &evidence)?;
                        Status::Rejected
                    }
                    None => Status::Accepted,
                });
            }
            Some(log) => log.apply(record),
        };
        if result.is_err() {
            return Ok(Status::Rejected);
        }
        store_record(self.store.connection(), record)?;
        self.unblocked += 1;
        self.bump_name_generation();
        if let Some(log) = self.accounts.get(&account).cloned() {
            for view in self.workspaces.values_mut() {
                view.update_account(log.clone());
            }
        }
        Ok(Status::Accepted)
    }

    fn evaluate_workspace_object(
        &mut self,
        workspace: Id,
        position: u64,
        object: &refmd_protocol::sync::Object,
        changes: &mut Changes,
    ) -> Result<Evaluation, Error> {
        let submission = Submission {
            objects: vec![object.clone()],
        };
        let admitted = match self.workspaces.get_mut(&workspace) {
            Some(view) => view
                .apply(&submission)
                .map(|_| ())
                .map_err(|(_, rejection)| rejection),
            // Nothing of a workspace is accepted before its creation, and
            // only the creation of this workspace creates it: the creation
            // of another would give this scope another workspace's state.
            None => match object.parse() {
                Ok(AnyObject::AuthorizationEntry(entry))
                    if matches!(
                        entry.tbs.operation,
                        refmd_protocol::authorization::Operation::CreateWorkspace(_)
                    ) && entry.tbs.workspace != workspace =>
                {
                    Err(Rejection::Invalid)
                }
                Ok(AnyObject::AuthorizationEntry(entry))
                    if matches!(
                        entry.tbs.operation,
                        refmd_protocol::authorization::Operation::CreateWorkspace(_)
                    ) =>
                {
                    FederatedWorkspaceView::create_legacy_v1(&entry, self.accounts.clone()).map(
                        |view| {
                            self.workspaces.insert(workspace, view);
                        },
                    )
                }
                Ok(AnyObject::AuthorizationEntryV2(entry))
                    if matches!(entry.tbs.operation, OperationV2::CreateWorkspace(_))
                        && entry.tbs.workspace != workspace =>
                {
                    Err(Rejection::Invalid)
                }
                Ok(AnyObject::AuthorizationEntryV2(entry))
                    if matches!(entry.tbs.operation, OperationV2::CreateWorkspace(_)) =>
                {
                    FederatedWorkspaceView::create_v2(&entry, self.accounts.clone()).map(|view| {
                        self.workspaces.insert(workspace, view);
                    })
                }
                Ok(_) => Err(Rejection::Pending),
                Err(_) => Err(Rejection::Invalid),
            },
        };
        match admitted {
            Ok(()) => {}
            // A conflict with the accepted history is evidence of a fork
            // (threat model, C4), unless the object may only be waiting for
            // entries before it.
            Err(rejection @ Rejection::Conflict { .. }) => {
                if let Some(evidence) = self.workspace_fork_evidence(workspace, object) {
                    self.record_fork(Scope::Workspace(workspace), &evidence)?;
                    changes.forks.insert(Scope::Workspace(workspace));
                    return Ok(Evaluation::rejected(rejection.reason()));
                }
                return Ok(Evaluation::pending(rejection.reason()));
            }
            // Objects that wait for account records or earlier objects are
            // evaluated again later; the others never become acceptable.
            Err(rejection @ Rejection::Pending) => {
                return Ok(Evaluation::pending(rejection.reason()));
            }
            Err(rejection) => return Ok(Evaluation::rejected(rejection.reason())),
        }
        if object.object_type.changes_view() {
            self.unblocked += 1;
        }
        if matches!(
            object.object_type,
            refmd_protocol::sync::ObjectType::AuthorizationEntry
                | refmd_protocol::sync::ObjectType::AuthorizationEntryV2
                | refmd_protocol::sync::ObjectType::MemberProfile
                | refmd_protocol::sync::ObjectType::MemberProfileV2
                | refmd_protocol::sync::ObjectType::GuestProfile
                | refmd_protocol::sync::ObjectType::GuestProfileV2
                | refmd_protocol::sync::ObjectType::WorkspaceKeyDelivery
                | refmd_protocol::sync::ObjectType::WorkspaceKeyDeliveryV2
        ) {
            self.bump_name_generation();
        }
        // Reading the content fails only for this object, unless the local
        // store fails.
        match self.read_content(workspace, position, object, changes) {
            Ok(unread) => Ok(Evaluation::read(unread)),
            Err(Error::Store(error)) => Err(Error::Store(error)),
            Err(_) => Ok(Evaluation::read(Unread::Unreadable)),
        }
    }

    /// Reads what an accepted object carries for this device: keys, and
    /// changes of documents.
    fn read_content(
        &mut self,
        workspace: Id,
        position: u64,
        object: &refmd_protocol::sync::Object,
        changes: &mut Changes,
    ) -> Result<Unread, Error> {
        match object.parse() {
            Ok(AnyObject::AuthorizationEntry(_)) => {
                changes.workspaces.insert(workspace);
            }
            Ok(AnyObject::AuthorizationEntryV2(entry)) => {
                let entry_hash = refmd_protocol::federation::authorization_entry_hash_v2(&entry);
                let frontier = refmd_protocol::federation::AuthorizationRefV2 {
                    heads: vec![entry_hash],
                };
                self.check_stale_branch_on_ingest(
                    workspace,
                    &frontier,
                    entry.tbs.created,
                    changes,
                )?;
                self.clear_stale_branch_if_converged(workspace, changes)?;
                changes.workspaces.insert(workspace);
            }
            Ok(AnyObject::CommentEvent(event)) => {
                changes
                    .documents
                    .insert((workspace, event.tbs.header.resource));
            }
            Ok(AnyObject::CommentEventV2(event)) => {
                self.check_stale_branch_on_ingest(
                    workspace,
                    &event.tbs.header.signer.authorization,
                    0,
                    changes,
                )?;
                changes
                    .documents
                    .insert((workspace, event.tbs.header.resource));
            }
            Ok(AnyObject::WorkspaceKeyDelivery(delivery)) => {
                let received = self.receive_legacy_workspace_key(workspace, &delivery)?;
                if received {
                    changes.workspaces.insert(workspace);
                    // Keys and changes that arrived before the key are read
                    // now.
                    self.reread_with_new_key(workspace, changes)?;
                }
            }
            Ok(AnyObject::WorkspaceKeyDeliveryV2(delivery)) => {
                let received = self.receive_workspace_key(workspace, &delivery)?;
                if received {
                    changes.workspaces.insert(workspace);
                    self.reread_with_new_key(workspace, changes)?;
                }
            }
            Ok(AnyObject::ResourceKeys(keys)) => {
                if self
                    .workspace_key(workspace, keys.batch.tbs.epoch)?
                    .is_none()
                {
                    return Ok(Unread::NeedsKey);
                }
                for resource in self.receive_legacy_resource_keys(workspace, &keys)? {
                    changes.documents.insert((workspace, resource));
                }
            }
            Ok(AnyObject::ResourceKeysV2(keys)) => {
                self.check_stale_branch_on_ingest(
                    workspace,
                    &keys.batch.tbs.signer.authorization,
                    0,
                    changes,
                )?;
                if self
                    .load_workspace_key(workspace, keys.batch.tbs.workspace_key_id)?
                    .is_none()
                {
                    return Ok(Unread::NeedsKey);
                }
                let recovered = self.receive_resource_keys(workspace, &keys)?;
                for resource in &recovered {
                    changes.documents.insert((workspace, *resource));
                }
                if !recovered.is_empty() {
                    self.reread_with_new_key(workspace, changes)?;
                }
            }
            Ok(AnyObject::UpdateBatch(batch)) => {
                let resource = batch.tbs.header.resource;
                self.snapshot_candidates.insert((workspace, resource));
                // A snapshot later in the batch may cover it.
                if self.defer_update(workspace, position, &batch) {
                    changes.documents.insert((workspace, resource));
                    return Ok(Unread::No);
                }
                match self.receive_legacy_update_batch(workspace, &batch)? {
                    Read::Imported => {
                        changes.documents.insert((workspace, resource));
                    }
                    Read::Unchanged => {}
                    Read::NeedsKey => return Ok(Unread::NeedsKey),
                }
            }
            Ok(AnyObject::UpdateBatchV2(batch)) => {
                let resource = batch.tbs.header.resource;
                self.check_stale_branch_on_ingest(
                    workspace,
                    &batch.tbs.header.signer.authorization,
                    0,
                    changes,
                )?;
                self.snapshot_candidates.insert((workspace, resource));
                // A SnapshotV2 later in the batch may cover it.
                if self.defer_update_v2(workspace, position, &batch) {
                    changes.documents.insert((workspace, resource));
                    return Ok(Unread::No);
                }
                match self.receive_update_batch(workspace, &batch)? {
                    Read::Imported => {
                        changes.documents.insert((workspace, resource));
                    }
                    Read::Unchanged => {}
                    Read::NeedsKey => return Ok(Unread::NeedsKey),
                }
            }
            Ok(AnyObject::Snapshot(snapshot)) => {
                let resource = snapshot.tbs.header.resource;
                match self.receive_legacy_snapshot(workspace, &snapshot)? {
                    Read::Imported => {
                        changes.documents.insert((workspace, resource));
                    }
                    Read::Unchanged => {}
                    Read::NeedsKey => return Ok(Unread::NeedsKey),
                }
            }
            Ok(AnyObject::SnapshotV2(snapshot)) => {
                let resource = snapshot.tbs.header.resource;
                self.check_stale_branch_on_ingest(
                    workspace,
                    &snapshot.tbs.header.signer.authorization,
                    0,
                    changes,
                )?;
                match self.receive_snapshot(workspace, &snapshot)? {
                    Read::Imported => {
                        changes.documents.insert((workspace, resource));
                    }
                    Read::Unchanged => {}
                    Read::NeedsKey => return Ok(Unread::NeedsKey),
                }
            }
            Ok(AnyObject::AttachmentManifest(manifest)) => {
                changes
                    .documents
                    .insert((workspace, manifest.tbs.header.resource));
            }
            Ok(AnyObject::AttachmentManifestV2(manifest)) => {
                self.check_stale_branch_on_ingest(
                    workspace,
                    &manifest.tbs.header.signer.authorization,
                    0,
                    changes,
                )?;
                changes
                    .documents
                    .insert((workspace, manifest.tbs.header.resource));
            }
            Ok(AnyObject::ResourceTrashEvent(event)) => {
                self.check_stale_branch_on_ingest(
                    workspace,
                    &event.tbs.signer.authorization,
                    event.tbs.created,
                    changes,
                )?;
                changes.documents.insert((workspace, event.tbs.resource));
                changes.workspaces.insert(workspace);
            }
            Ok(AnyObject::ResourcePurgeTombstone(tombstone)) => {
                self.forget_document(workspace, tombstone.tbs.resource)?;
                changes
                    .documents
                    .insert((workspace, tombstone.tbs.resource));
                changes.workspaces.insert(workspace);
            }
            _ => {}
        }
        Ok(Unread::No)
    }

    /// Opens a workspace key delivered to this account and stores the key
    /// if it matches the key check of its epoch.
    pub(crate) fn receive_legacy_workspace_key(
        &mut self,
        workspace: Id,
        delivery: &refmd_protocol::keys::WorkspaceKeyDelivery,
    ) -> Result<bool, Error> {
        let Some(account) = account::account_id(&self.store)? else {
            return Ok(false);
        };
        let context = delivery.tbs.context;
        if context.recipient_account != account {
            return Ok(false);
        }
        let Some(view) = self.workspaces.get(&workspace) else {
            return Ok(false);
        };
        let Some(check) = view
            .frozen_legacy_v1()
            .and_then(|legacy| legacy.log().current().epoch_key_check(context.epoch))
            .copied()
        else {
            return Ok(false);
        };
        let Some(sender) = view.directory().accounts.values().find_map(|log| {
            log.certificate_at(
                &delivery.tbs.signer.certificate,
                delivery.tbs.signer.account_sequence,
            )
        }) else {
            return Ok(false);
        };
        let connection = self.store.connection();
        let (Some(generation), Some(seed)) = (
            secrets::get_u32(connection, name::ENCRYPTION_GENERATION)?,
            secrets::get(connection, name::ENCRYPTION_SEED)?,
        ) else {
            return Ok(false);
        };
        if generation != context.encryption_generation {
            return Ok(false);
        }
        let key = refmd_protocol::suite::kem::DecapsulationKey::from_seed(
            refmd_protocol::suite::KemSuite::MlKem1024HkdfSha384Aes256Gcm,
            &seed,
        )?;
        if let Ok(workspace_key) =
            open_workspace_key(delivery, &context, &check, &sender.signing_key, &key)
        {
            let inserted = connection.execute(
                "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                params![
                    workspace.0.to_vec(),
                    context.epoch as i64,
                    workspace_key.to_vec()
                ],
            )?;
            if inserted > 0 {
                self.bump_name_generation();
                self.recover_earlier_epochs(workspace, context.epoch, &workspace_key)?;
            }
            return Ok(inserted > 0);
        }
        Ok(false)
    }
}

/// The resource a content object belongs to, for the local index.
fn object_resource(object: &refmd_protocol::sync::Object) -> Option<Id> {
    match object.parse().ok()? {
        AnyObject::UpdateBatch(batch) => Some(batch.tbs.header.resource),
        AnyObject::Snapshot(snapshot) => Some(snapshot.tbs.header.resource),
        AnyObject::AttachmentManifest(manifest) => Some(manifest.tbs.header.resource),
        AnyObject::CommentEvent(event) => Some(event.tbs.header.resource),
        AnyObject::UpdateBatchV2(batch) => Some(batch.tbs.header.resource),
        AnyObject::SnapshotV2(snapshot) => Some(snapshot.tbs.header.resource),
        AnyObject::AttachmentManifestV2(manifest) => Some(manifest.tbs.header.resource),
        AnyObject::CommentEventV2(event) => Some(event.tbs.header.resource),
        AnyObject::ResourceTrashEvent(event) => Some(event.tbs.resource),
        AnyObject::ResourcePurgeTombstone(tombstone) => Some(tombstone.tbs.resource),
        _ => None,
    }
}
