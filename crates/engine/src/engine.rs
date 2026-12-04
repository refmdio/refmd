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
use refmd_protocol::sync::{AnyObject, ObjectBatch, Submission, WorkspaceView};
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
}

impl Changes {
    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty() && self.workspaces.is_empty() && self.documents.is_empty()
    }

    /// Adds the changes of `other`.
    pub fn extend(&mut self, other: Changes) {
        self.accounts.extend(other.accounts);
        self.workspaces.extend(other.workspaces);
        self.documents.extend(other.documents);
    }
}

/// The engine of one account on one server.
pub struct Engine {
    store: Store,
    accounts: BTreeMap<Id, AccountLog>,
    workspaces: BTreeMap<Id, WorkspaceView>,
}

impl Engine {
    /// Opens the engine on a store, loading the verified account logs and
    /// workspace views it holds.
    pub fn open(store: Store) -> Result<Self, Error> {
        let mut engine = Self {
            store,
            accounts: BTreeMap::new(),
            workspaces: BTreeMap::new(),
        };
        engine.load_accounts()?;
        engine.load_workspaces()?;
        Ok(engine)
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
        object: &refmd_protocol::sync::Object,
        changes: &mut Changes,
    ) -> Result<Status, Error> {
        match scope {
            Scope::Account(account) => self.evaluate_account_object(account, object, changes),
            Scope::Workspace(workspace) => {
                self.evaluate_workspace_object(workspace, object, changes)
            }
        }
    }

    /// Creates the account of this device (sync, section 11.1).
    pub fn create_account(&mut self, created: Timestamp) -> Result<account::CreatedAccount, Error> {
        let created = account::create_account(&mut self.store, created)?;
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
    fn identity(&self) -> Result<(DeviceKeys, Hash, Id, &AccountLog), Error> {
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
                            trash_retention_days: 30,
                            history_retention_days: 365,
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
    pub fn ingest(&mut self, scope: Scope, batch: &ObjectBatch) -> Result<Changes, Error> {
        let (kind, id) = scope.key();
        let mut changes = Changes::default();
        for stored in &batch.objects {
            let status = match scope {
                Scope::Account(account) => {
                    self.evaluate_account_object(account, &stored.object, &mut changes)?
                }
                Scope::Workspace(workspace) => {
                    self.evaluate_workspace_object(workspace, &stored.object, &mut changes)?
                }
            };
            let resource = object_resource(&stored.object);
            self.store.transaction(|transaction| -> Result<(), Error> {
                transaction.execute(
                    "INSERT OR IGNORE INTO objects (scope_kind, scope_id, position, object_type, object, stored_at, resource, status)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        kind,
                        id.to_vec(),
                        stored.position as i64,
                        stored.object.object_type.value(),
                        encode(&stored.object),
                        stored.stored as i64,
                        resource.map(|resource| resource.0.to_vec()),
                        status as i64
                    ],
                )?;
                transaction.execute(
                    "INSERT INTO cursors (scope_kind, scope_id, position) VALUES (?1, ?2, ?3)
                     ON CONFLICT (scope_kind, scope_id) DO UPDATE SET position = max(position, excluded.position)",
                    params![kind, id.to_vec(), stored.position as i64],
                )?;
                Ok(())
            })?;
        }
        Ok(changes)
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
    ) -> Result<Status, Error> {
        match object.parse() {
            Ok(AnyObject::AccountRecord(record)) => {
                let before = self.accounts.get(&account).map(AccountLog::sequence);
                let status = self.add_account_record(account, &record)?;
                if self.accounts.get(&account).map(AccountLog::sequence) != before {
                    changes.accounts.insert(account);
                }
                Ok(status)
            }
            Ok(_) => Ok(Status::Accepted),
            Err(_) => Ok(Status::Rejected),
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
            Some(log) if record.tbs.sequence <= log.sequence() => return Ok(Status::Accepted),
            Some(log) => log.apply(record),
        };
        if result.is_err() {
            return Ok(Status::Rejected);
        }
        store_record(self.store.connection(), record)?;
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
        object: &refmd_protocol::sync::Object,
        changes: &mut Changes,
    ) -> Result<Status, Error> {
        let submission = Submission {
            objects: vec![object.clone()],
        };
        let admitted = match self.workspaces.get_mut(&workspace) {
            Some(view) => view.apply(&submission).is_ok(),
            None => match object.parse() {
                Ok(AnyObject::AuthorizationEntry(entry)) => {
                    match WorkspaceView::create(&entry, self.accounts.clone()) {
                        Ok(view) => {
                            self.workspaces.insert(workspace, view);
                            true
                        }
                        Err(_) => false,
                    }
                }
                _ => false,
            },
        };
        if !admitted {
            return Ok(Status::Pending);
        }
        match object.parse() {
            Ok(AnyObject::AuthorizationEntry(_)) => {
                changes.workspaces.insert(workspace);
            }
            Ok(AnyObject::WorkspaceKeyDelivery(delivery)) => {
                let received = self.receive_workspace_key(workspace, &delivery)?;
                if received {
                    changes.workspaces.insert(workspace);
                }
            }
            Ok(AnyObject::ResourceKeys(keys)) => {
                for resource in self.receive_resource_keys(workspace, &keys)? {
                    changes.documents.insert((workspace, resource));
                }
            }
            Ok(AnyObject::UpdateBatch(batch)) => {
                let imported = self.receive_update_batch(workspace, &batch)?;
                if imported {
                    changes
                        .documents
                        .insert((workspace, batch.tbs.header.resource));
                }
            }
            _ => {}
        }
        Ok(Status::Accepted)
    }

    /// Opens a workspace key delivered to this account and stores the key
    /// if it matches the key check of its epoch.
    fn receive_workspace_key(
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
            return Ok(inserted > 0);
        }
        Ok(false)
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
        })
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
    fn receive_resource_keys(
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

    /// Imports an admitted update batch of another sender.
    fn receive_update_batch(
        &mut self,
        workspace: Id,
        batch: &refmd_protocol::content::UpdateBatch,
    ) -> Result<bool, Error> {
        let header = &batch.tbs.header;
        let (_, own_certificate, _, _) = self.identity()?;
        if header.signer.certificate == own_certificate {
            return Ok(false);
        }
        let Some(key) = crate::document::resource_key(
            self.store.connection(),
            workspace,
            header.resource,
            header.key_version,
        )?
        else {
            return Ok(false);
        };
        let Some(view) = self.workspaces.get(&workspace) else {
            return Ok(false);
        };
        let context = refmd_protocol::acceptance::Context::new(view.log(), view.directory());
        let Ok(signer) = context.signer(&header.signer) else {
            return Ok(false);
        };
        let signing_key = signer.signing_key.clone();
        let connection = self.store.connection();
        let mut document =
            crate::document::load(connection, workspace, header.resource, &own_certificate)?;
        crate::document::import(connection, &mut document, batch, &signing_key, &key)
    }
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

    /// Adds the account of `member_log`, a verified account log, to a
    /// workspace with `role`, and delivers the current workspace key to it,
    /// in one submission.
    pub fn add_member(
        &mut self,
        workspace: Id,
        member_log: &AccountLog,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self.workspaces.get(&workspace).ok_or(Error::NoWorkspace)?;
        let state = view.log().current();
        let epoch = state.epoch();
        let key = self
            .workspace_key(workspace, epoch)?
            .ok_or(Error::NoWorkspace)?;
        let encryption = member_log
            .usable_encryption_key()
            .ok_or(Error::NoAccount)?
            .clone();
        let content = AuthorizationEntryContent {
            workspace,
            sequence: state.sequence() + 1,
            previous: state.last_hash(),
            created,
            author_account: account,
            author_certificate: certificate,
            author_account_sequence: account_sequence,
            operation: Operation::AddMember(refmd_protocol::authorization::AddMember {
                account: member_log.account(),
                identity_fingerprint: member_log.fingerprint(),
                role,
            }),
        };
        let entry: AuthorizationEntry =
            signed(&device.signing, label::AUTHORIZATION_ENTRY, content)?;
        let signer = Signer {
            certificate,
            account_sequence,
            authorization: AuthorizationRef {
                sequence: state.sequence() + 1,
                entry: authorization_entry_hash(&entry),
            },
        };
        let context = WorkspaceKeyContext {
            workspace,
            epoch,
            recipient_account: member_log.account(),
            encryption_generation: encryption.generation,
        };
        let delivery =
            deliver_workspace_key(context, &key, &encryption.key, signer, &device.signing)?;
        let submission = Submission {
            objects: vec![
                AnyObject::AuthorizationEntry(entry).to_object(),
                AnyObject::WorkspaceKeyDelivery(delivery).to_object(),
            ],
        };
        self.store.transaction(|transaction| -> Result<(), Error> {
            outbox::queue(
                transaction,
                Scope::Workspace(workspace),
                &submission,
                created,
            )?;
            Ok(())
        })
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
fn metadata_base(workspace: Id, epoch: u64) -> Vec<u8> {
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
