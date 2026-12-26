//! A guest of a share link (sync, section 9; key hierarchy, section 7): the
//! state of one link in its own store, separate from any account.
//!
//! The guest derives the link values from the link secret, holds its own
//! signing and encryption keys and its certificate signed by the link grant
//! key, and verifies everything its link channel delivers with a workspace
//! view that admits resource key excerpts. It reads the keys of the shared
//! resources from the link keys of its link and from the key deliveries
//! addressed to it, and, at the edit level, signs update batches itself.

mod attachments;
mod comments;
mod content;
mod ingest;
mod presence;
mod receive;

use std::collections::BTreeMap;

use refmd_protocol::acceptance::Context;
use refmd_protocol::account::{AccountLog, AccountRecord};
use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::federation::FederatedWorkspaceView;
use refmd_protocol::keys::{
    GuestCertificate, GuestCertificateContent, LinkId, LinkSecrets, guest_certificate_hash,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Object, ObjectType};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, Timestamp, decode, encode};
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use crate::engine::Status;
use crate::store::Store;
use crate::{Changes, Error, Scope, counters, document, outbox, secrets};

pub use comments::{GuestComment, GuestThread};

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

    /// Replays the account records, verified checkpoint (when present), and
    /// delta accepted objects held.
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
        // The records and objects were verified before they were stored, and
        // the encrypted store authenticates them, so their signatures are not
        // verified again; every other check is.
        let mut replayed = 0usize;
        refmd_protocol::wire::ops::replay_verified(|| -> Result<(), Error> {
            for (account, records) in records {
                if let Ok(log) = AccountLog::verify(&records) {
                    self.accounts.insert(account, log);
                }
            }
            let fresh_accounts: Vec<AccountLog> = self.accounts.values().cloned().collect();
            let cp_row: Option<(i64, Vec<u8>)> = self
                .store
                .connection()
                .query_row(
                    "SELECT position, checkpoint FROM workspace_checkpoints WHERE workspace = ?1",
                    [self.workspace.0.as_slice()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let mut replay_after: Option<i64> = None;
            if let Some((cp_pos, cp_bytes)) = cp_row {
                match crate::engine::bootstrap::try_restore_workspace_checkpoint(
                    self.store.connection(),
                    self.workspace,
                    cp_pos,
                    &cp_bytes,
                    &fresh_accounts,
                )? {
                    Some(view) => {
                        self.view = Some(view.for_guest());
                        replay_after = Some(cp_pos);
                    }
                    None => {
                        self.store.connection().execute(
                            "DELETE FROM workspace_checkpoints WHERE workspace = ?1",
                            [self.workspace.0.as_slice()],
                        )?;
                    }
                }
            }
            let delta_estimate = crate::engine::bootstrap::count_workspace_index_rows_after(
                self.store.connection(),
                self.workspace,
                replay_after,
            )?;
            if delta_estimate > 0 {
                let delta_objects = self.accepted_objects_after(replay_after)?;
                for object in &delta_objects {
                    self.admit(object);
                    replayed += 1;
                }
            }
            Ok(())
        })?;
        if let Some(view) = self.view.as_mut() {
            let mut stmt = self.store.connection().prepare(
                "SELECT resource, key_id FROM resource_keys_v2 WHERE workspace = ?1 AND poisoned = 1",
            )?;
            let poisoned: Vec<(Vec<u8>, Vec<u8>)> = stmt
                .query_map([self.workspace.0.as_slice()], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .filter_map(Result::ok)
                .collect();
            drop(stmt);
            for (res_bytes, kid_bytes) in poisoned {
                if let (Ok(res), Ok(kid)) = (
                    <[u8; 16]>::try_from(res_bytes.as_slice()).map(Id),
                    <[u8; 48]>::try_from(kid_bytes.as_slice()).map(Hash),
                ) {
                    view.mark_resource_key_poisoned(&res, kid);
                }
            }
        }
        if replayed >= crate::engine::bootstrap::AUTO_CHECKPOINT_REPLAY_THRESHOLD {
            self.maybe_save_checkpoint(None)?;
        }
        self.receive_keys()?;
        Ok(())
    }

    fn accepted_objects_after(&self, after_pos: Option<i64>) -> Result<Vec<Object>, Error> {
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let connection = self.store.connection();
        let mut objects = Vec::new();
        match after_pos {
            Some(cp_pos) => {
                let mut stmt = connection.prepare(
                    "SELECT object FROM objects
                     WHERE scope_kind = ?1 AND scope_id = ?2 AND status = ?3 AND position > ?4
                     ORDER BY position, part",
                )?;
                let rows = stmt.query_map(
                    params![kind, id.as_slice(), Status::Accepted as i64, cp_pos],
                    |row| row.get::<_, Vec<u8>>(0),
                )?;
                for row in rows {
                    if let Ok(object) = decode(&row?) {
                        objects.push(object);
                    }
                }
            }
            None => {
                let mut stmt = connection.prepare(
                    "SELECT object FROM objects
                     WHERE scope_kind = ?1 AND scope_id = ?2 AND status = ?3
                     ORDER BY position, part",
                )?;
                let rows = stmt.query_map(
                    params![kind, id.as_slice(), Status::Accepted as i64],
                    |row| row.get::<_, Vec<u8>>(0),
                )?;
                for row in rows {
                    if let Ok(object) = decode(&row?) {
                        objects.push(object);
                    }
                }
            }
        }
        Ok(objects)
    }

    pub(super) fn maybe_save_checkpoint(&self, min_advance: Option<i64>) -> Result<bool, Error> {
        let Some(view) = &self.view else {
            return Ok(false);
        };
        crate::engine::bootstrap::maybe_save_workspace_checkpoint_in(
            self.store.connection(),
            self.workspace,
            view,
            min_advance,
        )
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn store_mut(&mut self) -> &mut Store {
        &mut self.store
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

    fn objects_with_status(
        &self,
        status: Status,
        object_type: Option<u16>,
    ) -> Result<Vec<(u64, Object)>, Error> {
        // The first value is the row identifier: excerpts of one key batch
        // share a position.
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let connection = self.store.connection();
        let mut objects = Vec::new();
        match object_type {
            Some(ty) => {
                let mut statement = connection.prepare_cached(
                    "SELECT rowid, object FROM objects
                     WHERE scope_kind = ?1 AND scope_id = ?2 AND object_type = ?3 AND status = ?4
                     ORDER BY position, part",
                )?;
                let rows = statement.query_map(
                    params![kind, id.as_slice(), i64::from(ty), status as i64],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
                )?;
                for row in rows {
                    let (position, bytes) = row?;
                    // An object this client cannot read is skipped, not fatal.
                    if let Ok(object) = decode(&bytes) {
                        objects.push((position as u64, object));
                    }
                }
            }
            None => {
                let mut statement = connection.prepare_cached(
                    "SELECT rowid, object FROM objects
                     WHERE scope_kind = ?1 AND scope_id = ?2 AND status = ?3
                     ORDER BY position, part",
                )?;
                let rows = statement
                    .query_map(params![kind, id.as_slice(), status as i64], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
                    })?;
                for row in rows {
                    let (position, bytes) = row?;
                    if let Ok(object) = decode(&bytes) {
                        objects.push((position as u64, object));
                    }
                }
            }
        }
        Ok(objects)
    }

    fn content_objects(&self, resource: Id) -> Result<Vec<(u64, Object)>, Error> {
        let (kind, id) = Scope::Workspace(self.workspace).key();
        let mut statement = self.store.connection().prepare_cached(
            "SELECT position, part, object FROM objects
             WHERE scope_kind = ?1 AND scope_id = ?2 AND resource = ?4
               AND object_type IN (?5, ?6, ?7, ?8) AND status = ?3",
        )?;
        let rows = statement.query_map(
            params![
                kind,
                id.as_slice(),
                Status::Accepted as i64,
                resource.0.as_slice(),
                UPDATE_BATCH,
                SNAPSHOT,
                UPDATE_BATCH_V2,
                SNAPSHOT_V2,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )?;
        let mut keyed = Vec::new();
        for row in rows {
            let (position, part, bytes) = row?;
            // An object this client cannot read is skipped, not fatal.
            if let Ok(object) = decode(&bytes) {
                keyed.push(((position, part), (position as u64, object)));
            }
        }
        keyed.sort_by_key(|(key, _)| *key);
        Ok(keyed.into_iter().map(|(_, item)| item).collect())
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
        let mut resolved_pending = 0usize;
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
            resolved_pending += updates.len();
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
        if resolved_pending > 0 {
            self.maybe_save_checkpoint(None)?;
        }
        changes.extend(self.receive_keys()?);
        Ok(changes)
    }

    /// Whether changes wait to be sent.
    pub fn has_outbox(&self) -> Result<bool, Error> {
        Ok(!outbox::pending(self.store.connection(), Scope::Workspace(self.workspace))?.is_empty())
    }
}

// The tests use files; the web client is tested in tests/web.rs.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "../guest_tests.rs"]
mod tests;
