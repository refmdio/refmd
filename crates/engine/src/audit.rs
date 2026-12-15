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

fn ensure_tables(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(crate::store::schema::AUDIT_TABLES_SQL)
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
        ensure_tables(connection)?;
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
        ensure_tables(connection)?;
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
        ensure_tables(self.store().connection())?;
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

    /// The audit log of a workspace, newest first, for a device that can
    /// view it.
    pub fn audit_log(&self, workspace: Id) -> Result<AuditLog, Error> {
        if !self.can_view_audit(workspace) {
            return Err(Error::Refused("permission"));
        }
        ensure_tables(self.store().connection())?;
        self.remember_titles(workspace)?;
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let connection = self.store().connection();
        let mut log = AuditLog::default();

        // Changes the server verified, from the authorization log.
        for object in workspace_objects(connection, workspace, AUTHORIZATION_ENTRY)? {
            let Ok(AnyObject::AuthorizationEntry(entry)) = object.parse() else {
                continue;
            };
            let content = &entry.tbs;
            let (action, resource) = match &content.operation {
                Operation::CreateWorkspace(_) => (AuditAction::CreatedWorkspace, None),
                Operation::AddMember(add) => (
                    AuditAction::AddedMember {
                        account: add.account,
                        role: add.role,
                    },
                    None,
                ),
                Operation::ChangeMemberRole(change) => (
                    AuditAction::ChangedMemberRole {
                        account: change.account,
                        role: change.role,
                    },
                    None,
                ),
                Operation::RemoveMember(remove) => (
                    AuditAction::RemovedMember {
                        account: remove.account,
                    },
                    None,
                ),
                Operation::DefineRole(role) => (AuditAction::DefinedRole { role: role.role }, None),
                Operation::ChangeRole(role) => (AuditAction::ChangedRole { role: role.role }, None),
                Operation::DeleteRole(role) => (AuditAction::DeletedRole { role: role.role }, None),
                Operation::CreateShareLink(link) => (
                    AuditAction::CreatedShareLink { link: link.link },
                    Some(link.resource),
                ),
                Operation::ChangeShareLink(link) => {
                    (AuditAction::ChangedShareLink { link: link.link }, None)
                }
                Operation::RevokeShareLink(link) => {
                    (AuditAction::RevokedShareLink { link: link.link }, None)
                }
                Operation::ReplaceWorkspaceKey(replace) => (
                    AuditAction::ReplacedKeys {
                        reason: replace.reason,
                    },
                    None,
                ),
                Operation::SetAuditKey(set) => (
                    AuditAction::RecordedAuditKey {
                        generation: set.generation,
                    },
                    None,
                ),
                Operation::ChangeSettings(_) => (AuditAction::ChangedSettings, None),
                Operation::DeleteWorkspace => (AuditAction::DeletedWorkspace, None),
            };
            log.items.push(AuditItem {
                at: content.created,
                actor: AuditActor::Account(content.author_account),
                action,
                resource,
                title: None,
                verified: true,
                permitted: true,
            });
        }
        let mut v2_audit_gen: u32 = 0;
        for object in workspace_objects(connection, workspace, AUTHORIZATION_ENTRY_V2)? {
            let Ok(AnyObject::AuthorizationEntryV2(entry)) = object.parse() else {
                continue;
            };
            let content = &entry.tbs;
            let (action, resource) = match &content.operation {
                OperationV2::CreateWorkspace(_) => (AuditAction::CreatedWorkspace, None),
                OperationV2::AddMember(add) => (
                    AuditAction::AddedMember {
                        account: add.account,
                        role: add.role,
                    },
                    None,
                ),
                OperationV2::AcceptInvite(accept) => (
                    AuditAction::AddedMember {
                        account: accept.acceptance.tbs.invitee_account,
                        role: accept.invite.tbs.role,
                    },
                    None,
                ),
                OperationV2::ChangeMemberRole(change) => (
                    AuditAction::ChangedMemberRole {
                        account: change.account,
                        role: change.role,
                    },
                    None,
                ),
                OperationV2::RemoveMember(remove) => (
                    AuditAction::RemovedMember {
                        account: remove.account,
                    },
                    None,
                ),
                OperationV2::DefineRole(role) => {
                    (AuditAction::DefinedRole { role: role.role }, None)
                }
                OperationV2::ChangeRole(role) => {
                    (AuditAction::ChangedRole { role: role.role }, None)
                }
                OperationV2::DeleteRole(role) => {
                    (AuditAction::DeletedRole { role: role.role }, None)
                }
                OperationV2::CreateShareLink(link) => (
                    AuditAction::CreatedShareLink { link: link.link },
                    Some(link.resource),
                ),
                OperationV2::ChangeShareLink(link) => {
                    (AuditAction::ChangedShareLink { link: link.link }, None)
                }
                OperationV2::RevokeShareLink(link) => {
                    (AuditAction::RevokedShareLink { link: link.link }, None)
                }
                OperationV2::ReplaceWorkspaceKey(replace) => {
                    let reason = match replace.reason {
                        KeyReplacementReasonV2::MemberRemoved => {
                            KeyReplacementReason::MemberRemoved
                        }
                        KeyReplacementReasonV2::DeviceRevoked => {
                            KeyReplacementReason::DeviceRevoked
                        }
                        KeyReplacementReasonV2::Manual => KeyReplacementReason::Manual,
                        KeyReplacementReasonV2::ProtocolUpgrade => KeyReplacementReason::Manual,
                    };
                    (AuditAction::ReplacedKeys { reason }, None)
                }
                OperationV2::SetAuditKey(_) => {
                    let generation = v2_audit_gen;
                    v2_audit_gen = v2_audit_gen.saturating_add(1);
                    (AuditAction::RecordedAuditKey { generation }, None)
                }
                OperationV2::ChangeSettings(_) => (AuditAction::ChangedSettings, None),
                OperationV2::DeleteWorkspace => (AuditAction::DeletedWorkspace, None),
            };
            log.items.push(AuditItem {
                at: content.created,
                actor: AuditActor::Account(content.author_account),
                action,
                resource,
                title: None,
                verified: true,
                permitted: true,
            });
        }

        // Devices and identity keys of the members, from their account logs.
        let members: BTreeSet<Id> = view.current_state().members.keys().copied().collect();
        for account in members {
            let mut statement = connection.prepare(
                "SELECT record FROM account_records WHERE account = ?1 ORDER BY sequence",
            )?;
            let records = statement
                .query_map([account.0.to_vec()], |row| row.get::<_, Vec<u8>>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut first_device = true;
            let mut first_authority = true;
            for bytes in records {
                let Ok(record) = decode::<AccountRecord>(&bytes) else {
                    continue;
                };
                let action = match &record.tbs.body {
                    // The records that create the account are not changes.
                    AccountRecordBody::DeviceCertificate(_) if first_device => {
                        first_device = false;
                        continue;
                    }
                    AccountRecordBody::Authority(_) if first_authority => {
                        first_authority = false;
                        continue;
                    }
                    AccountRecordBody::DeviceCertificate(_) => AuditAction::AddedDevice,
                    AccountRecordBody::DeviceRevocation(_) => AuditAction::RemovedDevice,
                    AccountRecordBody::Authority(_) => AuditAction::ReplacedIdentityKey,
                    _ => continue,
                };
                log.items.push(AuditItem {
                    at: record.tbs.created,
                    actor: AuditActor::Account(account),
                    action,
                    resource: None,
                    title: None,
                    verified: true,
                    permitted: true,
                });
            }
        }

        // Operations on resources, reported by clients.
        if let Some(legacy) = view.frozen_legacy_v1() {
            let context = Context::new(legacy.log(), legacy.directory());
            let mut pairs: BTreeMap<u32, Option<kem::DecapsulationKey>> = BTreeMap::new();
            for object in workspace_objects(connection, workspace, AUDIT_ENTRY)? {
                let Ok(AnyObject::AuditEntry(entry)) = object.parse() else {
                    continue;
                };
                let generation = entry.tbs.context.audit_generation;
                let pair = pairs
                    .entry(generation)
                    .or_insert_with(|| self.audit_key_pair(workspace, generation).ok().flatten());
                let Some(pair) = pair else {
                    log.unreadable += 1;
                    continue;
                };
                let Some(item) = open_entry(&context, &entry, pair) else {
                    log.unreadable += 1;
                    continue;
                };
                log.items.push(item);
            }
        }
        {
            let mut pairs_v2: BTreeMap<Hash, Option<kem::DecapsulationKey>> = BTreeMap::new();
            for object in workspace_objects(connection, workspace, AUDIT_ENTRY_V2)? {
                let Ok(AnyObject::AuditEntryV2(entry)) = object.parse() else {
                    continue;
                };
                let key_id = entry.tbs.context.audit_key_id;
                let pair = pairs_v2
                    .entry(key_id)
                    .or_insert_with(|| self.audit_key_pair_v2(workspace, key_id).ok().flatten());
                let Some(pair) = pair else {
                    log.unreadable += 1;
                    continue;
                };
                let Some(item) = open_entry_v2(view, &entry, pair) else {
                    log.unreadable += 1;
                    continue;
                };
                log.items.push(item);
            }
        }

        let titles = self.known_titles(workspace)?;
        for item in &mut log.items {
            item.title = item
                .resource
                .and_then(|resource| titles.get(&resource).cloned());
        }
        log.items.sort_by_key(|item| std::cmp::Reverse(item.at));
        Ok(log)
    }

    /// The seed of the audit key pair of a generation held by this device,
    /// if it generates the key recorded for that generation.
    fn audit_key_pair(
        &self,
        workspace: Id,
        generation: u32,
    ) -> Result<Option<kem::DecapsulationKey>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        let Some(recorded) = view
            .frozen_legacy_v1()
            .and_then(|legacy| legacy.log().current().audit_key_of(generation))
        else {
            return Ok(None);
        };
        let Some(seed) =
            secrets::get(self.store().connection(), &seed_name(workspace, generation))?
        else {
            return Ok(None);
        };
        let pair = kem::DecapsulationKey::from_seed(SUITE, &seed)?;
        // A seed this device generated for a key that another holder's key
        // replaced in the log is of no use.
        Ok((pair.encapsulation_key() == recorded.0).then_some(pair))
    }

    fn audit_key_pair_v2(
        &self,
        workspace: Id,
        key_id: Hash,
    ) -> Result<Option<kem::DecapsulationKey>, Error> {
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        let Some(recorded) = view.current_state().audit_keys.get(&key_id) else {
            return Ok(None);
        };
        let Some(seed) = secrets::get(self.store().connection(), &seed_name_v2(workspace, key_id))?
        else {
            return Ok(None);
        };
        let pair = kem::DecapsulationKey::from_seed(SUITE, &seed)?;
        Ok((pair.encapsulation_key() == recorded.key.0).then_some(pair))
    }

    /// Opens the audit key deliveries addressed to this account and keeps
    /// their seeds, which the account encryption key may not open after it is
    /// replaced.
    fn receive_audit_keys(&self, workspace: Id) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let connection = self.store().connection();
        let (Some(encryption_generation), Some(seed)) = (
            secrets::get_u32(connection, name::ENCRYPTION_GENERATION)?,
            secrets::get(connection, name::ENCRYPTION_SEED)?,
        ) else {
            return Ok(false);
        };
        let account_key = kem::DecapsulationKey::from_seed(SUITE, &seed)?;
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        let mut received = false;
        if let Some(legacy) = view.frozen_legacy_v1() {
            let state = legacy.log().current();
            for object in workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY)? {
                let Ok(AnyObject::AuditKeyDelivery(delivery)) = object.parse() else {
                    continue;
                };
                let context = delivery.tbs.context;
                if context.workspace != workspace
                    || context.recipient_account != account
                    || context.encryption_generation != encryption_generation
                    || self
                        .audit_key_pair(workspace, context.audit_generation)?
                        .is_some()
                {
                    continue;
                }
                let Some(recorded) = state.audit_key_of(context.audit_generation) else {
                    continue;
                };
                let signer = &delivery.tbs.signer;
                let Some(sender) = legacy.directory().accounts.values().find_map(|log| {
                    log.certificate_at(&signer.certificate, signer.account_sequence)
                }) else {
                    continue;
                };
                let Ok(pair) = open_audit_key(
                    &delivery,
                    &context,
                    recorded,
                    &sender.signing_key,
                    &account_key,
                ) else {
                    continue;
                };
                secrets::put(
                    connection,
                    &seed_name(workspace, context.audit_generation),
                    pair.seed(),
                )?;
                received = true;
            }
        }
        for object in workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY_V2)? {
            let Ok(AnyObject::AuditKeyDeliveryV2(delivery)) = object.parse() else {
                continue;
            };
            let context = delivery.tbs.context;
            if context.workspace != workspace
                || context.recipient_account != account
                || context.encryption_generation != encryption_generation
                || self
                    .audit_key_pair_v2(workspace, context.audit_key_id)?
                    .is_some()
            {
                continue;
            }
            let Some(recorded) = view.current_state().audit_keys.get(&context.audit_key_id) else {
                continue;
            };
            let Some(sender_key) = view.signer_public_key_v2(&delivery.tbs.signer) else {
                continue;
            };
            let Ok(pair) = open_audit_key_v2(
                &delivery,
                &context,
                &recorded.key,
                &sender_key,
                &account_key,
            ) else {
                continue;
            };
            secrets::put(
                connection,
                &seed_name_v2(workspace, context.audit_key_id),
                pair.seed(),
            )?;
            received = true;
        }
        Ok(received)
    }

    fn queued_audit_key_v2(&self, workspace: Id) -> Result<bool, Error> {
        let connection = self.store().connection();
        for item in outbox::pending(connection, Scope::Workspace(workspace))? {
            if let Some(Ok(AnyObject::AuthorizationEntryV2(entry))) =
                item.submission.objects.first().map(|object| object.parse())
                && matches!(entry.tbs.operation, OperationV2::SetAuditKey(_))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn record_audit_key_v2(&self, workspace: Id, created: Timestamp) -> Result<(), Error> {
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let state = view.current_state();
        let heads = view.dag().current_heads().heads;
        let key_parents: Vec<Hash> = state.active_audit_keys.iter().copied().collect();
        let pair = kem::DecapsulationKey::generate(SUITE)?;
        let key = KemPublicKey(pair.encapsulation_key());
        let key_id = audit_key_id(
            &AuditKeyIdContext {
                workspace,
                auth_parents: heads.clone(),
                key_parents: key_parents.clone(),
                author_certificate: certificate,
            },
            &key,
        );
        let entry: AuthorizationEntryV2 = signed(
            &device.signing,
            label::AUTHORIZATION_ENTRY_V2,
            AuthorizationEntryContentV2 {
                workspace,
                parents: heads.clone(),
                auth_parents: heads,
                created,
                author_account: account,
                author_certificate: certificate,
                author_account_sequence: account_sequence,
                operation: OperationV2::SetAuditKey(SetAuditKeyV2 {
                    key_id,
                    key_parents,
                    key: key.clone(),
                }),
            },
        )?;
        let entry_hash = authorization_entry_hash_v2(&entry);
        let signer = SignerV2 {
            certificate,
            account_sequence,
            authorization: AuthorizationRefV2 {
                heads: vec![entry_hash],
            },
        };
        let mut objects = vec![AnyObject::AuthorizationEntryV2(entry).to_object()];
        let mut delivered = Vec::new();
        for recipient in holders_v2(state) {
            let Some(delivery) = self.audit_delivery_v2(
                workspace,
                key_id,
                recipient,
                pair.seed(),
                signer.clone(),
                &device.signing,
            )?
            else {
                continue;
            };
            delivered.push((recipient, delivery.tbs.context.encryption_generation));
            objects.push(AnyObject::AuditKeyDeliveryV2(delivery).to_object());
        }
        let connection = self.store().connection();
        secrets::put(connection, &seed_name_v2(workspace, key_id), pair.seed())?;
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(())
    }

    fn deliver_audit_key_to_holders_v2(
        &self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let state = view.current_state();
        let Some(&key_id) = state.active_audit_keys.iter().next() else {
            return Ok(false);
        };
        let Some(recorded) = state.audit_keys.get(&key_id) else {
            return Ok(false);
        };
        let key = recorded.key.clone();
        let Some(pair) = self.audit_key_pair_v2(workspace, key_id)? else {
            return Ok(false);
        };
        let (keys, signer) = self.content_signer_v2(workspace)?;
        let connection = self.store().connection();
        let own = workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY_V2)?
            .into_iter()
            .filter_map(|object| match object.parse() {
                Ok(AnyObject::AuditKeyDeliveryV2(delivery)) => Some(delivery.tbs.context),
                _ => None,
            })
            .filter(|context| {
                context.recipient_account == account && context.audit_key_id == key_id
            })
            .map(|context| context.encryption_generation)
            .collect::<BTreeSet<u32>>();
        let mut objects = Vec::new();
        let mut delivered = Vec::new();
        for recipient in holders_v2(state) {
            let Some(current) = view
                .directory()
                .accounts
                .get(&recipient)
                .or_else(|| self.account_log(&recipient))
                .and_then(|log| log.usable_encryption_key())
                .map(|k| k.generation)
            else {
                continue;
            };
            let known = if recipient == account {
                own.contains(&current)
            } else {
                delivered_before(connection, workspace, &key, recipient, current)?
            };
            if known {
                continue;
            }
            if let Some(delivery) = self.audit_delivery_v2(
                workspace,
                key_id,
                recipient,
                pair.seed(),
                signer.clone(),
                &keys.signing,
            )? {
                delivered.push((recipient, delivery.tbs.context.encryption_generation));
                objects.push(AnyObject::AuditKeyDeliveryV2(delivery).to_object());
            }
        }
        if objects.is_empty() {
            return Ok(false);
        }
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(true)
    }

    fn audit_delivery_v2(
        &self,
        workspace: Id,
        audit_key_id: Hash,
        recipient: Id,
        seed: &[u8; kem::SEED_LEN],
        signer: SignerV2,
        signing: &refmd_protocol::suite::signature::SigningKey,
    ) -> Result<Option<AuditKeyDeliveryV2>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let Some(key) = view
            .directory()
            .accounts
            .get(&recipient)
            .or_else(|| self.account_log(&recipient))
            .and_then(|log| log.usable_encryption_key())
        else {
            return Ok(None);
        };
        Ok(Some(deliver_audit_key_v2(
            AuditKeyContextV2 {
                workspace,
                audit_key_id,
                recipient_account: recipient,
                encryption_generation: key.generation,
            },
            seed,
            &key.key,
            signer,
            signing,
        )?))
    }

    /// Whether this device queued an audit key that may still take its
    /// place in the log. A queued key whose place another entry took is
    /// dropped, to be recorded again if still needed.
    fn queued_audit_key(&self, workspace: Id) -> Result<bool, Error> {
        let Some(legacy) = self
            .workspace(&workspace)
            .and_then(|view| view.legacy_v1_active())
        else {
            return Ok(false);
        };
        let head = legacy.log().current().sequence();
        let connection = self.store().connection();
        let mut queued = false;
        for item in outbox::pending(connection, Scope::Workspace(workspace))? {
            let Some(Ok(AnyObject::AuthorizationEntry(entry))) =
                item.submission.objects.first().map(|object| object.parse())
            else {
                continue;
            };
            if !matches!(entry.tbs.operation, Operation::SetAuditKey(_)) {
                continue;
            }
            if entry.tbs.sequence > head {
                queued = true;
            } else {
                outbox::remove(connection, item.id)?;
            }
        }
        Ok(queued)
    }

    /// Records a new audit key pair in the authorization log, with the
    /// delivery of its seed to every member holding `view_audit`.
    fn record_audit_key(&self, workspace: Id, created: Timestamp) -> Result<(), Error> {
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let legacy = view
            .legacy_v1_active()
            .ok_or(Error::Refused("legacy v1 only"))?;
        let state = legacy.log().current();
        let generation = match state.audit_key() {
            None => 0,
            Some((generation, _)) => generation
                .checked_add(1)
                .ok_or(Error::Refused("audit key generations"))?,
        };
        let pair = kem::DecapsulationKey::generate(SUITE)?;
        let key = KemPublicKey(pair.encapsulation_key());
        let sequence = state.sequence() + 1;
        let entry: AuthorizationEntry = signed(
            &device.signing,
            label::AUTHORIZATION_ENTRY,
            AuthorizationEntryContent {
                workspace,
                sequence,
                previous: state.last_hash(),
                created,
                author_account: account,
                author_certificate: certificate,
                author_account_sequence: account_sequence,
                operation: Operation::SetAuditKey(SetAuditKey {
                    generation,
                    key: key.clone(),
                }),
            },
        )?;
        let signer = Signer {
            certificate,
            account_sequence,
            authorization: AuthorizationRef {
                sequence,
                entry: authorization_entry_hash(&entry),
            },
        };
        let mut objects = vec![AnyObject::AuthorizationEntry(entry).to_object()];
        let mut delivered = Vec::new();
        for recipient in holders(state) {
            let Some(delivery) = self.audit_delivery(
                workspace,
                generation,
                recipient,
                pair.seed(),
                signer,
                &device.signing,
            )?
            else {
                continue;
            };
            delivered.push((recipient, delivery.tbs.context.encryption_generation));
            objects.push(AnyObject::AuditKeyDelivery(delivery).to_object());
        }
        let connection = self.store().connection();
        secrets::put(connection, &seed_name(workspace, generation), pair.seed())?;
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(())
    }

    /// Delivers the current audit key's seed to members holding
    /// `view_audit` to whom this device has not delivered it: members granted
    /// it later, and members whose account encryption key was replaced.
    fn deliver_audit_key_to_holders(
        &self,
        workspace: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let Some(legacy) = view.legacy_v1_active() else {
            return Ok(false);
        };
        let state = legacy.log().current();
        let Some((generation, key)) = state.audit_key() else {
            return Ok(false);
        };
        let key = key.clone();
        let Some(pair) = self.audit_key_pair(workspace, generation)? else {
            return Ok(false);
        };
        let (keys, signer) = self.content_signer_pub(workspace)?;
        let connection = self.store().connection();
        // Deliveries to this account are visible to it; others are known
        // only by those this device made.
        let own = workspace_objects(connection, workspace, AUDIT_KEY_DELIVERY)?
            .into_iter()
            .filter_map(|object| match object.parse() {
                Ok(AnyObject::AuditKeyDelivery(delivery)) => Some(delivery.tbs.context),
                _ => None,
            })
            .filter(|context| {
                context.recipient_account == account && context.audit_generation == generation
            })
            .map(|context| context.encryption_generation)
            .collect::<BTreeSet<u32>>();
        let mut objects = Vec::new();
        let mut delivered = Vec::new();
        for recipient in holders(state) {
            let Some(current) = view
                .directory()
                .accounts
                .get(&recipient)
                .or_else(|| self.account_log(&recipient))
                .and_then(|log| log.usable_encryption_key())
                .map(|key| key.generation)
            else {
                continue;
            };
            let known = if recipient == account {
                own.contains(&current)
            } else {
                delivered_before(connection, workspace, &key, recipient, current)?
            };
            if known {
                continue;
            }
            if let Some(delivery) = self.audit_delivery(
                workspace,
                generation,
                recipient,
                pair.seed(),
                signer,
                &keys.signing,
            )? {
                delivered.push((recipient, delivery.tbs.context.encryption_generation));
                objects.push(AnyObject::AuditKeyDelivery(delivery).to_object());
            }
        }
        if objects.is_empty() {
            return Ok(false);
        }
        outbox::queue(
            connection,
            Scope::Workspace(workspace),
            &Submission { objects },
            created,
        )?;
        for (recipient, encryption_generation) in delivered {
            note_delivery(
                connection,
                workspace,
                &key,
                recipient,
                encryption_generation,
            )?;
        }
        Ok(true)
    }

    /// The delivery of an audit key seed to a member's current account
    /// encryption key, if the member has one.
    fn audit_delivery(
        &self,
        workspace: Id,
        generation: u32,
        recipient: Id,
        seed: &[u8; kem::SEED_LEN],
        signer: Signer,
        signing: &refmd_protocol::suite::signature::SigningKey,
    ) -> Result<Option<AuditKeyDelivery>, Error> {
        let view = self.workspace(&workspace).ok_or(Error::NoWorkspace)?;
        let Some(key) = view
            .directory()
            .accounts
            .get(&recipient)
            .or_else(|| self.account_log(&recipient))
            .and_then(|log| log.usable_encryption_key())
        else {
            return Ok(None);
        };
        Ok(Some(deliver_audit_key(
            AuditKeyContext {
                workspace,
                audit_generation: generation,
                recipient_account: recipient,
                encryption_generation: key.generation,
            },
            seed,
            &key.key,
            signer,
            signing,
        )?))
    }

    /// Keeps the titles of the workspace's resources, so that the log still
    /// names resources after they are purged.
    fn remember_titles(&self, workspace: Id) -> Result<(), Error> {
        let connection = self.store().connection();
        ensure_tables(connection)?;
        for document in self.all_documents(workspace)? {
            connection.execute(
                "INSERT INTO audit_titles (workspace, resource, title) VALUES (?1, ?2, ?3)
                 ON CONFLICT (workspace, resource) DO UPDATE SET title = excluded.title",
                params![
                    workspace.0.to_vec(),
                    document.resource.0.to_vec(),
                    document.title
                ],
            )?;
        }
        Ok(())
    }

    /// Keeps the title of one resource.
    fn remember_title(&self, workspace: Id, resource: Id) -> Result<(), Error> {
        self.store().connection().execute(
            "INSERT INTO audit_titles (workspace, resource, title)
             SELECT workspace, resource, title FROM documents
             WHERE workspace = ?1 AND resource = ?2
             ON CONFLICT (workspace, resource) DO UPDATE SET title = excluded.title",
            params![workspace.0.to_vec(), resource.0.to_vec()],
        )?;
        Ok(())
    }

    fn known_titles(&self, workspace: Id) -> Result<BTreeMap<Id, String>, Error> {
        let connection = self.store().connection();
        let mut statement =
            connection.prepare("SELECT resource, title FROM audit_titles WHERE workspace = ?1")?;
        let rows = statement.query_map([workspace.0.to_vec()], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut titles = BTreeMap::new();
        for row in rows {
            let (resource, title) = row?;
            if let Ok(resource) = <[u8; 16]>::try_from(resource.as_slice()) {
                titles.insert(Id(resource), title);
            }
        }
        Ok(titles)
    }
}

impl Engine {
    /// The audit log of a workspace as the clients show it, with the names
    /// this device knows for accounts and roles.
    pub fn audit_rows(&self, workspace: Id) -> Result<refmd_model::AuditLog, Error> {
        use refmd_model::{AuditKind, AuditRow, encode_id};
        if !self.can_view_audit(workspace) {
            return Ok(refmd_model::AuditLog::default());
        }
        let log = self.audit_log(workspace)?;
        let roles: BTreeMap<Id, String> = self
            .roles(workspace)?
            .into_iter()
            .map(|(role, name, _)| (role, name))
            .chain([(Id::OWNER_ROLE, "Owner".to_owned())])
            .collect();
        let name = |account: Id| self.person_name(account);
        let rows = log
            .items
            .into_iter()
            .map(|item| {
                let (action, subject, role) = match item.action {
                    AuditAction::Resource(operation) => (
                        match operation {
                            AuditOperation::Create => AuditKind::Created,
                            AuditOperation::Move => AuditKind::Moved,
                            AuditOperation::Rename => AuditKind::Renamed,
                            AuditOperation::Trash => AuditKind::Trashed,
                            AuditOperation::Restore => AuditKind::Restored,
                            AuditOperation::Purge => AuditKind::Purged,
                            AuditOperation::Publish => AuditKind::Published,
                            AuditOperation::Withdraw => AuditKind::Withdrew,
                            AuditOperation::RestoreVersion => AuditKind::RestoredVersion,
                        },
                        None,
                        None,
                    ),
                    AuditAction::CreatedWorkspace => (AuditKind::CreatedWorkspace, None, None),
                    AuditAction::AddedMember { account, role } => {
                        (AuditKind::AddedMember, Some(account), Some(role))
                    }
                    AuditAction::ChangedMemberRole { account, role } => {
                        (AuditKind::ChangedMemberRole, Some(account), Some(role))
                    }
                    AuditAction::RemovedMember { account } => {
                        (AuditKind::RemovedMember, Some(account), None)
                    }
                    AuditAction::DefinedRole { role } => (AuditKind::DefinedRole, None, Some(role)),
                    AuditAction::ChangedRole { role } => (AuditKind::ChangedRole, None, Some(role)),
                    AuditAction::DeletedRole { role } => (AuditKind::DeletedRole, None, Some(role)),
                    AuditAction::CreatedShareLink { .. } => {
                        (AuditKind::CreatedShareLink, None, None)
                    }
                    AuditAction::ChangedShareLink { .. } => {
                        (AuditKind::ChangedShareLink, None, None)
                    }
                    AuditAction::RevokedShareLink { .. } => {
                        (AuditKind::RevokedShareLink, None, None)
                    }
                    AuditAction::ReplacedKeys { .. } => (AuditKind::ReplacedKeys, None, None),
                    AuditAction::RecordedAuditKey { .. } => {
                        (AuditKind::RecordedAuditKey, None, None)
                    }
                    AuditAction::ChangedSettings => (AuditKind::ChangedSettings, None, None),
                    AuditAction::DeletedWorkspace => (AuditKind::DeletedWorkspace, None, None),
                    AuditAction::AddedDevice => (AuditKind::AddedDevice, None, None),
                    AuditAction::RemovedDevice => (AuditKind::RemovedDevice, None, None),
                    AuditAction::ReplacedIdentityKey => {
                        (AuditKind::ReplacedIdentityKey, None, None)
                    }
                };
                let actor = match item.actor {
                    AuditActor::Account(account) => Some(account),
                    AuditActor::Guest { .. } => None,
                };
                AuditRow {
                    at: item.at,
                    action,
                    actor: actor.map(|account| encode_id(&account.0)),
                    actor_name: actor.and_then(name),
                    subject: subject.map(|account| encode_id(&account.0)),
                    subject_name: subject.and_then(name),
                    role_name: role.and_then(|role| roles.get(&role).cloned()),
                    resource: item.resource.map(|resource| encode_id(&resource.0)),
                    title: item.title,
                    verified: item.verified,
                    permitted: item.permitted,
                }
            })
            .collect();
        Ok(refmd_model::AuditLog {
            permitted: true,
            rows,
            unreadable: log.unreadable as u32,
        })
    }
}

/// Opens an audit entry and checks its operation against the signer's
/// permissions in the state it refers to.
fn open_entry(
    context: &Context<'_, refmd_protocol::acceptance::Verified>,
    entry: &AuditEntry,
    pair: &kem::DecapsulationKey,
) -> Option<AuditItem> {
    let signer = context.accept_audit_entry(entry).ok()?;
    let record = open_audit_entry(entry, signer.signing_key, pair).ok()?;
    let permitted = signer
        .permissions(signer.state, Some(record.resource))
        .contains(record.operation.permission());
    let actor = match signer.principal {
        Principal::Account(account) => AuditActor::Account(account),
        Principal::Guest { link, .. } => AuditActor::Guest { link },
    };
    Some(AuditItem {
        at: record.time,
        actor,
        action: AuditAction::Resource(record.operation),
        resource: Some(record.resource),
        title: None,
        verified: false,
        permitted,
    })
}

fn holders_v2(state: &ResolvedWorkspaceState) -> Vec<Id> {
    state
        .members
        .iter()
        .filter(|(_, member)| {
            state
                .role_permissions(member.role)
                .contains(Permission::ViewAudit)
        })
        .map(|(&account, _)| account)
        .collect()
}

fn open_entry_v2(
    view: &FederatedWorkspaceView,
    entry: &AuditEntryV2,
    pair: &kem::DecapsulationKey,
) -> Option<AuditItem> {
    let signer = &entry.tbs.context.signer;
    let (signing_key, account) = view.signer_principal_v2(signer)?;
    let record = open_audit_entry_v2(entry, &signing_key, pair).ok()?;
    let (actor, permitted) = match account {
        Some(acct) => {
            let kind = view
                .directory()
                .accounts
                .get(&acct)?
                .certificate_at(&signer.certificate, signer.account_sequence)?
                .kind
                .clone();
            let historical = view
                .dag()
                .clone()
                .resolve(&signer.authorization, &view.directory().accounts)
                .ok()?;
            let perms = historical.effective_permissions_for(&acct, &kind, Some(record.resource));
            (
                AuditActor::Account(acct),
                perms.is_some_and(|p| p.contains(record.operation.permission())),
            )
        }
        None => {
            let guest = view.directory().guests.get(&signer.certificate)?;
            (
                AuditActor::Guest {
                    link: guest.tbs.link,
                },
                false,
            )
        }
    };
    Some(AuditItem {
        at: record.time,
        actor,
        action: AuditAction::Resource(record.operation),
        resource: Some(record.resource),
        title: None,
        verified: false,
        permitted,
    })
}

fn note_delivery(
    connection: &Connection,
    workspace: Id,
    key: &KemPublicKey,
    recipient: Id,
    encryption_generation: u32,
) -> Result<(), Error> {
    connection.execute(
        "INSERT OR IGNORE INTO audit_deliveries (workspace, key, recipient, encryption_generation)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            workspace.0.to_vec(),
            key_digest(key),
            recipient.0.to_vec(),
            encryption_generation
        ],
    )?;
    Ok(())
}

fn delivered_before(
    connection: &Connection,
    workspace: Id,
    key: &KemPublicKey,
    recipient: Id,
    encryption_generation: u32,
) -> Result<bool, Error> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM audit_deliveries
             WHERE workspace = ?1 AND key = ?2 AND recipient = ?3 AND encryption_generation = ?4",
            params![
                workspace.0.to_vec(),
                key_digest(key),
                recipient.0.to_vec(),
                encryption_generation
            ],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
