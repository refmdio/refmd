//! The engine of one account on one server: verified logs, workspace views,
//! keys, and the objects exchanged with the server.

pub(crate) mod api_client;
pub(crate) mod bootstrap;
pub(crate) mod channel_wire;
pub(crate) mod counters;
mod documents;
mod ingest;
pub mod outbox;
pub(crate) mod pending;
pub(crate) mod starter;
pub(crate) mod sync_driver;

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::account::{AccountLog, AccountRecord};
use refmd_protocol::federation::FederatedWorkspaceView;
use refmd_protocol::sync::ObjectBatch;
use refmd_protocol::wire::{Hash, Id, Timestamp, encode};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::secrets::{self, name};
use crate::store::Store;
use crate::{Error, Scope};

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

    /// Whether this change set only updates live document content in an active
    /// workspace, with no membership, account, or fork changes — allowing sync
    /// loops to notify the UI immediately before background maintenance.
    pub fn is_live_doc_only(&self, scope: Scope, lost: bool) -> bool {
        matches!(scope, Scope::Workspace(_))
            && !lost
            && !self.documents.is_empty()
            && self.workspaces.is_empty()
            && self.accounts.is_empty()
            && !self.account_messages
            && self.forks.is_empty()
    }
}

const HOT_DOC_CACHE_CAP: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct DocStoreFingerprint {
    state_rowid: Option<i64>,
    state_len: i64,
    update_count: i64,
    max_update_seq: i64,
}

struct CachedDocument {
    workspace: Id,
    resource: Id,
    certificate: Hash,
    fingerprint: DocStoreFingerprint,
    document: crate::document::Document,
}

/// The engine of one account on one server.
pub struct Engine {
    store: Store,
    accounts: BTreeMap<Id, AccountLog>,
    workspaces: BTreeMap<Id, FederatedWorkspaceView>,
    /// Resources this device restored, with how many trash-state pushes that
    /// still list them may yet be stale: a push the server queued before
    /// handling the restore arrives after it.
    pub(crate) restoring: BTreeMap<(Id, Id), u8>,
    /// While a batch of objects is taken in, the documents its update batches
    /// changed, stored once at its end.
    batch_documents: Option<BTreeMap<(Id, Id), crate::document::Document>>,
    /// Bounded cache of recently accessed Loro documents verified against
    /// SQLite `(state_rowid, state_len, update_count, max_update_seq)` so
    /// keystrokes, presence updates, and reads avoid re-parsing 80–100 KiB
    /// Loro snapshots on every operation.
    hot_docs: std::cell::RefCell<Vec<CachedDocument>>,
    /// Pre-reserved sender-counter leases `(generation, remaining)` for
    /// ephemeral `PRESENCE_V2` packets, persisted upfront in SQLite via
    /// `counters::reserve(..., PRESENCE_COUNTER_BATCH)` so rapid cursor moves
    /// never issue a separate synchronous DB transaction per keystroke while
    /// remaining strictly crash-safe against counter reuse.
    pub(crate) presence_leases: std::cell::RefCell<BTreeMap<Vec<u8>, (u32, u32)>>,
    /// Update batches set aside for a snapshot later in the batch.
    pub(crate) deferred: crate::snapshots::Deferred,
    /// Documents that received update batches, which may be due for a
    /// snapshot, and the time of the batch that brought them.
    snapshot_candidates: BTreeSet<(Id, Id)>,
    /// `KIND_PLUGIN_DATA` documents that healed pre-cut offline divergence and
    /// need a healing shallow `SnapshotV2` emitted once the outbox clears.
    pub(crate) healing_snapshots: BTreeSet<(Id, Id)>,
    /// Changes of submissions the server acknowledged, reported with the
    /// next batch taken in (`acknowledge`).
    acknowledged: Changes,
    /// Member names opened from the stored objects, cached until a name-bearing
    /// object, authorization entry, account record, or workspace key changes
    /// (`name_generation`).
    pub(crate) names: std::cell::RefCell<crate::names::NameCache>,
    pub(crate) name_generation: std::cell::Cell<u64>,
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
        Self::open_with_progress(store, |_| {})
    }

    /// Opens the engine on a store like [`Self::open`], reporting monotonic
    /// startup progress (`0..=100`) to `on_progress` as account logs and any
    /// uncheckpointed workspace objects are replayed.
    pub fn open_with_progress(store: Store, on_progress: impl FnMut(u8)) -> Result<Self, Error> {
        let mut engine = Self {
            store,
            accounts: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            restoring: BTreeMap::new(),
            batch_documents: None,
            hot_docs: std::cell::RefCell::new(Vec::new()),
            presence_leases: std::cell::RefCell::new(BTreeMap::new()),
            deferred: Default::default(),
            snapshot_candidates: BTreeSet::new(),
            healing_snapshots: BTreeSet::new(),
            batch_clock: 0,
            acknowledged: Changes::default(),
            names: Default::default(),
            name_generation: std::cell::Cell::new(1),
            unblocked: 1,
            retried: BTreeMap::new(),
        };
        // Stored data that does not decode was written in other encodings,
        // whatever the store's version says.
        let incompatible = |error: Error| match error {
            Error::Protocol(_) => Error::Store(crate::store::StoreError::Incompatible),
            other => other,
        };
        engine
            .load_verified_with_progress(on_progress)
            .map_err(incompatible)?;
        Ok(engine)
    }

    /// Loads the account logs and workspace views from the records,
    /// checkpoints, and delta objects stored. Each was verified before it was
    /// stored, and the store authenticates what it holds, so their signatures
    /// are not verified again; every other check is.
    fn load_verified(&mut self) -> Result<(), Error> {
        self.load_verified_with_progress(|_| {})
    }

    fn load_verified_with_progress(
        &mut self,
        mut on_progress: impl FnMut(u8),
    ) -> Result<(), Error> {
        self.clear_hot_documents();
        self.presence_leases.borrow_mut().clear();
        let mut last_percent: Option<u8> = None;
        let mut emit = |pct: u8| {
            let clamped = pct.min(100);
            if last_percent.is_none_or(|prev| clamped > prev) {
                last_percent = Some(clamped);
                on_progress(clamped);
            }
        };
        self.accounts.clear();
        self.workspaces.clear();
        self.bump_name_generation();
        refmd_protocol::wire::ops::replay_verified(|| {
            self.load_accounts()?;
            emit(5);
            self.load_workspaces_with_progress(&mut emit)
        })?;
        emit(100);
        Ok(())
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub(crate) fn store_mut(&mut self) -> &mut Store {
        &mut self.store
    }

    /// The verified log of an account.
    pub fn account_log(&self, account: &Id) -> Option<&AccountLog> {
        self.accounts.get(account)
    }

    /// The view of a workspace.
    pub fn workspace(&self, workspace: &Id) -> Option<&FederatedWorkspaceView> {
        self.workspaces.get(workspace)
    }

    pub(crate) fn workspace_mut(&mut self, workspace: &Id) -> Option<&mut FederatedWorkspaceView> {
        self.workspaces.get_mut(workspace)
    }

    /// The workspaces this device holds a verified view of.
    pub(crate) fn workspace_ids(&self) -> Vec<Id> {
        self.workspaces.keys().copied().collect()
    }

    /// How many objects of types this client does not know were skipped on
    /// this device.
    pub fn skipped_objects(&self) -> Result<u64, Error> {
        Ok(self
            .device_setting(SKIPPED_OBJECTS)?
            .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
            .map_or(0, u64::from_be_bytes))
    }

    /// Invalidates [`NameCache`] after a name-bearing object, authorization
    /// entry, account record, workspace key, or forgotten workspace changes.
    pub(crate) fn bump_name_generation(&self) {
        self.name_generation
            .set(self.name_generation.get().wrapping_add(1));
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
        self.healing_snapshots
            .retain(|(in_workspace, _)| *in_workspace != workspace);
        self.invalidate_hot_workspace(workspace);
        self.presence_leases.borrow_mut().clear();
        self.bump_name_generation();
    }

    /// Evicts a purged document from any active batch write-back buffer and
    /// pending snapshot-candidate set so it cannot be resurrected on batch commit.
    pub(crate) fn evict_document_batch_state(&mut self, workspace: Id, resource: Id) {
        if let Some(batch) = self.batch_documents.as_mut() {
            batch.remove(&(workspace, resource));
        }
        self.snapshot_candidates.remove(&(workspace, resource));
        self.healing_snapshots.remove(&(workspace, resource));
        self.invalidate_hot_document(workspace, resource);
    }

    fn doc_store_fingerprint(
        conn: &Connection,
        workspace: Id,
        resource: Id,
    ) -> Result<DocStoreFingerprint, Error> {
        let key = params![workspace.0.as_slice(), resource.0.as_slice()];
        let state_info: Option<(i64, i64)> = conn
            .prepare_cached(
                "SELECT rowid, length(state) FROM document_states WHERE workspace = ?1 AND resource = ?2",
            )?
            .query_row(key, |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let (update_count, max_update_seq): (i64, i64) = conn
            .prepare_cached(
                "SELECT count(*), coalesce(max(sequence), -1) FROM document_updates WHERE workspace = ?1 AND resource = ?2",
            )?
            .query_row(key, |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(DocStoreFingerprint {
            state_rowid: state_info.map(|(id, _)| id),
            state_len: state_info.map_or(0, |(_, len)| len),
            update_count,
            max_update_seq,
        })
    }

    pub(crate) fn take_hot_document(
        &self,
        workspace: Id,
        resource: Id,
        certificate: &Hash,
    ) -> Result<crate::document::Document, Error> {
        let candidate = {
            let mut cache = self.hot_docs.borrow_mut();
            cache
                .iter()
                .position(|entry| {
                    entry.workspace == workspace
                        && entry.resource == resource
                        && entry.certificate == *certificate
                })
                .map(|idx| cache.remove(idx))
        };
        if let Some(entry) = candidate
            && Self::doc_store_fingerprint(self.store.connection(), workspace, resource)?
                == entry.fingerprint
        {
            return Ok(entry.document);
        }
        crate::document::load(self.store.connection(), workspace, resource, certificate)
    }

    pub(crate) fn put_hot_document(
        &self,
        workspace: Id,
        resource: Id,
        certificate: Hash,
        document: crate::document::Document,
    ) {
        let Ok(fingerprint) =
            Self::doc_store_fingerprint(self.store.connection(), workspace, resource)
        else {
            return;
        };
        let mut cache = self.hot_docs.borrow_mut();
        cache.retain(|entry| !(entry.workspace == workspace && entry.resource == resource));
        if cache.len() >= HOT_DOC_CACHE_CAP {
            cache.remove(0);
        }
        cache.push(CachedDocument {
            workspace,
            resource,
            certificate,
            fingerprint,
            document,
        });
    }

    pub(crate) fn with_hot_document<T>(
        &self,
        workspace: Id,
        resource: Id,
        certificate: &Hash,
        f: impl FnOnce(&crate::document::Document) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let document = self.take_hot_document(workspace, resource, certificate)?;
        let result = f(&document);
        self.put_hot_document(workspace, resource, *certificate, document);
        result
    }

    pub(crate) fn invalidate_hot_document(&self, workspace: Id, resource: Id) {
        self.hot_docs
            .borrow_mut()
            .retain(|entry| !(entry.workspace == workspace && entry.resource == resource));
    }

    pub(crate) fn invalidate_hot_workspace(&self, workspace: Id) {
        self.hot_docs
            .borrow_mut()
            .retain(|entry| entry.workspace != workspace);
    }

    pub(crate) fn clear_hot_documents(&self) {
        self.hot_docs.borrow_mut().clear();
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
                self.invalidate_hot_document(workspace, resource);
                crate::document::save(self.store.connection(), workspace, resource, &mut document)?;
            }
            let mut candidates = std::mem::take(&mut self.snapshot_candidates);
            candidates.extend(self.healing_snapshots.iter().copied());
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

    /// The verified account logs this device holds.
    pub(crate) fn accounts_view(&self) -> &BTreeMap<Id, AccountLog> {
        &self.accounts
    }

    /// The key of a workspace epoch held by this device.
    pub(crate) fn workspace_key(
        &self,
        workspace: Id,
        epoch: u64,
    ) -> Result<Option<[u8; 32]>, Error> {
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
#[path = "tests/ingest.rs"]
mod ingest_tests;

#[cfg(test)]
#[path = "tests/integrity.rs"]
mod integrity_tests;

// The unit tests use files; the web client is tested in tests/web.rs.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

/// The device setting that counts objects skipped for their unknown type.
const SKIPPED_OBJECTS: &str = "skipped-objects";

/// Decodes an `ObjectBatch` as the server sends it, keeping the objects of
/// types this client knows and listing the others, with their positions and
/// types, instead of failing the whole batch.
pub fn decode_batch(
    bytes: &[u8],
) -> Result<(ObjectBatch, Vec<(u64, u16)>), refmd_protocol::wire::Error> {
    ObjectBatch::decode_lossy(bytes)
}
