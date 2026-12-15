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
use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::federation::{
    ContentHeaderV2, FederatedWorkspaceView, GuestKeyContextV2, ResourceKeyIdContext, SignerV2,
    open_guest_delivery_v2, open_guest_profile_v2, open_snapshot_v2, open_update_batch_v2,
    resource_key_id, seal_guest_profile_v2, seal_update_batch_v2, unwrap_link_key_v2_verified,
};
use refmd_protocol::keys::{
    DerivedKey, GuestCertificate, GuestCertificateContent, LinkId, LinkSecrets, crdt_peer,
    derived_key, guest_certificate_hash, guest_profile, open_guest_keys, open_guest_profile,
    resource_key_check,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Object, ObjectBatch, ObjectType, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{
    Hash, Id, KemPublicKey, SignaturePublicKey, Signer, Timestamp, decode, encode,
};
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use crate::engine::Status;
use crate::store::Store;
use crate::{
    Changes, DocumentSummary, Error, Scope, SearchHit, counters, document, outbox, secrets,
};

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
const AUTHORIZATION_ENTRY: u16 = ObjectType::AuthorizationEntry.value();
const UPDATE_BATCH: u16 = ObjectType::UpdateBatch.value();
const SNAPSHOT: u16 = ObjectType::Snapshot.value();
const UPDATE_BATCH_V2: u16 = ObjectType::UpdateBatchV2.value();
const SNAPSHOT_V2: u16 = ObjectType::SnapshotV2.value();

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
    view: Option<FederatedWorkspaceView>,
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
    pub fn view(&self) -> Option<&FederatedWorkspaceView> {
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
            .current_state()
            .links
            .get(&self.link)
            .map(|link| link.resource)
    }

    /// Whether the link is revoked.
    pub fn revoked(&self) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.current_state()
                .links
                .get(&self.link)
                .is_some_and(|link| link.revoked_by.is_some())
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

    fn evaluate(&mut self, object: &Object, changes: &mut Changes) -> Result<Status, Error> {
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
            Ok(AnyObject::UpdateBatch(batch)) => match self.import(&batch) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, batch.tbs.header.resource));
                }
                Ok(false) => {}
                Err(_) => return Ok(Status::Rejected),
            },
            Ok(AnyObject::UpdateBatchV2(batch)) => match self.import_v2(&batch) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, batch.tbs.header.resource));
                }
                Ok(false) => {}
                Err(_) => return Ok(Status::Rejected),
            },
            Ok(AnyObject::Snapshot(snapshot)) => match self.import_snapshot(&snapshot) {
                Ok(true) => {
                    changes
                        .documents
                        .insert((self.workspace, snapshot.tbs.header.resource));
                }
                Ok(false) => {}
                Err(_) => return Ok(Status::Rejected),
            },
            Ok(AnyObject::SnapshotV2(snapshot)) => match self.import_snapshot_v2(&snapshot) {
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

    fn import_v2(&self, batch: &refmd_protocol::federation::UpdateBatchV2) -> Result<bool, Error> {
        let header = &batch.tbs.header;
        if header.signer.certificate == self.certificate_hash {
            return Ok(false);
        }
        let connection = self.store.connection();
        let Some(key) = crate::federation::load_resource_key_v2_in(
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

    fn import_snapshot(&self, snapshot: &refmd_protocol::content::Snapshot) -> Result<bool, Error> {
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

    fn import_snapshot_v2(
        &self,
        snapshot: &refmd_protocol::federation::SnapshotV2,
    ) -> Result<bool, Error> {
        let header = &snapshot.tbs.header;
        if header.signer.certificate == self.certificate_hash {
            return Ok(false);
        }
        let connection = self.store.connection();
        let Some(key) = crate::federation::load_resource_key_v2_in(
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

    /// Unwraps the keys of the link's resources from the link keys of this
    /// link and opens the key deliveries addressed to this guest, checking
    /// each key against its accepted key item; then reads the changes of
    /// resources whose keys arrived.
    fn receive_keys(&mut self) -> Result<Changes, Error> {
        let Some(view) = &self.view else {
            return Ok(Changes::default());
        };
        let connection = self.store.connection();
        let mut received: BTreeSet<Id> = BTreeSet::new();
        let mut anchored = self.anchored;

        // Legacy v1 link keys, guest deliveries, and resource key excerpts.
        if let Some(legacy) = view.frozen_legacy_v1() {
            let key_check = |resource: Id, version: u64| {
                legacy
                    .resource_keys(&resource)?
                    .version(version)
                    .map(|version| version.key_check)
            };
            let mut store = |resource: Id, version: u64, key: &[u8; 32]| -> Result<(), Error> {
                if document::resource_key(connection, self.workspace, resource, version)?.is_none()
                {
                    document::store_resource_key(
                        connection,
                        self.workspace,
                        resource,
                        version,
                        key,
                    )?;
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
                        anchored = true;
                        store(item.resource, item.version, &key)?;
                    }
                }
            }
            let context = Context::new(legacy.log(), legacy.directory());
            // Deliveries are trusted only in a view anchored by the link secret.
            let deliveries = if anchored {
                self.objects_with_status(
                    Status::Accepted,
                    Some(ObjectType::GuestKeyDelivery.value()),
                )?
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
        }

        // v2 link keys, guest key deliveries, and resource key excerpts.
        if view.is_v2() {
            let store_v2 = |received: &mut BTreeSet<Id>,
                            resource: Id,
                            key_id: Hash,
                            key: &[u8; 32]|
             -> Result<(), Error> {
                if crate::federation::load_resource_key_v2_in(
                    connection,
                    self.workspace,
                    resource,
                    key_id,
                )?
                .is_none()
                {
                    crate::federation::store_resource_key_v2_in(
                        connection,
                        self.workspace,
                        resource,
                        key_id,
                        key,
                    )?;
                    received.insert(resource);
                }
                Ok(())
            };
            let id_ctx_for = |resource: Id, key_id: Hash| -> Option<ResourceKeyIdContext> {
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
            };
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
                    if let Some(ctx) = id_ctx_for(item.resource, item.resource_key_id)
                        && let Ok(key) = unwrap_link_key_v2_verified(
                            self.workspace,
                            self.link,
                            item,
                            &self.wrapping_key,
                            &ctx,
                        )
                    {
                        anchored = true;
                        store_v2(&mut received, item.resource, item.resource_key_id, &key)?;
                    }
                }
            }
            if anchored {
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
                            if let Some(ctx) = id_ctx_for(item.resource, item.resource_key_id)
                                && resource_key_id(&ctx, &item.key) == item.resource_key_id
                            {
                                store_v2(
                                    &mut received,
                                    item.resource,
                                    item.resource_key_id,
                                    &item.key,
                                )?;
                            }
                        }
                    }
                }
                // Recover earlier parent keys (v2 and boundary legacy v1) from
                // accepted ResourceKeyExcerptV2 chains.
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
                        let Some(child_key) = crate::federation::load_resource_key_v2_in(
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
                                let Some(legacy) = view.frozen_legacy_v1() else {
                                    continue;
                                };
                                let Some(legacy_ver) =
                                    legacy.resource_keys(&item.resource).and_then(|v| {
                                        v.versions
                                            .iter()
                                            .find(|entry| entry.key_check == chained.key_id)
                                            .map(|entry| entry.version)
                                    })
                                else {
                                    continue;
                                };
                                if document::resource_key(
                                    connection,
                                    self.workspace,
                                    item.resource,
                                    legacy_ver,
                                )?
                                .is_some()
                                {
                                    continue;
                                }
                                if let Ok(parent_key) =
                                    item.unchain_parent(self.workspace, &child_key, chained.key_id)
                                    && resource_key_check(
                                        &document::version(
                                            self.workspace,
                                            item.resource,
                                            legacy_ver,
                                        ),
                                        &parent_key,
                                    ) == chained.key_id
                                {
                                    document::store_resource_key(
                                        connection,
                                        self.workspace,
                                        item.resource,
                                        legacy_ver,
                                        &parent_key,
                                    )?;
                                    received.insert(item.resource);
                                    progress = true;
                                }
                            } else {
                                if crate::federation::load_resource_key_v2_in(
                                    connection,
                                    self.workspace,
                                    item.resource,
                                    chained.key_id,
                                )?
                                .is_some()
                                {
                                    continue;
                                }
                                let Some(parent_ctx) = id_ctx_for(item.resource, chained.key_id)
                                else {
                                    continue;
                                };
                                if let Ok(parent_key) =
                                    item.unchain_parent(self.workspace, &child_key, chained.key_id)
                                    && resource_key_id(&parent_ctx, &parent_key) == chained.key_id
                                {
                                    store_v2(
                                        &mut received,
                                        item.resource,
                                        chained.key_id,
                                        &parent_key,
                                    )?;
                                    progress = true;
                                }
                            }
                        }
                    }
                    if !progress {
                        break;
                    }
                }
            }
        }

        // Recover earlier legacy v1 key versions after v2 unchaining has
        // populated boundary legacy v1 keys and anchored the view.
        if anchored && let Some(legacy) = view.frozen_legacy_v1() {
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
                let legacy_ctx = view
                    .frozen_legacy_v1()
                    .map(|legacy| Context::new(legacy.log(), legacy.directory()));
                for (resource, objects) in &per_resource {
                    let mut document =
                        document::load(transaction, workspace, *resource, &certificate_hash)?;
                    let mut changed = false;
                    let mut key_cache: BTreeMap<u64, Option<[u8; 32]>> = BTreeMap::new();
                    let mut key_cache_v2: BTreeMap<Hash, Option<Zeroizing<[u8; 32]>>> =
                        BTreeMap::new();
                    for (_, object) in objects {
                        match object.parse() {
                            Ok(AnyObject::UpdateBatch(batch)) => {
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
                                let (Some(key), Some(context)) = (key, legacy_ctx.as_ref()) else {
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
                            Ok(AnyObject::Snapshot(snapshot)) => {
                                let header = &snapshot.tbs.header;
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
                                let (Some(key), Some(context)) = (key, legacy_ctx.as_ref()) else {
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
                                let key = match key_cache_v2.get(&header.resource_key_id) {
                                    Some(cached) => cached.clone(),
                                    None => {
                                        let loaded = crate::federation::load_resource_key_v2_in(
                                            transaction,
                                            workspace,
                                            header.resource,
                                            header.resource_key_id,
                                        )?;
                                        key_cache_v2.insert(header.resource_key_id, loaded.clone());
                                        loaded
                                    }
                                };
                                let Some(key) = key else {
                                    continue;
                                };
                                let Some(signing_key) = view.signer_public_key_v2(&header.signer)
                                else {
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
                                let key = match key_cache_v2.get(&header.resource_key_id) {
                                    Some(cached) => cached.clone(),
                                    None => {
                                        let loaded = crate::federation::load_resource_key_v2_in(
                                            transaction,
                                            workspace,
                                            header.resource,
                                            header.resource_key_id,
                                        )?;
                                        key_cache_v2.insert(header.resource_key_id, loaded.clone());
                                        loaded
                                    }
                                };
                                let Some(key) = key else {
                                    continue;
                                };
                                let Some(signing_key) = view.signer_public_key_v2(&header.signer)
                                else {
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
               AND object_type IN (?5, ?6, ?7, ?8)
             ORDER BY position, part",
        )?;
        let rows = statement.query_map(
            params![
                kind,
                id.to_vec(),
                Status::Accepted as i64,
                resource.0.to_vec(),
                UPDATE_BATCH,
                SNAPSHOT,
                UPDATE_BATCH_V2,
                SNAPSHOT_V2,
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
        const AUTHORIZATION_ENTRY_V2: u16 = ObjectType::AuthorizationEntryV2.value();
        let mut objects = Vec::new();
        for status in [Status::Accepted, Status::Pending] {
            for object_type in [AUTHORIZATION_ENTRY, AUTHORIZATION_ENTRY_V2] {
                for (_, object) in self.objects_with_status(status, Some(object_type))? {
                    objects.push(object);
                }
            }
        }
        Ok(crate::queries::missing_accounts_from(objects, |account| {
            self.accounts.contains_key(account)
        }))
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
        crate::queries::visible_documents_in(self.store.connection(), self.workspace)
    }

    /// Searches the titles, bodies, and tags of documents shared by this link
    /// using the SQLite FTS5 trigram index shared with [`crate::Engine`].
    pub fn search(&self, query: &str) -> Result<Vec<SearchHit>, Error> {
        if !self.anchored {
            return Ok(Vec::new());
        }
        let mut allowed = BTreeSet::new();
        allowed.insert(self.workspace);
        crate::queries::search_in(self.store.connection(), query, &allowed)
    }

    /// How many changed documents wait to be indexed for search.
    pub fn index_pending_count(&self) -> Result<u64, Error> {
        crate::queries::index_pending_count_in(self.store.connection())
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

    /// This guest's legacy v1 signer in the latest verified state.
    fn signer(&self) -> Result<Signer, Error> {
        let legacy = self
            .view
            .as_ref()
            .and_then(|v| v.legacy_v1_active())
            .ok_or(Error::NoWorkspace)?;
        Ok(Signer {
            certificate: self.certificate_hash,
            account_sequence: 0,
            authorization: legacy.log().current_ref(),
        })
    }

    /// This guest's v2 signer in the latest verified state.
    fn signer_v2(&self) -> Result<SignerV2, Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        Ok(SignerV2 {
            certificate: self.certificate_hash,
            account_sequence: 0,
            authorization: view.dag().current_heads(),
        })
    }

    /// The current legacy v1 key version of a resource and its key.
    fn current_key(&self, resource: Id, sequence: u64) -> Result<(u64, [u8; 32]), Error> {
        let legacy = self
            .view
            .as_ref()
            .and_then(|v| v.frozen_legacy_v1())
            .ok_or(Error::NoWorkspace)?;
        let version = legacy
            .resource_keys(&resource)
            .and_then(|versions| versions.current_at(sequence))
            .ok_or(Error::NoWorkspace)?
            .version;
        let key =
            document::resource_key(self.store.connection(), self.workspace, resource, version)?
                .ok_or(Error::NoWorkspace)?;
        Ok((version, key))
    }

    /// The current v2 resource key wrapped for this guest's link.
    fn current_key_v2(&self, resource: Id) -> Result<(Hash, Zeroizing<[u8; 32]>), Error> {
        let view = self.view.as_ref().ok_or(Error::NoWorkspace)?;
        let dag = view.resource_keys_v2(&resource).ok_or(Error::NoWorkspace)?;
        for rk_id in view.active_resource_key_ids(&resource) {
            if dag.is_wrapped_for_link(&rk_id, &self.link)
                && let Some(key) = crate::federation::load_resource_key_v2_in(
                    self.store.connection(),
                    self.workspace,
                    resource,
                    rk_id,
                )?
            {
                return Ok((rk_id, key));
            }
        }
        Err(Error::NoWorkspace)
    }

    /// Changes a document at the edit level, and queues the update batch.
    pub fn edit_document(
        &mut self,
        resource: Id,
        created: Timestamp,
        edit: impl FnOnce(&document::Document) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !self.anchored {
            return Err(Error::NoWorkspace);
        }
        if self.level() != ShareLevel::Edit {
            return Err(Error::Refused("the link does not allow editing"));
        }
        if self.revoked() {
            return Err(Error::Refused("the link is revoked"));
        }
        if self.view.as_ref().is_some_and(|v| v.is_v2()) {
            let signer = self.signer_v2()?;
            let (rk_id, key) = self.current_key_v2(resource)?;
            let workspace = self.workspace;
            let certificate = self.certificate_hash;
            let signing = &self.signing;
            return self.store.transaction(|transaction| -> Result<(), Error> {
                let mut document = document::load(transaction, workspace, resource, &certificate)?;
                edit(&document)?;
                let Some(update) = document.take_update()? else {
                    return Ok(());
                };
                let sequence =
                    counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
                let mut base = b"update-batch-v2:".to_vec();
                base.extend_from_slice(&workspace.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&rk_id.0);
                let generation =
                    counters::reserve(transaction, &base, aead::UPDATE_BATCH_V2.as_str(), 1)?;
                let header = ContentHeaderV2 {
                    workspace,
                    resource,
                    resource_key_id: rk_id,
                    signer,
                    sequence,
                };
                let batch = seal_update_batch_v2(header, &update, &key, signing, generation)?;
                document::save(transaction, workspace, resource, &mut document)?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![AnyObject::UpdateBatchV2(batch).to_object()],
                    },
                    created,
                )?;
                Ok(())
            });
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
        created: Timestamp,
    ) -> Result<(), Error> {
        let resource = self.shared_resource().ok_or(Error::NoWorkspace)?;
        if self.view.as_ref().is_some_and(|v| v.is_v2()) {
            let signer = self.signer_v2()?;
            let (rk_id, key) = self.current_key_v2(resource)?;
            let connection = self.store.connection();
            let mut base = b"guest-profile-v2:".to_vec();
            base.extend_from_slice(&self.certificate_hash.0);
            base.extend_from_slice(&rk_id.0);
            let generation =
                counters::reserve(connection, &base, aead::GUEST_DISPLAY_NAME_V2.as_str(), 1)?;
            let profile = seal_guest_profile_v2(
                self.workspace,
                resource,
                rk_id,
                signer,
                display_name,
                &key,
                generation,
                &self.signing,
            )?;
            outbox::queue(
                connection,
                Scope::Workspace(self.workspace),
                &Submission {
                    objects: vec![AnyObject::GuestProfileV2(profile).to_object()],
                },
                created,
            )?;
            secrets::put(connection, name::DISPLAY_NAME, display_name.as_bytes())?;
            return Ok(());
        }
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
            created,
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
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut statement = self.store.connection().prepare(
            "SELECT object FROM objects
             WHERE scope_kind = ?1 AND scope_id = ?2 AND status = ?3
               AND object_type IN (?4, ?5)
             ORDER BY position, part",
        )?;
        let rows = statement.query_map(
            params![
                kind,
                id.to_vec(),
                Status::Accepted as i64,
                ObjectType::GuestProfile.value() as i64,
                ObjectType::GuestProfileV2.value() as i64,
            ],
            |row| row.get::<_, Vec<u8>>(0),
        )?;
        for row in rows {
            let bytes = row?;
            let Ok(object) = decode::<Object>(&bytes) else {
                continue;
            };
            match object.parse() {
                Ok(AnyObject::GuestProfile(profile)) => {
                    let Some(certificate) =
                        view.directory().guests.get(&profile.tbs.guest_certificate)
                    else {
                        continue;
                    };
                    let version =
                        document::version(self.workspace, resource, profile.tbs.key_version);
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
                    if let Ok(name) =
                        open_guest_profile(&profile, certificate, resource, &metadata_key)
                    {
                        names.insert(profile.tbs.guest_certificate, name);
                    }
                }
                Ok(AnyObject::GuestProfileV2(profile)) => {
                    let Some(certificate) =
                        view.directory().guests.get(&profile.tbs.signer.certificate)
                    else {
                        continue;
                    };
                    let Some(key) = crate::federation::load_resource_key_v2_in(
                        self.store.connection(),
                        self.workspace,
                        profile.tbs.resource,
                        profile.tbs.resource_key_id,
                    )?
                    else {
                        continue;
                    };
                    if let Ok(name) =
                        open_guest_profile_v2(&profile, &certificate.tbs.signing_key, &key)
                    {
                        names.insert(profile.tbs.signer.certificate, name);
                    }
                }
                _ => {}
            }
        }
        Ok(names)
    }

    /// Whether changes wait to be sent.
    pub fn has_outbox(&self) -> Result<bool, Error> {
        Ok(!outbox::pending(self.store.connection(), Scope::Workspace(self.workspace))?.is_empty())
    }
}

mod attachments;
mod comments;
mod presence;

use attachments::content_resource;
pub use comments::{GuestComment, GuestThread};

// The tests use files; the web client is tested in tests/web.rs.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "guest_tests.rs"]
mod tests;
