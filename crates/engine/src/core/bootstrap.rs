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
