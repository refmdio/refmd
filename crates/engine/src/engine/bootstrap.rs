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
use rusqlite::params;
use zeroize::Zeroizing;

use crate::account::{self, DeviceKeys};
use crate::federation::{random_key, random_salt};
use crate::secrets::{self, name};
use crate::{Error, Scope, outbox};

use super::{Engine, store_record};

impl Engine {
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
        let recovery = refmd_protocol::account::RecoveryKey::generate()?;
        self.create_account_with_recovery(description, recovery, created)
    }

    /// Creates an account using a pre-generated `recovery` key.
    pub fn create_account_with_recovery(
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

    pub(super) fn load_workspaces(&mut self) -> Result<(), Error> {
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
                None => match submission.objects[0].parse() {
                    Ok(AnyObject::AuthorizationEntry(entry))
                        if entry.tbs.workspace == workspace =>
                    {
                        if let Ok(view) =
                            FederatedWorkspaceView::create_legacy_v1(&entry, self.accounts.clone())
                        {
                            self.workspaces.insert(workspace, view);
                        }
                    }
                    Ok(AnyObject::AuthorizationEntryV2(entry))
                        if entry.tbs.workspace == workspace =>
                    {
                        if let Ok(view) =
                            FederatedWorkspaceView::create_v2(&entry, self.accounts.clone())
                        {
                            self.workspaces.insert(workspace, view);
                        }
                    }
                    _ => {}
                },
            }
        }
        // Re-apply persisted poisoned resource key quarantine rows into memory
        // so quarantined keys never become active again after restart.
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
