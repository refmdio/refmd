//! The engine of one account on one server: verified logs, workspace views,
//! keys, and the objects exchanged with the server.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::account::{AccountLog, AccountRecord};
use refmd_protocol::authorization::{
    AuthorizationEntry, AuthorizationEntryContent, CreateWorkspace, EncryptedMetadata, Operation,
    Permission, Permissions, PrivateSettings, RoleDefinition, WorkspaceSettings,
    authorization_entry_hash,
};
use refmd_protocol::keys::{
    WorkspaceEpoch, WorkspaceKeyContext, deliver_workspace_key, open_workspace_key, random_key,
    workspace_key_check, workspace_metadata_key,
};
use refmd_protocol::sync::{AnyObject, ObjectBatch, Rejection, Submission, WorkspaceView};
use refmd_protocol::wire::label::{aead, signature as label};
use refmd_protocol::wire::ops::{encrypt, signed};
use refmd_protocol::wire::{AuthorizationRef, Hash, Id, Signer, Timestamp, decode, encode};
use rusqlite::{Connection, params};

use crate::account::{self, DeviceKeys};
use crate::secrets::{self, name};
use crate::store::Store;
use crate::{Error, Scope, counters, outbox};

/// The acceptance status of a stored object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum Status {
    Pending = 0,
    Accepted = 1,
    Rejected = 2,
}

/// Whether the content of an accepted object has been read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub(crate) enum Unread {
    /// Read, or nothing to read.
    No = 0,
    /// Waiting for a key this device does not hold yet; read again when one
    /// arrives.
    NeedsKey = 1,
    /// Accepted by the authorization rules, but its content could not be
    /// decrypted or imported; never read again.
    Unreadable = 2,
}

/// The result of evaluating an object received from the server: its
/// acceptance status, the reason it was not accepted, and whether its
/// content was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Evaluation {
    pub status: Status,
    pub reason: Option<&'static str>,
    pub unread: Unread,
}

impl Evaluation {
    pub(crate) const ACCEPTED: Self = Self {
        status: Status::Accepted,
        reason: None,
        unread: Unread::No,
    };

    fn pending(reason: &'static str) -> Self {
        Self {
            status: Status::Pending,
            reason: Some(reason),
            unread: Unread::No,
        }
    }

    fn rejected(reason: &'static str) -> Self {
        Self {
            status: Status::Rejected,
            reason: Some(reason),
            unread: Unread::No,
        }
    }

    fn read(unread: Unread) -> Self {
        Self {
            unread,
            reason: (unread == Unread::Unreadable).then_some("unreadable"),
            ..Self::ACCEPTED
        }
    }
}

/// What a change to the engine's state affects, so that views refresh only
/// what changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Accounts whose verified logs grew.
    pub accounts: BTreeSet<Id>,
    /// Workspaces whose authorization state, keys, or settings changed.
    pub workspaces: BTreeSet<Id>,
    /// Documents whose collaborative state changed, as (workspace, resource).
    pub documents: BTreeSet<(Id, Id)>,
    /// Enrollment messages or account secrets arrived on the account channel.
    pub account_messages: bool,
    /// Scopes in which a fork was detected (threat model, C4).
    pub forks: BTreeSet<crate::Scope>,
    /// Workspaces this device lost and whose data it deleted (storage,
    /// section 7); they are in `workspaces` too.
    pub removed: BTreeSet<Id>,
}

impl Changes {
    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
            && self.workspaces.is_empty()
            && self.documents.is_empty()
            && !self.account_messages
            && self.forks.is_empty()
            && self.removed.is_empty()
    }

    /// Adds the changes of `other`.
    pub fn extend(&mut self, other: Changes) {
        self.accounts.extend(other.accounts);
        self.workspaces.extend(other.workspaces);
        self.documents.extend(other.documents);
        self.account_messages |= other.account_messages;
        self.forks.extend(other.forks);
        self.removed.extend(other.removed);
    }
}

/// The engine of one account on one server.
pub struct Engine {
    store: Store,
    accounts: BTreeMap<Id, AccountLog>,
    workspaces: BTreeMap<Id, WorkspaceView>,
    /// Resources this device restored, with how many trash-state pushes that
    /// still list them may yet be stale: a push the server queued before
    /// handling the restore arrives after it.
    pub(crate) restoring: BTreeMap<(Id, Id), u8>,
    /// While a batch of objects is taken in, the documents its update batches
    /// changed, stored once at its end.
    batch_documents: Option<BTreeMap<(Id, Id), crate::document::Document>>,
    /// Update batches set aside for a snapshot later in the batch.
    pub(crate) deferred: crate::snapshots::Deferred,
    /// Documents that received update batches, which may be due for a
    /// snapshot, and the time of the batch that brought them.
    snapshot_candidates: BTreeSet<(Id, Id)>,
    /// Changes of submissions the server acknowledged, reported with the
    /// next batch taken in (`acknowledge`).
    acknowledged: Changes,
    /// Member names opened from the stored objects, for as long as the
    /// database does not change (names.rs).
    pub(crate) names: std::cell::RefCell<crate::names::NameCache>,
    batch_clock: Timestamp,
    /// Counts what can let a pending object be accepted: account records and
    /// authorization entries, key batches, link keys, and guest certificates
    /// accepted. Pending objects are evaluated again only when it changed.
    pub(crate) unblocked: u64,
    pub(crate) retried: BTreeMap<Id, u64>,
}

impl Engine {
    /// Opens the engine on a store, loading the verified account logs and
    /// workspace views it holds.
    pub fn open(store: Store) -> Result<Self, Error> {
        let mut engine = Self {
            store,
            accounts: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            restoring: BTreeMap::new(),
            batch_documents: None,
            deferred: Default::default(),
            snapshot_candidates: BTreeSet::new(),
            batch_clock: 0,
            acknowledged: Changes::default(),
            names: Default::default(),
            unblocked: 1,
            retried: BTreeMap::new(),
        };
        // Stored data that does not decode was written in other encodings,
        // whatever the store's format says.
        let incompatible = |error: Error| match error {
            Error::Protocol(_) => Error::Store(crate::store::StoreError::Incompatible),
            other => other,
        };
        engine.load_verified().map_err(incompatible)?;
        engine.mark_unread_once().map_err(incompatible)?;
        Ok(engine)
    }

    /// Loads the account logs and workspace views from the records and
    /// objects stored. Each was verified before it was stored, and the store
    /// authenticates what it holds, so their signatures are not verified
    /// again; every other check is.
    fn load_verified(&mut self) -> Result<(), Error> {
        self.accounts.clear();
        self.workspaces.clear();
        refmd_protocol::wire::ops::replay_verified(|| {
            self.load_accounts()?;
            self.load_workspaces()
        })
    }

    /// Records which accepted key batches and update batches could not be
    /// read for lack of a key, for stores written before the store recorded
    /// it, so that only those are read again when a key arrives.
    fn mark_unread_once(&mut self) -> Result<(), Error> {
        const MARKED: &str = "engine.unread-marked";
        let connection = self.store.connection();
        let marked = connection
            .prepare("SELECT 1 FROM settings WHERE name = ?1")?
            .exists([MARKED])?;
        if marked {
            return Ok(());
        }
        let mut unread = Vec::new();
        {
            let mut statement = connection.prepare(
                "SELECT scope_id, position, object FROM objects
                 WHERE scope_kind = 1 AND status = 1 AND object_type IN (19, 25)",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })?;
            for row in rows {
                let (workspace, position, bytes) = row?;
                let Ok(workspace) = <[u8; 16]>::try_from(workspace.as_slice()).map(Id) else {
                    continue;
                };
                let Ok(object) = decode::<refmd_protocol::sync::Object>(&bytes) else {
                    continue;
                };
                let missing = match object.parse() {
                    Ok(AnyObject::ResourceKeys(keys)) => self
                        .workspace_key(workspace, keys.batch.tbs.epoch)?
                        .is_none(),
                    Ok(AnyObject::UpdateBatch(batch)) => crate::document::resource_key(
                        connection,
                        workspace,
                        batch.tbs.header.resource,
                        batch.tbs.header.key_version,
                    )?
                    .is_none(),
                    _ => false,
                };
                if missing {
                    unread.push((workspace, position));
                }
            }
        }
        self.store.transaction(|transaction| -> Result<(), Error> {
            for (workspace, position) in &unread {
                transaction.execute(
                    "UPDATE objects SET unread = 1 WHERE scope_kind = 1 AND scope_id = ?1 AND position = ?2",
                    params![workspace.0.to_vec(), position],
                )?;
            }
            transaction.execute(
                "INSERT OR REPLACE INTO settings (name, value) VALUES (?1, x'01')",
                [MARKED],
            )?;
            Ok(())
        })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut Store {
        &mut self.store
    }

    /// The verified log of an account.
    pub fn account_log(&self, account: &Id) -> Option<&AccountLog> {
        self.accounts.get(account)
    }

    /// The view of a workspace.
    pub fn workspace(&self, workspace: &Id) -> Option<&WorkspaceView> {
        self.workspaces.get(workspace)
    }

    /// The workspaces this device holds a verified view of.
    pub fn workspace_ids(&self) -> Vec<Id> {
        self.workspaces.keys().copied().collect()
    }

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

    /// Creates the account of this device (sync, section 11.1).
    pub fn create_account(&mut self, created: Timestamp) -> Result<account::CreatedAccount, Error> {
        self.create_account_named("", created)
    }

    /// Creates an account like [`Engine::create_account`], naming this device
    /// `description` in its certificate.
    pub fn create_account_named(
        &mut self,
        description: &str,
        created: Timestamp,
    ) -> Result<account::CreatedAccount, Error> {
        let created = account::create_account_named(&mut self.store, description, created)?;
        let records: Vec<AccountRecord> = created
            .submission
            .objects
            .iter()
            .filter_map(|object| match object.parse() {
                Ok(AnyObject::AccountRecord(record)) => Some(record),
                _ => None,
            })
            .collect();
        self.store.transaction(|transaction| -> Result<(), Error> {
            for record in &records {
                store_record(transaction, record)?;
            }
            Ok(())
        })?;
        self.accounts.insert(
            created.account,
            AccountLog::verify(&records).map_err(|_| Error::Internal("own log"))?,
        );
        Ok(created)
    }

    fn load_accounts(&mut self) -> Result<(), Error> {
        let mut statement = self
            .store
            .connection()
            .prepare("SELECT account, record FROM account_records ORDER BY account, sequence")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut records: BTreeMap<Id, Vec<AccountRecord>> = BTreeMap::new();
        for row in rows {
            let (account, record) = row?;
            let account = Id(account
                .try_into()
                .map_err(|_| Error::Internal("account id"))?);
            records.entry(account).or_default().push(decode(&record)?);
        }
        drop(statement);
        for (account, records) in records {
            if let Ok(log) = AccountLog::verify(&records) {
                self.accounts.insert(account, log);
            }
        }
        Ok(())
    }

    fn load_workspaces(&mut self) -> Result<(), Error> {
        let mut statement = self.store.connection().prepare(
            "SELECT scope_id, object FROM objects WHERE scope_kind = 1 AND status = 1 ORDER BY scope_id, position",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut objects: Vec<(Id, Vec<u8>)> = Vec::new();
        for row in rows {
            let (workspace, object) = row?;
            objects.push((
                Id(workspace
                    .try_into()
                    .map_err(|_| Error::Internal("workspace id"))?),
                object,
            ));
        }
        drop(statement);
        for (workspace, object) in objects {
            let object = decode(&object)?;
            let submission = Submission {
                objects: vec![object],
            };
            match self.workspaces.get_mut(&workspace) {
                Some(view) => {
                    let _ = view.apply(&submission);
                }
                None => {
                    if let Ok(AnyObject::AuthorizationEntry(entry)) = submission.objects[0].parse()
                        && entry.tbs.workspace == workspace
                        && let Ok(view) = WorkspaceView::create(&entry, self.accounts.clone())
                    {
                        self.workspaces.insert(workspace, view);
                    }
                }
            }
        }
        Ok(())
    }

    /// This device's keys, signer certificate, and account.
    pub(crate) fn identity(&self) -> Result<(DeviceKeys, Hash, Id, &AccountLog), Error> {
        let keys = account::device_keys(&self.store)?.ok_or(Error::NoAccount)?;
        let certificate =
            secrets::get_fixed::<48>(self.store.connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?;
        let account = account::account_id(&self.store)?.ok_or(Error::NoAccount)?;
        let log = self.accounts.get(&account).ok_or(Error::NoAccount)?;
        Ok((keys, Hash(*certificate), account, log))
    }

    /// Creates a workspace named `workspace_name` with this account as its
    /// owner, and queues its creation entry with the delivery of its first
    /// key to this account's other devices.
    pub fn create_workspace(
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
        let key = random_key()?;
        let epoch = WorkspaceEpoch {
            workspace,
            epoch: 0,
        };
        let metadata_key = workspace_metadata_key(key.as_slice(), &epoch)?;

        let submission = self
            .store
            .transaction(|transaction| -> Result<Submission, Error> {
                let mut metadata = |plaintext: &[u8]| -> Result<EncryptedMetadata, Error> {
                    let generation = counters::reserve(
                        transaction,
                        &metadata_base(workspace, 0),
                        aead::WORKSPACE_METADATA.as_str(),
                        1,
                    )?;
                    let ciphertext = encrypt(
                        metadata_key.as_slice(),
                        aead::WORKSPACE_METADATA,
                        &epoch,
                        plaintext,
                        &certificate,
                        generation,
                    )?;
                    Ok(EncryptedMetadata {
                        epoch: 0,
                        ciphertext,
                    })
                };
                let role = |name: &str,
                            permissions: Permissions,
                            metadata: &mut dyn FnMut(&[u8]) -> Result<EncryptedMetadata, Error>|
                 -> Result<RoleDefinition, Error> {
                    Ok(RoleDefinition {
                        role: Id::random()?,
                        permissions,
                        name: metadata(name.as_bytes())?,
                    })
                };
                let roles = vec![
                    role("Admin", Permissions::ALL, &mut metadata)?,
                    role(
                        "Editor",
                        Permissions::of(&[
                            Permission::Edit,
                            Permission::Delete,
                            Permission::Comment,
                            Permission::Share,
                        ]),
                        &mut metadata,
                    )?,
                    role("Viewer", Permissions::NONE, &mut metadata)?,
                ];
                let private_settings = metadata(&encode(&PrivateSettings {
                    name: workspace_name.as_bytes().to_vec(),
                    recommended_plugins: Vec::new(),
                }))?;
                let content = AuthorizationEntryContent {
                    workspace,
                    sequence: 0,
                    previous: Hash::ZERO,
                    created,
                    author_account: account,
                    author_certificate: certificate,
                    author_account_sequence: account_sequence,
                    operation: Operation::CreateWorkspace(CreateWorkspace {
                        owner_fingerprint: fingerprint,
                        roles,
                        settings: WorkspaceSettings {
                            trash_retention_days: retention.trash_days.default,
                            history_retention_days: retention.history_days.default,
                            private_settings,
                        },
                        key_check: workspace_key_check(&epoch, &key),
                    }),
                };
                let entry: AuthorizationEntry =
                    signed(&device.signing, label::AUTHORIZATION_ENTRY, content)?;
                let signer = Signer {
                    certificate,
                    account_sequence,
                    authorization: AuthorizationRef {
                        sequence: 0,
                        entry: authorization_entry_hash(&entry),
                    },
                };
                let context = WorkspaceKeyContext {
                    workspace,
                    epoch: 0,
                    recipient_account: account,
                    encryption_generation: encryption.generation,
                };
                let delivery =
                    deliver_workspace_key(context, &key, &encryption.key, signer, &device.signing)?;
                transaction.execute(
                    "INSERT INTO workspace_keys (workspace, epoch, key) VALUES (?1, 0, ?2)",
                    params![workspace.0.to_vec(), key.to_vec()],
                )?;
                let submission = Submission {
                    objects: vec![
                        AnyObject::AuthorizationEntry(entry).to_object(),
                        AnyObject::WorkspaceKeyDelivery(delivery).to_object(),
                    ],
                };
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
        let mut changes = self.in_batch(|engine| engine.take_in(scope, &batch.objects, true))?;
        changes.extend(std::mem::take(&mut self.acknowledged));
        // Once the scope has caught up, its latest state is the server's:
        // a workspace this device lost is deleted (storage, section 7).
        if batch.caught_up {
            let at = self.batch_clock;
            changes.extend(self.forget_lost(scope, at)?);
        }
        Ok(changes)
    }

    /// Takes in a batch the server pushed as it arrived: the objects this
    /// client knows are ingested, and those of a type it does not know, as
    /// from a newer server, are skipped without failing the batch. Their
    /// positions still move the scope's cursor, so that they are not
    /// delivered again, and the device setting `skipped-objects` counts them.
    /// Returns the changes and how many objects were skipped.
    pub fn ingest_bytes(&mut self, scope: Scope, bytes: &[u8]) -> Result<(Changes, usize), Error> {
        let (batch, skipped) = decode_batch(bytes)?;
        let changes = self.ingest(scope, &batch)?;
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
        }
        Ok((changes, skipped.len()))
    }

    /// How many objects of types this client does not know were skipped on
    /// this device.
    pub fn skipped_objects(&self) -> Result<u64, Error> {
        Ok(self
            .device_setting(SKIPPED_OBJECTS)?
            .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
            .map_or(0, u64::from_be_bytes))
    }

    /// Drops what the engine keeps in memory of a workspace whose data was
    /// deleted.
    pub(crate) fn drop_workspace_view(&mut self, workspace: Id) {
        self.workspaces.remove(&workspace);
        self.retried.remove(&workspace);
        self.restoring
            .retain(|(in_workspace, _), _| *in_workspace != workspace);
        self.snapshot_candidates
            .retain(|(in_workspace, _)| *in_workspace != workspace);
    }

    /// Stores and evaluates objects of one resource of a workspace that the
    /// server returned for a resource request (sync, section 4.3), without
    /// moving the scope's cursor: the catch-up still delivers what lies
    /// before them, and skips them when it reaches them.
    pub fn take_in_resource(
        &mut self,
        workspace: Id,
        objects: &[refmd_protocol::sync::StoredObject],
    ) -> Result<Changes, Error> {
        self.in_batch(|engine| engine.take_in(Scope::Workspace(workspace), objects, false))
    }

    /// Records that the server stored a queued submission at `positions`
    /// (sync, section 6): its objects are taken in at those positions,
    /// without moving the scope's cursor, and it leaves the outbox, in one
    /// transaction. What this device wrote therefore never disappears
    /// between the server's answer and the next catch-up, which skips these
    /// objects when it reaches them. Without one position per object, the
    /// submission only leaves the outbox and the catch-up brings it.
    pub fn acknowledge(
        &mut self,
        item: &crate::outbox::Queued,
        positions: &[u64],
    ) -> Result<Changes, Error> {
        if positions.len() != item.submission.objects.len() {
            crate::outbox::remove(self.store().connection(), item.id)?;
            return Ok(Changes::default());
        }
        let stored = self.batch_clock;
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
        let changes = self.in_batch(|engine| {
            let changes = engine.take_in(scope, &objects, false)?;
            crate::outbox::remove(engine.store().connection(), id)?;
            Ok(changes)
        })?;
        self.acknowledged.extend(changes.clone());
        Ok(changes)
    }

    fn take_in(
        &mut self,
        scope: Scope,
        objects: &[refmd_protocol::sync::StoredObject],
        advance: bool,
    ) -> Result<Changes, Error> {
        let (kind, id) = scope.key();
        {
            let engine = self;
            let mut changes = Changes::default();
            let mut last = None;
            if let Scope::Workspace(workspace) = scope {
                engine.deferred.snapshots = engine.plan_deferral(workspace, objects)?;
            }
            for stored in objects {
                engine.batch_clock = engine.batch_clock.max(stored.stored);
                last = last.max(Some(stored.position));
                let known = engine
                    .store
                    .connection()
                    .prepare_cached(
                        "SELECT 1 FROM objects WHERE scope_kind = ?1 AND scope_id = ?2 AND position = ?3",
                    )?
                    .exists(params![kind, id.to_vec(), stored.position as i64])?;
                // An object delivered again, for example by a resource
                // request, was taken in when it was first stored.
                if known {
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

    /// Runs `body` in one transaction in which update batches that change the
    /// same document load and store it once. If the local store fails, the
    /// transaction is rolled back and the verified state is loaded again from
    /// the store, since `body` may have changed it in memory.
    pub(crate) fn in_batch<T>(
        &mut self,
        body: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if self.batch_documents.is_some() || !self.store.connection().is_autocommit() {
            return body(self);
        }
        self.store.connection().execute_batch("BEGIN IMMEDIATE")?;
        self.batch_documents = Some(BTreeMap::new());
        let result = body(self).and_then(|value| {
            for ((workspace, resource), mut document) in
                self.batch_documents.take().unwrap_or_default()
            {
                crate::document::save(self.store.connection(), workspace, resource, &mut document)?;
            }
            let candidates = std::mem::take(&mut self.snapshot_candidates);
            self.write_due_snapshots(candidates, self.batch_clock)?;
            self.store.connection().execute_batch("COMMIT")?;
            Ok(value)
        });
        self.batch_documents = None;
        self.snapshot_candidates.clear();
        self.deferred = Default::default();
        if result.is_err() {
            let _ = self.store.connection().execute_batch("ROLLBACK");
            self.load_verified()?;
        }
        result
    }

    /// The cursor of a scope: the last position stored locally.
    pub fn cursor(&self, scope: Scope) -> Result<u64, Error> {
        let (kind, id) = scope.key();
        let position: Option<i64> = self
            .store
            .connection()
            .query_row(
                "SELECT position FROM cursors WHERE scope_kind = ?1 AND scope_id = ?2",
                params![kind, id.to_vec()],
                |row| row.get(0),
            )
            .ok();
        Ok(position.unwrap_or(0) as u64)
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
                    if matches!(entry.tbs.operation, Operation::CreateWorkspace(_))
                        && entry.tbs.workspace != workspace =>
                {
                    Err(Rejection::Invalid)
                }
                Ok(AnyObject::AuthorizationEntry(entry))
                    if matches!(entry.tbs.operation, Operation::CreateWorkspace(_)) =>
                {
                    WorkspaceView::create(&entry, self.accounts.clone()).map(|view| {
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
        if matches!(object.object_type.value(), 16 | 19 | 21 | 22) {
            self.unblocked += 1;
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
            Ok(AnyObject::CommentEvent(event)) => {
                changes
                    .documents
                    .insert((workspace, event.tbs.header.resource));
            }
            Ok(AnyObject::WorkspaceKeyDelivery(delivery)) => {
                let received = self.receive_workspace_key(workspace, &delivery)?;
                if received {
                    changes.workspaces.insert(workspace);
                    // Keys and changes that arrived before the key are read
                    // now.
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
                for resource in self.receive_resource_keys(workspace, &keys)? {
                    changes.documents.insert((workspace, resource));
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
                match self.receive_snapshot(workspace, &snapshot)? {
                    Read::Imported => {
                        changes.documents.insert((workspace, resource));
                    }
                    Read::Unchanged => {}
                    Read::NeedsKey => return Ok(Unread::NeedsKey),
                }
            }
            _ => {}
        }
        Ok(Unread::No)
    }

    /// Opens a workspace key delivered to this account and stores the key
    /// if it matches the key check of its epoch.
    pub(crate) fn receive_workspace_key(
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
        let Some(check) = view.log().current().epoch_key_check(context.epoch).copied() else {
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
                self.recover_earlier_epochs(workspace, context.epoch, &workspace_key)?;
            }
            return Ok(inserted > 0);
        }
        Ok(false)
    }

    /// The verified account logs this device holds.
    pub(crate) fn accounts_view(&self) -> &BTreeMap<Id, AccountLog> {
        &self.accounts
    }

    /// The key of a workspace epoch held by this device.
    pub fn workspace_key(&self, workspace: Id, epoch: u64) -> Result<Option<[u8; 32]>, Error> {
        let key: Option<Vec<u8>> = self
            .store
            .connection()
            .query_row(
                "SELECT key FROM workspace_keys WHERE workspace = ?1 AND epoch = ?2",
                params![workspace.0.to_vec(), epoch as i64],
                |row| row.get(0),
            )
            .ok();
        Ok(key.and_then(|key| key.try_into().ok()))
    }
}

impl Engine {
    /// This device's keys and signer in the latest verified state of a
    /// workspace.
    pub(crate) fn content_signer_pub(
        &self,
        workspace: Id,
    ) -> Result<(crate::account::DeviceKeys, Signer), Error> {
        self.content_signer(workspace)
    }

    /// This device's signer in the latest verified state of a workspace.
    fn content_signer(&self, workspace: Id) -> Result<(crate::account::DeviceKeys, Signer), Error> {
        let (keys, certificate, _account, log) = self.identity()?;
        let view = self.workspaces.get(&workspace).ok_or(Error::NoWorkspace)?;
        let signer = Signer {
            certificate,
            account_sequence: log.sequence(),
            authorization: view.log().current_ref(),
        };
        Ok((keys, signer))
    }

    /// Creates a document or folder in a workspace and returns its resource.
    pub fn create_document(
        &mut self,
        workspace: Id,
        title: &str,
        kind: &str,
        parent: Option<Id>,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let (keys, signer) = self.content_signer(workspace)?;
        let epoch = self.workspaces[&workspace].log().current().epoch();
        let workspace_key = self
            .workspace_key(workspace, epoch)?
            .ok_or(Error::NoWorkspace)?;
        let content_signer = crate::document::ContentSigner {
            signer,
            signing: &keys.signing,
        };
        let resource = self.store.transaction(|transaction| -> Result<Id, Error> {
            let (resource, _) = crate::document::create(
                transaction,
                workspace,
                epoch,
                &workspace_key,
                &content_signer,
                title,
                kind,
                parent,
                created,
            )?;
            Ok(resource)
        })?;
        if parent.is_some() {
            self.wrap_for_covering_links(workspace, resource, created)?;
        }
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Create,
            resource,
            created,
        )?;
        Ok(resource)
    }

    /// Edits a document's body with `edit` and queues the change.
    pub fn edit_document(
        &mut self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
        edit: impl FnOnce(&crate::document::Document) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let (keys, signer) = self.content_signer(workspace)?;
        // A resource this device created is usable before the server has
        // returned its key batch.
        let current = match self.workspaces[&workspace].resource_keys(&resource) {
            Some(versions) => {
                versions
                    .current_at(signer.authorization.sequence)
                    .ok_or(Error::NoWorkspace)?
                    .version
            }
            None => self
                .latest_local_key_version(workspace, resource)?
                .ok_or(Error::NoWorkspace)?,
        };
        let key =
            crate::document::resource_key(self.store.connection(), workspace, resource, current)?
                .ok_or(Error::NoWorkspace)?;
        let content_signer = crate::document::ContentSigner {
            signer,
            signing: &keys.signing,
        };
        self.store.transaction(|transaction| -> Result<(), Error> {
            let mut document = crate::document::load(
                transaction,
                workspace,
                resource,
                &content_signer.signer.certificate,
            )?;
            edit(&document)?;
            let target = crate::document::KeyedResource {
                workspace,
                resource,
                version: current,
                key,
            };
            crate::document::commit(
                transaction,
                &target,
                &mut document,
                &content_signer,
                created,
            )?;
            Ok(())
        })
    }

    /// Replaces the body of a document with `text`, queuing only the span
    /// that changed. Returns whether anything changed.
    pub fn set_document_text(
        &mut self,
        workspace: Id,
        resource: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<bool, Error> {
        if self.document_text(workspace, resource)? == text {
            return Ok(false);
        }
        self.edit_document(workspace, resource, created, |document| {
            document.replace_body(text).map(|_| ())
        })?;
        Ok(true)
    }

    /// Renames a document or folder.
    pub fn rename_document(
        &mut self,
        workspace: Id,
        resource: Id,
        title: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.edit_document(workspace, resource, created, |document| {
            document.set_title(title)
        })?;
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Rename,
            resource,
            created,
        )?;
        Ok(())
    }

    /// The body of a document as stored on this device.
    pub fn document_text(&self, workspace: Id, resource: Id) -> Result<String, Error> {
        let (_, certificate, _, _) = self.identity()?;
        Ok(
            crate::document::load(self.store.connection(), workspace, resource, &certificate)?
                .body()
                .to_string(),
        )
    }

    /// Unwraps the resource keys of an admitted batch with the workspace keys
    /// this device holds.
    pub(crate) fn receive_resource_keys(
        &mut self,
        workspace: Id,
        keys: &refmd_protocol::keys::ResourceKeys,
    ) -> Result<Vec<Id>, Error> {
        let epoch = keys.batch.tbs.epoch;
        let Some(workspace_key) = self.workspace_key(workspace, epoch)? else {
            return Ok(Vec::new());
        };
        let mut resources = Vec::new();
        for item in &keys.items {
            if let Ok(key) = item.unwrap_key(workspace, &workspace_key) {
                crate::document::store_resource_key(
                    self.store.connection(),
                    workspace,
                    item.resource,
                    item.version,
                    &key,
                )?;
                resources.push(item.resource);
            }
        }
        Ok(resources)
    }

    /// Imports an admitted update batch of another sender. While a batch of
    /// objects is taken in, the document is kept to be stored at its end.
    pub(crate) fn receive_update_batch(
        &mut self,
        workspace: Id,
        batch: &refmd_protocol::content::UpdateBatch,
    ) -> Result<Read, Error> {
        let header = &batch.tbs.header;
        // A device waiting to be added reads updates once it is added.
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(Read::NeedsKey);
        };
        if header.signer.certificate == own_certificate {
            return Ok(Read::Unchanged);
        }
        let Some(key) = crate::document::resource_key(
            self.store.connection(),
            workspace,
            header.resource,
            header.key_version,
        )?
        else {
            return Ok(Read::NeedsKey);
        };
        let Some(view) = self.workspaces.get(&workspace) else {
            return Ok(Read::NeedsKey);
        };
        let context = refmd_protocol::acceptance::Context::new(view.log(), view.directory());
        let signing_key = context
            .signer(&header.signer)
            .map_err(|_| Error::Internal("signer"))?
            .signing_key
            .clone();
        let mut document = self.take_document(workspace, header.resource, &own_certificate)?;
        let imported = crate::document::import_unsaved(&mut document, batch, &signing_key, &key);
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

    /// The document of a resource, from the batch being taken in or the
    /// store.
    pub(crate) fn take_document(
        &mut self,
        workspace: Id,
        resource: Id,
        own_certificate: &Hash,
    ) -> Result<crate::document::Document, Error> {
        match self
            .batch_documents
            .as_mut()
            .and_then(|documents| documents.remove(&(workspace, resource)))
        {
            Some(document) => Ok(document),
            None => crate::document::load(
                self.store.connection(),
                workspace,
                resource,
                own_certificate,
            ),
        }
    }

    /// Keeps a document for the end of the batch being taken in, or stores
    /// it at once if it `changed` outside a batch.
    pub(crate) fn put_document(
        &mut self,
        workspace: Id,
        resource: Id,
        mut document: crate::document::Document,
        changed: bool,
    ) -> Result<(), Error> {
        match &mut self.batch_documents {
            Some(documents) => {
                documents.insert((workspace, resource), document);
            }
            None if changed => {
                crate::document::save(self.store.connection(), workspace, resource, &mut document)?;
            }
            None => {}
        }
        Ok(())
    }

    /// The hash of this device's certificate, once it has one.
    pub(crate) fn own_certificate(&self) -> Result<Option<Hash>, Error> {
        Ok(
            secrets::get_fixed::<48>(self.store.connection(), name::DEVICE_CERTIFICATE)?
                .map(|certificate| Hash(*certificate)),
        )
    }
}

/// What reading an update batch did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Read {
    Imported,
    /// Nothing new, or a batch of this device.
    Unchanged,
    /// The resource key, the workspace, or this device's certificate is not
    /// available yet.
    NeedsKey,
}

impl Engine {
    /// The roles of a workspace with their decrypted names.
    pub fn roles(&self, workspace: Id) -> Result<Vec<(Id, String, Permissions)>, Error> {
        let view = self.workspaces.get(&workspace).ok_or(Error::NoWorkspace)?;
        let mut roles = Vec::new();
        for (id, role) in view.log().current().roles() {
            let name = self
                .decrypt_metadata(workspace, &role.name)
                .unwrap_or_default();
            roles.push((
                *id,
                String::from_utf8_lossy(&name).into_owned(),
                role.permissions,
            ));
        }
        Ok(roles)
    }

    /// Decrypts workspace metadata with the metadata key of its epoch.
    pub(crate) fn decrypt_workspace_metadata(
        &self,
        workspace: Id,
        metadata: &EncryptedMetadata,
    ) -> Result<Vec<u8>, Error> {
        self.decrypt_metadata(workspace, metadata)
    }

    /// Decrypts workspace metadata with the metadata key of its epoch.
    fn decrypt_metadata(
        &self,
        workspace: Id,
        metadata: &EncryptedMetadata,
    ) -> Result<Vec<u8>, Error> {
        let key = self
            .workspace_key(workspace, metadata.epoch)?
            .ok_or(Error::NoWorkspace)?;
        let epoch = WorkspaceEpoch {
            workspace,
            epoch: metadata.epoch,
        };
        let metadata_key = workspace_metadata_key(&key, &epoch)?;
        Ok(refmd_protocol::wire::ops::decrypt(
            metadata_key.as_slice(),
            aead::WORKSPACE_METADATA,
            &epoch,
            &metadata.ciphertext,
        )?
        .to_vec())
    }
}

/// The resource a content object belongs to, for the local index.
fn object_resource(object: &refmd_protocol::sync::Object) -> Option<Id> {
    match object.parse().ok()? {
        AnyObject::UpdateBatch(batch) => Some(batch.tbs.header.resource),
        AnyObject::Snapshot(snapshot) => Some(snapshot.tbs.header.resource),
        AnyObject::AttachmentManifest(manifest) => Some(manifest.tbs.header.resource),
        AnyObject::CommentEvent(event) => Some(event.tbs.header.resource),
        _ => None,
    }
}

/// The name of the workspace metadata key of an epoch for sender counters.
pub(crate) fn metadata_base(workspace: Id, epoch: u64) -> Vec<u8> {
    let mut base = b"workspace-metadata:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&epoch.to_be_bytes());
    base
}

fn store_record(connection: &Connection, record: &AccountRecord) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO account_records (account, sequence, record) VALUES (?1, ?2, ?3)",
        params![
            record.tbs.account.0.to_vec(),
            record.tbs.sequence as i64,
            encode(record)
        ],
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "ingest_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "integrity_tests.rs"]
mod integrity_tests;

/// The device setting that counts objects skipped for their unknown type.
const SKIPPED_OBJECTS: &str = "skipped-objects";

/// Decodes an `ObjectBatch` as the server sends it, keeping the objects of
/// types this client knows and listing the others, with their positions and
/// types, instead of failing the whole batch.
pub fn decode_batch(
    bytes: &[u8],
) -> Result<(ObjectBatch, Vec<(u64, u16)>), refmd_protocol::wire::Error> {
    use refmd_protocol::sync::{MAX_OBJECT_SIZE, Object, ObjectType, StoredObject};
    use refmd_protocol::wire::Reader;
    let mut reader = Reader::new(bytes);
    let body = reader.opaque(0, 0xffff_ffff)?;
    let caught_up = match reader.u8()? {
        0 => false,
        1 => true,
        other => return Err(refmd_protocol::wire::Error::InvalidPresence(other)),
    };
    reader.finish()?;
    let mut entries = Reader::new(body);
    let mut objects = Vec::new();
    let mut skipped = Vec::new();
    while !entries.is_empty() {
        let position = entries.u64()?;
        let stored = entries.u64()?;
        let kind = entries.u16()?;
        let bytes = entries.opaque(1, MAX_OBJECT_SIZE)?;
        match ObjectType::from_value(kind) {
            Ok(object_type) => objects.push(StoredObject {
                position,
                stored,
                object: Object {
                    object_type,
                    bytes: bytes.to_vec(),
                },
            }),
            Err(_) => skipped.push((position, kind)),
        }
    }
    Ok((ObjectBatch { objects, caught_up }, skipped))
}
