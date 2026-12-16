//! Engine support for decentralized E2EE federation:
//! - Signed `HomeServerRecord` emission on opt-in handle setup
//! - Stage-1 `FederatedInvite` creation and Stage-2 `AcceptInvite` entry signing
//! - Content-addressed v2 key storage (`workspace_keys_v2`, `resource_keys_v2`)
//!   with poisoned-key quarantine
//! - Persistent `ResourceTrashEvent` and `ResourcePurgeTombstone` creation
//! - Stale-branch / eclipse warning persistence (`federation_warnings`)

use std::collections::BTreeSet;

use refmd_protocol::account::{AccountLog, AccountRecordBody, HomeServerRecord};
use refmd_protocol::federation::{
    AcceptInvite, AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2,
    EncryptedMetadataV2, FederatedHandle, FederatedInvite, FederatedInviteContent,
    InviteAcceptanceContent, OperationV2, ResolvedMetadata, ResourceKeyChainContextV2,
    ResourceKeyIdContext, ResourceKeyItemV2, ResourceKeysV2, ResourcePurgeTombstone,
    ResourcePurgeTombstoneContent, ResourceTrashEvent, ResourceTrashEventContent, SignerV2,
    TrashAction, WorkspaceKeyChainContextV2, WorkspaceKeyContextId, WorkspaceKeyContextV2,
    WorkspaceKeyDeliveryV2, WorkspaceKeyIdContext, authorization_entry_hash_v2,
    deliver_workspace_key_v2, federated_invite_hash, is_valid_server_name, open_workspace_key_v2,
    unchain_resource_key_v2, unchain_workspace_key_v2, workspace_key_id, workspace_metadata_key_v2,
};
use refmd_protocol::keys::{
    ResourceVersion, WorkspaceEpoch, resource_key_check, workspace_key_check,
};
use refmd_protocol::policy::{
    ChainFinalDecision, ChainStepOutcome, can_use_workspace_key_v2, compute_tainted_nodes,
    evaluate_chain_node, finalize_key_chain,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Object, ObjectType, Submission};
use refmd_protocol::wire::label::{aead, hpke as hpke_label, signature as sig_label};
use refmd_protocol::wire::ops::{decrypt_v2, encrypt_v2, open, seal, signed};
use refmd_protocol::wire::{Hash, Id, Timestamp, decode};
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use crate::account::device_keys;
use crate::engine::Status;
use crate::secrets::{self, name};
use crate::{Engine, Error, Scope, counters, document, outbox};

/// Parsed invite destination from user input (UI / CLI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InviteTarget {
    /// A federated handle (`@localpart:server_name`).
    FederatedHandle(FederatedHandle),
    /// A same-server email address.
    Email(String),
}

impl InviteTarget {
    /// Parses user input into either a federated `@localpart:server` handle or
    /// a traditional email address. Requiring `@` + `:` cleanly disambiguates
    /// federated handles from RefMD `@<22-char-base64url>` IDs and emails.
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('@') {
            return FederatedHandle::parse(trimmed).map(Self::FederatedHandle);
        }
        if !trimmed.contains(char::is_whitespace)
            && let Some((local, domain)) = trimmed.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
        {
            return Some(Self::Email(trimmed.to_ascii_lowercase()));
        }
        None
    }
}

/// Warning kind recorded when a v2 workspace receives changes signed against a
/// stale authorization branch predating a local member removal or device
/// revocation.
pub const STALE_BRANCH_WARNING: &str = "stale_branch";

/// A persisted federation warning for a workspace (e.g., eclipse / stale-branch
/// edits received after a local member removal or device revocation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FederationWarning {
    pub workspace: Id,
    pub warning_kind: String,
    pub detail: String,
    pub recorded_at: u64,
}

impl Engine {
    /// Signs and queues an `AccountRecordBody::HomeServer` record using this
    /// full device's `certification_key` (`SignatureLabel::HOME_SERVER`).
    pub fn set_home_server(&mut self, server_name: &str, created: Timestamp) -> Result<(), Error> {
        let canonical = server_name.trim().to_ascii_lowercase();
        if !is_valid_server_name(canonical.as_bytes()) {
            return Err(Error::Refused("invalid server name"));
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let cert_seed = secrets::get(self.store().connection(), name::CERTIFICATION_SEED)?
            .ok_or(Error::Refused("requires full device certification key"))?;
        let cert_key = signature::SigningKey::from_seed(SignatureSuite::MlDsa87, &cert_seed)?;
        let log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let body = AccountRecordBody::HomeServer(HomeServerRecord {
            server_name: canonical.into_bytes(),
        });
        let content = log.next_content(created, body);
        let record = signed(&cert_key, sig_label::HOME_SERVER, content)?;
        let mut check_log = log;
        check_log
            .apply(&record)
            .map_err(|_| Error::Internal("home server record rejected by account log"))?;
        let submission = Submission {
            objects: vec![AnyObject::AccountRecord(record).to_object()],
        };
        self.queue_account_submission(account, &submission, created)
    }

    /// Returns the verified home server domain recorded in this device's own
    /// `AccountLog`, if set.
    pub fn home_server(&self) -> Result<Option<String>, Error> {
        let Some(account) = self.account()? else {
            return Ok(None);
        };
        Ok(self
            .account_log(&account)
            .and_then(|log| log.home_server().map(str::to_owned)))
    }

    /// Returns the current workspace authorization frontier (`AuthorizationRefV2`)
    /// anchored to the workspace's current DAG heads.
    pub fn workspace_auth_ref(&self, workspace: Id) -> Result<AuthorizationRefV2, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        Ok(view.dag().current_heads())
    }

    /// Creates a Stage-1 off-DAG signed `FederatedInvite` addressed to
    /// `invitee_account`, encrypting `workspace_name_preview` to the invitee's
    /// verified `AccountLog.encryption_key`.
    #[allow(clippy::too_many_arguments)]
    pub fn create_federated_invite(
        &self,
        workspace: Id,
        invitee_account: Id,
        invitee_log: &AccountLog,
        invitee_home_server: Option<&str>,
        role: Id,
        workspace_name_preview: &str,
        authorization: AuthorizationRefV2,
        expires: Timestamp,
        created: Timestamp,
    ) -> Result<FederatedInvite, Error> {
        let inviter_account = self.account()?.ok_or(Error::NoAccount)?;
        if invitee_log.account() != invitee_account {
            return Err(Error::Refused("account log mismatch"));
        }
        let inviter_log = self.account_log(&inviter_account).ok_or(Error::NoAccount)?;
        let keys = device_keys(self.store())?.ok_or(Error::NoAccount)?;
        let cert_hash =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?;
        let device_kind = inviter_log
            .certificate_at(&Hash(*cert_hash), inviter_log.sequence())
            .map(|c| c.kind.clone())
            .ok_or(Error::Refused("unknown device certificate"))?;
        if let Some(view) = self.workspace(&workspace) {
            let perms = view
                .current_state()
                .effective_permissions(&inviter_account, &device_kind)
                .ok_or(Error::Refused("not a workspace member"))?;
            if !perms.contains(refmd_protocol::authorization::Permission::ManageMembers) {
                return Err(Error::Refused("missing ManageMembers permission"));
            }
            if role == Id::OWNER_ROLE {
                let is_owner = view
                    .current_state()
                    .members
                    .get(&inviter_account)
                    .is_some_and(|m| m.role == Id::OWNER_ROLE)
                    && matches!(device_kind, refmd_protocol::account::DeviceKind::Full);
                if !is_owner {
                    return Err(Error::Refused("only an owner may assign Owner"));
                }
            } else {
                let role_perms = view
                    .current_state()
                    .roles
                    .get(&role)
                    .copied()
                    .ok_or(Error::Refused("unknown role"))?;
                if !perms.includes(role_perms) {
                    return Err(Error::Refused("role exceeds inviter permissions"));
                }
            }
        }
        let invite_id = Id::random()?;
        let preview_bytes = workspace_name_preview.as_bytes();
        let sealed_preview = if preview_bytes.is_empty() {
            None
        } else {
            struct InvitePreviewContext {
                workspace: Id,
                invite_id: Id,
                invitee_account: Id,
                encryption_generation: u32,
            }
            impl refmd_protocol::wire::Encode for InvitePreviewContext {
                fn encode(&self, w: &mut refmd_protocol::wire::Writer) {
                    self.workspace.encode(w);
                    self.invite_id.encode(w);
                    self.invitee_account.encode(w);
                    w.u32(self.encryption_generation);
                }
            }
            let enc = invitee_log
                .usable_encryption_key()
                .ok_or(Error::Refused("invitee has no usable encryption key"))?;
            let ct = seal(
                &enc.key.0,
                hpke_label::INVITE_PREVIEW,
                &InvitePreviewContext {
                    workspace,
                    invite_id,
                    invitee_account,
                    encryption_generation: enc.generation,
                },
                preview_bytes,
            )?;
            Some(ct)
        };
        let content = FederatedInviteContent {
            workspace,
            invite_id,
            inviter_account,
            invitee_account,
            invitee_fingerprint: invitee_log.fingerprint(),
            invitee_home_server: invitee_home_server
                .map(|s| s.trim().to_ascii_lowercase().into_bytes()),
            role,
            expires,
            created,
            signer: SignerV2 {
                authorization,
                account_sequence: inviter_log.sequence(),
                certificate: Hash(*cert_hash),
            },
            preview: sealed_preview,
        };
        Ok(signed(&keys.signing, sig_label::FEDERATED_INVITE, content)?)
    }

    /// Creates a Stage-2 `AuthorizationEntryV2::AcceptInvite` signed by this
    /// invitee device, ready to submit to `POST /api/federated-invites/:id/accept`.
    pub fn accept_federated_invite_entry(
        &self,
        invite: &FederatedInvite,
        parents: Vec<Hash>,
        auth_parents: Vec<Hash>,
        created: Timestamp,
    ) -> Result<AuthorizationEntryV2, Error> {
        let account = self.account()?.ok_or(Error::NoAccount)?;
        if invite.tbs.invitee_account != account {
            return Err(Error::Refused("invite is addressed to another account"));
        }
        if created > invite.tbs.expires {
            return Err(Error::Refused("invite has expired"));
        }
        if parents.is_empty() || parents.len() > refmd_protocol::federation::MAX_DAG_PARENTS {
            return Err(Error::Refused("invalid parent frontier"));
        }
        let log = self.account_log(&account).ok_or(Error::NoAccount)?;
        if invite.tbs.invitee_fingerprint != log.fingerprint() {
            return Err(Error::Refused("invite fingerprint mismatch"));
        }
        let keys = device_keys(self.store())?.ok_or(Error::NoAccount)?;
        let cert_hash =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?;
        let acceptance = signed(
            &keys.signing,
            sig_label::INVITE_ACCEPTANCE,
            InviteAcceptanceContent {
                invite_hash: federated_invite_hash(invite),
                workspace: invite.tbs.workspace,
                invitee_account: account,
                invitee_certificate: Hash(*cert_hash),
                invitee_account_sequence: log.sequence(),
                created,
            },
        )?;
        let entry_content = AuthorizationEntryContentV2 {
            workspace: invite.tbs.workspace,
            parents,
            auth_parents,
            author_account: account,
            author_account_sequence: log.sequence(),
            author_certificate: Hash(*cert_hash),
            created,
            operation: OperationV2::AcceptInvite(Box::new(AcceptInvite {
                invite: invite.clone(),
                acceptance,
            })),
        };
        Ok(signed(
            &keys.signing,
            sig_label::AUTHORIZATION_ENTRY_V2,
            entry_content,
        )?)
    }

    /// Decrypts the optional HPKE workspace-name preview on a Stage-1
    /// `FederatedInvite` addressed to this account.
    pub fn open_federated_invite_preview(&self, invite: &FederatedInvite) -> Option<String> {
        let preview = invite.tbs.preview.as_ref()?;
        let account = self.account().ok()??;
        if invite.tbs.invitee_account != account {
            return None;
        }
        let connection = self.store().connection();
        let generation = secrets::get_u32(connection, name::ENCRYPTION_GENERATION).ok()??;
        let seed = secrets::get(connection, name::ENCRYPTION_SEED).ok()??;
        let decaps =
            kem::DecapsulationKey::from_seed(KemSuite::MlKem1024HkdfSha384Aes256Gcm, &seed).ok()?;
        struct InvitePreviewContext {
            workspace: Id,
            invite_id: Id,
            invitee_account: Id,
            encryption_generation: u32,
        }
        impl refmd_protocol::wire::Encode for InvitePreviewContext {
            fn encode(&self, w: &mut refmd_protocol::wire::Writer) {
                self.workspace.encode(w);
                self.invite_id.encode(w);
                self.invitee_account.encode(w);
                w.u32(self.encryption_generation);
            }
        }
        let plaintext = open(
            &decaps,
            hpke_label::INVITE_PREVIEW,
            &InvitePreviewContext {
                workspace: invite.tbs.workspace,
                invite_id: invite.tbs.invite_id,
                invitee_account: account,
                encryption_generation: generation,
            },
            preview,
        )
        .ok()?;
        String::from_utf8(plaintext.to_vec())
            .ok()
            .filter(|s| !s.trim().is_empty())
    }

    /// Creates a signed persistent `ResourceTrashEvent` (replaces wall-clock
    /// `ServerRequest` for trash/restore in federated v2 workspaces).
    pub fn create_trash_event(
        &self,
        workspace: Id,
        resource: Id,
        action: TrashAction,
        parents: Vec<Hash>,
        authorization: AuthorizationRefV2,
        created: Timestamp,
    ) -> Result<ResourceTrashEvent, Error> {
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let log = self.account_log(&account).ok_or(Error::NoAccount)?;
        let keys = device_keys(self.store())?.ok_or(Error::NoAccount)?;
        let cert_hash =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?;
        let content = ResourceTrashEventContent {
            workspace,
            resource,
            action,
            parents,
            created,
            signer: SignerV2 {
                authorization,
                account_sequence: log.sequence(),
                certificate: Hash(*cert_hash),
            },
        };
        Ok(signed(&keys.signing, sig_label::RESOURCE_TRASH, content)?)
    }

    /// Creates a signed persistent `ResourcePurgeTombstone` permanently purging
    /// a resource across all federated peers.
    pub fn create_purge_tombstone(
        &self,
        workspace: Id,
        resource: Id,
        authorization: AuthorizationRefV2,
        created: Timestamp,
    ) -> Result<ResourcePurgeTombstone, Error> {
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let log = self.account_log(&account).ok_or(Error::NoAccount)?;
        let keys = device_keys(self.store())?.ok_or(Error::NoAccount)?;
        let cert_hash =
            secrets::get_fixed::<48>(self.store().connection(), name::DEVICE_CERTIFICATE)?
                .ok_or(Error::NoAccount)?;
        let content = ResourcePurgeTombstoneContent {
            workspace,
            resource,
            created,
            signer: SignerV2 {
                authorization,
                account_sequence: log.sequence(),
                certificate: Hash(*cert_hash),
            },
        };
        Ok(signed(&keys.signing, sig_label::RESOURCE_PURGE, content)?)
    }

    /// Stores a content-addressed v2 workspace key.
    pub fn store_workspace_key(
        &mut self,
        workspace: Id,
        key_id: Hash,
        key: &[u8; 32],
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT OR IGNORE INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
             VALUES (?1, ?2, ?3, 0)",
            params![workspace.0.as_slice(), key_id.0.as_slice(), key.as_slice()],
        )?;
        Ok(())
    }

    /// Loads a non-poisoned v2 workspace key for encryption/redistribution.
    /// Poisoned keys are quarantined and return `Ok(None)`.
    pub fn load_workspace_key(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
        let raw: Option<Vec<u8>> = self
            .store()
            .connection()
            .query_row(
                "SELECT key FROM workspace_keys_v2
                 WHERE workspace = ?1 AND key_id = ?2 AND poisoned = 0",
                params![workspace.0.as_slice(), key_id.0.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(bytes) if bytes.len() == 32 => {
                let mut arr = Zeroizing::new([0u8; 32]);
                arr.copy_from_slice(&bytes);
                Ok(Some(arr))
            }
            _ => Ok(None),
        }
    }

    /// Quarantines a v2 workspace key whose `ChainedKey` verification failed
    /// so it will never be used for encryption or redistributed to peers.
    /// Upserts a tombstone row even if the key was not previously stored,
    /// preventing any subsequent `store_workspace_key` call from un-poisoning it.
    pub fn mark_workspace_key_poisoned(
        &mut self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT INTO workspace_keys_v2 (workspace, key_id, key, poisoned)
             VALUES (?1, ?2, X'', 1)
             ON CONFLICT (workspace, key_id) DO UPDATE SET poisoned = 1, key = X''",
            params![workspace.0.as_slice(), key_id.0.as_slice()],
        )?;
        Ok(())
    }

    /// Stores a content-addressed v2 resource key.
    pub fn store_resource_key(
        &mut self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
        key: &[u8; 32],
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
             VALUES (?1, ?2, ?3, ?4, 0)",
            params![
                workspace.0.as_slice(),
                resource.0.as_slice(),
                key_id.0.as_slice(),
                key.as_slice()
            ],
        )?;
        Ok(())
    }

    /// Loads a non-poisoned v2 resource key for encryption/redistribution.
    pub fn load_resource_key(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
        load_resource_key_in(self.store().connection(), workspace, resource, key_id)
    }
}

/// Loads a non-poisoned v2 resource key from a SQLite connection (shared by
/// member and guest engines).
pub(crate) fn load_resource_key_in(
    connection: &rusqlite::Connection,
    workspace: Id,
    resource: Id,
    key_id: Hash,
) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
    let raw: Option<Vec<u8>> = connection
        .query_row(
            "SELECT key FROM resource_keys_v2
             WHERE workspace = ?1 AND resource = ?2 AND key_id = ?3 AND poisoned = 0",
            params![
                workspace.0.as_slice(),
                resource.0.as_slice(),
                key_id.0.as_slice()
            ],
            |row| row.get(0),
        )
        .optional()?;
    match raw {
        Some(bytes) if bytes.len() == 32 => {
            let mut arr = Zeroizing::new([0u8; 32]);
            arr.copy_from_slice(&bytes);
            Ok(Some(arr))
        }
        _ => Ok(None),
    }
}

/// Stores a v2 resource key in a SQLite connection (shared by member and guest
/// engines).
pub(crate) fn store_resource_key_in(
    connection: &rusqlite::Connection,
    workspace: Id,
    resource: Id,
    key_id: Hash,
    key: &[u8; 32],
) -> Result<(), Error> {
    connection.execute(
        "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
         VALUES (?1, ?2, ?3, ?4, 0)",
        params![
            workspace.0.as_slice(),
            resource.0.as_slice(),
            key_id.0.as_slice(),
            key.as_slice()
        ],
    )?;
    Ok(())
}

impl Engine {
    /// Quarantines a poisoned v2 resource key.
    /// Upserts a tombstone row even if the key was not previously stored.
    pub fn mark_resource_key_poisoned(
        &mut self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
             VALUES (?1, ?2, ?3, X'', 1)
             ON CONFLICT (workspace, resource, key_id) DO UPDATE SET poisoned = 1, key = X''",
            params![
                workspace.0.as_slice(),
                resource.0.as_slice(),
                key_id.0.as_slice()
            ],
        )?;
        Ok(())
    }

    /// Persists a stale-branch / eclipse warning for UI display.
    pub fn record_eclipse_warning(
        &mut self,
        workspace: Id,
        warning_kind: &str,
        detail: &str,
        recorded_at: u64,
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "INSERT INTO federation_warnings (workspace, warning_kind, detail, recorded_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (workspace, warning_kind) DO UPDATE
               SET detail = excluded.detail, recorded_at = excluded.recorded_at",
            params![
                workspace.0.as_slice(),
                warning_kind,
                detail,
                recorded_at as i64
            ],
        )?;
        Ok(())
    }

    /// Lists active federation warnings for `workspace`.
    pub fn eclipse_warnings(&self, workspace: Id) -> Result<Vec<FederationWarning>, Error> {
        let mut stmt = self.store().connection().prepare(
            "SELECT warning_kind, detail, recorded_at FROM federation_warnings
             WHERE workspace = ?1 ORDER BY recorded_at DESC",
        )?;
        let rows = stmt
            .query_map(params![workspace.0.as_slice()], |row| {
                Ok(FederationWarning {
                    workspace,
                    warning_kind: row.get(0)?,
                    detail: row.get(1)?,
                    recorded_at: row.get::<_, i64>(2)? as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Lists active federation warnings across all workspaces, newest first.
    pub fn all_eclipse_warnings(&self) -> Result<Vec<FederationWarning>, Error> {
        let mut stmt = self.store().connection().prepare(
            "SELECT workspace, warning_kind, detail, recorded_at FROM federation_warnings
             ORDER BY recorded_at DESC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)? as u64,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut warnings = Vec::with_capacity(rows.len());
        for (ws_bytes, warning_kind, detail, recorded_at) in rows {
            if let Ok(arr) = <[u8; 16]>::try_from(ws_bytes.as_slice()) {
                warnings.push(FederationWarning {
                    workspace: Id(arr),
                    warning_kind,
                    detail,
                    recorded_at,
                });
            }
        }
        Ok(warnings)
    }

    /// Clears a federation warning after the workspace converges or the user
    /// dismisses it.
    pub fn clear_eclipse_warning(
        &mut self,
        workspace: Id,
        warning_kind: &str,
    ) -> Result<(), Error> {
        self.store_mut().connection().execute(
            "DELETE FROM federation_warnings WHERE workspace = ?1 AND warning_kind = ?2",
            params![workspace.0.as_slice(), warning_kind],
        )?;
        Ok(())
    }

    /// Checks whether `incoming_frontier` fails to causally include a locally
    /// accepted `RemoveMember` or `ReplaceWorkspaceKey(DeviceRevoked)` entry
    /// (A4 eclipse / stale-branch detection) and persists a warning if so.
    pub(crate) fn check_stale_branch_on_ingest(
        &mut self,
        workspace: Id,
        incoming_frontier: &AuthorizationRefV2,
        recorded_at: u64,
        changes: &mut crate::Changes,
    ) -> Result<(), Error> {
        let stale = self
            .workspace_mut(&workspace)
            .filter(|v| v.is_v2())
            .and_then(|v| v.is_stale_branch_change(incoming_frontier).ok())
            .unwrap_or(false);
        if stale {
            self.record_eclipse_warning(
                workspace,
                STALE_BRANCH_WARNING,
                "received changes from a branch that predates a member removal or device revocation",
                recorded_at,
            )?;
            changes.workspaces.insert(workspace);
        }
        Ok(())
    }

    /// Clears any persisted stale-branch warning once the workspace's
    /// authorization DAG converges to a single head and no longer requires key
    /// replacement.
    pub(crate) fn clear_stale_branch_if_converged(
        &mut self,
        workspace: Id,
        changes: &mut crate::Changes,
    ) -> Result<(), Error> {
        let converged = self.workspace(&workspace).is_some_and(|v| {
            v.is_v2() && v.dag().all_heads().len() == 1 && !v.current_state().needs_key_replacement
        });
        if converged {
            let deleted = self.store_mut().connection().execute(
                "DELETE FROM federation_warnings WHERE workspace = ?1 AND warning_kind = ?2",
                params![workspace.0.as_slice(), STALE_BRANCH_WARNING],
            )?;
            if deleted > 0 {
                changes.workspaces.insert(workspace);
            }
        }
        Ok(())
    }

    fn queue_account_submission(
        &mut self,
        account: Id,
        submission: &Submission,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.store_mut().transaction(|tx| -> Result<(), Error> {
            crate::outbox::queue(tx, Scope::Account(account), submission, created)?;
            Ok(())
        })
    }
}

pub(crate) type KeyPair = (Hash, Zeroizing<[u8; 32]>);
type RecoveredParentKey = (Hash, Zeroizing<[u8; 32]>, Option<u64>);

enum VerifiedKeyGraph {
    Quarantine(Vec<Hash>),
    Accept {
        v2_keys: Vec<KeyPair>,
        v1_keys: Vec<(u64, Zeroizing<[u8; 32]>)>,
    },
}

/// Verifies an entire transitive parent key graph in memory BEFORE storing any
/// key, propagating taint strictly backwards along `(child, parent)` edges so a
/// poisoned ancestor quarantines its descendants (including the root) without
/// ever over-quarantining clean sibling branches of a merge key.
fn verify_key_chain_graph<C>(
    root_id: Hash,
    root_key: Zeroizing<[u8; 32]>,
    root_context: C,
    is_poisoned: impl Fn(&Hash) -> Result<bool, Error>,
    verify_chains: impl Fn(&C, &[u8; 32]) -> Result<Vec<RecoveredParentKey>, ()>,
    lookup_parent_context: impl Fn(Hash) -> Option<C>,
) -> Result<VerifiedKeyGraph, Error> {
    let mut nodes: Vec<KeyPair> = vec![(root_id, root_key)];
    let mut node_index: std::collections::BTreeMap<Hash, usize> =
        std::collections::BTreeMap::from([(root_id, 0)]);
    let mut locally_bad: Vec<bool> = vec![false];
    let mut edges: Vec<(usize, usize)> = Vec::new();
    let mut v1_keys: Vec<(u64, Zeroizing<[u8; 32]>)> = Vec::new();
    let mut queue: std::collections::VecDeque<(usize, C)> =
        std::collections::VecDeque::from([(0, root_context)]);

    while let Some((cur_idx, cur_ctx)) = queue.pop_front() {
        let (cur_id, cur_key) = (nodes[cur_idx].0, nodes[cur_idx].1.clone());
        let already_poisoned = is_poisoned(&cur_id)?;
        let parents_result = if already_poisoned {
            Err(())
        } else {
            verify_chains(&cur_ctx, &cur_key)
        };
        match evaluate_chain_node(already_poisoned, parents_result.is_ok()) {
            ChainStepOutcome::QuarantineDescendants
            | ChainStepOutcome::QuarantineCurrentAndDescendants => {
                locally_bad[cur_idx] = true;
            }
            ChainStepOutcome::Continue => {
                let parents = parents_result.expect("verified when continuing");
                for (parent_id, parent_key, legacy_ver) in parents {
                    if let Some(ver) = legacy_ver {
                        v1_keys.push((ver, parent_key));
                    } else {
                        let parent_idx = match node_index.get(&parent_id) {
                            Some(&idx) => idx,
                            None => {
                                let idx = nodes.len();
                                nodes.push((parent_id, parent_key));
                                locally_bad.push(false);
                                node_index.insert(parent_id, idx);
                                if let Some(parent_ctx) = lookup_parent_context(parent_id) {
                                    queue.push_back((idx, parent_ctx));
                                } else if is_poisoned(&parent_id)? {
                                    locally_bad[idx] = true;
                                }
                                idx
                            }
                        };
                        edges.push((cur_idx, parent_idx));
                    }
                }
            }
        }
    }

    let tainted = compute_tainted_nodes(&locally_bad, &edges);
    if finalize_key_chain(tainted[0]) == ChainFinalDecision::QuarantineAll {
        let quarantined = nodes
            .iter()
            .enumerate()
            .filter_map(|(idx, (id, _))| tainted[idx].then_some(*id))
            .collect();
        Ok(VerifiedKeyGraph::Quarantine(quarantined))
    } else {
        Ok(VerifiedKeyGraph::Accept {
            v2_keys: nodes,
            v1_keys,
        })
    }
}

/// Derives the sender-counter base name for v2 workspace metadata.
pub(crate) fn metadata_base(workspace: Id, key_id: Hash) -> Vec<u8> {
    let mut base = b"workspace-metadata-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&key_id.0);
    base
}

pub(crate) fn key_chain_base(workspace: Id, key_id: Hash) -> Vec<u8> {
    let mut base = b"key-chain-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&key_id.0);
    base
}

pub(crate) fn resource_wrap_base(workspace: Id, wk_id: Hash) -> Vec<u8> {
    let mut base = b"resource-key-wrap-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&wk_id.0);
    base
}

pub(crate) fn link_wrap_base(workspace: Id, link: Id) -> Vec<u8> {
    let mut base = b"link-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&link.0);
    base
}

pub(crate) fn resource_chain_base(workspace: Id, resource: Id, rk_id: Hash) -> Vec<u8> {
    let mut base = b"resource-key-chain-v2:".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&resource.0);
    base.extend_from_slice(&rk_id.0);
    base
}

pub(crate) fn random_key() -> Result<Zeroizing<[u8; 32]>, Error> {
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::fill(key.as_mut()).map_err(|_| Error::Internal("random"))?;
    Ok(key)
}

pub(crate) fn random_salt() -> Result<[u8; 16], Error> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| Error::Internal("random"))?;
    Ok(salt)
}

impl Engine {
    /// Decrypts either legacy v1 or v2 resolved workspace metadata.
    pub(crate) fn decrypt_resolved_metadata(
        &self,
        workspace: Id,
        metadata: &ResolvedMetadata,
    ) -> Result<Vec<u8>, Error> {
        match metadata {
            ResolvedMetadata::V1(m) => self.decrypt_legacy_workspace_metadata(workspace, m),
            ResolvedMetadata::V2(m) => self.decrypt_workspace_metadata(workspace, m),
        }
    }

    /// Decrypts v2 workspace metadata using its content-addressed `workspace_key_id`.
    pub(crate) fn decrypt_workspace_metadata(
        &self,
        workspace: Id,
        metadata: &EncryptedMetadataV2,
    ) -> Result<Vec<u8>, Error> {
        let key = self
            .load_workspace_key(workspace, metadata.workspace_key_id)?
            .ok_or(Error::NoWorkspace)?;
        let ctx = WorkspaceKeyContextId {
            workspace,
            workspace_key_id: metadata.workspace_key_id,
        };
        let meta_key = workspace_metadata_key_v2(key.as_slice(), &ctx)?;
        Ok(decrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &ctx,
            &metadata.ciphertext,
        )?
        .to_vec())
    }

    /// Encrypts workspace metadata under a v2 workspace key.
    pub(crate) fn seal_workspace_metadata(
        transaction: &Connection,
        workspace: Id,
        key_id: Hash,
        workspace_key: &[u8; 32],
        certificate: &Hash,
        plaintext: &[u8],
    ) -> Result<EncryptedMetadataV2, Error> {
        let ctx = WorkspaceKeyContextId {
            workspace,
            workspace_key_id: key_id,
        };
        let meta_key = workspace_metadata_key_v2(workspace_key, &ctx)?;
        let generation = counters::reserve(
            transaction,
            &metadata_base(workspace, key_id),
            aead::WORKSPACE_METADATA_V2.as_str(),
            1,
        )?;
        let ciphertext = encrypt_v2(
            meta_key.as_slice(),
            aead::WORKSPACE_METADATA_V2,
            &ctx,
            plaintext,
            certificate,
            generation,
        )?;
        Ok(EncryptedMetadataV2 {
            workspace_key_id: key_id,
            ciphertext,
        })
    }

    /// Returns this device's v2 signer anchored to the workspace's current DAG
    /// heads (or a pending local creation/upgrade entry in the outbox).
    pub(crate) fn content_signer(
        &self,
        workspace: Id,
    ) -> Result<(crate::account::DeviceKeys, SignerV2), Error> {
        let (keys, certificate, _account, log) = self.identity()?;
        let authorization = if let Some(pending_head) = self.pending_auth_head(workspace)? {
            AuthorizationRefV2 {
                heads: vec![pending_head],
            }
        } else if let Some(view) = self.workspace(&workspace) {
            view.dag().current_heads()
        } else {
            return Err(Error::NoWorkspace);
        };
        let signer = SignerV2 {
            authorization,
            account_sequence: log.sequence(),
            certificate,
        };
        Ok((keys, signer))
    }

    /// Looks for a locally queued v2 creation or upgrade entry in the outbox so
    /// immediate follow-up writes before sync reference its hash and key.
    pub(crate) fn pending_auth_head(&self, workspace: Id) -> Result<Option<Hash>, Error> {
        let mut latest = None;
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse() {
                    latest = Some(authorization_entry_hash_v2(&entry));
                }
            }
        }
        Ok(latest)
    }

    /// Returns the active v2 `(key_id, key)` for `workspace`, checking locally
    /// queued v2 creation/upgrade entries first if not yet confirmed by server.
    pub(crate) fn active_workspace_key(&self, workspace: Id) -> Result<Option<KeyPair>, Error> {
        // Prefer a locally queued v2 workspace key (creation or upgrade in outbox).
        let mut queued_key_id = None;
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse() {
                    match &entry.tbs.operation {
                        OperationV2::CreateWorkspace(c) => queued_key_id = Some(c.key_id),
                        OperationV2::ReplaceWorkspaceKey(r) => queued_key_id = Some(r.key_id),
                        _ => {}
                    }
                }
            }
        }
        if let Some(key_id) = queued_key_id
            && let Some(key) = self.load_workspace_key(workspace, key_id)?
        {
            return Ok(Some((key_id, key)));
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        if !view.is_v2() {
            return Ok(None);
        }
        for &key_id in &view.current_state().active_workspace_keys {
            let is_legacy = view
                .current_state()
                .workspace_keys
                .get(&key_id)
                .is_none_or(|meta| meta.is_legacy_v1);
            let is_poisoned = self.is_workspace_key_poisoned(workspace, key_id)?;
            if can_use_workspace_key_v2(is_poisoned, is_legacy)
                && let Some(key) = self.load_workspace_key(workspace, key_id)?
            {
                return Ok(Some((key_id, key)));
            }
        }
        Ok(None)
    }

    /// Opens an incoming `WorkspaceKeyDeliveryV2`, verifies ALL `ChainedKey`
    /// entries on the defining `ReplaceWorkspaceKeyV2` (quarantining the key
    /// as poisoned on ANY mismatch), stores valid keys and recovers parent keys
    /// (including legacy v1 epoch keys on `ProtocolUpgrade`).
    pub(crate) fn receive_workspace_key(
        &mut self,
        workspace: Id,
        delivery: &WorkspaceKeyDeliveryV2,
    ) -> Result<bool, Error> {
        let Some(account) = crate::account::account_id(self.store())? else {
            return Ok(false);
        };
        let context = delivery.tbs.context;
        if context.recipient_account != account {
            return Ok(false);
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        let Some(wk_meta) = view
            .current_state()
            .workspace_keys
            .get(&context.workspace_key_id)
            .cloned()
        else {
            return Ok(false);
        };
        let Some(node) = view.dag().node(&wk_meta.entry_hash).cloned() else {
            return Ok(false);
        };
        let Some(sender_pk) = view.signer_public_key_v2(&delivery.tbs.signer) else {
            return Ok(false);
        };
        let connection = self.store().connection();
        let (Some(generation), Some(seed)) = (
            secrets::get_u32(connection, secrets::name::ENCRYPTION_GENERATION)?,
            secrets::get(connection, secrets::name::ENCRYPTION_SEED)?,
        ) else {
            return Ok(false);
        };
        if generation != context.encryption_generation {
            return Ok(false);
        }
        let decaps = kem::DecapsulationKey::from_seed(
            refmd_protocol::suite::KemSuite::MlKem1024HkdfSha384Aes256Gcm,
            &seed,
        )?;
        let key_id_ctx = WorkspaceKeyIdContext {
            workspace,
            auth_parents: node.auth_parents.clone(),
            key_parents: wk_meta.key_parents.clone(),
            author_certificate: node.author_certificate,
        };
        let Ok(wk_sym) =
            open_workspace_key_v2(delivery, &context, &key_id_ctx, &sender_pk, &decaps)
        else {
            return Ok(false);
        };
        let mut wk_bytes = Zeroizing::new([0u8; 32]);
        wk_bytes.copy_from_slice(wk_sym.as_slice());

        let verified = verify_key_chain_graph(
            context.workspace_key_id,
            wk_bytes,
            context.workspace_key_id,
            |cur_id| self.is_workspace_key_poisoned(workspace, *cur_id),
            |cur_id, cur_key| self.verify_workspace_key_chains(workspace, *cur_id, cur_key),
            Some,
        )?;
        match verified {
            VerifiedKeyGraph::Quarantine(tainted_ids) => {
                for id in tainted_ids {
                    self.mark_workspace_key_poisoned(workspace, id)?;
                }
                Ok(false)
            }
            VerifiedKeyGraph::Accept {
                v2_keys,
                v1_keys: verified_v1,
            } => {
                let already_had = self
                    .load_workspace_key(workspace, context.workspace_key_id)?
                    .is_some();
                for (parent_id, parent_key) in v2_keys {
                    self.store_workspace_key(workspace, parent_id, &parent_key)?;
                }
                for (epoch, parent_key) in verified_v1 {
                    self.store().connection().execute(
                    "INSERT OR IGNORE INTO workspace_keys (workspace, epoch, key) VALUES (?1, ?2, ?3)",
                    params![workspace.0.to_vec(), epoch as i64, parent_key.as_slice()],
                )?;
                    let _ = self.recover_earlier_epochs(workspace, epoch, &parent_key);
                }
                Ok(!already_had)
            }
        }
    }

    pub(super) fn is_workspace_key_poisoned(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<bool, Error> {
        let poisoned: Option<i64> =
            rusqlite::OptionalExtension::optional(self.store().connection().query_row(
                "SELECT poisoned FROM workspace_keys_v2 WHERE workspace = ?1 AND key_id = ?2",
                params![workspace.0.as_slice(), key_id.0.as_slice()],
                |row| row.get(0),
            ))?;
        Ok(poisoned == Some(1))
    }

    fn is_resource_key_poisoned(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<bool, Error> {
        let poisoned: Option<i64> =
            rusqlite::OptionalExtension::optional(self.store().connection().query_row(
                "SELECT poisoned FROM resource_keys_v2
             WHERE workspace = ?1 AND resource = ?2 AND key_id = ?3",
                params![
                    workspace.0.as_slice(),
                    resource.0.as_slice(),
                    key_id.0.as_slice()
                ],
                |row| row.get(0),
            ))?;
        Ok(poisoned == Some(1))
    }

    /// Verifies every `ChainedKey` on the `AuthorizationEntryV2::ReplaceWorkspaceKey`
    /// that defined `key_id`. Returns `Err(())` if ANY chained key fails decryption
    /// or mismatches its committed parent `key_id` (triggering quarantine).
    fn verify_workspace_key_chains(
        &self,
        workspace: Id,
        key_id: Hash,
        key: &[u8; 32],
    ) -> Result<Vec<RecoveredParentKey>, ()> {
        let Some(view) = self.workspace(&workspace) else {
            return Err(());
        };
        let expects_parents = view
            .current_state()
            .workspace_keys
            .get(&key_id)
            .is_some_and(|wk| !wk.key_parents.is_empty());
        let Some(entry) = self.find_stored_auth_entry_for_key(workspace, key_id) else {
            return if expects_parents {
                Err(())
            } else {
                Ok(Vec::new())
            };
        };
        let OperationV2::ReplaceWorkspaceKey(op) = &entry.tbs.operation else {
            return Ok(Vec::new());
        };
        let mut recovered = Vec::new();
        for chained in &op.previous_keys {
            if chained.ciphertext.sender_certificate != entry.tbs.author_certificate {
                return Err(());
            }
            let chain_ctx = WorkspaceKeyChainContextV2 {
                workspace,
                new_key_id: key_id,
                parent_key_id: chained.key_id,
            };
            let parent_sym = unchain_workspace_key_v2(key, &chain_ctx, chained).map_err(|_| ())?;
            let mut parent_bytes = Zeroizing::new([0u8; 32]);
            parent_bytes.copy_from_slice(parent_sym.as_slice());

            let parent_meta = view
                .current_state()
                .workspace_keys
                .get(&chained.key_id)
                .ok_or(())?;
            if parent_meta.is_legacy_v1 {
                // Verify against the frozen legacy v1 epoch key_check!
                let legacy_epoch = view
                    .frozen_legacy_v1()
                    .and_then(|legacy| {
                        (0..=legacy.log().current().epoch()).find(|&ep| {
                            legacy.log().current().epoch_key_check(ep) == Some(&chained.key_id)
                        })
                    })
                    .ok_or(())?;
                let expected = workspace_key_check(
                    &WorkspaceEpoch {
                        workspace,
                        epoch: legacy_epoch,
                    },
                    &parent_bytes,
                );
                if expected != chained.key_id {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, Some(legacy_epoch)));
            } else {
                let parent_node = view.dag().node(&parent_meta.entry_hash).ok_or(())?;
                let parent_ctx = WorkspaceKeyIdContext {
                    workspace,
                    auth_parents: parent_node.auth_parents.clone(),
                    key_parents: parent_meta.key_parents.clone(),
                    author_certificate: parent_node.author_certificate,
                };
                if workspace_key_id(&parent_ctx, &parent_bytes) != chained.key_id {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, None));
            }
        }
        Ok(recovered)
    }

    fn find_stored_auth_entry_for_key(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Option<AuthorizationEntryV2> {
        let mut stmt = self
            .store()
            .connection()
            .prepare(
                "SELECT object FROM objects
             WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 AND status = 1",
            )
            .ok()?;
        let rows = stmt
            .query_map(
                params![
                    workspace.0.to_vec(),
                    ObjectType::AuthorizationEntryV2.value() as i64
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .ok()?;
        for row in rows.flatten() {
            if let Ok(AnyObject::AuthorizationEntryV2(entry)) =
                decode::<Object>(&row).and_then(|o| o.parse())
                && matches!(
                    &entry.tbs.operation,
                    OperationV2::ReplaceWorkspaceKey(r) if r.key_id == key_id
                )
            {
                return Some(entry);
            }
        }
        None
    }

    /// Unwraps v2 resource keys from an admitted `ResourceKeysV2` batch,
    /// verifying all `ChainedKey` parents and quarantining any poisoned key.
    pub(crate) fn receive_resource_keys(
        &mut self,
        workspace: Id,
        batch: &ResourceKeysV2,
    ) -> Result<Vec<Id>, Error> {
        let wk_id = batch.batch.tbs.workspace_key_id;
        let Some(wk) = self.load_workspace_key(workspace, wk_id)? else {
            return Ok(Vec::new());
        };
        let author_cert = batch.batch.tbs.signer.certificate;
        let mut resources = Vec::new();
        for item in &batch.items {
            let Ok(rk_sym) = item.unwrap_key(workspace, wk_id, &wk, &author_cert) else {
                // Corrupt ciphertext or commitment mismatch under a valid wk:
                // quarantine so the unreadable key cannot shadow honest parents.
                self.mark_resource_key_poisoned(workspace, item.resource, item.key_id)?;
                if let Some(view) = self.workspace_mut(&workspace) {
                    view.mark_resource_key_poisoned(&item.resource, item.key_id);
                }
                continue;
            };
            let mut rk_bytes = Zeroizing::new([0u8; 32]);
            rk_bytes.copy_from_slice(rk_sym.as_slice());

            let verified = verify_key_chain_graph(
                item.key_id,
                rk_bytes,
                (item.clone(), author_cert),
                |cur_id| self.is_resource_key_poisoned(workspace, item.resource, *cur_id),
                |(cur_item, cur_author), cur_key| {
                    self.verify_resource_key_chains(workspace, cur_item, cur_author, cur_key)
                },
                |parent_id| self.find_stored_resource_key_item(workspace, item.resource, parent_id),
            )?;
            match verified {
                VerifiedKeyGraph::Quarantine(tainted_ids) => {
                    for id in tainted_ids {
                        self.mark_resource_key_poisoned(workspace, item.resource, id)?;
                        if let Some(view) = self.workspace_mut(&workspace) {
                            view.mark_resource_key_poisoned(&item.resource, id);
                        }
                    }
                    continue;
                }
                VerifiedKeyGraph::Accept {
                    v2_keys,
                    v1_keys: verified_v1,
                } => {
                    for (parent_id, parent_key) in v2_keys {
                        self.store_resource_key(workspace, item.resource, parent_id, &parent_key)?;
                    }
                    for (ver, parent_key) in verified_v1 {
                        document::store_resource_key(
                            self.store().connection(),
                            workspace,
                            item.resource,
                            ver,
                            &parent_key,
                        )?;
                    }
                    resources.push(item.resource);
                }
            }
        }
        Ok(resources)
    }

    fn find_stored_resource_key_item(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Option<(ResourceKeyItemV2, Hash)> {
        let mut stmt = self
            .store()
            .connection()
            .prepare(
                "SELECT object FROM objects
             WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 AND status = 1",
            )
            .ok()?;
        let rows = stmt
            .query_map(
                params![
                    workspace.0.to_vec(),
                    ObjectType::ResourceKeysV2.value() as i64
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .ok()?;
        for row in rows.flatten() {
            if let Ok(AnyObject::ResourceKeysV2(batch)) =
                decode::<Object>(&row).and_then(|o| o.parse())
                && let Some(found) = batch
                    .items
                    .into_iter()
                    .find(|i| i.resource == resource && i.key_id == key_id)
            {
                return Some((found, batch.batch.tbs.signer.certificate));
            }
        }
        None
    }

    fn verify_resource_key_chains(
        &self,
        workspace: Id,
        item: &ResourceKeyItemV2,
        author_cert: &Hash,
        key: &[u8; 32],
    ) -> Result<Vec<RecoveredParentKey>, ()> {
        let Some(view) = self.workspace(&workspace) else {
            return Err(());
        };
        let mut recovered = Vec::new();
        for chained in &item.previous_keys {
            if chained.ciphertext.sender_certificate != *author_cert {
                return Err(());
            }
            let ctx = ResourceKeyChainContextV2 {
                workspace,
                resource: item.resource,
                new_key_id: item.key_id,
                parent_key_id: chained.key_id,
            };
            let parent_sym = unchain_resource_key_v2(key, &ctx, chained).map_err(|_| ())?;
            let mut parent_bytes = Zeroizing::new([0u8; 32]);
            parent_bytes.copy_from_slice(parent_sym.as_slice());

            if let Some(res_dag) = view.resource_keys_v2(&item.resource)
                && let Some(parent_node) = res_dag.node(&chained.key_id)
                && !parent_node.is_legacy_v1
            {
                let parent_ctx = ResourceKeyIdContext {
                    workspace,
                    resource: item.resource,
                    workspace_key_id: parent_node.workspace_key_id,
                    key_parents: parent_node.key_parents.clone(),
                    author_certificate: parent_node.author_certificate,
                };
                if refmd_protocol::federation::resource_key_id(&parent_ctx, &parent_bytes)
                    != chained.key_id
                {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, None));
            } else if let Some((ver, check)) = view
                .latest_legacy_resource_key_check(&item.resource)
                .filter(|(_, c)| *c == chained.key_id)
            {
                let expected = resource_key_check(
                    &ResourceVersion {
                        workspace,
                        resource: item.resource,
                        version: ver,
                    },
                    &parent_bytes,
                );
                if expected != check {
                    return Err(());
                }
                recovered.push((chained.key_id, parent_bytes, Some(ver)));
            } else {
                return Err(());
            }
        }
        Ok(recovered)
    }

    /// High-availability key distribution for v2 workspaces: if any active
    /// member lacks a `WorkspaceKeyDeliveryV2` for the current active key and
    /// this full device holds the key, queues deliveries for them.
    pub fn deliver_missing_workspace_keys(
        &mut self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<usize, Error> {
        if !self.is_full_device()? {
            return Ok(0);
        }
        let Some((wk_id, wk)) = self.active_workspace_key(workspace)? else {
            return Ok(0);
        };
        let Some(view) = self.workspace(&workspace) else {
            return Ok(0);
        };
        if !view.is_v2() || view.current_state().deleted {
            return Ok(0);
        }
        // Scan already-accepted deliveries for `wk_id` to find who already has it.
        let mut delivered: BTreeSet<(Id, u32)> = BTreeSet::new();
        {
            let mut stmt = self.store().connection().prepare(
                "SELECT object FROM objects
             WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 AND status = ?3",
            )?;
            let rows = stmt.query_map(
                params![
                    workspace.0.to_vec(),
                    ObjectType::WorkspaceKeyDeliveryV2.value() as i64,
                    Status::Accepted as i64
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows.flatten() {
                if let Ok(AnyObject::WorkspaceKeyDeliveryV2(d)) =
                    decode::<Object>(&row).and_then(|o| o.parse())
                    && d.tbs.context.workspace_key_id == wk_id
                {
                    delivered.insert((
                        d.tbs.context.recipient_account,
                        d.tbs.context.encryption_generation,
                    ));
                }
            }
        }
        // Also deduplicate against pending deliveries already queued in outbox.
        for queued in outbox::pending(self.store().connection(), Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                if let Ok(AnyObject::WorkspaceKeyDeliveryV2(d)) = object.parse()
                    && d.tbs.context.workspace_key_id == wk_id
                {
                    delivered.insert((
                        d.tbs.context.recipient_account,
                        d.tbs.context.encryption_generation,
                    ));
                }
            }
        }

        let mut missing = Vec::new();
        for &member_id in view.current_state().members.keys() {
            if let Some(member_log) = view
                .directory()
                .accounts
                .get(&member_id)
                .or_else(|| self.account_log(&member_id))
                && let Some(enc) = member_log.usable_encryption_key()
                && !delivered.contains(&(member_id, enc.generation))
            {
                missing.push((member_id, enc.clone()));
            }
        }
        if missing.is_empty() {
            return Ok(0);
        }

        let (device, signer) = self.content_signer(workspace)?;
        let mut objects = Vec::with_capacity(missing.len());
        for (member_id, enc) in &missing {
            let delivery = deliver_workspace_key_v2(
                WorkspaceKeyContextV2 {
                    workspace,
                    workspace_key_id: wk_id,
                    recipient_account: *member_id,
                    encryption_generation: enc.generation,
                },
                &wk,
                &enc.key,
                signer.clone(),
                &device.signing,
            )?;
            objects.push(AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object());
        }
        let count = objects.len();
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        Ok(count)
    }
}

#[cfg(test)]
#[path = "federation_tests.rs"]
mod scenario_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{DatabaseKey, Store};

    #[test]
    fn invite_target_disambiguates_handles_emails_and_protocol_ids() {
        assert!(matches!(
            InviteTarget::parse("@alice:refmd.io"),
            Some(InviteTarget::FederatedHandle(h)) if h.localpart == "alice" && h.server_name == "refmd.io"
        ));
        assert!(matches!(
            InviteTarget::parse("alice@example.com"),
            Some(InviteTarget::Email(e)) if e == "alice@example.com"
        ));
        // Protocol ID `@<22-char-base64url>` without `:` is NOT a federated handle.
        assert!(InviteTarget::parse("@AAAAAAAAAAAAAAAAAAAAAA").is_none());
        assert!(InviteTarget::parse("not-an-email").is_none());
        assert!(InviteTarget::parse("a@b@c").is_none());
        assert!(InviteTarget::parse("alice@").is_none());
        assert!(InviteTarget::parse("@").is_none());
    }

    #[test]
    fn v2_key_quarantine_and_eclipse_warnings_round_trip() {
        let store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
        let mut engine = Engine::open(store).unwrap();
        let ws = Id::random().unwrap();
        let res = Id::random().unwrap();
        let wk_id = Hash([0x11; 48]);
        let rk_id = Hash([0x22; 48]);
        let key = [0xaa; 32];

        engine.store_workspace_key(ws, wk_id, &key).unwrap();
        assert_eq!(*engine.load_workspace_key(ws, wk_id).unwrap().unwrap(), key);
        engine.mark_workspace_key_poisoned(ws, wk_id).unwrap();
        assert!(engine.load_workspace_key(ws, wk_id).unwrap().is_none());
        // Poisoning before storing must block subsequent insertion.
        let wk_id_pre = Hash([0x33; 48]);
        engine.mark_workspace_key_poisoned(ws, wk_id_pre).unwrap();
        engine.store_workspace_key(ws, wk_id_pre, &key).unwrap();
        assert!(engine.load_workspace_key(ws, wk_id_pre).unwrap().is_none());

        engine.store_resource_key(ws, res, rk_id, &key).unwrap();
        assert_eq!(
            *engine.load_resource_key(ws, res, rk_id).unwrap().unwrap(),
            key
        );
        engine.mark_resource_key_poisoned(ws, res, rk_id).unwrap();
        assert!(engine.load_resource_key(ws, res, rk_id).unwrap().is_none());

        engine
            .record_eclipse_warning(
                ws,
                "stale_branch",
                "Peer editing with pre-revocation key",
                1234,
            )
            .unwrap();
        let warnings = engine.eclipse_warnings(ws).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].warning_kind, "stale_branch");
        engine.clear_eclipse_warning(ws, "stale_branch").unwrap();
        assert!(engine.eclipse_warnings(ws).unwrap().is_empty());
    }

    #[test]
    fn v2_trash_restore_and_purge_emit_and_propagate_persistent_events() {
        use crate::document::KIND_MARKDOWN;
        use crate::testing::LocalServer;

        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let mut bob =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();

        let _ = alice.create_account(1).unwrap();
        let _ = bob.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let bob_acct = bob.account().unwrap().unwrap();
        for rec in server.account_records(bob_acct) {
            alice.add_account_record(bob_acct, &rec).unwrap();
        }
        let alice_acct = alice.account().unwrap().unwrap();
        for rec in server.account_records(alice_acct) {
            bob.add_account_record(alice_acct, &rec).unwrap();
        }

        let ws = alice.create_workspace("Fed Trash", 2).unwrap();
        server.sync(&mut alice).unwrap();
        alice
            .add_member_by_address(ws, bob_acct, "bob@example.com", Id::OWNER_ROLE, 3)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let doc = alice
            .create_document(ws, KIND_MARKDOWN, "Notes", None, 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        assert!(
            bob.all_documents(ws)
                .unwrap()
                .iter()
                .any(|d| d.resource == doc)
        );

        // Trash emits a persistent ResourceTrashEvent(Trash) that syncs to Bob.
        alice.trash_document(ws, doc, 5).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        assert!(
            !bob.workspace(&ws)
                .unwrap()
                .trash_event_heads(&doc)
                .is_empty()
        );
        assert!(
            bob.trashed_documents(ws)
                .unwrap()
                .iter()
                .any(|d| d.resource == doc)
        );

        // Restore chains onto the Trash event's causal head.
        let trash_heads = alice.workspace(&ws).unwrap().trash_event_heads(&doc);
        alice.restore_document(ws, doc, 6).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        let restore_heads = bob.workspace(&ws).unwrap().trash_event_heads(&doc);
        assert_ne!(restore_heads, trash_heads);
        assert!(bob.trashed_documents(ws).unwrap().is_empty());

        // Trash again and purge: ResourcePurgeTombstone propagates to Bob and
        // immediately forgets the purged document locally.
        alice.trash_document(ws, doc, 7).unwrap();
        server.sync(&mut alice).unwrap();
        alice.purge_document(ws, doc).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        assert!(bob.workspace(&ws).unwrap().is_resource_purged(&doc));
        assert!(
            !bob.all_documents(ws)
                .unwrap()
                .iter()
                .any(|d| d.resource == doc),
            "Bob must forget the document upon ingesting ResourcePurgeTombstone"
        );
    }

    #[test]
    fn v2_stale_branch_change_records_and_clears_eclipse_warning() {
        use crate::document::KIND_MARKDOWN;
        use crate::members::Intent;
        use crate::testing::LocalServer;

        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let mut bob =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let mut carol =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();

        let _ = alice.create_account(1).unwrap();
        let _ = bob.create_account(1).unwrap();
        let _ = carol.create_account(1).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut carol).unwrap();

        let alice_acct = alice.account().unwrap().unwrap();
        let bob_acct = bob.account().unwrap().unwrap();
        let carol_acct = carol.account().unwrap().unwrap();
        for acct in [alice_acct, bob_acct, carol_acct] {
            for rec in server.account_records(acct) {
                alice.add_account_record(acct, &rec).unwrap();
                bob.add_account_record(acct, &rec).unwrap();
                carol.add_account_record(acct, &rec).unwrap();
            }
        }

        let ws = alice.create_workspace("Eclipse Test", 2).unwrap();
        server.sync(&mut alice).unwrap();
        alice
            .add_member_by_address(ws, bob_acct, "bob@example.com", Id::OWNER_ROLE, 3)
            .unwrap();
        server.sync(&mut alice).unwrap();
        alice
            .add_member_by_address(ws, carol_acct, "carol@example.com", Id::OWNER_ROLE, 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        let doc = alice
            .create_document(ws, KIND_MARKDOWN, "Doc", None, 5)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut carol).unwrap();

        // Carol edits offline BEFORE learning Bob was removed (stale branch).
        carol
            .edit_document(ws, doc, 6, |d| {
                d.replace_body("offline edit")?;
                Ok(())
            })
            .unwrap();

        // Alice removes Bob (and auto-rotates keys) and syncs with the server.
        alice
            .change_members(ws, Intent::RemoveMember { account: bob_acct }, 7)
            .unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.eclipse_warnings(ws).unwrap().is_empty());

        // Now Carol reconnects and submits her stale-branch UpdateBatchV2; Alice ingests it.
        server.sync(&mut carol).unwrap();
        server.sync(&mut alice).unwrap();

        let warnings = alice.eclipse_warnings(ws).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].warning_kind, STALE_BRANCH_WARNING);
        assert_eq!(alice.all_eclipse_warnings().unwrap().len(), 1);

        // Once a new DAG entry converges on the single head (and keys are clean),
        // the stale-branch warning clears automatically.
        let mut settings = alice.workspace_settings(ws).unwrap();
        settings.name = "Eclipse Converged".to_owned();
        alice.change_workspace_settings(ws, &settings, 10).unwrap();
        server.sync(&mut alice).unwrap();
        assert!(alice.eclipse_warnings(ws).unwrap().is_empty());
    }
}
