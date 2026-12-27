//! What a device deletes when it loses a workspace (storage, section 7): when
//! its account leaves the workspace or is removed from it, or a restricted
//! device's scope no longer includes it. The device deletes everything it
//! holds of the workspace in one transaction, and remembers only the
//! workspace's name, to tell the user once.
//!
//! A device decides from the authorization log it verified, never from what
//! the server says: the entry that removes the account arrives before the
//! server closes the channel. The decision is made only once a scope has
//! caught up, so that a device catching up on a workspace it joined later
//! does not mistake an earlier state for a removal.
//!
//! The device keeps its counters, sender counters and header sequence
//! numbers, which must never repeat if the account is added again, and the
//! account logs of the workspace's members, which other workspaces may share.

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Changes, Engine, Error, Id, Scope};

/// The device setting that lists the workspaces this device lost, until the
/// user has seen them.
const REMOVED: &str = "removed-workspaces";

/// The device setting of members this device added and has yet to notify,
/// as `notifications.rs` keeps it: pairs of workspace and account.
const SHARES: &str = "notifications.shares";

fn put_setting(connection: &Connection, name: &str, value: &[u8]) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO settings (name, value) VALUES (?1, ?2)
         ON CONFLICT (name) DO UPDATE SET value = excluded.value",
        params![name, value],
    )?;
    Ok(())
}

/// A workspace this device lost: its identifier, its name as the device last
/// knew it, when the device deleted its data, and whether the workspace itself
/// was deleted by an owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedWorkspace {
    pub workspace: Id,
    pub name: Option<String>,
    pub at: u64,
    pub deleted: bool,
}

fn encode_removed(removed: &[RemovedWorkspace]) -> Vec<u8> {
    let list: Vec<serde_json::Value> = removed
        .iter()
        .map(|entry| {
            serde_json::json!({
                "workspace": hex(entry.workspace),
                "name": entry.name,
                "at": entry.at,
                "deleted": entry.deleted,
            })
        })
        .collect();
    serde_json::to_vec(&list).unwrap_or_default()
}

fn decode_removed(bytes: &[u8]) -> Vec<RemovedWorkspace> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_slice(bytes) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|entry| {
            let text = entry["workspace"].as_str()?;
            let mut workspace = [0u8; 16];
            if text.len() != 32 {
                return None;
            }
            for (index, byte) in workspace.iter_mut().enumerate() {
                *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
            }
            Some(RemovedWorkspace {
                workspace: Id(workspace),
                name: entry["name"].as_str().map(str::to_owned),
                at: entry["at"].as_u64()?,
                deleted: entry["deleted"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

fn hex(id: Id) -> String {
    id.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Tables that hold a workspace's data in a `workspace` column.
const WORKSPACE_TABLES: [&str; 19] = [
    "documents",
    "document_states",
    "document_updates",
    "links",
    "search_pending",
    "attachment_chunks",
    "attachment_uploads",
    "requests",
    "opened_notifications",
    "workspace_keys",
    "resource_keys",
    "workspace_keys_v2",
    "resource_keys_v2",
    "federation_warnings",
    "workspace_checkpoints",
    // Created on first use.
    "document_tags",
    "document_links",
    "plugin_data_cache",
    "document_query_cache",
];

/// Tables of the audit log, created on first use.
const AUDIT_TABLES: [&str; 3] = ["audit_titles", "audit_renames", "audit_deliveries"];

fn table_exists(connection: &Connection, table: &str) -> rusqlite::Result<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

impl Engine {
    /// Whether this device holds `workspace` but may no longer use it: its
    /// account is not a member in the latest verified state, or, for a
    /// restricted device, its scope no longer includes the workspace.
    fn has_lost(&self, workspace: Id) -> Result<bool, Error> {
        let Some(account) = self.account()? else {
            return Ok(false);
        };
        let Some(view) = self.workspace(&workspace) else {
            return Ok(false);
        };
        Ok(view.current_state().deleted
            || !view.current_state().members.contains_key(&account)
            || !self.works_in(workspace))
    }

    /// After a scope caught up: deletes the workspaces this device lost.
    /// A workspace scope decides for itself; the account scope, whose log
    /// may have narrowed a restricted device's scope, for every workspace.
    pub(crate) fn forget_lost(&mut self, scope: Scope, at: u64) -> Result<Changes, Error> {
        let candidates = match scope {
            Scope::Workspace(workspace) => vec![workspace],
            Scope::Account(_) => {
                // A restricted device certified again adopts its latest
                // certificate, whose scope decides below. A certificate
                // that does not carry its keys is not adopted, and does not
                // fail the batch.
                if self.is_restricted_device()? {
                    let _ = self.complete_restricted_enrollment();
                }
                self.workspace_ids()
            }
        };
        let mut changes = Changes::default();
        for workspace in candidates {
            if self.has_lost(workspace)? {
                self.forget_workspace(workspace, at)?;
                changes.workspaces.insert(workspace);
                changes.removed.insert(workspace);
            }
        }
        Ok(changes)
    }

    /// Deletes everything this device holds of a workspace, in one
    /// transaction, and remembers its name to tell the user.
    pub(crate) fn forget_workspace(&mut self, workspace: Id, at: u64) -> Result<(), Error> {
        let name = self.workspace_name(workspace);
        let deleted = self
            .workspace(&workspace)
            .is_some_and(|view| view.current_state().deleted);
        let mut links: std::collections::BTreeSet<Id> = self
            .workspace(&workspace)
            .map(|view| view.dag().known_links())
            .unwrap_or_default();
        if let Some(view) = self.workspace(&workspace) {
            links.extend(view.current_state().links.keys().copied());
            if let Some(legacy) = view.frozen_legacy_v1() {
                links.extend(legacy.log().current().links().keys().copied());
            }
        }
        // Also collect any share links queued in the outbox before acceptance.
        if let Ok(pending) =
            crate::outbox::pending(self.store().connection(), Scope::Workspace(workspace))
        {
            for item in pending {
                for object in &item.submission.objects {
                    match object.parse() {
                        Ok(refmd_protocol::sync::AnyObject::AuthorizationEntry(entry)) => {
                            if let refmd_protocol::authorization::Operation::CreateShareLink(l) =
                                entry.tbs.operation
                            {
                                links.insert(l.link);
                            }
                        }
                        Ok(refmd_protocol::sync::AnyObject::AuthorizationEntryV2(entry)) => {
                            if let refmd_protocol::federation::OperationV2::CreateShareLink(l) =
                                entry.tbs.operation
                            {
                                links.insert(l.link);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let mut removed = self.removed_workspaces()?;
        removed.retain(|entry| entry.workspace != workspace);
        removed.push(RemovedWorkspace {
            workspace,
            name,
            at,
            deleted,
        });
        let listed = encode_removed(&removed);
        // Members this device added to the workspace are no longer told.
        let shares: Vec<u8> = self
            .device_setting(SHARES)?
            .unwrap_or_default()
            .as_chunks::<32>()
            .0
            .iter()
            .filter(|pair| pair[..16] != workspace.0)
            .flatten()
            .copied()
            .collect();
        let id = workspace.0.to_vec();
        let hex = hex(workspace);
        let (kind, _) = Scope::Workspace(workspace).key();
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                for table in WORKSPACE_TABLES.iter().chain(&AUDIT_TABLES) {
                    if table_exists(transaction, table)? {
                        transaction
                            .execute(&format!("DELETE FROM {table} WHERE workspace = ?1"), [&id])?;
                    }
                }
                transaction.execute("DELETE FROM search WHERE workspace = ?1", [&id])?;
                for table in ["objects", "cursors", "outbox"] {
                    transaction.execute(
                        &format!("DELETE FROM {table} WHERE scope_kind = ?1 AND scope_id = ?2"),
                        params![kind, id],
                    )?;
                }
                for pattern in [
                    format!("settings.{hex}"),
                    format!("role.{hex}.%"),
                    format!("invitation.{hex}.%"),
                    format!("fork.workspace.{hex}"),
                ] {
                    transaction.execute("DELETE FROM settings WHERE name LIKE ?1", [pattern])?;
                }
                transaction.execute(
                    "DELETE FROM secrets WHERE name LIKE ?1 OR name LIKE ?2",
                    [format!("audit.{hex}.%"), format!("audit_v2.{hex}.%")],
                )?;
                for link in &links {
                    transaction.execute(
                        "DELETE FROM secrets WHERE name = ?1",
                        [format!("link.{}", self::hex(*link))],
                    )?;
                }
                put_setting(transaction, SHARES, &shares)?;
                put_setting(transaction, REMOVED, &listed)?;
                Ok(())
            })?;
        self.drop_workspace_view(workspace);
        Ok(())
    }

    /// Takes in what the server sends when it refuses this device a
    /// workspace its account was removed from (sync, section 4.1): the
    /// records of the accounts the entries name, then the authorization
    /// entries up to the removal. They are verified like any others, without
    /// moving the scope's cursor, and the workspace's data is deleted only
    /// if the verified log shows the account removed; a server that sends
    /// anything else changes nothing.
    pub(crate) fn take_in_removal(
        &mut self,
        workspace: Id,
        entries: &refmd_protocol::sync::ObjectBatch,
        accounts: &[(Id, Vec<refmd_protocol::account::AccountRecord>)],
        at: u64,
    ) -> Result<Changes, Error> {
        if self.workspace(&workspace).is_none() {
            return Ok(Changes::default());
        }
        for (account, records) in accounts {
            let have = self.account_log(account).map(|log| log.sequence());
            for record in records {
                if have.is_none_or(|have| record.tbs.sequence > have) {
                    self.add_account_record(*account, record)?;
                }
            }
        }
        // Only authorization entries are taken.
        let only_entries: Vec<_> = entries
            .objects
            .iter()
            .filter(|stored| {
                matches!(
                    stored.object.parse(),
                    Ok(refmd_protocol::sync::AnyObject::AuthorizationEntry(_)
                        | refmd_protocol::sync::AnyObject::AuthorizationEntryV2(_))
                )
            })
            .cloned()
            .collect();
        let mut changes = self.take_in_resource(workspace, &only_entries)?;
        changes.extend(self.forget_lost(Scope::Workspace(workspace), at)?);
        Ok(changes)
    }

    /// Takes in a join refusal of `workspace` as the server sends it, a JSON
    /// object; a refusal that is not a removal still cleans up `workspace` if
    /// this device's verified local log already records its deletion or removal.
    pub(crate) fn take_in_refusal(
        &mut self,
        workspace: Id,
        refusal: &serde_json::Value,
        at: u64,
    ) -> Result<Changes, Error> {
        match parse_refusal(refusal) {
            Some((entries, accounts)) => self.take_in_removal(workspace, &entries, &accounts, at),
            None => self.forget_lost(Scope::Workspace(workspace), at),
        }
    }

    /// The workspaces this device lost, which the user has not dismissed.
    pub(crate) fn removed_workspaces(&self) -> Result<Vec<RemovedWorkspace>, Error> {
        Ok(self
            .device_setting(REMOVED)?
            .map(|bytes| decode_removed(&bytes))
            .unwrap_or_default())
    }
}

/// What a removal refusal carries: the entries up to the removal, and the
/// records of the accounts they name.
pub type Removal = (
    refmd_protocol::sync::ObjectBatch,
    Vec<(Id, Vec<refmd_protocol::account::AccountRecord>)>,
);

/// The entries and account records of a removal refusal (sync, section
/// 4.1): `{"reason": "removed", "entries": base64, "accounts": [{"account":
/// base64url, "records": base64}]}`, the batches as `ObjectBatch`.
pub fn parse_refusal(refusal: &serde_json::Value) -> Option<Removal> {
    use base64ct::{Base64, Base64UrlUnpadded, Encoding as _};
    use refmd_protocol::sync::{AnyObject, ObjectBatch};

    if refusal["reason"] != "removed" {
        return None;
    }
    let batch = |text: &serde_json::Value| -> Option<ObjectBatch> {
        let bytes = Base64::decode_vec(text.as_str()?).ok()?;
        refmd_protocol::wire::decode(&bytes).ok()
    };
    let entries = batch(&refusal["entries"])?;
    let mut accounts = Vec::new();
    for account in refusal["accounts"].as_array()? {
        let id: [u8; 16] = Base64UrlUnpadded::decode_vec(account["account"].as_str()?)
            .ok()?
            .try_into()
            .ok()?;
        let records = batch(&account["records"])?
            .objects
            .into_iter()
            .filter_map(|stored| match stored.object.parse() {
                Ok(AnyObject::AccountRecord(record)) => Some(record),
                _ => None,
            })
            .collect();
        accounts.push((Id(id), records));
    }
    Some((entries, accounts))
}

#[cfg(test)]
#[path = "tests/forget.rs"]
mod tests;
