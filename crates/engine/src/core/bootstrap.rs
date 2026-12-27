use std::collections::BTreeMap;

use refmd_protocol::account::{AccountLog, AccountRecord};
use refmd_protocol::authorization::{EncryptedMetadata, Permission, Permissions, PrivateSettings};
use refmd_protocol::federation::{
    AuthorizationEntryContentV2, AuthorizationRefV2, CreateWorkspaceV2, FederatedWorkspaceView,
    OperationV2, RoleDefinitionV2, SignerV2, WorkspaceKeyContextV2, WorkspaceKeyIdContext,
    WorkspaceSettingsV2, authorization_entry_hash_v2, deliver_workspace_key_v2, derive_role_id,
    workspace_key_id,
};
use refmd_protocol::keys::{WorkspaceEpoch, workspace_metadata_key};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::{aead, signature as sig_label};
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id, Timestamp, decode, encode};
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use crate::account::{self, DeviceKeys};
use crate::federation::{random_key, random_salt};
use crate::secrets::{self, name};
use crate::{Error, Scope, outbox};

use super::{Engine, store_record};

/// Minimum number of replayed workspace objects during `load_workspaces` that
/// triggers an immediate auto-checkpoint so pre-existing large stores upgrade
/// to O(1) startup on their very first open.
pub(crate) const AUTO_CHECKPOINT_REPLAY_THRESHOLD: usize = 32;

/// Minimum cursor advance between incremental workspace checkpoints while a
/// catch-up stream is still in flight (`!batch.caught_up`).
pub(crate) const INGEST_CHECKPOINT_INTERVAL: i64 = 128;

/// Loose index scan recursive CTE over `objects`'s primary key
/// `(scope_kind, scope_id, position, part)`. Touches `O(#workspaces * log N)`
/// B-tree index keys and zero overflow/table pages regardless of total row count.
pub(crate) const DISCOVER_WORKSPACES_LOOSE_SCAN_SQL: &str = "
WITH RECURSIVE ws(id) AS (
    SELECT (
        SELECT scope_id FROM objects
        WHERE scope_kind = 1
        ORDER BY scope_id
        LIMIT 1
    )
    UNION ALL
    SELECT (
        SELECT scope_id FROM objects
        WHERE scope_kind = 1 AND scope_id > ws.id
        ORDER BY scope_id
        LIMIT 1
    )
    FROM ws
    WHERE ws.id IS NOT NULL
)
SELECT id FROM ws WHERE id IS NOT NULL
";

/// Validates and decodes a stored `workspace_checkpoints` row for `workspace`.
///
/// Returns `Ok(Some(view))` only when:
/// 1. `cp_pos >= 0` and `cursors` holds `cursor_pos >= cp_pos`,
/// 2. No pending (`status = 0`) object exists in `objects` at `position <= cp_pos`, and
/// 3. `FederatedWorkspaceView::from_checkpoint_bytes` succeeds and overlays `fresh_accounts`.
///
/// Any validation or checkpoint-decoding failure returns `Ok(None)` so the
/// caller self-heals by deleting the stale checkpoint row and replaying `objects`.
pub(crate) fn try_restore_workspace_checkpoint(
    connection: &Connection,
    workspace: Id,
    cp_pos: i64,
    cp_bytes: &[u8],
    fresh_accounts: &[AccountLog],
) -> Result<Option<FederatedWorkspaceView>, Error> {
    if cp_pos < 0 {
        return Ok(None);
    }
    let cursor_pos: Option<i64> = connection
        .prepare_cached("SELECT position FROM cursors WHERE scope_kind = 1 AND scope_id = ?1")?
        .query_row([workspace.0.as_slice()], |row| row.get(0))
        .optional()?;
    if !cursor_pos.is_some_and(|c| cp_pos <= c) {
        return Ok(None);
    }
    let has_pending_up_to_cp = connection
        .prepare_cached(
            "SELECT 1 FROM objects INDEXED BY objects_pending
             WHERE scope_kind = 1 AND scope_id = ?1 AND status = 0 AND position <= ?2
             LIMIT 1",
        )?
        .exists(params![workspace.0.as_slice(), cp_pos])?;
    if has_pending_up_to_cp {
        return Ok(None);
    }
    Ok(FederatedWorkspaceView::from_checkpoint_bytes(workspace, cp_bytes, fresh_accounts).ok())
}

/// Persists a verified gap-free checkpoint of `view` at `C = cursors.position`
/// when all three gap-free invariants hold:
/// 1. `cursors` has `position = C` (`C >= 0`) for `(scope_kind = 1, scope_id = workspace)`,
/// 2. Zero pending (`status = 0`) objects exist in `workspace`, and
/// 3. Zero out-of-order objects exist ahead of `C` (`position > C`) in `workspace`.
///
/// Skips redundant writes when `workspace_checkpoints.position` already equals
/// `C`, or when `min_advance` is `Some(step)`, an earlier checkpoint row already
/// exists at `existing_pos`, and `C - existing_pos < step`.
pub(crate) fn maybe_save_workspace_checkpoint_in(
    connection: &Connection,
    workspace: Id,
    view: &FederatedWorkspaceView,
    min_advance: Option<i64>,
) -> Result<bool, Error> {
    let cursor_pos: Option<i64> = connection
        .prepare_cached("SELECT position FROM cursors WHERE scope_kind = 1 AND scope_id = ?1")?
        .query_row([workspace.0.as_slice()], |row| row.get(0))
        .optional()?;
    let Some(cursor_pos) = cursor_pos.filter(|&c| c >= 0) else {
        return Ok(false);
    };
    let existing_pos: Option<i64> = connection
        .prepare_cached("SELECT position FROM workspace_checkpoints WHERE workspace = ?1")?
        .query_row([workspace.0.as_slice()], |row| row.get(0))
        .optional()?;
    if existing_pos == Some(cursor_pos) {
        return Ok(false);
    }
    if let Some(step) = min_advance
        && let Some(existing) = existing_pos
        && cursor_pos.saturating_sub(existing) < step
    {
        return Ok(false);
    }
    let has_pending = connection
        .prepare_cached(
            "SELECT 1 FROM objects INDEXED BY objects_pending
             WHERE scope_kind = 1 AND scope_id = ?1 AND status = 0
             LIMIT 1",
        )?
        .exists([workspace.0.as_slice()])?;
    if has_pending {
        return Ok(false);
    }
    let has_ahead = connection
        .prepare_cached(
            "SELECT 1 FROM objects
             WHERE scope_kind = 1 AND scope_id = ?1 AND position > ?2
             LIMIT 1",
        )?
        .exists(params![workspace.0.as_slice(), cursor_pos])?;
    if has_ahead {
        return Ok(false);
    }
    let checkpoint = view.to_checkpoint_bytes();
    connection.execute(
        "INSERT INTO workspace_checkpoints (workspace, position, checkpoint)
         VALUES (?1, ?2, ?3)
         ON CONFLICT (workspace) DO UPDATE SET
             position = excluded.position,
             checkpoint = excluded.checkpoint",
        params![workspace.0.as_slice(), cursor_pos, checkpoint],
    )?;
    Ok(true)
}

/// Counts rows in `objects` for `workspace` (optionally strictly after `after_pos`)
/// using ONLY the covering primary-key index `(scope_kind, scope_id, position, part)`.
pub(crate) fn count_workspace_index_rows_after(
    connection: &Connection,
    workspace: Id,
    after_pos: Option<i64>,
) -> Result<usize, Error> {
    let count: i64 = match after_pos {
        Some(pos) => connection
            .prepare_cached(
                "SELECT count(*) FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 AND position > ?2",
            )?
            .query_row(params![workspace.0.as_slice(), pos], |row| row.get(0))?,
        None => connection
            .prepare_cached(
                "SELECT count(*) FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1",
            )?
            .query_row([workspace.0.as_slice()], |row| row.get(0))?,
    };
    Ok(count.max(0) as usize)
}

impl Engine {
    /// Creates the account of this device (sync, section 11.1).
    pub fn create_account(&mut self, created: Timestamp) -> Result<account::CreatedAccount, Error> {
        self.create_account_named("", created)
    }

    /// Creates an account like [`Engine::create_account`], naming this device
    /// `description` in its certificate.
    pub(crate) fn create_account_named(
        &mut self,
        description: &str,
        created: Timestamp,
    ) -> Result<account::CreatedAccount, Error> {
        let recovery = refmd_protocol::account::RecoveryKey::generate()?;
        self.create_account_with_recovery(description, recovery, created)
    }

    /// Creates an account using a pre-generated `recovery` key.
    pub(crate) fn create_account_with_recovery(
        &mut self,
        description: &str,
        recovery: refmd_protocol::account::RecoveryKey,
        created: Timestamp,
    ) -> Result<account::CreatedAccount, Error> {
        let created =
            account::create_account_with_recovery(&mut self.store, description, recovery, created)?;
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

    pub(super) fn load_accounts(&mut self) -> Result<(), Error> {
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

    pub(super) fn load_workspaces_with_progress(
        &mut self,
        on_progress: &mut dyn FnMut(u8),
    ) -> Result<(), Error> {
        let fresh_accounts: Vec<AccountLog> = self.accounts.values().cloned().collect();

        // 1. Load any persisted workspace checkpoints.
        let mut checkpoints: BTreeMap<Id, (i64, Vec<u8>)> = BTreeMap::new();
        {
            let mut cp_stmt = self
                .store
                .connection()
                .prepare("SELECT workspace, position, checkpoint FROM workspace_checkpoints")?;
            let rows = cp_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })?;
            for row in rows {
                let (raw_ws, pos, bytes) = row?;
                if let Ok(arr) = <[u8; 16]>::try_from(raw_ws.as_slice()) {
                    checkpoints.insert(Id(arr), (pos, bytes));
                } else {
                    self.store.connection().execute(
                        "DELETE FROM workspace_checkpoints WHERE workspace = ?1",
                        [raw_ws.as_slice()],
                    )?;
                }
            }
        }

        // 2. Discover all workspaces present in `objects` via loose index scan CTE
        //    (`O(#workspaces * log N)` covering PK probes, 0 table/overflow pages).
        let mut discovered: Vec<Id> = Vec::new();
        {
            let mut ws_stmt = self
                .store
                .connection()
                .prepare(DISCOVER_WORKSPACES_LOOSE_SCAN_SQL)?;
            let rows = ws_stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
            for row in rows {
                let raw_ws = row?;
                let ws = Id(raw_ws
                    .try_into()
                    .map_err(|_| Error::Internal("workspace id"))?);
                discovered.push(ws);
            }
        }

        // Delete any orphaned checkpoints for workspaces with no `objects` rows.
        for orphan in checkpoints
            .keys()
            .copied()
            .filter(|ws| !discovered.contains(ws))
            .collect::<Vec<_>>()
        {
            checkpoints.remove(&orphan);
            self.store.connection().execute(
                "DELETE FROM workspace_checkpoints WHERE workspace = ?1",
                [orphan.0.as_slice()],
            )?;
        }

        // 3. Validate checkpoints & measure covering-index delta counts per workspace.
        let mut plans: Vec<(Id, Option<i64>, usize)> = Vec::with_capacity(discovered.len());
        let mut total_delta_estimate = 0usize;
        for &ws in &discovered {
            let mut replay_after: Option<i64> = None;
            if let Some((cp_pos, cp_bytes)) = checkpoints.remove(&ws) {
                match try_restore_workspace_checkpoint(
                    self.store.connection(),
                    ws,
                    cp_pos,
                    &cp_bytes,
                    &fresh_accounts,
                )? {
                    Some(view) => {
                        self.workspaces.insert(ws, view);
                        replay_after = Some(cp_pos);
                    }
                    None => {
                        self.store.connection().execute(
                            "DELETE FROM workspace_checkpoints WHERE workspace = ?1",
                            [ws.0.as_slice()],
                        )?;
                    }
                }
            }
            let delta_estimate =
                count_workspace_index_rows_after(self.store.connection(), ws, replay_after)?;
            total_delta_estimate = total_delta_estimate.saturating_add(delta_estimate);
            plans.push((ws, replay_after, delta_estimate));
        }

        // 4. Stream and replay only delta rows (`position > cp_pos` when checkpointed).
        let mut replayed_per_ws: Vec<(Id, usize)> = Vec::new();
        let mut global_replayed = 0usize;
        {
            let Self {
                store,
                accounts,
                workspaces,
                ..
            } = self;
            let connection = store.connection();
            for (workspace, replay_after, delta_estimate) in plans {
                if delta_estimate == 0 {
                    continue;
                }
                let mut ws_replayed = 0usize;
                let mut pending_replay: Vec<refmd_protocol::sync::Object> = Vec::new();
                let mut replay_row = |raw_object: &[u8]| -> Result<(), Error> {
                    let object: refmd_protocol::sync::Object = decode(raw_object)?;
                    match workspaces.get_mut(&workspace) {
                        Some(view) => match view.replay_object(&object) {
                            Ok(_) => {}
                            Err(refmd_protocol::sync::Rejection::Pending) => {
                                pending_replay.push(object);
                            }
                            Err(rejection) => {
                                return Err(Error::Refused(rejection.reason()));
                            }
                        },
                        None => match object.parse() {
                            Ok(AnyObject::AuthorizationEntry(entry))
                                if entry.tbs.workspace == workspace =>
                            {
                                let view = FederatedWorkspaceView::create_legacy_v1(
                                    &entry,
                                    accounts.clone(),
                                )
                                .map_err(|rejection| Error::Refused(rejection.reason()))?;
                                workspaces.insert(workspace, view);
                            }
                            Ok(AnyObject::AuthorizationEntryV2(entry))
                                if entry.tbs.workspace == workspace =>
                            {
                                let view =
                                    FederatedWorkspaceView::create_v2(&entry, accounts.clone())
                                        .map_err(|rejection| Error::Refused(rejection.reason()))?;
                                workspaces.insert(workspace, view);
                            }
                            _ => {
                                pending_replay.push(object);
                            }
                        },
                    }
                    ws_replayed += 1;
                    global_replayed += 1;
                    if global_replayed & 255 == 0 {
                        let denom = total_delta_estimate.max(global_replayed).max(1);
                        let scaled = 10 + ((global_replayed.saturating_mul(85)) / denom).min(85);
                        on_progress(scaled as u8);
                    }
                    Ok(())
                };

                match replay_after {
                    Some(cp_pos) => {
                        let mut stmt = connection.prepare(
                            "SELECT object FROM objects
                             WHERE scope_kind = 1 AND scope_id = ?1 AND status = 1 AND position > ?2
                             ORDER BY position, part",
                        )?;
                        let mut rows = stmt.query(params![workspace.0.as_slice(), cp_pos])?;
                        while let Some(row) = rows.next()? {
                            let raw_object = row.get_ref(0)?.as_blob().map_err(|err| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    0,
                                    rusqlite::types::Type::Blob,
                                    Box::new(err),
                                )
                            })?;
                            replay_row(raw_object)?;
                        }
                    }
                    None => {
                        let mut stmt = connection.prepare(
                            "SELECT object FROM objects
                             WHERE scope_kind = 1 AND scope_id = ?1 AND status = 1
                             ORDER BY position, part",
                        )?;
                        let mut rows = stmt.query([workspace.0.as_slice()])?;
                        while let Some(row) = rows.next()? {
                            let raw_object = row.get_ref(0)?.as_blob().map_err(|err| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    0,
                                    rusqlite::types::Type::Blob,
                                    Box::new(err),
                                )
                            })?;
                            replay_row(raw_object)?;
                        }
                    }
                }
                while !pending_replay.is_empty() {
                    let mut still_pending = Vec::new();
                    let mut progressed = false;
                    let mut last_rejection = refmd_protocol::sync::Rejection::Pending;
                    for object in pending_replay {
                        match workspaces.get_mut(&workspace) {
                            Some(view) => match view.replay_object(&object) {
                                Ok(_) => progressed = true,
                                Err(refmd_protocol::sync::Rejection::Pending) => {
                                    last_rejection = refmd_protocol::sync::Rejection::Pending;
                                    still_pending.push(object);
                                }
                                Err(rejection) => {
                                    return Err(Error::Refused(rejection.reason()));
                                }
                            },
                            None => {
                                still_pending.push(object);
                            }
                        }
                    }
                    if !progressed {
                        return Err(Error::Refused(last_rejection.reason()));
                    }
                    pending_replay = still_pending;
                }
                if ws_replayed >= AUTO_CHECKPOINT_REPLAY_THRESHOLD {
                    replayed_per_ws.push((workspace, ws_replayed));
                }
            }
        }

        // 5. Re-apply persisted poisoned resource key quarantine rows into memory
        //    so quarantined keys never become active again after restart.
        let mut poisoned_stmt = self.store.connection().prepare(
            "SELECT workspace, resource, key_id FROM resource_keys_v2 WHERE poisoned = 1",
        )?;
        let poisoned_rows: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = poisoned_stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .filter_map(Result::ok)
            .collect();
        drop(poisoned_stmt);
        for (ws_bytes, res_bytes, kid_bytes) in poisoned_rows {
            if let (Ok(ws), Ok(res), Ok(kid)) = (
                <[u8; 16]>::try_from(ws_bytes.as_slice()).map(Id),
                <[u8; 16]>::try_from(res_bytes.as_slice()).map(Id),
                <[u8; 48]>::try_from(kid_bytes.as_slice()).map(Hash),
            ) && let Some(view) = self.workspaces.get_mut(&ws)
            {
                view.mark_resource_key_poisoned(&res, kid);
            }
        }

        // 6. Auto-checkpoint any workspace that replayed >= 32 objects so existing
        //    uncheckpointed stores upgrade immediately on first open.
        for (ws, _) in replayed_per_ws {
            self.maybe_save_workspace_checkpoint(ws)?;
        }
        Ok(())
    }

    /// Flushes exact verified checkpoints for all loaded workspaces whose
    /// cursors have advanced past their last persisted checkpoint.
    pub(crate) fn save_all_workspace_checkpoints(&mut self) -> Result<(), Error> {
        for ws in self.workspace_ids() {
            self.maybe_save_workspace_checkpoint(ws)?;
        }
        Ok(())
    }

    /// Saves a verified gap-free checkpoint for `workspace` at `cursors.position`
    /// when zero pending objects and zero out-of-order objects ahead of `cursor`
    /// exist in `workspace`.
    pub(crate) fn maybe_save_workspace_checkpoint(&mut self, workspace: Id) -> Result<bool, Error> {
        self.maybe_save_workspace_checkpoint_with_interval(workspace, None)
    }

    pub(crate) fn maybe_save_workspace_checkpoint_on_ingest(
        &mut self,
        workspace: Id,
        caught_up: bool,
        live_after_catchup: bool,
    ) -> Result<bool, Error> {
        let min_advance = if !caught_up {
            Some(INGEST_CHECKPOINT_INTERVAL)
        } else if live_after_catchup {
            Some(AUTO_CHECKPOINT_REPLAY_THRESHOLD as i64)
        } else {
            None
        };
        self.maybe_save_workspace_checkpoint_with_interval(workspace, min_advance)
    }

    fn maybe_save_workspace_checkpoint_with_interval(
        &mut self,
        workspace: Id,
        min_advance: Option<i64>,
    ) -> Result<bool, Error> {
        let Some(view) = self.workspaces.get(&workspace) else {
            return Ok(false);
        };
        maybe_save_workspace_checkpoint_in(self.store.connection(), workspace, view, min_advance)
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

    /// Creates a native v2 workspace (`AuthorizationEntryV2::CreateWorkspace` +
    /// `WorkspaceKeyDeliveryV2`) and stores its key in `workspace_keys_v2`.
    pub fn create_workspace(
        &mut self,
        workspace_name: &str,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let retention = self.retention();
        let workspace = Id::random()?;
        let default_roles = [
            (Id::OWNER_ROLE, "Admin".to_owned(), Permissions::ALL),
            (
                Id::OWNER_ROLE,
                "Editor".to_owned(),
                Permissions::of(&[
                    Permission::Edit,
                    Permission::Delete,
                    Permission::Comment,
                    Permission::Share,
                    Permission::Export,
                ]),
            ),
            (Id::OWNER_ROLE, "Viewer".to_owned(), Permissions::NONE),
        ];
        let private = PrivateSettings {
            name: workspace_name.as_bytes().to_vec(),
            recommended_plugins: Vec::new(),
        };
        self.create_workspace_with_details(
            workspace,
            &private,
            retention.trash_days.default,
            retention.history_days.default,
            &default_roles,
            created,
        )?;
        Ok(workspace)
    }

    /// Creates a native v2 workspace with explicit identifier, settings, and
    /// role definitions. Returns `(root_entry_hash, workspace_key_id,
    /// workspace_key, old_role_id -> new_role_id)`.
    #[allow(clippy::type_complexity)]
    pub(crate) fn create_workspace_with_details(
        &mut self,
        workspace: Id,
        private: &PrivateSettings,
        trash_retention_days: u32,
        history_retention_days: u32,
        role_defs: &[(Id, String, Permissions)],
        created: Timestamp,
    ) -> Result<(Hash, Hash, Zeroizing<[u8; 32]>, BTreeMap<Id, Id>), Error> {
        let (device, certificate, account, log) = self.identity()?;
        let encryption = log.usable_encryption_key().ok_or(Error::NoAccount)?.clone();
        let fingerprint = log.fingerprint();
        let account_sequence = log.sequence();
        let wk = random_key()?;
        let key_ctx = WorkspaceKeyIdContext {
            workspace,
            auth_parents: Vec::new(),
            key_parents: Vec::new(),
            author_certificate: certificate,
        };
        let key_id = workspace_key_id(&key_ctx, &wk);

        let (entry_hash, role_map) = self.store_mut().transaction(
            |transaction| -> Result<(Hash, BTreeMap<Id, Id>), Error> {
                let mut roles = Vec::with_capacity(role_defs.len());
                let mut role_map = BTreeMap::new();
                for (old_role_id, name, permissions) in role_defs {
                    let salt = random_salt()?;
                    let role = derive_role_id(workspace, account, certificate, salt);
                    let enc_name = Self::seal_workspace_metadata(
                        transaction,
                        workspace,
                        key_id,
                        &wk,
                        &certificate,
                        name.as_bytes(),
                    )?;
                    roles.push(RoleDefinitionV2 {
                        role,
                        salt,
                        name: enc_name,
                        permissions: *permissions,
                    });
                    if *old_role_id != Id::OWNER_ROLE {
                        role_map.insert(*old_role_id, role);
                    }
                }
                let private_settings = Self::seal_workspace_metadata(
                    transaction,
                    workspace,
                    key_id,
                    &wk,
                    &certificate,
                    &encode(private),
                )?;
                let entry_content = AuthorizationEntryContentV2 {
                    workspace,
                    parents: Vec::new(),
                    auth_parents: Vec::new(),
                    author_account: account,
                    author_account_sequence: account_sequence,
                    author_certificate: certificate,
                    created,
                    operation: OperationV2::CreateWorkspace(CreateWorkspaceV2 {
                        owner_fingerprint: fingerprint,
                        roles,
                        settings: WorkspaceSettingsV2 {
                            trash_retention_days,
                            history_retention_days,
                            private_settings,
                        },
                        key_id,
                    }),
                };
                let entry = signed(
                    &device.signing,
                    sig_label::AUTHORIZATION_ENTRY_V2,
                    entry_content,
                )?;
                let entry_hash = authorization_entry_hash_v2(&entry);
                let delivery = deliver_workspace_key_v2(
                    WorkspaceKeyContextV2 {
                        workspace,
                        workspace_key_id: key_id,
                        recipient_account: account,
                        encryption_generation: encryption.generation,
                    },
                    &wk,
                    &encryption.key,
                    SignerV2 {
                        authorization: AuthorizationRefV2 {
                            heads: vec![entry_hash],
                        },
                        account_sequence,
                        certificate,
                    },
                    &device.signing,
                )?;
                let submission = Submission {
                    objects: vec![
                        AnyObject::AuthorizationEntryV2(entry).to_object(),
                        AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object(),
                    ],
                };
                transaction.execute(
                    "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
                 VALUES (?1, ?2, ?3, 0)",
                    params![workspace.0.as_slice(), key_id.0.as_slice(), wk.as_slice()],
                )?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &submission,
                    created,
                )?;
                Ok((entry_hash, role_map))
            },
        )?;
        self.bump_name_generation();
        Ok((entry_hash, key_id, wk, role_map))
    }

    /// The roles of a workspace with their decrypted names.
    pub fn roles(&self, workspace: Id) -> Result<Vec<(Id, String, Permissions)>, Error> {
        let view = self.workspaces.get(&workspace).ok_or(Error::NoWorkspace)?;
        let state = view.current_state();
        let mut roles = Vec::new();
        for (&id, &permissions) in &state.roles {
            let name = state
                .role_names
                .get(&id)
                .and_then(|meta| self.decrypt_resolved_metadata(workspace, meta).ok())
                .unwrap_or_default();
            roles.push((id, String::from_utf8_lossy(&name).into_owned(), permissions));
        }
        Ok(roles)
    }

    /// Decrypts workspace metadata with the metadata key of its epoch.
    pub(crate) fn decrypt_legacy_workspace_metadata(
        &self,
        workspace: Id,
        metadata: &EncryptedMetadata,
    ) -> Result<Vec<u8>, Error> {
        self.decrypt_metadata(workspace, metadata)
    }

    /// Decrypts workspace metadata with the metadata key of its epoch.
    pub(super) fn decrypt_metadata(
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use refmd_protocol::federation::{ContentHeaderV2, seal_update_batch_v2};
    use refmd_protocol::sync::{AnyObject, Rejection, Submission};

    use crate::Engine;
    use crate::document::KIND_MARKDOWN;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;

    #[test]
    fn reopen_preserves_sequence_tracking_and_rejects_equivocated_update_batch() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("reopen_seq.db");
        let db_key = DatabaseKey::generate().unwrap();
        let mut server = LocalServer::default();

        let (workspace, doc) = {
            let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
            engine.create_account(1).unwrap();
            server.sync(&mut engine).unwrap();
            let ws = engine.create_workspace("SeqTrack", 2).unwrap();
            server.sync(&mut engine).unwrap();
            let d = engine
                .create_document(ws, "Doc", KIND_MARKDOWN, None, 3)
                .unwrap();
            engine
                .set_document_text(ws, d, "initial content", 4)
                .unwrap();
            server.sync(&mut engine).unwrap();
            (ws, d)
        };

        // Reopen Engine from SQLite and craft an equivocated UpdateBatchV2
        // reusing sequence = 1 (which create_document already used).
        let mut reopened = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        let (device, signer) = reopened.content_signer(workspace).unwrap();
        let (rk_id, rk) = reopened
            .reusable_resource_key(workspace, doc)
            .unwrap()
            .expect("active resource key");
        let equivocated = seal_update_batch_v2(
            ContentHeaderV2 {
                workspace,
                resource: doc,
                resource_key_id: rk_id,
                signer,
                sequence: 1,
            },
            b"forged-equivocation",
            &rk,
            &device.signing,
            999,
        )
        .unwrap();
        let view = reopened.workspace_mut(&workspace).unwrap();
        let result = view.apply(&Submission {
            objects: vec![AnyObject::UpdateBatchV2(equivocated).to_object()],
        });
        assert_eq!(result, Err((0, Rejection::Duplicate)));
    }

    fn checkpoint_row(engine: &Engine, workspace: crate::Id) -> Option<(i64, Vec<u8>)> {
        use rusqlite::OptionalExtension;
        engine
            .store()
            .connection()
            .query_row(
                "SELECT position, checkpoint FROM workspace_checkpoints WHERE workspace = ?1",
                [workspace.0.as_slice()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .unwrap()
    }

    #[test]
    fn first_open_populates_checkpoint_and_reopen_preserves_full_view_state() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("cp_full_state.db");
        let db_key = DatabaseKey::generate().unwrap();
        let mut server = LocalServer::default();

        let (workspace, live_doc, trashed_doc, purged_doc, poisoned_doc, poisoned_kid) = {
            let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
            engine.create_account(1).unwrap();
            server.sync(&mut engine).unwrap();
            let ws = engine.create_workspace("Checkpointed", 2).unwrap();
            server.sync(&mut engine).unwrap();

            // Create >= 32 workspace objects so auto-checkpoint threshold is exceeded.
            let live = engine
                .create_document(ws, "Live Doc", KIND_MARKDOWN, None, 3)
                .unwrap();
            for step in 0..35u64 {
                engine
                    .set_document_text(ws, live, &format!("revision-{step}"), 10 + step)
                    .unwrap();
            }
            let trashed = engine
                .create_document(ws, "Trashed Doc", KIND_MARKDOWN, None, 50)
                .unwrap();
            let purged = engine
                .create_document(ws, "Purged Doc", KIND_MARKDOWN, None, 51)
                .unwrap();
            let poisoned = engine
                .create_document(ws, "Poisoned Doc", KIND_MARKDOWN, None, 52)
                .unwrap();
            server.sync(&mut engine).unwrap();

            engine.trash_document(ws, trashed, 60).unwrap();
            engine.trash_document(ws, purged, 61).unwrap();
            server.sync(&mut engine).unwrap();
            engine.purge_document(ws, purged).unwrap();
            server.sync(&mut engine).unwrap();

            let p_kid = *engine
                .workspace(&ws)
                .unwrap()
                .active_resource_key_ids(&poisoned)
                .iter()
                .next()
                .unwrap();
            engine
                .mark_resource_key_poisoned(ws, poisoned, p_kid)
                .unwrap();
            assert!(
                !engine
                    .workspace(&ws)
                    .unwrap()
                    .active_resource_key_ids(&poisoned)
                    .contains(&p_kid),
                "in-memory view must immediately exclude poisoned resource key"
            );

            // Simulate upgrading an older uncheckpointed store by deleting the checkpoint row.
            engine
                .store()
                .connection()
                .execute("DELETE FROM workspace_checkpoints", [])
                .unwrap();
            assert!(checkpoint_row(&engine, ws).is_none());
            (ws, live, trashed, purged, poisoned, p_kid)
        };

        // 1st reopen: replays >= 32 objects, emits strictly increasing progress
        // ending at 100, and auto-populates `workspace_checkpoints`.
        let mut progress_steps = Vec::new();
        let first_reopen =
            Engine::open_with_progress(Store::open(&db_path, &db_key).unwrap(), |pct| {
                progress_steps.push(pct)
            })
            .unwrap();
        assert!(!progress_steps.is_empty());
        assert_eq!(*progress_steps.last().unwrap(), 100);
        for pair in progress_steps.windows(2) {
            assert!(
                pair[0] < pair[1],
                "progress must be strictly monotonic: {progress_steps:?}"
            );
        }
        let cursor = first_reopen
            .cursor(crate::Scope::Workspace(workspace))
            .unwrap() as i64;
        let (cp_pos, cp_bytes) = checkpoint_row(&first_reopen, workspace)
            .expect("auto-checkpoint written on first open");
        assert_eq!(cp_pos, cursor);
        assert!(!cp_bytes.is_empty());
        let expected_workspaces = first_reopen.workspaces().unwrap();
        let expected_docs = first_reopen.documents(workspace).unwrap();
        let expected_perms = first_reopen.permissions(workspace);
        let expected_trash_heads = first_reopen
            .workspace(&workspace)
            .unwrap()
            .trash_event_heads(&trashed_doc);
        drop(first_reopen);

        // 2nd reopen: restores from `workspace_checkpoints` with zero delta replay.
        let mut second_reopen = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        assert_eq!(second_reopen.workspaces().unwrap(), expected_workspaces);
        assert_eq!(second_reopen.documents(workspace).unwrap(), expected_docs);
        assert_eq!(
            second_reopen.document_text(workspace, live_doc).unwrap(),
            "revision-34"
        );
        assert_eq!(second_reopen.permissions(workspace), expected_perms);
        let view = second_reopen.workspace(&workspace).unwrap();
        assert!(view.is_resource_purged(&purged_doc));
        assert_eq!(view.trash_event_heads(&trashed_doc), expected_trash_heads);
        assert!(!view.trash_event_heads(&trashed_doc).is_empty());
        assert!(
            !view
                .active_resource_key_ids(&poisoned_doc)
                .contains(&poisoned_kid)
        );

        // Verify sequence-reuse equivocation rejection still works after checkpoint restore.
        let (device, signer) = second_reopen.content_signer(workspace).unwrap();
        let (rk_id, rk) = second_reopen
            .reusable_resource_key(workspace, live_doc)
            .unwrap()
            .expect("active resource key");
        let equivocated = seal_update_batch_v2(
            ContentHeaderV2 {
                workspace,
                resource: live_doc,
                resource_key_id: rk_id,
                signer,
                sequence: 1,
            },
            b"forged-after-checkpoint",
            &rk,
            &device.signing,
            999,
        )
        .unwrap();
        let res = second_reopen
            .workspace_mut(&workspace)
            .unwrap()
            .apply(&Submission {
                objects: vec![AnyObject::UpdateBatchV2(equivocated).to_object()],
            });
        assert_eq!(res, Err((0, Rejection::Duplicate)));
    }

    #[test]
    fn three_condition_guard_protects_pending_and_out_of_order_gaps_across_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let bob_path = dir.path().join("bob_gaps.db");
        let bob_key = DatabaseKey::generate().unwrap();
        let mut server = LocalServer::default();

        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let alice_created = alice.create_account(1).unwrap();
        let a_id = alice_created.account;
        server.sync(&mut alice).unwrap();

        let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
        let b_id = bob.create_account(1).unwrap().account;
        server.sync(&mut bob).unwrap();
        for rec in bob.account_records(b_id).unwrap() {
            alice.add_account_record(b_id, &rec).unwrap();
        }

        let ws = alice.create_workspace("GapFree", 2).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = alice
            .roles(ws)
            .unwrap()
            .into_iter()
            .find(|(_, r, _)| r == "Editor")
            .unwrap()
            .0;
        let bob_log = alice.account_log(&b_id).unwrap().clone();
        alice.add_member(ws, &bob_log, editor, 3).unwrap();
        let doc = alice
            .create_document(ws, "Shared", KIND_MARKDOWN, None, 4)
            .unwrap();
        alice.set_document_text(ws, doc, "v1", 5).unwrap();
        server.sync(&mut alice).unwrap();

        // Bob catches up WITH Alice's initial account records so baseline checkpoint exists.
        for rec in alice.account_records(a_id).unwrap() {
            bob.add_account_record(a_id, &rec).unwrap();
        }
        server.sync(&mut bob).unwrap();
        let base_cursor = bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
        assert_eq!(checkpoint_row(&bob, ws).map(|(p, _)| p), Some(base_cursor));

        // --- Guard 1: Pending object (`signer.account_sequence > known`) prevents advancing checkpoint ---
        // Enroll a second full device on Alice's account, advancing Alice's AccountLog sequence,
        // and edit `doc` before Bob learns Alice's new AccountRecord!
        let mut alice2 =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        alice2.prepare_device(a_id).unwrap();
        server.sync(&mut alice2).unwrap();
        alice2
            .restore_with_recovery_key(&alice_created.recovery_key, 6)
            .unwrap();
        server.sync(&mut alice2).unwrap();
        server.sync(&mut alice).unwrap();
        alice
            .set_document_text(ws, doc, "from-alice-ahead", 8)
            .unwrap();
        server.sync(&mut alice).unwrap();

        // Bob catches up on workspace `ws` before learning Alice's newer AccountRecord:
        // Alice's edit cites `signer.account_sequence > bob_known_seq`, so it enters `Status::Pending`!
        server
            .catch_up(&mut bob, crate::Scope::Workspace(ws))
            .unwrap();
        let cursor_with_pending = bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
        assert!(cursor_with_pending > base_cursor);
        assert_eq!(bob.document_text(ws, doc).unwrap(), "v1");
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(base_cursor),
            "checkpoint MUST NOT advance while pending objects exist"
        );

        // Reload Bob while pending object exists, then deliver Alice's new AccountRecord + retry_pending.
        drop(bob);
        let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
        assert_eq!(bob.document_text(ws, doc).unwrap(), "v1");
        for rec in alice.account_records(a_id).unwrap() {
            bob.add_account_record(a_id, &rec).unwrap();
        }
        bob.retry_pending(ws).unwrap();
        assert_eq!(bob.document_text(ws, doc).unwrap(), "from-alice-ahead");
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(cursor_with_pending),
            "retry_pending must save checkpoint once pending objects resolve"
        );

        // --- Guard 2: Out-of-order `acknowledge` (`position > cursor`) prevents checkpointing across gap ---
        // Alice pushes an intermediate edit on the server that Bob hasn't caught up on yet.
        alice.set_document_text(ws, doc, "alice-gap", 9).unwrap();
        server
            .flush(&mut alice, crate::Scope::Workspace(ws))
            .unwrap();
        // Bob locally creates a new doc and flushes (`acknowledge` stores at `position > cursor + 1`
        // WITHOUT advancing Bob's cursor!).
        let bob_doc = bob
            .create_document(ws, "Bob OutOfOrder", KIND_MARKDOWN, None, 10)
            .unwrap();
        bob.set_document_text(ws, bob_doc, "bob-local-ack", 11)
            .unwrap();
        server.flush(&mut bob, crate::Scope::Workspace(ws)).unwrap();
        assert_eq!(
            bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64,
            cursor_with_pending,
            "flush/acknowledge does not advance cursor"
        );
        // Even if `maybe_save_workspace_checkpoint` is called explicitly, `position > cursor` blocks it.
        assert!(!bob.maybe_save_workspace_checkpoint(ws).unwrap());
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(cursor_with_pending)
        );

        // Reload Bob mid-gap: checkpoint at `cursor_with_pending` + delta replay of acknowledged
        // objects at `position > cursor_with_pending`, then catch up the missing Alice object in the gap!
        drop(bob);
        let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
        assert_eq!(bob.document_text(ws, bob_doc).unwrap(), "bob-local-ack");
        server
            .catch_up(&mut bob, crate::Scope::Workspace(ws))
            .unwrap();
        let final_cursor = bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
        assert!(final_cursor > cursor_with_pending + 1);
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(final_cursor),
            "once catch-up closes the cursor gap, checkpoint advances cleanly"
        );
        assert_eq!(bob.document_text(ws, bob_doc).unwrap(), "bob-local-ack");
        assert_eq!(bob.document_text(ws, doc).unwrap(), "alice-gap");
    }

    #[test]
    fn account_record_added_after_checkpoint_overlays_device_revocation_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let bob_path = dir.path().join("bob_acct_overlay.db");
        let bob_key = DatabaseKey::generate().unwrap();
        let mut server = LocalServer::default();

        let mut alice_desktop =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let alice_created = alice_desktop.create_account(1).unwrap();
        let a_id = alice_created.account;
        server.sync(&mut alice_desktop).unwrap();

        // Enroll a second full device (`alice_lost`) on Alice's account.
        let mut alice_lost =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        alice_lost.prepare_device(a_id).unwrap();
        server.sync(&mut alice_lost).unwrap();
        alice_lost
            .restore_with_recovery_key(&alice_created.recovery_key, 2)
            .unwrap();
        server.sync(&mut alice_lost).unwrap();
        server.sync(&mut alice_desktop).unwrap();
        let lost_device_id = alice_lost.devices().unwrap()[0].device;

        let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
        let b_id = bob.create_account(3).unwrap().account;
        server.sync(&mut bob).unwrap();
        for rec in bob.account_records(b_id).unwrap() {
            alice_desktop.add_account_record(b_id, &rec).unwrap();
        }

        let ws = alice_desktop.create_workspace("OverlayAuth", 4).unwrap();
        server.sync(&mut alice_desktop).unwrap();
        let editor = alice_desktop
            .roles(ws)
            .unwrap()
            .into_iter()
            .find(|(_, r, _)| r == "Editor")
            .unwrap()
            .0;
        let bob_log = alice_desktop.account_log(&b_id).unwrap().clone();
        alice_desktop.add_member(ws, &bob_log, editor, 5).unwrap();
        let doc = alice_desktop
            .create_document(ws, "Doc", KIND_MARKDOWN, None, 6)
            .unwrap();
        server.sync(&mut alice_desktop).unwrap();
        server.sync(&mut alice_lost).unwrap();

        for rec in alice_desktop.account_records(a_id).unwrap() {
            bob.add_account_record(a_id, &rec).unwrap();
        }
        server.sync(&mut bob).unwrap();
        assert!(
            checkpoint_row(&bob, ws).is_some(),
            "Bob saved checkpoint pre-revocation"
        );
        let seq_before = bob
            .workspace(&ws)
            .unwrap()
            .directory()
            .accounts
            .get(&a_id)
            .unwrap()
            .sequence();

        // Alice revokes `alice_lost`, producing newer AccountRecords on `a_id`.
        alice_desktop
            .revoke_device(lost_device_id, Some(&alice_created.recovery_key), 7)
            .unwrap();
        let latest_records = alice_desktop.account_records(a_id).unwrap();
        let new_seq = latest_records.last().unwrap().tbs.sequence;
        assert!(new_seq > seq_before);

        // Bob receives ONLY `add_account_record` (no workspace objects ingested, so
        // `workspace_checkpoints` on disk still holds the pre-revocation snapshot!).
        let cp_before = checkpoint_row(&bob, ws).unwrap();
        for rec in &latest_records {
            bob.add_account_record(a_id, rec).unwrap();
        }
        assert_eq!(
            checkpoint_row(&bob, ws).unwrap(),
            cp_before,
            "checkpoint bytes on disk unchanged prior to reopen"
        );
        drop(bob);

        // Reopen Bob: `from_checkpoint_bytes` MUST overlay `fresh_accounts` from `account_records`!
        let mut reopened_bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
        let restored_alice_log = reopened_bob
            .workspace(&ws)
            .unwrap()
            .directory()
            .accounts
            .get(&a_id)
            .unwrap();
        assert_eq!(restored_alice_log.sequence(), new_seq);

        // Craft an UpdateBatchV2 signed by `alice_lost` claiming `account_sequence = new_seq`
        // (at which `alice_lost` is revoked!): restored view MUST reject it as `Forbidden`!
        let (lost_keys, mut lost_signer) = alice_lost.content_signer(ws).unwrap();
        lost_signer.account_sequence = new_seq;
        let (rk_id, rk) = alice_lost
            .reusable_resource_key(ws, doc)
            .unwrap()
            .expect("resource key");
        let post_revoke_batch = seal_update_batch_v2(
            ContentHeaderV2 {
                workspace: ws,
                resource: doc,
                resource_key_id: rk_id,
                signer: lost_signer,
                sequence: 77,
            },
            b"revoked-device-write",
            &rk,
            &lost_keys.signing,
            100,
        )
        .unwrap();
        let res = reopened_bob.workspace_mut(&ws).unwrap().apply(&Submission {
            objects: vec![AnyObject::UpdateBatchV2(post_revoke_batch).to_object()],
        });
        assert_eq!(res, Err((0, Rejection::Forbidden)));
    }

    #[test]
    fn forget_workspace_deletes_checkpoint_and_corrupt_checkpoint_self_heals() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("corrupt_and_forget.db");
        let db_key = DatabaseKey::generate().unwrap();
        let mut server = LocalServer::default();

        let (ws_keep, ws_forget, doc_keep) = {
            let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
            engine.create_account(1).unwrap();
            server.sync(&mut engine).unwrap();
            let keep = engine.create_workspace("Keep", 2).unwrap();
            let forget = engine.create_workspace("ForgetMe", 3).unwrap();
            server.sync(&mut engine).unwrap();
            let d = engine
                .create_document(keep, "Note", KIND_MARKDOWN, None, 4)
                .unwrap();
            for i in 0..35u64 {
                engine
                    .set_document_text(keep, d, &format!("hello-{i}"), 10 + i)
                    .unwrap();
            }
            server.sync(&mut engine).unwrap();
            assert!(checkpoint_row(&engine, keep).is_some());
            assert!(checkpoint_row(&engine, forget).is_some());

            // `forget_workspace` MUST wipe the `workspace_checkpoints` row!
            engine.forget_workspace(forget, 100).unwrap();
            assert!(
                checkpoint_row(&engine, forget).is_none(),
                "forget_workspace must delete workspace_checkpoints row"
            );

            // Corrupt the remaining workspace's checkpoint bytes on disk.
            engine
                .store()
                .connection()
                .execute(
                    "UPDATE workspace_checkpoints SET checkpoint = X'DEADBEEF001122' WHERE workspace = ?1",
                    [keep.0.as_slice()],
                )
                .unwrap();
            (keep, forget, d)
        };

        // Reopen: corrupt checkpoint must NOT fail with `Incompatible`; it must delete the
        // corrupt row, fall back to full replay, restore state, and write a fresh valid checkpoint!
        let reopened = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        assert!(reopened.workspace(&ws_forget).is_none());
        assert!(checkpoint_row(&reopened, ws_forget).is_none());
        assert_eq!(
            reopened.document_text(ws_keep, doc_keep).unwrap(),
            "hello-34"
        );
        let (healed_pos, healed_bytes) =
            checkpoint_row(&reopened, ws_keep).expect("self-healed checkpoint re-saved");
        assert!(healed_pos >= 36);
        assert_ne!(healed_bytes, vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22]);
    }

    #[test]
    fn pending_workspace_offline_lifecycle_before_sync_produces_zero_duplicates() {
        use refmd_protocol::authorization::Permissions;

        use crate::document::KIND_FOLDER;

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("pending_ws_lifecycle.db");
        let db_key = DatabaseKey::generate().unwrap();
        let mut server = LocalServer::default();

        let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();

        // Locally create a workspace WITHOUT syncing first.
        let ws = engine.create_workspace("Pending Offline", 2).unwrap();
        assert!(engine.workspace(&ws).is_none());
        assert!(engine.has_pending_workspace_creation(ws).unwrap());
        assert_eq!(
            engine.permissions(ws),
            None,
            "verified permissions remain None until the server acknowledges CreateWorkspace"
        );
        assert!(!engine.can_share(ws));

        let summaries = engine.workspaces().unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].workspace, ws);
        assert!(summaries[0].pending);
        assert!(summaries[0].can_edit);

        // Create top-level folders + child markdown doc with `Some(folder)` parent
        // (regression test for `wrap_for_covering_links` failing after committing!).
        let folder_a = engine
            .create_document(ws, "Folder A", KIND_FOLDER, None, 3)
            .unwrap();
        let folder_b = engine
            .create_document(ws, "Folder B", KIND_FOLDER, None, 4)
            .unwrap();
        let child = engine
            .create_document(ws, "Draft Child", KIND_MARKDOWN, Some(folder_a), 5)
            .unwrap();

        // Edit body, rename, post + read + delete own pending comments, move, trash, restore.
        engine
            .set_document_text(ws, child, "Hello pre-sync world", 6)
            .unwrap();
        engine
            .rename_document(ws, child, "Renamed Child", 7)
            .unwrap();

        let c1 = engine
            .post_comment(ws, child, None, Some(0..5), "Offline note", 8)
            .unwrap();
        let reply = engine
            .post_comment(ws, child, Some(c1), None, "Temporary reply", 9)
            .unwrap();
        let threads_before_delete = engine.comments(ws, child).unwrap();
        assert_eq!(threads_before_delete.len(), 1);
        assert_eq!(threads_before_delete[0].comments.len(), 2);
        assert!(threads_before_delete[0].comments[0].mine);
        assert!(threads_before_delete[0].comments[0].pending);
        assert_eq!(threads_before_delete[0].comments[0].text, "Offline note");
        assert_eq!(threads_before_delete[0].range, Some(0..5));

        engine.delete_comment(ws, child, reply, 10).unwrap();
        let threads_after_delete = engine.comments(ws, child).unwrap();
        assert!(threads_after_delete[0].comments[1].deleted);

        engine.move_document(ws, child, Some(folder_b), 11).unwrap();
        engine.trash_document(ws, child, 12).unwrap();
        assert_eq!(engine.documents(ws).unwrap().len(), 2);
        assert_eq!(engine.trashed_documents(ws).unwrap().len(), 1);

        engine.restore_document(ws, child, 13).unwrap();
        let pre_sync_docs = engine.documents(ws).unwrap();
        assert_eq!(pre_sync_docs.len(), 3);

        // Also create, trash, and permanently purge a document offline on the
        // pending workspace so `ResourcePurgeTombstone` emission is verified.
        let purged_doc = engine
            .create_document(ws, "Purged Offline", KIND_MARKDOWN, Some(folder_a), 14)
            .unwrap();
        engine.trash_document(ws, purged_doc, 15).unwrap();
        engine.purge_document(ws, purged_doc).unwrap();

        // Now sync everything with LocalServer and verify zero duplicate docs,
        // causal `ResourceTrashEvent` chain + `ResourcePurgeTombstone` state,
        // verified permissions, and valid persisted checkpoint.
        server.sync(&mut engine).unwrap();
        assert!(engine.workspace(&ws).is_some());
        assert!(!engine.has_pending_workspace_creation(ws).unwrap());
        assert_eq!(engine.permissions(ws), Some(Permissions::ALL));
        assert!(engine.can_share(ws));
        assert!(
            !engine
                .workspace(&ws)
                .unwrap()
                .trash_event_heads(&child)
                .is_empty(),
            "back-to-back offline trash + restore must emit causally chained ResourceTrashEvents"
        );
        assert!(
            engine
                .workspace(&ws)
                .unwrap()
                .is_resource_purged(&purged_doc),
            "offline purge_document on pending workspace must emit ResourcePurgeTombstone"
        );
        assert!(engine.trashed_documents(ws).unwrap().is_empty());

        let post_sync_docs = engine.documents(ws).unwrap();
        assert_eq!(
            post_sync_docs.len(),
            3,
            "sync must produce zero duplicate documents and forget purged_doc: {post_sync_docs:?}"
        );
        assert!(!post_sync_docs.iter().any(|d| d.resource == purged_doc));
        let synced_child = post_sync_docs
            .iter()
            .find(|d| d.resource == child)
            .expect("child doc exists");
        assert_eq!(synced_child.title, "Renamed Child");
        assert_eq!(synced_child.parent, Some(folder_b));
        assert_eq!(synced_child.trashed, None);
        assert_eq!(
            engine.document_text(ws, child).unwrap(),
            "Hello pre-sync world"
        );

        let synced_threads = engine.comments(ws, child).unwrap();
        assert_eq!(synced_threads.len(), 1);
        assert_eq!(synced_threads[0].comments[0].text, "Offline note");
        assert!(!synced_threads[0].comments[0].pending);
        assert!(synced_threads[0].comments[1].deleted);

        let cursor = engine.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
        assert!(cursor > 0);
        assert_eq!(checkpoint_row(&engine, ws).map(|(p, _)| p), Some(cursor));

        drop(engine);
        let reopened = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        assert_eq!(reopened.documents(ws).unwrap(), post_sync_docs);
        assert_eq!(
            reopened.document_text(ws, child).unwrap(),
            "Hello pre-sync world"
        );
        assert_eq!(reopened.permissions(ws), Some(Permissions::ALL));
        assert!(
            !reopened
                .workspace(&ws)
                .unwrap()
                .trash_event_heads(&child)
                .is_empty()
        );
        assert!(
            reopened
                .workspace(&ws)
                .unwrap()
                .is_resource_purged(&purged_doc)
        );
    }

    #[test]
    fn ingest_channel_batch_throttles_live_checkpoints_until_threshold_or_flush() {
        use refmd_protocol::sync::ObjectBatch;

        use super::AUTO_CHECKPOINT_REPLAY_THRESHOLD;
        use crate::Scope;

        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let a_id = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();

        let mut bob =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let b_id = bob.create_account(2).unwrap().account;
        server.sync(&mut bob).unwrap();
        for rec in bob.account_records(b_id).unwrap() {
            alice.add_account_record(b_id, &rec).unwrap();
        }
        for rec in alice.account_records(a_id).unwrap() {
            bob.add_account_record(a_id, &rec).unwrap();
        }

        let ws = alice.create_workspace("LiveStream", 3).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = alice
            .roles(ws)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let bob_log = alice.account_log(&b_id).unwrap().clone();
        alice.add_member(ws, &bob_log, editor, 4).unwrap();
        let doc = alice
            .create_document(ws, "LiveDoc", KIND_MARKDOWN, None, 5)
            .unwrap();
        server.sync(&mut alice).unwrap();

        let scope = Scope::Workspace(ws);
        assert!(checkpoint_row(&bob, ws).is_none());

        // 1. `live_after_catchup = true` MUST still save immediately when
        //    `existing_pos.is_none()` (no baseline checkpoint exists yet), even
        //    when `cursor_pos < 32`!
        let initial_batch = server.scope_batch(scope, 0, true);
        let initial_cursor = initial_batch.objects.last().unwrap().position as i64;
        assert!(initial_cursor < AUTO_CHECKPOINT_REPLAY_THRESHOLD as i64);
        bob.ingest_channel_batch(scope, &initial_batch, &[], true)
            .unwrap();
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(initial_cursor),
            "live_after_catchup = true must save immediately when no checkpoint row exists yet"
        );

        // 2. `live_after_catchup = false` always saves immediately, even for a
        //    1-object advance above an existing checkpoint.
        alice
            .set_document_text(ws, doc, "catchup-exact", 6)
            .unwrap();
        server.flush(&mut alice, scope).unwrap();
        let exact_batch = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
        assert_eq!(exact_batch.objects.len(), 1);
        bob.ingest_channel_batch(scope, &exact_batch, &[], false)
            .unwrap();
        let base_cp = bob.cursor(scope).unwrap() as i64;
        assert_eq!(base_cp, initial_cursor + 1);
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(base_cp),
            "live_after_catchup = false must save immediately"
        );

        // 3. `live_after_catchup = true` throttles checkpoint writes while
        //    `cursor_pos - existing_pos < 32`, then saves automatically at delta == 32.
        let threshold = AUTO_CHECKPOINT_REPLAY_THRESHOLD as u64;
        for step in 1..threshold {
            let text = format!("live-step-{step}");
            alice.set_document_text(ws, doc, &text, 10 + step).unwrap();
            server.flush(&mut alice, scope).unwrap();
            let live_one: ObjectBatch = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
            assert_eq!(live_one.objects.len(), 1);
            bob.ingest_channel_batch(scope, &live_one, &[], true)
                .unwrap();
            assert_eq!(bob.document_text(ws, doc).unwrap(), text);
            assert_eq!(bob.cursor(scope).unwrap() as i64, base_cp + step as i64);
            assert_eq!(
                checkpoint_row(&bob, ws).map(|(p, _)| p),
                Some(base_cp),
                "checkpoint must remain throttled at delta {step} (< {threshold})"
            );
        }

        // Step 32 (`delta == 32`): automatically saves checkpoint!
        alice
            .set_document_text(ws, doc, "live-step-32", 10 + threshold)
            .unwrap();
        server.flush(&mut alice, scope).unwrap();
        let threshold_batch = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
        assert_eq!(threshold_batch.objects.len(), 1);
        bob.ingest_channel_batch(scope, &threshold_batch, &[], true)
            .unwrap();
        let second_cp = base_cp + threshold as i64;
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(second_cp),
            "checkpoint must advance automatically once delta reaches {threshold}"
        );

        // 4. Push 5 more live edits (< 32 delta), then call
        //    `save_all_workspace_checkpoints()` (idle / shutdown hook) and verify
        //    the exact latest cursor is flushed.
        for extra in 1..=5u64 {
            alice
                .set_document_text(ws, doc, &format!("tail-{extra}"), 100 + extra)
                .unwrap();
            server.flush(&mut alice, scope).unwrap();
            let live_tail = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
            bob.ingest_channel_batch(scope, &live_tail, &[], true)
                .unwrap();
        }
        let latest_cursor = bob.cursor(scope).unwrap() as i64;
        assert_eq!(latest_cursor, second_cp + 5);
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(second_cp),
            "tail live edits remain throttled prior to explicit idle/shutdown flush"
        );

        bob.save_all_workspace_checkpoints().unwrap();
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(latest_cursor),
            "save_all_workspace_checkpoints must flush the exact latest cursor"
        );
    }
}
