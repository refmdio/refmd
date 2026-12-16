//! The audit log of a workspace (requirement F-ACCT-5; key hierarchy,
//! section 6.6).
//!
//! It combines what the server verifies — the authorization log's changes to
//! members, roles, share links, keys, and settings, and the devices added to
//! and removed from the members' account logs — with the encrypted entries
//! that clients write about their operations on resources. Only members
//! holding `view_audit` read the entries: they hold the seed of the workspace's
//! audit key pair, which a holder records in the authorization log and
//! delivers to the account encryption key of every holder.
//!
//! Audit entries are written by the client that acts and can be omitted, so
//! the log is not complete; an entry whose signer lacked the permission for its
//! operation is shown as not permitted.

use std::collections::{BTreeMap, BTreeSet};

use refmd_protocol::acceptance::{Context, Principal};
use refmd_protocol::account::{AccountRecord, AccountRecordBody};
use refmd_protocol::authorization::{
    AuthorizationEntry, AuthorizationEntryContent, KeyReplacementReason, Operation, Permission,
    SetAuditKey, WorkspaceState, authorization_entry_hash,
};
use refmd_protocol::content::{
    AuditContext, AuditEntry, AuditOperation, AuditRecord, open_audit_entry, seal_audit_entry,
};
use refmd_protocol::federation::{
    AuditContextV2, AuditEntryV2, AuditKeyContextV2, AuditKeyDeliveryV2, AuditKeyIdContext,
    AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2, FederatedWorkspaceView,
    KeyReplacementReasonV2, OperationV2, ResolvedWorkspaceState, SetAuditKeyV2, SignerV2,
    audit_key_id, authorization_entry_hash_v2, deliver_audit_key_v2, open_audit_entry_v2,
    open_audit_key_v2, seal_audit_entry_v2,
};
use refmd_protocol::keys::{AuditKeyContext, AuditKeyDelivery, deliver_audit_key, open_audit_key};
use refmd_protocol::suite::hash::sha384;
use refmd_protocol::suite::{KemSuite, kem};
use refmd_protocol::sync::{AnyObject, Object, Submission};
use refmd_protocol::wire::label::signature as label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{
    AuthorizationRef, Hash, Id, KemPublicKey, Signer, Timestamp, decode, encode,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::engine::Status;
use crate::secrets::{self, name};
use crate::{Engine, Error, Scope, outbox};

const AUTHORIZATION_ENTRY: u16 = refmd_protocol::sync::ObjectType::AuthorizationEntry.value();
const AUDIT_KEY_DELIVERY: u16 = refmd_protocol::sync::ObjectType::AuditKeyDelivery.value();
const AUDIT_ENTRY: u16 = refmd_protocol::sync::ObjectType::AuditEntry.value();
const AUTHORIZATION_ENTRY_V2: u16 = refmd_protocol::sync::ObjectType::AuthorizationEntryV2.value();
const AUDIT_KEY_DELIVERY_V2: u16 = refmd_protocol::sync::ObjectType::AuditKeyDeliveryV2.value();
const AUDIT_ENTRY_V2: u16 = refmd_protocol::sync::ObjectType::AuditEntryV2.value();
const SUITE: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;
/// Renames of a resource within this many milliseconds share one entry.
const RENAME_WINDOW: u64 = 5 * 60 * 1000;

/// What an item of the audit log describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditAction {
    /// An operation on a resource, reported by the client that performed it.
    Resource(AuditOperation),
    CreatedWorkspace,
    AddedMember {
        account: Id,
        role: Id,
    },
    ChangedMemberRole {
        account: Id,
        role: Id,
    },
    RemovedMember {
        account: Id,
    },
    DefinedRole {
        role: Id,
    },
    ChangedRole {
        role: Id,
    },
    DeletedRole {
        role: Id,
    },
    CreatedShareLink {
        link: Id,
    },
    ChangedShareLink {
        link: Id,
    },
    RevokedShareLink {
        link: Id,
    },
    ReplacedKeys {
        reason: KeyReplacementReason,
    },
    RecordedAuditKey {
        generation: u32,
    },
    ChangedSettings,
    DeletedWorkspace,
    /// A device was added to a member's account.
    AddedDevice,
    /// A device was removed from a member's account.
    RemovedDevice,
    /// A member's identity key was replaced.
    ReplacedIdentityKey,
}

/// Who performed an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditActor {
    Account(Id),
    /// A guest of a share link.
    Guest {
        link: Id,
    },
}

/// An item of the audit log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditItem {
    pub at: Timestamp,
    pub actor: AuditActor,
    pub action: AuditAction,
    /// The resource the action concerns, if any.
    pub resource: Option<Id>,
    /// The resource's title as this device knows or last knew it.
    pub title: Option<String>,
    /// Whether the server verified the item: it comes from the authorization
    /// log or an account log. Other items are reported by clients.
    pub verified: bool,
    /// For reported items: whether the signer held the operation's
    /// permission for the resource.
    pub permitted: bool,
}

/// The audit log of a workspace, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditLog {
    pub items: Vec<AuditItem>,
    /// Reported entries this device cannot open, for example those written
    /// under an audit key that was replaced before this account received it.
    pub unreadable: usize,
}

/// The name of the secret holding the seed of an audit key pair.
fn seed_name(workspace: Id, generation: u32) -> String {
    let hex: String = workspace
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("audit.{hex}.{generation}")
}

fn seed_name_v2(workspace: Id, key_id: Hash) -> String {
    let ws: String = workspace.0.iter().map(|b| format!("{b:02x}")).collect();
    let kid: String = key_id.0[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("audit_v2.{ws}.{kid}")
}

/// A short digest of an audit encapsulation key, to tell generations apart
/// when two holders record one at the same time.
fn key_digest(key: &KemPublicKey) -> Vec<u8> {
    sha384(&[&encode(key)])[..16].to_vec()
}

/// The accepted objects of a type in a workspace, in log order.
fn workspace_objects(
    connection: &Connection,
    workspace: Id,
    object_type: u16,
) -> Result<Vec<Object>, Error> {
    let mut statement = connection.prepare(
        "SELECT object FROM objects
         WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2 AND status = ?3
         ORDER BY position",
    )?;
    let rows = statement.query_map(
        params![workspace.0.to_vec(), object_type, Status::Accepted as i64],
        |row| row.get::<_, Vec<u8>>(0),
    )?;
    let mut objects = Vec::new();
    for row in rows {
        if let Ok(object) = decode::<Object>(&row?) {
            objects.push(object);
        }
    }
    Ok(objects)
}

/// The accounts holding `view_audit` in a state.
fn holders(state: &WorkspaceState) -> Vec<Id> {
    state
        .members()
        .keys()
        .filter(|account| {
            state
                .member_permissions(account)
                .is_some_and(|permissions| permissions.contains(Permission::ViewAudit))
        })
        .copied()
        .collect()
}

mod keys;
mod read;
#[cfg(test)]
mod tests;

impl Engine {
    /// Whether this device can read a workspace's audit log: it is a full
    /// device of a member holding `view_audit`.
    pub fn can_view_audit(&self, workspace: Id) -> bool {
        self.is_full_device().unwrap_or(false)
            && self
                .workspace(&workspace)
                .zip(self.account().ok().flatten())
                .and_then(|(view, account)| {
                    view.current_state()
                        .effective_permissions(&account, &refmd_protocol::account::DeviceKind::Full)
                })
                .is_some_and(|permissions| permissions.contains(Permission::ViewAudit))
    }

    /// Queues an audit entry about an operation this device performed on a
    /// resource. Nothing is written while the workspace has no current audit
    /// key (authorization, section 8). Returns whether an entry was queued.
    pub fn record_audit(
        &self,
        workspace: Id,
        operation: AuditOperation,
        resource: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        if view.is_v2() {
            return self.record_audit_v2(workspace, view, operation, resource, created);
        }
        let Some(legacy) = view.legacy_v1_active() else {
            return Ok(false);
        };
        let state = legacy.log().current();
        if state.audit_key_pending() {
            return Ok(false);
        }
        let Some((generation, key)) = state.audit_key() else {
            return Ok(false);
        };
        let connection = self.store().connection();
        if !self.check_rename_window(connection, workspace, resource, operation, created)? {
            return Ok(false);
        }
        self.remember_title(workspace, resource)?;
        let (keys, signer) = self.content_signer_pub(workspace)?;
        let entry = seal_audit_entry(
            AuditContext {
                workspace,
                audit_generation: generation,
                signer,
            },
            &AuditRecord {
                operation,
                resource,
                time: created,
            },
            key,
            &keys.signing,
        )?;
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![AnyObject::AuditEntry(entry).to_object()],
            },
            created,
        )?;
        Ok(true)
    }

    fn record_audit_v2(
        &self,
        workspace: Id,
        view: &FederatedWorkspaceView,
        operation: AuditOperation,
        resource: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let state = view.current_state();
        if state.audit_pending {
            return Ok(false);
        }
        let Some(&audit_key_id) = state.active_audit_keys.iter().next() else {
            return Ok(false);
        };
        let Some(recorded) = state.audit_keys.get(&audit_key_id) else {
            return Ok(false);
        };
        let connection = self.store().connection();
        if !self.check_rename_window(connection, workspace, resource, operation, created)? {
            return Ok(false);
        }
        self.remember_title(workspace, resource)?;
        let (keys, signer) = self.content_signer_v2(workspace)?;
        let entry = seal_audit_entry_v2(
            AuditContextV2 {
                workspace,
                audit_key_id,
                signer,
            },
            &AuditRecord {
                operation,
                resource,
                time: created,
            },
            &recorded.key,
            &keys.signing,
        )?;
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![AnyObject::AuditEntryV2(entry).to_object()],
            },
            created,
        )?;
        Ok(true)
    }

    fn check_rename_window(
        &self,
        connection: &Connection,
        workspace: Id,
        resource: Id,
        operation: AuditOperation,
        created: Timestamp,
    ) -> Result<bool, Error> {
        // Typing a title renames a document several times; one entry stands
        // for the renames of a few minutes.
        if operation == AuditOperation::Rename {
            let recent: Option<i64> = connection
                .query_row(
                    "SELECT at FROM audit_renames WHERE workspace = ?1 AND resource = ?2",
                    params![workspace.0.to_vec(), resource.0.to_vec()],
                    |row| row.get(0),
                )
                .optional()?;
            if recent.is_some_and(|at| created.saturating_sub(at as u64) < RENAME_WINDOW) {
                return Ok(false);
            }
            connection.execute(
                "INSERT INTO audit_renames (workspace, resource, at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (workspace, resource) DO UPDATE SET at = excluded.at",
                params![workspace.0.to_vec(), resource.0.to_vec(), created as i64],
            )?;
        }
        Ok(true)
    }

    /// Keeps a workspace's audit key working, after its objects were
    /// ingested: takes audit key seeds delivered to this account, records a
    /// new audit key pair when the workspace has none or needs a new one, and
    /// delivers the current seed to members holding `view_audit` who lack
    /// it. Returns whether anything was queued to send.
    pub fn maintain_audit(&mut self, workspace: Id, created: Timestamp) -> Result<bool, Error> {
        self.receive_audit_keys(workspace)?;
        if !self.can_view_audit(workspace) {
            return Ok(false);
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        if view.is_v2() {
            if self.queued_audit_key_v2(workspace)? {
                return Ok(false);
            }
            let state = view.current_state();
            if state.active_audit_keys.is_empty() || state.audit_pending {
                self.record_audit_key_v2(workspace, created)?;
                return Ok(true);
            }
            return self.deliver_audit_key_to_holders_v2(workspace, created);
        }
        if self.queued_audit_key(workspace)? {
            return Ok(false);
        }
        let Some(legacy) = view.legacy_v1_active() else {
            return Ok(false);
        };
        let state = legacy.log().current();
        if state.audit_key().is_none() || state.audit_key_pending() {
            self.record_audit_key(workspace, created)?;
            return Ok(true);
        }
        self.deliver_audit_key_to_holders(workspace, created)
    }
}
