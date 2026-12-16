//! Engine support for decentralized E2EE federation:
//! - Signed `HomeServerRecord` emission on opt-in handle setup
//! - Stage-1 `FederatedInvite` creation and Stage-2 `AcceptInvite` entry signing
//! - Content-addressed v2 key storage (`workspace_keys_v2`, `resource_keys_v2`)
//!   with poisoned-key quarantine
//! - Persistent `ResourceTrashEvent` and `ResourcePurgeTombstone` creation
//! - Stale-branch / eclipse warning persistence (`federation_warnings`)

use refmd_protocol::account::{AccountLog, AccountRecordBody, HomeServerRecord};
use refmd_protocol::federation::{
    AcceptInvite, AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2,
    FederatedHandle, FederatedInvite, FederatedInviteContent, InviteAcceptanceContent, OperationV2,
    ResourcePurgeTombstone, ResourcePurgeTombstoneContent, ResourceTrashEvent,
    ResourceTrashEventContent, SignerV2, TrashAction, federated_invite_hash, is_valid_server_name,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::{hpke as hpke_label, signature as sig_label};
use refmd_protocol::wire::ops::{open, seal, signed};
use refmd_protocol::wire::{Hash, Id, Timestamp};
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use crate::account::device_keys;
use crate::secrets::{self, name};
use crate::{Engine, Error, Scope};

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
    pub fn workspace_auth_ref_v2(&self, workspace: Id) -> Result<AuthorizationRefV2, Error> {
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
    pub fn store_workspace_key_v2(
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
    pub fn load_workspace_key_v2(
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
    /// preventing any subsequent `store_workspace_key_v2` call from un-poisoning it.
    pub fn mark_workspace_key_v2_poisoned(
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
    pub fn store_resource_key_v2(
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
    pub fn load_resource_key_v2(
        &self,
        workspace: Id,
        resource: Id,
        key_id: Hash,
    ) -> Result<Option<Zeroizing<[u8; 32]>>, Error> {
        load_resource_key_v2_in(self.store().connection(), workspace, resource, key_id)
    }
}

/// Loads a non-poisoned v2 resource key from a SQLite connection (shared by
/// member and guest engines).
pub(crate) fn load_resource_key_v2_in(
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
pub(crate) fn store_resource_key_v2_in(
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
    pub fn mark_resource_key_v2_poisoned(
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

        engine.store_workspace_key_v2(ws, wk_id, &key).unwrap();
        assert_eq!(
            *engine.load_workspace_key_v2(ws, wk_id).unwrap().unwrap(),
            key
        );
        engine.mark_workspace_key_v2_poisoned(ws, wk_id).unwrap();
        assert!(engine.load_workspace_key_v2(ws, wk_id).unwrap().is_none());
        // Poisoning before storing must block subsequent insertion.
        let wk_id_pre = Hash([0x33; 48]);
        engine
            .mark_workspace_key_v2_poisoned(ws, wk_id_pre)
            .unwrap();
        engine.store_workspace_key_v2(ws, wk_id_pre, &key).unwrap();
        assert!(
            engine
                .load_workspace_key_v2(ws, wk_id_pre)
                .unwrap()
                .is_none()
        );

        engine.store_resource_key_v2(ws, res, rk_id, &key).unwrap();
        assert_eq!(
            *engine
                .load_resource_key_v2(ws, res, rk_id)
                .unwrap()
                .unwrap(),
            key
        );
        engine
            .mark_resource_key_v2_poisoned(ws, res, rk_id)
            .unwrap();
        assert!(
            engine
                .load_resource_key_v2(ws, res, rk_id)
                .unwrap()
                .is_none()
        );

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

        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();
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

        alice.set_server_dag_v2(true).unwrap();
        bob.set_server_dag_v2(true).unwrap();
        carol.set_server_dag_v2(true).unwrap();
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
