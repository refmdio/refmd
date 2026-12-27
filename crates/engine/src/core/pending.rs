//! Outbox inspection, missing principal account-log discovery, and
//! re-evaluation of pending workspace objects once dependency logs or
//! authorization entries arrive.

use std::collections::BTreeSet;

use refmd_protocol::authorization::Operation;
use refmd_protocol::sync::{AnyObject, Object, ObjectType};
use refmd_protocol::wire::{Id, decode};
use rusqlite::params;

use crate::engine::{Changes, Status};
use crate::{Engine, Error, Scope, outbox};

impl Engine {
    /// The stored records of an account's log, in order.
    pub fn account_records(
        &self,
        account: Id,
    ) -> Result<Vec<refmd_protocol::account::AccountRecord>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT record FROM account_records WHERE account = ?1 ORDER BY sequence")?;
        let rows =
            statement.query_map(params![account.0.to_vec()], |row| row.get::<_, Vec<u8>>(0))?;
        let mut records = Vec::new();
        for row in rows {
            records.push(decode(&row?)?);
        }
        Ok(records)
    }

    /// The scopes with submissions waiting in the outbox.
    pub fn scopes_with_outbox(&self) -> Result<Vec<Scope>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT DISTINCT scope_kind, scope_id FROM outbox ORDER BY scope_kind")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut scopes = Vec::new();
        for row in rows {
            let (kind, id) = row?;
            let Ok(id) = id.try_into() else { continue };
            scopes.push(match kind {
                0 => Scope::Account(Id(id)),
                _ => Scope::Workspace(Id(id)),
            });
        }
        Ok(scopes)
    }

    /// Whether a scope has submissions waiting in the outbox.
    pub(crate) fn has_outbox(&self, scope: Scope) -> Result<bool, Error> {
        Ok(!outbox::pending(self.store().connection(), scope)?.is_empty())
    }

    /// The workspaces this device has stored objects or queued submissions
    /// for, whether or not it has verified their logs yet.
    pub(crate) fn known_workspaces(&self) -> Result<Vec<Id>, Error> {
        let mut known: BTreeSet<Id> = self.workspace_ids().into_iter().collect();
        let mut statement = self.store().connection().prepare(
            "SELECT scope_id FROM cursors WHERE scope_kind = 1
             UNION SELECT scope_id FROM outbox WHERE scope_kind = 1",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        for row in rows {
            if let Ok(id) = row?.try_into() {
                known.insert(Id(id));
            }
        }
        Ok(known.into_iter().collect())
    }

    /// The accounts that a workspace's authorization entries name and whose
    /// logs this device does not hold, so that it can request them.
    pub fn missing_accounts(&self, workspace: Id) -> Result<Vec<Id>, Error> {
        let mut objects: Vec<Object> = self
            .stored_objects(workspace, Some(ObjectType::AuthorizationEntry.value()))?
            .into_iter()
            .map(|(_, object, _)| object)
            .collect();
        objects.extend(
            self.stored_objects(workspace, Some(ObjectType::AuthorizationEntryV2.value()))?
                .into_iter()
                .map(|(_, object, _)| object),
        );
        Ok(missing_accounts_from(objects, |account| {
            self.account_log(account).is_some()
        }))
    }

    /// The accounts whose logs a workspace's principals need, with the number
    /// of records this device holds for each.
    pub fn principal_record_counts(&self, workspace: Id) -> Vec<(Id, u64)> {
        self.workspace(&workspace)
            .map(|view| {
                view.directory()
                    .accounts
                    .keys()
                    .map(|account| {
                        let count = self
                            .account_log(account)
                            .map_or(0, |log| log.sequence() + 1);
                        (*account, count)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Evaluates again, in order, the objects of a workspace that waited for
    /// account logs or earlier objects. It does nothing unless an account
    /// record or an object that changes what the workspace accepts arrived
    /// since the last time, and repeats only while such objects are accepted,
    /// so that objects that stay pending are not verified again and again.
    pub fn retry_pending(&mut self, workspace: Id) -> Result<Changes, Error> {
        if self.retried.get(&workspace) == Some(&self.unblocked) {
            return Ok(Changes::default());
        }
        let mut resolved_pending = 0usize;
        let changes = self.in_batch(|engine| {
            let mut changes = Changes::default();
            loop {
                let before = engine.unblocked;
                let pending = engine.pending_objects(workspace)?;
                for (position, object) in pending {
                    let evaluation = engine.evaluate_scope_object(
                        Scope::Workspace(workspace),
                        position,
                        &object,
                        &mut changes,
                    )?;
                    if evaluation.status != Status::Pending {
                        resolved_pending += 1;
                        engine.store().connection().execute(
                            "UPDATE objects SET status = ?1, reason = ?2, unread = ?3
                             WHERE scope_kind = 1 AND scope_id = ?4 AND position = ?5",
                            params![
                                evaluation.status as i64,
                                evaluation.reason,
                                evaluation.unread as i64,
                                workspace.0.to_vec(),
                                position as i64
                            ],
                        )?;
                    }
                }
                if engine.unblocked == before {
                    break;
                }
            }
            engine.retried.insert(workspace, engine.unblocked);
            Ok(changes)
        })?;
        if resolved_pending > 0 {
            self.maybe_save_workspace_checkpoint(workspace)?;
        }
        Ok(changes)
    }

    /// The objects of a workspace that wait, in order.
    fn pending_objects(&self, workspace: Id) -> Result<Vec<(u64, Object)>, Error> {
        let mut statement = self.store().connection().prepare_cached(
            "SELECT position, object FROM objects INDEXED BY objects_pending
             WHERE scope_kind = 1 AND scope_id = ?1 AND status = 0 ORDER BY position",
        )?;
        let rows = statement.query_map(params![workspace.0.to_vec()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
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

    fn stored_objects(
        &self,
        workspace: Id,
        object_type: Option<u16>,
    ) -> Result<Vec<(u64, Object, i64)>, Error> {
        let connection = self.store().connection();
        let mut objects = Vec::new();
        match object_type {
            Some(ty) => {
                let mut statement = connection.prepare_cached(
                    "SELECT position, object, status FROM objects
                     WHERE scope_kind = 1 AND scope_id = ?1 AND object_type = ?2
                     ORDER BY position, part",
                )?;
                let rows =
                    statement.query_map(params![workspace.0.as_slice(), i64::from(ty)], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Vec<u8>>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })?;
                for row in rows {
                    let (position, bytes, status) = row?;
                    if let Ok(object) = decode(&bytes) {
                        objects.push((position as u64, object, status));
                    }
                }
            }
            None => {
                let mut statement = connection.prepare_cached(
                    "SELECT position, object, status FROM objects
                     WHERE scope_kind = 1 AND scope_id = ?1
                     ORDER BY position, part",
                )?;
                let rows = statement.query_map([workspace.0.as_slice()], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?;
                for row in rows {
                    let (position, bytes, status) = row?;
                    if let Ok(object) = decode(&bytes) {
                        objects.push((position as u64, object, status));
                    }
                }
            }
        }
        Ok(objects)
    }
}

/// Extracts account identifiers referenced by authorization entries whose logs
/// are not yet held locally. Shared by [`Engine`] and [`crate::guest::GuestEngine`].
pub(crate) fn missing_accounts_from(
    objects: impl IntoIterator<Item = Object>,
    has_account: impl Fn(&Id) -> bool,
) -> Vec<Id> {
    let mut missing = BTreeSet::new();
    for object in objects {
        match object.parse() {
            Ok(AnyObject::AuthorizationEntry(entry)) => {
                let mut accounts = vec![entry.tbs.author_account];
                match &entry.tbs.operation {
                    Operation::AddMember(operation) => accounts.push(operation.account),
                    Operation::ChangeMemberRole(operation) => accounts.push(operation.account),
                    Operation::RemoveMember(operation) => accounts.push(operation.account),
                    _ => {}
                }
                missing.extend(accounts.into_iter().filter(|account| !has_account(account)));
            }
            Ok(AnyObject::AuthorizationEntryV2(entry)) => {
                let mut accounts = vec![entry.tbs.author_account];
                match &entry.tbs.operation {
                    refmd_protocol::federation::OperationV2::AddMember(op) => {
                        accounts.push(op.account)
                    }
                    refmd_protocol::federation::OperationV2::AcceptInvite(op) => {
                        accounts.push(op.invite.tbs.inviter_account);
                        accounts.push(op.acceptance.tbs.invitee_account);
                    }
                    refmd_protocol::federation::OperationV2::ChangeMemberRole(op) => {
                        accounts.push(op.account)
                    }
                    refmd_protocol::federation::OperationV2::RemoveMember(op) => {
                        accounts.push(op.account)
                    }
                    _ => {}
                }
                missing.extend(accounts.into_iter().filter(|account| !has_account(account)));
            }
            _ => {}
        }
    }
    missing.into_iter().collect()
}
