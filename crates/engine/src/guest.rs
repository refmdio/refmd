//! A guest of a share link (sync, section 9; key hierarchy, section 7): the
//! state of one link in its own store, separate from any account.
//!
//! The guest derives the link values from the link secret, holds its own
//! signing and encryption keys and its certificate signed by the link grant
//! key, and verifies everything its link channel delivers with a workspace
//! view that admits resource key excerpts. It reads the keys of the shared
//! resources from the link keys of its link and from the key deliveries
//! addressed to it, and, at the edit level, signs update batches itself.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::acceptance::Context;
use refmd_protocol::account::{AccountLog, AccountRecord};
use refmd_protocol::authorization::{Operation, ShareLevel};
use refmd_protocol::keys::{
    DerivedKey, GuestCertificate, GuestCertificateContent, LinkId, LinkSecrets, derived_key,
    guest_certificate_hash, guest_profile, open_guest_keys, open_guest_profile,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Object, ObjectBatch, Submission, WorkspaceView};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{
    Hash, Id, KemPublicKey, SignaturePublicKey, Signer, Timestamp, decode, encode,
};
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use crate::engine::Status;
use crate::store::Store;
use crate::{Changes, DocumentSummary, Error, Scope, counters, document, outbox, secrets};

/// The names of a guest's secrets.
mod name {
    pub const WORKSPACE: &str = "guest.workspace";
    pub const LINK: &str = "guest.link";
    pub const SECRET: &str = "guest.link-secret";
    pub const SIGNING_SEED: &str = "guest.signing-seed";
    pub const ENCRYPTION_SEED: &str = "guest.encryption-seed";
    pub const CERTIFICATE: &str = "guest.certificate";
    pub const TOKEN: &str = "guest.token";
    pub const DISPLAY_NAME: &str = "guest.display-name";
}

/// The workspace object types, as stored.
const AUTHORIZATION_ENTRY: u16 = 16;
const UPDATE_BATCH: u16 = 25;

/// A share link: its workspace, its identifier, and its secret from the URL
/// fragment.
#[derive(Clone)]
pub struct LinkSecret {
    pub workspace: Id,
    pub link: Id,
    secret: Zeroizing<[u8; 32]>,
}

impl core::fmt::Debug for LinkSecret {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("LinkSecret")
            .field("workspace", &self.workspace)
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

impl LinkSecret {
    pub fn new(workspace: Id, link: Id, secret: [u8; 32]) -> Self {
        Self {
            workspace,
            link,
            secret: Zeroizing::new(secret),
        }
    }

    /// The link of a share link URL, `https://{host}/s/{workspace}/{link}#{secret}`
    /// (or `http://` for a loopback development server).
    pub fn from_url(url: &str) -> Option<Self> {
        let parsed = refmd_protocol::keys::ShareLinkUrl::parse(url).ok()?;
        Some(Self::new(parsed.workspace, parsed.link, *parsed.secret))
    }

    fn derive(&self) -> Result<LinkSecrets, Error> {
        Ok(LinkSecrets::derive(
            &self.secret,
            &LinkId {
                workspace: self.workspace,
                link: self.link,
            },
        )?)
    }

    /// The access token the server checks before registering a guest.
    pub fn access_token(&self) -> Result<Zeroizing<[u8; 32]>, Error> {
        Ok(Zeroizing::new(*self.derive()?.access_token))
    }
}

/// The guest of one share link.
pub struct GuestEngine {
    store: Store,
    workspace: Id,
    link: Id,
    wrapping_key: Zeroizing<[u8; 32]>,
    access_token: Zeroizing<[u8; 32]>,
    certificate: GuestCertificate,
    certificate_hash: Hash,
    signing: signature::SigningKey,
    encryption: kem::DecapsulationKey,
    accounts: BTreeMap<Id, AccountLog>,
    view: Option<WorkspaceView>,
    /// Whether link keys of this link that open under the wrapping key
    /// derived from the link secret, and match their key checks, are
    /// accepted in the view. Until then the view may be one the server made
    /// up, so nothing is shown and no key delivery is trusted.
    anchored: bool,
}

impl GuestEngine {
    /// Becomes a guest of `link` in an empty store: creates the guest's keys
    /// and its certificate for the link's `level` and `expires`, which the
    /// server states before registration (sync, section 9.1).
    pub fn create(
        store: Store,
        link: &LinkSecret,
        level: ShareLevel,
        expires: Option<Timestamp>,
    ) -> Result<Self, Error> {
        let derived = link.derive()?;
        let signing = signature::SigningKey::generate(SignatureSuite::MlDsa87)?;
        let encryption = kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm)?;
        let certificate = GuestCertificateContent {
            workspace: link.workspace,
            link: link.link,
            guest: Id::random()?,
            signing_key: SignaturePublicKey(signing.verifying_key()),
            encryption_key: KemPublicKey(encryption.encapsulation_key()),
            level,
            expires,
        }
        .sign(&derived.grant_key)?;
        let connection = store.connection();
        secrets::put(connection, name::WORKSPACE, &link.workspace.0)?;
        secrets::put(connection, name::LINK, &link.link.0)?;
        secrets::put(connection, name::SECRET, link.secret.as_slice())?;
        secrets::put(connection, name::SIGNING_SEED, signing.seed().as_slice())?;
        secrets::put(connection, name::ENCRYPTION_SEED, encryption.seed())?;
        secrets::put(connection, name::CERTIFICATE, &encode(&certificate))?;
        Self::open(store)
    }

    /// Opens the guest held in `store`, verifying again what it stored.
    pub fn open(store: Store) -> Result<Self, Error> {
        let connection = store.connection();
        let missing = || Error::Internal("guest state");
        let workspace =
            Id(*secrets::get_fixed::<16>(connection, name::WORKSPACE)?.ok_or_else(missing)?);
        let link = Id(*secrets::get_fixed::<16>(connection, name::LINK)?.ok_or_else(missing)?);
        let secret: [u8; 32] =
            *secrets::get_fixed::<32>(connection, name::SECRET)?.ok_or_else(missing)?;
        let signing_seed = secrets::get(connection, name::SIGNING_SEED)?.ok_or_else(missing)?;
        let encryption_seed =
            secrets::get(connection, name::ENCRYPTION_SEED)?.ok_or_else(missing)?;
        let certificate: GuestCertificate =
            decode(&secrets::get(connection, name::CERTIFICATE)?.ok_or_else(missing)?)?;
        let derived = LinkSecret::new(workspace, link, secret).derive()?;
        let mut guest = Self {
            workspace,
            link,
            wrapping_key: Zeroizing::new(*derived.wrapping_key),
            access_token: Zeroizing::new(*derived.access_token),
            certificate_hash: guest_certificate_hash(&certificate),
            certificate,
            signing: signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &signing_seed)?,
            encryption: kem::DecapsulationKey::from_seed(
                KemSuite::MlKem1024HkdfSha384Aes256Gcm,
                &encryption_seed,
            )?,
            accounts: BTreeMap::new(),
            view: None,
            anchored: false,
            store,
        };
        guest.load()?;
        Ok(guest)
    }

    /// Replays the account records and accepted objects held.
    fn load(&mut self) -> Result<(), Error> {
        let mut records: BTreeMap<Id, Vec<AccountRecord>> = BTreeMap::new();
        {
            let mut statement = self
                .store
                .connection()
                .prepare("SELECT record FROM account_records ORDER BY account, sequence")?;
            let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
            for row in rows {
                let record: AccountRecord = decode(&row?)?;
                records.entry(record.tbs.account).or_default().push(record);
            }
        }
        let accepted = self.objects_with_status(Status::Accepted, None)?;
        // The records and objects were verified before they were stored, and
        // the encrypted store authenticates them, so their signatures are not
        // verified again; every other check is.
        refmd_protocol::wire::ops::replay_verified(|| {
            for (account, records) in records {
                if let Ok(log) = AccountLog::verify(&records) {
                    self.accounts.insert(account, log);
                }
            }
            for (_, object) in &accepted {
                self.admit(object);
            }
        });
        self.receive_keys()?;
        Ok(())
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn workspace(&self) -> Id {
        self.workspace
    }

    pub fn link(&self) -> Id {
        self.link
    }

    /// The level the link grants.
    pub fn level(&self) -> ShareLevel {
        self.certificate.tbs.level
    }

    /// The encoded certificate, which registration stores.
    pub fn certificate_bytes(&self) -> Vec<u8> {
        encode(&self.certificate)
    }

    pub fn certificate_hash(&self) -> Hash {
        self.certificate_hash
    }

    /// An encoded renewal of this guest's registration created at `created`,
    /// signed with the guest's key, with which a registered guest obtains a
    /// new guest token (sync, section 9.1).
    pub fn renewal(&self, created: refmd_protocol::wire::Timestamp) -> Result<Vec<u8>, Error> {
        let renewal = refmd_protocol::keys::GuestRenewalContent {
            workspace: self.workspace,
            link: self.link,
            guest_certificate: self.certificate_hash,
            created,
        }
        .sign(&self.signing)?;
        Ok(encode(&renewal))
    }

    pub fn access_token(&self) -> &[u8; 32] {
        &self.access_token
    }

    /// The guest token of the last registration, if any.
    pub fn token(&self) -> Result<Option<Zeroizing<String>>, Error> {
        Ok(secrets::get(self.store.connection(), name::TOKEN)?
            .and_then(|token| String::from_utf8(token.to_vec()).ok())
            .map(Zeroizing::new))
    }

    pub fn set_token(&self, token: &str) -> Result<(), Error> {
        Ok(secrets::put(
            self.store.connection(),
            name::TOKEN,
            token.as_bytes(),
        )?)
    }

    /// The verified view of the workspace, once its first entry is accepted.
    pub fn view(&self) -> Option<&WorkspaceView> {
        self.view.as_ref()
    }

    /// Whether the view is anchored in link keys that only holders of the
    /// link secret could have made (key hierarchy, section 7).
    pub fn anchored(&self) -> bool {
        self.anchored
    }

    /// The resource the link shares.
    pub fn shared_resource(&self) -> Option<Id> {
        if !self.anchored {
            return None;
        }
        self.view
            .as_ref()?
            .log()
            .current()
            .links()
            .get(&self.link)
            .map(|link| link.resource)
    }

    /// Whether the link is revoked.
    pub fn revoked(&self) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.log()
                .current()
                .links()
                .get(&self.link)
                .is_some_and(|link| link.revoked())
        })
    }

    /// The last position stored from the link channel.
    pub fn cursor(&self) -> Result<u64, Error> {
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let position: Option<i64> = self
            .store
            .connection()
            .query_row(
                "SELECT position FROM cursors WHERE scope_kind = ?1 AND scope_id = ?2",
                params![kind, id.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(position.unwrap_or(0) as u64)
    }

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
        changes.extend(self.receive_keys()?);
        Ok(changes)
    }

    /// Admits one object to the view, creating the view from the first
    /// authorization entry. Returns whether it was admitted.
    fn admit(&mut self, object: &Object) -> bool {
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
                    match WorkspaceView::create(&entry, self.accounts.clone()) {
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

    fn evaluate(&mut self, object: &Object, changes: &mut Changes) -> Result<Status, Error> {
        if self.view.is_none()
            && let Ok(AnyObject::AuthorizationEntry(entry)) = object.parse()
            && entry.tbs.workspace != self.workspace
        {
            return Ok(Status::Rejected);
        }
        if !self.admit(object) {
            return Ok(Status::Pending);
        }
        match object.parse() {
            Ok(AnyObject::AuthorizationEntry(_) | AnyObject::GuestProfile(_)) => {
                changes.workspaces.insert(self.workspace);
            }
            // A change that does not open is set aside; later ones are still
            // read.
            Ok(AnyObject::UpdateBatch(batch)) => match self.import(&batch) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, batch.tbs.header.resource));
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
    fn import(&self, batch: &refmd_protocol::content::UpdateBatch) -> Result<bool, Error> {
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
        let Some(view) = &self.view else {
            return Ok(false);
        };
        let Ok(signer) = Context::new(view.log(), view.directory()).signer(&header.signer) else {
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

    /// Unwraps the keys of the link's resources from the link keys of this
    /// link and opens the key deliveries addressed to this guest, checking
    /// each key against its accepted key item; then reads the changes of
    /// resources whose keys arrived.
    fn receive_keys(&mut self) -> Result<Changes, Error> {
        let Some(view) = &self.view else {
            return Ok(Changes::default());
        };
        let connection = self.store.connection();
        let key_check = |resource: Id, version: u64| {
            view.resource_keys(&resource)?
                .version(version)
                .map(|version| version.key_check)
        };
        let mut received: BTreeSet<Id> = BTreeSet::new();
        let mut anchored = self.anchored;
        let mut store = |resource: Id, version: u64, key: &[u8; 32]| -> Result<(), Error> {
            if document::resource_key(connection, self.workspace, resource, version)?.is_none() {
                document::store_resource_key(connection, self.workspace, resource, version, key)?;
                received.insert(resource);
            }
            Ok(())
        };
        for (_, object) in self.objects_with_status(Status::Accepted, Some(21))? {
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
                    anchored = true;
                    store(item.resource, item.version, &key)?;
                }
            }
        }
        let context = Context::new(view.log(), view.directory());
        // Deliveries are trusted only in a view anchored by the link secret.
        let deliveries = if anchored {
            self.objects_with_status(Status::Accepted, Some(24))?
        } else {
            Vec::new()
        };
        for (_, object) in deliveries {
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
        // Keys of earlier versions, from the chain each version carries.
        if anchored {
            let excerpts: Vec<_> = self
                .objects_with_status(Status::Accepted, Some(20))?
                .into_iter()
                .filter_map(|(_, object)| match object.parse() {
                    Ok(AnyObject::ResourceKeyExcerpt(excerpt)) => Some(excerpt),
                    _ => None,
                })
                .collect();
            received.extend(document::recover_earlier_versions(
                connection,
                self.workspace,
                excerpts.iter().map(|excerpt| &excerpt.item),
                key_check,
            )?);
        }
        let mut changes = Changes::default();
        if anchored && !self.anchored {
            changes.workspaces.insert(self.workspace);
        }
        self.anchored = anchored;
        if !received.is_empty() {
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
                let context = Context::new(view.log(), view.directory());
                for (resource, objects) in &per_resource {
                    let mut document =
                        document::load(transaction, workspace, *resource, &certificate_hash)?;
                    let mut changed = false;
                    let mut key_cache: BTreeMap<u64, Option<[u8; 32]>> = BTreeMap::new();
                    for (_, object) in objects {
                        let Ok(AnyObject::UpdateBatch(batch)) = object.parse() else {
                            continue;
                        };
                        let header = &batch.tbs.header;
                        if header.signer.certificate == certificate_hash {
                            continue;
                        }
                        let key = match key_cache.get(&header.key_version) {
                            Some(cached) => *cached,
                            None => {
                                let loaded = document::resource_key(
                                    transaction,
                                    workspace,
                                    header.resource,
                                    header.key_version,
                                )?;
                                key_cache.insert(header.key_version, loaded);
                                loaded
                            }
                        };
                        let Some(key) = key else {
                            continue;
                        };
                        let Ok(signer) = context.signer(&header.signer) else {
                            continue;
                        };
                        if let Ok(true) = document::import_unsaved(
                            &mut document,
                            &batch,
                            signer.signing_key,
                            &key,
                        ) {
                            changed = true;
                        }
                    }
                    if changed {
                        document::save(transaction, workspace, *resource, &mut document)?;
                    }
                    changes.documents.insert((workspace, *resource));
                }
                Ok(())
            })?;
        }
        Ok(changes)
    }

    fn objects_with_status(
        &self,
        status: Status,
        object_type: Option<u16>,
    ) -> Result<Vec<(u64, Object)>, Error> {
        // The first value is the row identifier: excerpts of one key batch
        // share a position.
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut statement = self.store.connection().prepare(
            "SELECT rowid, object FROM objects
             WHERE scope_kind = ?1 AND scope_id = ?2 AND status = ?3
               AND (?4 IS NULL OR object_type = ?4)
             ORDER BY position, part",
        )?;
        let rows = statement.query_map(
            params![kind, id.to_vec(), status as i64, object_type],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?;
        let mut objects = Vec::new();
        for row in rows {
            let (position, bytes) = row?;
            // An object this client cannot read is skipped, not fatal.
            if let Ok(object) = decode(&bytes) {
                objects.push((position as u64, object));
            }
        }
        Ok(objects)
    }

    fn content_objects(&self, resource: Id) -> Result<Vec<(u64, Object)>, Error> {
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut statement = self.store.connection().prepare(
            "SELECT position, object FROM objects
             WHERE scope_kind = ?1 AND scope_id = ?2 AND status = ?3 AND resource = ?4
               AND object_type = ?5
             ORDER BY position, part",
        )?;
        let rows = statement.query_map(
            params![
                kind,
                id.to_vec(),
                Status::Accepted as i64,
                resource.0.to_vec(),
                UPDATE_BATCH
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?;
        let mut objects = Vec::new();
        for row in rows {
            let (position, bytes) = row?;
            // An object this client cannot read is skipped, not fatal.
            if let Ok(object) = decode(&bytes) {
                objects.push((position as u64, object));
            }
        }
        Ok(objects)
    }

    /// Adds a record of an account log of the workspace's principals.
    pub fn add_account_record(&mut self, record: &AccountRecord) -> Result<bool, Error> {
        let account = record.tbs.account;
        let result = match self.accounts.get_mut(&account) {
            None => AccountLog::first(record).map(|log| {
                self.accounts.insert(account, log);
            }),
            Some(log) if record.tbs.sequence <= log.sequence() => return Ok(false),
            Some(log) => log.apply(record),
        };
        if result.is_err() {
            return Ok(false);
        }
        self.store.connection().execute(
            "INSERT OR IGNORE INTO account_records (account, sequence, record) VALUES (?1, ?2, ?3)",
            params![
                account.0.to_vec(),
                record.tbs.sequence as i64,
                encode(record)
            ],
        )?;
        if let (Some(view), Some(log)) = (&mut self.view, self.accounts.get(&account)) {
            view.update_account(log.clone());
        }
        Ok(true)
    }

    /// The accounts that the workspace's entries name and this guest does not
    /// hold a log of.
    pub fn missing_accounts(&self) -> Result<Vec<Id>, Error> {
        let mut missing = BTreeSet::new();
        for status in [Status::Accepted, Status::Pending] {
            for (_, object) in self.objects_with_status(status, Some(AUTHORIZATION_ENTRY))? {
                if let Ok(AnyObject::AuthorizationEntry(entry)) = object.parse() {
                    let mut accounts = vec![entry.tbs.author_account];
                    match &entry.tbs.operation {
                        Operation::AddMember(operation) => accounts.push(operation.account),
                        Operation::ChangeMemberRole(operation) => accounts.push(operation.account),
                        Operation::RemoveMember(operation) => accounts.push(operation.account),
                        _ => {}
                    }
                    missing.extend(
                        accounts
                            .into_iter()
                            .filter(|account| !self.accounts.contains_key(account)),
                    );
                }
            }
        }
        Ok(missing.into_iter().collect())
    }

    /// The principals' accounts, with the number of records held of each.
    pub fn principal_record_counts(&self) -> Vec<(Id, u64)> {
        self.view
            .as_ref()
            .map(|view| {
                view.directory()
                    .accounts
                    .keys()
                    .map(|account| {
                        let count = self
                            .accounts
                            .get(account)
                            .map_or(0, |log| log.sequence() + 1);
                        (*account, count)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Evaluates again, in order, the objects that waited for account logs or
    /// earlier objects, until no more are accepted.
    pub fn retry_pending(&mut self) -> Result<Changes, Error> {
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut changes = Changes::default();
        loop {
            let pending = self.objects_with_status(Status::Pending, None)?;
            let mut updates = Vec::new();
            for (row, object) in pending {
                let status = self.evaluate(&object, &mut changes)?;
                if status != Status::Pending {
                    updates.push((row, status));
                }
            }
            if updates.is_empty() {
                break;
            }
            self.store.transaction(|transaction| -> Result<(), Error> {
                let mut stmt = transaction.prepare_cached(
                    "UPDATE objects SET status = ?1 WHERE scope_kind = ?2 AND scope_id = ?3 AND rowid = ?4",
                )?;
                for (row, status) in updates {
                    stmt.execute(params![status as i64, kind, id.to_vec(), row as i64])?;
                }
                Ok(())
            })?;
        }
        changes.extend(self.receive_keys()?);
        Ok(changes)
    }

    /// The documents and folders of the link whose keys this guest holds,
    /// except those in the trash.
    pub fn documents(&self) -> Result<Vec<DocumentSummary>, Error> {
        if !self.anchored {
            return Ok(Vec::new());
        }
        let mut statement = self.store.connection().prepare(
            "SELECT resource, title, kind, parent, trashed_at FROM documents
             WHERE workspace = ?1 AND kind != 'plugin-data'
             ORDER BY title COLLATE NOCASE, resource",
        )?;
        let rows = statement.query_map(params![self.workspace.0.to_vec()], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ))
        })?;
        let mut documents = Vec::new();
        for row in rows {
            let (resource, title, kind, parent, trashed) = row?;
            let Ok(resource) = resource.try_into() else {
                continue;
            };
            documents.push(DocumentSummary {
                resource: Id(resource),
                title,
                kind,
                parent: parent.and_then(|parent| parent.try_into().ok()).map(Id),
                trashed: trashed.map(|time| time as u64),
            });
        }
        let trashed: BTreeSet<Id> = documents
            .iter()
            .filter(|document| document.trashed.is_some())
            .map(|document| document.resource)
            .collect();
        let in_trash = |document: &DocumentSummary| {
            let mut current = Some(document.resource);
            for _ in 0..1024 {
                let Some(id) = current else {
                    return false;
                };
                if trashed.contains(&id) {
                    return true;
                }
                current = documents
                    .iter()
                    .find(|other| other.resource == id)
                    .and_then(|other| other.parent);
            }
            false
        };
        Ok(documents
            .iter()
            .filter(|document| !in_trash(document))
            .cloned()
            .collect())
    }

    /// The body of a document as stored.
    pub fn document_text(&self, resource: Id) -> Result<String, Error> {
        if !self.anchored {
            return Ok(String::new());
        }
        Ok(document::load(
            self.store.connection(),
            self.workspace,
            resource,
            &self.certificate_hash,
        )?
        .body()
        .to_string())
    }

    /// This guest's signer in the latest verified state.
    fn signer(&self) -> Result<Signer, Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        Ok(Signer {
            certificate: self.certificate_hash,
            account_sequence: 0,
            authorization: view.log().current_ref(),
        })
    }

    /// The current key version of a resource and its key.
    fn current_key(&self, resource: Id, sequence: u64) -> Result<(u64, [u8; 32]), Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let version = view
            .resource_keys(&resource)
            .and_then(|versions| versions.current_at(sequence))
            .ok_or(Error::NoWorkspace)?
            .version;
        let key =
            document::resource_key(self.store.connection(), self.workspace, resource, version)?
                .ok_or(Error::NoWorkspace)?;
        Ok((version, key))
    }

    /// Changes a document at the edit level, and queues the update batch.
    pub fn edit_document(
        &mut self,
        resource: Id,
        created: Timestamp,
        edit: impl FnOnce(&document::Document) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.level() != ShareLevel::Edit {
            return Err(Error::Refused("the link does not allow editing"));
        }
        if self.revoked() {
            return Err(Error::Refused("the link is revoked"));
        }
        let signer = self.signer()?;
        let (version, key) = self.current_key(resource, signer.authorization.sequence)?;
        let content_signer = document::ContentSigner {
            signer,
            signing: &self.signing,
        };
        let workspace = self.workspace;
        let certificate = self.certificate_hash;
        self.store.transaction(|transaction| -> Result<(), Error> {
            let mut document = document::load(transaction, workspace, resource, &certificate)?;
            edit(&document)?;
            document::commit(
                transaction,
                &document::KeyedResource {
                    workspace,
                    resource,
                    version,
                    key,
                },
                &mut document,
                &content_signer,
                created,
            )?;
            Ok(())
        })
    }

    /// Replaces a document's text. Returns whether it changed.
    pub fn set_document_text(
        &mut self,
        resource: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<bool, Error> {
        if self.document_text(resource)? == text {
            return Ok(false);
        }
        self.edit_document(resource, created, |document| {
            document.replace_body(text).map(|_| ())
        })?;
        Ok(true)
    }

    pub fn rename_document(
        &mut self,
        resource: Id,
        title: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.edit_document(resource, created, |document| document.set_title(title))
    }

    /// The display name this guest published, if any.
    pub fn display_name(&self) -> Result<Option<String>, Error> {
        Ok(secrets::get(self.store.connection(), name::DISPLAY_NAME)?
            .and_then(|name| String::from_utf8(name.to_vec()).ok()))
    }

    /// Publishes a display name in a guest profile, encrypted with the
    /// metadata key of the shared resource (key hierarchy, section 7).
    pub fn set_display_name(
        &mut self,
        display_name: &str,
        _created: Timestamp,
    ) -> Result<(), Error> {
        let resource = self.shared_resource().ok_or(Error::NoWorkspace)?;
        let sequence = self.signer()?.authorization.sequence;
        let (version, key) = self.current_key(resource, sequence)?;
        let resource_version = document::version(self.workspace, resource, version);
        let metadata_key = derived_key(&key, DerivedKey::Metadata, &resource_version)?;
        let connection = self.store.connection();
        let mut base = b"guest-profile".to_vec();
        base.extend_from_slice(&self.certificate_hash.0);
        base.extend_from_slice(&version.to_be_bytes());
        let generation =
            counters::reserve(connection, &base, aead::GUEST_DISPLAY_NAME.as_str(), 1)?;
        let profile = guest_profile(
            &self.certificate,
            &resource_version,
            &metadata_key,
            display_name,
            generation,
            &self.signing,
        )?;
        outbox::queue(
            connection,
            Scope::Workspace(self.workspace),
            &Submission {
                objects: vec![AnyObject::GuestProfile(profile).to_object()],
            },
            _created,
        )?;
        secrets::put(connection, name::DISPLAY_NAME, display_name.as_bytes())?;
        Ok(())
    }

    /// The display names that the guests of links covering the shared
    /// resource published, by guest certificate hash; the latest wins.
    pub fn guest_names(&self) -> Result<BTreeMap<Hash, String>, Error> {
        let mut names = BTreeMap::new();
        let (Some(view), Some(resource)) = (&self.view, self.shared_resource()) else {
            return Ok(names);
        };
        for (_, object) in self.objects_with_status(Status::Accepted, Some(23))? {
            let Ok(AnyObject::GuestProfile(profile)) = object.parse() else {
                continue;
            };
            let Some(certificate) = view.directory().guests.get(&profile.tbs.guest_certificate)
            else {
                continue;
            };
            let version = document::version(self.workspace, resource, profile.tbs.key_version);
            let Some(key) = document::resource_key(
                self.store.connection(),
                self.workspace,
                resource,
                profile.tbs.key_version,
            )?
            else {
                continue;
            };
            let metadata_key = derived_key(&key, DerivedKey::Metadata, &version)?;
            if let Ok(name) = open_guest_profile(&profile, certificate, resource, &metadata_key) {
                names.insert(profile.tbs.guest_certificate, name);
            }
        }
        Ok(names)
    }

    /// Whether changes wait to be sent.
    pub fn has_outbox(&self) -> Result<bool, Error> {
        Ok(!outbox::pending(self.store.connection(), Scope::Workspace(self.workspace))?.is_empty())
    }
}

impl GuestEngine {
    /// Seals this guest's selection in a document, given as character
    /// offsets of its text, into an encoded `PresenceMessage` (sync, section
    /// 10).
    pub fn seal_presence(
        &self,
        resource: Id,
        anchor: usize,
        head: usize,
        sent: u64,
        generations: &mut crate::presence::Generations,
    ) -> Result<Vec<u8>, Error> {
        let sequence = self
            .view
            .as_ref()
            .ok_or(Error::NoWorkspace)?
            .log()
            .current()
            .sequence();
        let (version, key) = self.current_key(resource, sequence)?;
        let connection = self.store.connection();
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let state = crate::presence::PresenceState {
            sent,
            anchor: text.cursor_at(anchor).unwrap_or_default(),
            head: text.cursor_at(head).unwrap_or_default(),
            name: crate::presence::presence_name(self.display_name()?),
        };
        let mut base = b"presence".to_vec();
        base.extend_from_slice(&self.workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&version.to_be_bytes());
        let generation = generations.next(connection, base)?;
        let context = refmd_protocol::content::PresenceContext {
            workspace: self.workspace,
            resource,
            key_version: version,
        };
        let message = refmd_protocol::content::seal_presence(
            context,
            &key,
            &encode(&state),
            &self.certificate_hash,
            generation,
        )?;
        Ok(encode(&message))
    }

    /// Opens an encoded `PresenceMessage` from another device or guest. A
    /// guest knows other guests by their display names; members' names are
    /// not shown to guests.
    pub fn open_presence(
        &self,
        resource: Id,
        bytes: &[u8],
    ) -> Result<crate::presence::Peer, Error> {
        let message: refmd_protocol::content::PresenceMessage = decode(bytes)?;
        if message.context.workspace != self.workspace || message.context.resource != resource {
            return Err(Error::Refused("presence for another document"));
        }
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let keys = view
            .resource_keys(&resource)
            .ok_or(Error::Refused("no key for the document"))?;
        refmd_protocol::acceptance::accept_presence(&message, keys, view.log().current())
            .map_err(|_| Error::Refused("presence"))?;
        let connection = self.store.connection();
        let key = document::resource_key(
            connection,
            self.workspace,
            resource,
            message.context.key_version,
        )?
        .ok_or(Error::Refused("no key for the document"))?;
        let plaintext = refmd_protocol::content::open_presence(&message, &key)?;
        let state: crate::presence::PresenceState = decode(&plaintext)?;
        let device = message.ciphertext.sender_certificate;
        if device == self.certificate_hash {
            return Err(Error::Refused("own presence"));
        }
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let length = text.body().len_unicode();
        let anchor = text.cursor_offset(&state.anchor).unwrap_or(0).min(length);
        let head = text
            .cursor_offset(&state.head)
            .unwrap_or(anchor)
            .min(length);
        let account = view.directory().accounts.iter().find_map(|(account, log)| {
            log.devices()
                .any(|known| known.certificate_hash == device)
                .then_some(*account)
        });
        // A guest knows members by the names they state in presence.
        let sender = match account {
            Some(account) => match crate::presence::stated_name(&state) {
                Some(name) => crate::presence::Sender::StatedMember { account, name },
                None => crate::presence::Sender::Member {
                    account,
                    email: None,
                },
            },
            None => crate::presence::Sender::Guest {
                name: self.guest_names()?.remove(&device),
            },
        };
        Ok(crate::presence::Peer {
            device,
            account,
            sender,
            anchor,
            head,
            sent: state.sent,
        })
    }
}

/// A comment as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestComment {
    pub comment: Id,
    /// The guest's display name for another guest, `None` for a member,
    /// whose name guests do not see.
    pub guest_name: Option<String>,
    /// Whether the author is a member of the workspace.
    pub member: bool,
    pub text: String,
    /// When it was written, by its author's clock, and last edited.
    pub created: Timestamp,
    pub edited: Option<Timestamp>,
    pub deleted: bool,
    /// Whether this guest wrote it.
    pub mine: bool,
    /// Not yet stored by the server.
    pub pending: bool,
}

/// A thread of comments as a guest sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestThread {
    pub thread: Id,
    pub comments: Vec<GuestComment>,
    pub resolved: bool,
    /// The characters of the document the thread comments on now: empty
    /// where all of them were deleted, and `None` for a thread on the whole
    /// document.
    pub range: Option<std::ops::Range<usize>>,
}

impl GuestEngine {
    /// Whether the link lets this guest comment.
    pub fn can_comment(&self) -> bool {
        self.anchored && !self.revoked() && self.level() != ShareLevel::View
    }

    /// The comment threads of a shared document, in the order they started.
    pub fn comments(&self, resource: Id) -> Result<Vec<GuestThread>, Error> {
        use refmd_protocol::acceptance::Principal;
        use refmd_protocol::content::{CommentEventType, open_comment_event};
        if !self.anchored {
            return Ok(Vec::new());
        }
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let context = Context::new(view.log(), view.directory());
        let connection = self.store.connection();
        let text = document::load(connection, self.workspace, resource, &self.certificate_hash)?;
        let mut events = Vec::new();
        for (_, object) in self.objects_with_status(Status::Accepted, Some(28))? {
            if let Ok(AnyObject::CommentEvent(event)) = object.parse()
                && event.tbs.header.resource == resource
            {
                events.push((event, false));
            }
        }
        for queued in outbox::pending(connection, Scope::Workspace(self.workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::CommentEvent(event)) = object.parse()
                    && event.tbs.header.resource == resource
                    && !events.iter().any(|(stored, _)| stored == &event)
                {
                    events.push((event, true));
                }
            }
        }
        let names = self.guest_names()?;
        let own_key = SignaturePublicKey(self.signing.verifying_key());
        let mut threads: Vec<GuestThread> = Vec::new();
        let mut index: BTreeMap<Id, (usize, usize)> = BTreeMap::new();
        for (event, pending) in events {
            let header = &event.tbs.header;
            let Some(key) =
                document::resource_key(connection, self.workspace, resource, header.key_version)?
            else {
                continue;
            };
            let mine = header.signer.certificate == self.certificate_hash;
            let (signing_key, member, guest_name) = if mine {
                (own_key.clone(), false, self.display_name()?)
            } else {
                match context.signer(&header.signer) {
                    Ok(signer) => match signer.principal {
                        Principal::Account(_) => (signer.signing_key.clone(), true, None),
                        Principal::Guest { certificate, .. } => (
                            signer.signing_key.clone(),
                            false,
                            names.get(&certificate).cloned(),
                        ),
                    },
                    Err(_) => continue,
                }
            };
            let Ok(body) = open_comment_event(&event, &signing_key, &key) else {
                continue;
            };
            let comment = event.tbs.comment;
            match (event.tbs.kind, body) {
                (CommentEventType::Post, Some(body)) => {
                    let entry = GuestComment {
                        comment,
                        guest_name,
                        member,
                        text: String::from_utf8_lossy(&body.text).into_owned(),
                        created: body.created,
                        edited: None,
                        deleted: false,
                        mine,
                        pending,
                    };
                    if let Some((thread, _)) = index.get(&body.thread).copied() {
                        index.insert(comment, (thread, threads[thread].comments.len()));
                        threads[thread].comments.push(entry);
                    } else {
                        index.insert(comment, (threads.len(), 0));
                        let range = (!body.start.is_empty())
                            .then(|| text.cursor_range(&body.start, &body.end))
                            .map(|range| range.unwrap_or(0..0));
                        threads.push(GuestThread {
                            thread: comment,
                            comments: vec![entry],
                            resolved: false,
                            range,
                        });
                    }
                }
                (CommentEventType::Edit, Some(body)) => {
                    if let Some((thread, position)) = index.get(&comment).copied() {
                        let entry = &mut threads[thread].comments[position];
                        entry.text = String::from_utf8_lossy(&body.text).into_owned();
                        entry.edited = Some(body.created);
                    }
                }
                (CommentEventType::Delete, None) => {
                    if let Some((thread, position)) = index.get(&comment).copied() {
                        let entry = &mut threads[thread].comments[position];
                        entry.deleted = true;
                        entry.text.clear();
                    }
                }
                (kind @ (CommentEventType::Resolve | CommentEventType::Reopen), None) => {
                    if let Some((thread, _)) = index.get(&comment).copied() {
                        threads[thread].resolved = kind == CommentEventType::Resolve;
                    }
                }
                _ => {}
            }
        }
        Ok(threads)
    }

    /// Posts a comment at the comment or edit level: a new thread anchored at
    /// a character offset of the document, or a reply to `thread`.
    pub fn post_comment(
        &mut self,
        resource: Id,
        thread: Option<Id>,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        created: Timestamp,
    ) -> Result<Id, Error> {
        use refmd_protocol::content::{CommentBody, CommentEventType};
        if !self.can_comment() {
            return Err(Error::Refused("the link does not allow comments"));
        }
        if text.trim().is_empty() {
            return Err(Error::Refused("empty comment"));
        }
        let comment = Id::random()?;
        let (start, end) = match (thread, range) {
            (None, Some(range)) => document::load(
                self.store.connection(),
                self.workspace,
                resource,
                &self.certificate_hash,
            )?
            .range_cursors(range)
            .ok_or(Error::Refused("no text to comment on"))?,
            _ => (Vec::new(), Vec::new()),
        };
        let body = CommentBody {
            thread: thread.unwrap_or(comment),
            start,
            end,
            created,
            text: text.as_bytes().to_vec(),
        };
        self.comment_event(
            resource,
            CommentEventType::Post,
            comment,
            Some(&body),
            created,
        )?;
        Ok(comment)
    }

    /// Replaces the text of the guest's own comment.
    pub fn edit_comment(
        &mut self,
        resource: Id,
        comment: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::{CommentBody, CommentEventType};
        if text.trim().is_empty() {
            return Err(Error::Refused("empty comment"));
        }
        let thread = self.own_comment_thread(resource, comment)?;
        let body = CommentBody {
            thread,
            start: Vec::new(),
            end: Vec::new(),
            created,
            text: text.as_bytes().to_vec(),
        };
        self.comment_event(
            resource,
            CommentEventType::Edit,
            comment,
            Some(&body),
            created,
        )
    }

    /// Deletes the guest's own comment.
    pub fn delete_comment(
        &mut self,
        resource: Id,
        comment: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::CommentEventType;
        self.own_comment_thread(resource, comment)?;
        self.comment_event(resource, CommentEventType::Delete, comment, None, created)
    }

    /// Resolves a thread, or reopens it.
    pub fn resolve_thread(
        &mut self,
        resource: Id,
        thread: Id,
        resolved: bool,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::CommentEventType;
        let kind = if resolved {
            CommentEventType::Resolve
        } else {
            CommentEventType::Reopen
        };
        self.comment_event(resource, kind, thread, None, created)
    }

    /// The thread of one of the guest's own comments, which only its author
    /// edits or deletes (key hierarchy, section 6.4).
    fn own_comment_thread(&self, resource: Id, comment: Id) -> Result<Id, Error> {
        self.comments(resource)?
            .into_iter()
            .find(|thread| {
                thread
                    .comments
                    .iter()
                    .any(|entry| entry.comment == comment && entry.mine && !entry.deleted)
            })
            .map(|thread| thread.thread)
            .ok_or(Error::Refused("forbidden"))
    }

    /// Signs, queues, and checks a comment event as the guest.
    fn comment_event(
        &mut self,
        resource: Id,
        kind: refmd_protocol::content::CommentEventType,
        comment: Id,
        body: Option<&refmd_protocol::content::CommentBody>,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::{ContentHeader, seal_comment_event};
        if !self.can_comment() {
            return Err(Error::Refused("the link does not allow comments"));
        }
        let signer = self.signer()?;
        let (version, key) = self.current_key(resource, signer.authorization.sequence)?;
        let workspace = self.workspace;
        let signing = &self.signing;
        let submission = self
            .store
            .transaction(|transaction| -> Result<Submission, Error> {
                let sequence =
                    counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
                let mut base = b"comment".to_vec();
                base.extend_from_slice(&workspace.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&version.to_be_bytes());
                let generation =
                    counters::reserve(transaction, &base, aead::COMMENT_EVENT.as_str(), 1)?;
                let header = ContentHeader {
                    workspace,
                    resource,
                    key_version: version,
                    signer,
                    sequence,
                };
                let event =
                    seal_comment_event(header, kind, comment, body, &key, generation, signing)?;
                let submission = Submission {
                    objects: vec![AnyObject::CommentEvent(event).to_object()],
                };
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &submission,
                    created,
                )?;
                Ok(submission)
            })?;
        // The view checks the guest's permission as other clients will.
        if let Some(view) = &self.view
            && let Err((_, rejection)) = view.clone().apply(&submission)
            && rejection.reason() != "pending"
        {
            let connection = self.store.connection();
            let queued = outbox::pending(connection, Scope::Workspace(workspace))?;
            if let Some(item) = queued
                .iter()
                .rev()
                .find(|item| item.submission == submission)
            {
                outbox::remove(connection, item.id)?;
            }
            return Err(Error::Refused(rejection.reason()));
        }
        Ok(())
    }
}

/// The resource of a content change, as stored for rereading.
fn content_resource(object: &Object) -> Option<Id> {
    match object.parse().ok()? {
        AnyObject::UpdateBatch(batch) => Some(batch.tbs.header.resource),
        AnyObject::Snapshot(snapshot) => Some(snapshot.tbs.header.resource),
        AnyObject::AttachmentManifest(manifest) => Some(manifest.tbs.header.resource),
        AnyObject::CommentEvent(event) => Some(event.tbs.header.resource),
        _ => None,
    }
}

impl GuestEngine {
    /// The relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for `resource`.
    pub fn document_attachments(&self, resource: Id) -> Result<BTreeMap<String, Id>, Error> {
        let document = document::load(
            self.store.connection(),
            self.workspace,
            resource,
            &self.certificate_hash,
        )?;
        Ok(document.attachments())
    }

    /// Encrypts a file for a shared document at the edit level, keeps its
    /// chunks to upload, and returns the attachment id.
    pub fn add_attachment(
        &mut self,
        resource: Id,
        data: &[u8],
        created: Timestamp,
    ) -> Result<Id, Error> {
        use refmd_protocol::content::{ContentHeader, seal_attachment};

        if self.level() != ShareLevel::Edit {
            return Err(Error::Refused("the link does not allow editing"));
        }
        if self.revoked() {
            return Err(Error::Refused("the link is revoked"));
        }
        if data.len() > crate::attachments::MAX_ATTACHMENT {
            return Err(Error::Refused("too_large"));
        }
        let signer = self.signer()?;
        let (version, key) = self.current_key(resource, signer.authorization.sequence)?;
        let workspace = self.workspace;
        let attachment = Id::random()?;
        let count = data
            .len()
            .div_ceil(refmd_protocol::content::CHUNK_SIZE)
            .max(1) as u32;
        let signing = &self.signing;
        self.store.transaction(|transaction| -> Result<(), Error> {
            let sequence = counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
            let mut base = b"attachment".to_vec();
            base.extend_from_slice(&workspace.0);
            base.extend_from_slice(&resource.0);
            base.extend_from_slice(&version.to_be_bytes());
            let generation =
                counters::reserve(transaction, &base, aead::ATTACHMENT_CHUNK.as_str(), count)?;
            let header = ContentHeader {
                workspace,
                resource,
                key_version: version,
                signer,
                sequence,
            };
            let sealed = seal_attachment(header, attachment, data, &key, generation, signing)?;
            for (index, chunk) in sealed.chunks.chunks.iter().enumerate() {
                crate::attachments::store_chunk(
                    transaction,
                    workspace,
                    attachment,
                    index as u32,
                    chunk,
                    false,
                    created,
                )?;
            }
            transaction.execute(
                "INSERT INTO attachment_uploads (workspace, attachment, manifest, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    workspace.0.to_vec(),
                    attachment.0.to_vec(),
                    encode(&sealed.manifest),
                    created as i64
                ],
            )?;
            Ok(())
        })?;
        Ok(attachment)
    }

    /// Encrypts a file for a shared document and registers its relative path
    /// (`./attachments/<unique>`) inside the document's collaborative state.
    pub fn add_named_attachment(
        &mut self,
        resource: Id,
        name: &str,
        data: &[u8],
        created: Timestamp,
    ) -> Result<(Id, String), Error> {
        let attachment = self.add_attachment(resource, data, created)?;
        let mut relative_path = String::new();
        self.edit_document(resource, created, |doc| {
            relative_path = doc.register_attachment(name, attachment)?;
            Ok(())
        })?;
        Ok((attachment, relative_path))
    }

    /// The chunks that wait to be uploaded, oldest attachment first.
    pub fn pending_chunks(&self) -> Result<Vec<crate::attachments::PendingChunk>, Error> {
        let mut statement = self.store.connection().prepare(
            "SELECT c.workspace, c.attachment, c.chunk, c.ciphertext FROM attachment_chunks c
             JOIN attachment_uploads u ON u.workspace = c.workspace AND u.attachment = c.attachment
             WHERE c.uploaded = 0 ORDER BY u.created_at, c.chunk",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        let mut chunks = Vec::new();
        for row in rows {
            let (workspace, attachment, index, bytes) = row?;
            if let (Ok(workspace), Ok(attachment)) = (workspace.try_into(), attachment.try_into()) {
                chunks.push(crate::attachments::PendingChunk {
                    workspace: Id(workspace),
                    attachment: Id(attachment),
                    index: index as u32,
                    bytes,
                });
            }
        }
        Ok(chunks)
    }

    /// Records that the server stored a chunk; once every chunk of an
    /// attachment is stored, queues its manifest.
    pub fn chunk_uploaded(
        &mut self,
        attachment: Id,
        index: u32,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::AttachmentManifest;

        let workspace = self.workspace;
        let connection = self.store.connection();
        connection.execute(
            "UPDATE attachment_chunks SET uploaded = 1
             WHERE workspace = ?1 AND attachment = ?2 AND chunk = ?3",
            params![workspace.0.to_vec(), attachment.0.to_vec(), index as i64],
        )?;
        let remaining: i64 = connection.query_row(
            "SELECT count(*) FROM attachment_chunks
             WHERE workspace = ?1 AND attachment = ?2 AND uploaded = 0",
            params![workspace.0.to_vec(), attachment.0.to_vec()],
            |row| row.get(0),
        )?;
        if remaining > 0 {
            return Ok(());
        }
        let manifest: Option<Vec<u8>> = connection
            .query_row(
                "SELECT manifest FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
                params![workspace.0.to_vec(), attachment.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(manifest) = manifest else {
            return Ok(());
        };
        let manifest: AttachmentManifest = decode(&manifest)?;
        self.store.transaction(|transaction| -> Result<(), Error> {
            outbox::queue(
                transaction,
                Scope::Workspace(workspace),
                &Submission {
                    objects: vec![AnyObject::AttachmentManifest(manifest).to_object()],
                },
                created,
            )?;
            transaction.execute(
                "DELETE FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
                params![workspace.0.to_vec(), attachment.0.to_vec()],
            )?;
            Ok(())
        })
    }

    /// The chunks of an attachment that this guest lacks, by index.
    pub fn missing_chunks(&self, attachment: Id) -> Result<Vec<u32>, Error> {
        let Some((manifest, _)) = self.manifest(attachment)? else {
            return Ok(Vec::new());
        };
        let mut missing = Vec::new();
        for index in 0..manifest.tbs.chunk_count {
            if crate::attachments::load_chunk(
                self.store.connection(),
                self.workspace,
                attachment,
                index,
            )?
            .is_none()
            {
                missing.push(index);
            }
        }
        Ok(missing)
    }

    /// Keeps a downloaded chunk.
    pub fn store_downloaded_chunk(
        &self,
        attachment: Id,
        index: u32,
        bytes: &[u8],
        accessed: Timestamp,
    ) -> Result<(), Error> {
        let chunk: refmd_protocol::wire::AeadCiphertext = decode(bytes)?;
        crate::attachments::store_chunk(
            self.store.connection(),
            self.workspace,
            attachment,
            index,
            &chunk,
            true,
            accessed,
        )
    }

    /// What this guest holds of an attachment, or `None` if its manifest
    /// isn't here.
    pub fn attachment_status(
        &self,
        attachment: Id,
    ) -> Result<Option<crate::attachments::AttachmentStatus>, Error> {
        let Some((manifest, _)) = self.manifest(attachment)? else {
            return Ok(None);
        };
        let chunks = manifest.tbs.chunk_count;
        let mut held = 0;
        let mut size = 0u64;
        for index in 0..chunks {
            if let Some(chunk) = crate::attachments::load_chunk(
                self.store.connection(),
                self.workspace,
                attachment,
                index,
            )? {
                held += 1;
                size += chunk
                    .ciphertext
                    .len()
                    .saturating_sub(crate::attachments::TAG_LENGTH) as u64;
            }
        }
        Ok(Some(crate::attachments::AttachmentStatus {
            chunks,
            held,
            size: (held == chunks).then_some(size),
        }))
    }

    /// The decrypted contents of an attachment, once every chunk is held.
    pub fn attachment_data(&self, attachment: Id) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        use refmd_protocol::content::{AttachmentChunks, SealedAttachment, open_attachment};

        let Some((manifest, signing_key)) = self.manifest(attachment)? else {
            return Ok(None);
        };
        let mut chunks = Vec::with_capacity(manifest.tbs.chunk_count as usize);
        for index in 0..manifest.tbs.chunk_count {
            match crate::attachments::load_chunk(
                self.store.connection(),
                self.workspace,
                attachment,
                index,
            )? {
                Some(chunk) => chunks.push(chunk),
                None => return Ok(None),
            }
        }
        let header = &manifest.tbs.header;
        let key = document::resource_key(
            self.store.connection(),
            self.workspace,
            header.resource,
            header.key_version,
        )?
        .ok_or(Error::NoWorkspace)?;
        let sealed = SealedAttachment {
            manifest,
            chunks: AttachmentChunks { chunks },
        };
        Ok(Some(open_attachment(&sealed, &signing_key, &key)?))
    }

    /// Records that the guest opened an attachment at `accessed`.
    pub fn touch_attachment(&self, attachment: Id, accessed: Timestamp) -> Result<(), Error> {
        self.store.connection().execute(
            "UPDATE attachment_chunks SET accessed_at = max(accessed_at, ?3)
             WHERE workspace = ?1 AND attachment = ?2",
            params![
                self.workspace.0.to_vec(),
                attachment.0.to_vec(),
                accessed as i64
            ],
        )?;
        Ok(())
    }

    fn manifest(
        &self,
        attachment: Id,
    ) -> Result<
        Option<(
            refmd_protocol::content::AttachmentManifest,
            SignaturePublicKey,
        )>,
        Error,
    > {
        let found = self.find_manifest(attachment)?;
        if let Some((manifest, _)) = &found
            && manifest.tbs.chunk_count > crate::attachments::MAX_CHUNKS
        {
            return Err(Error::Refused("attachment larger than 100 MiB"));
        }
        Ok(found)
    }

    fn find_manifest(
        &self,
        attachment: Id,
    ) -> Result<
        Option<(
            refmd_protocol::content::AttachmentManifest,
            SignaturePublicKey,
        )>,
        Error,
    > {
        use refmd_protocol::content::AttachmentManifest;

        let own = |manifest: AttachmentManifest| {
            Some((manifest, SignaturePublicKey(self.signing.verifying_key())))
        };
        let connection = self.store.connection();
        let pending: Option<Vec<u8>> = connection
            .query_row(
                "SELECT manifest FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
                params![self.workspace.0.to_vec(), attachment.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(pending) = pending {
            return Ok(own(decode(&pending)?));
        }
        let mut found = None;
        {
            let mut statement = connection.prepare(
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 AND object_type = 27 AND status = ?2 ORDER BY position",
            )?;
            let rows = statement.query_map(
                params![self.workspace.0.to_vec(), Status::Accepted as i64],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows {
                if let Ok(AnyObject::AttachmentManifest(manifest)) =
                    decode::<Object>(&row?).and_then(|object| object.parse())
                    && manifest.tbs.attachment == attachment
                {
                    found = Some(manifest);
                    break;
                }
            }
        }
        if found.is_none() {
            for queued in outbox::pending(connection, Scope::Workspace(self.workspace))? {
                for object in &queued.submission.objects {
                    if let Ok(AnyObject::AttachmentManifest(manifest)) = object.parse()
                        && manifest.tbs.attachment == attachment
                    {
                        found = Some(manifest);
                    }
                }
            }
        }
        let Some(manifest) = found else {
            return Ok(None);
        };
        if manifest.tbs.header.signer.certificate == self.certificate_hash {
            return Ok(own(manifest));
        }
        let Some(view) = &self.view else {
            return Ok(None);
        };
        let signer = Context::new(view.log(), view.directory())
            .signer(&manifest.tbs.header.signer)
            .ok()
            .map(|signer| signer.signing_key.clone());
        Ok(signer.map(|key| (manifest, key)))
    }
}

// The tests use files; the web client is tested in tests/web.rs.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "guest_tests.rs"]
mod tests;
