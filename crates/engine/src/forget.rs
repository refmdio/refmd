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
/// knew it, and when the device deleted its data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedWorkspace {
    pub workspace: Id,
    pub name: Option<String>,
    pub at: u64,
}

fn encode_removed(removed: &[RemovedWorkspace]) -> Vec<u8> {
    let list: Vec<serde_json::Value> = removed
        .iter()
        .map(|entry| {
            serde_json::json!({
                "workspace": hex(entry.workspace),
                "name": entry.name,
                "at": entry.at,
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
            })
        })
        .collect()
}

fn hex(id: Id) -> String {
    id.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Tables that hold a workspace's data in a `workspace` column.
const WORKSPACE_TABLES: [&str; 13] = [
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
    // Created on first use.
    "document_tags",
    "document_links",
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
        Ok(!view.log().current().members().contains_key(&account) || !self.works_in(workspace))
    }

    /// After a scope caught up: deletes the workspaces this device lost.
    /// A workspace scope decides for itself; the account scope, whose log
    /// may have narrowed a restricted device's scope, for every workspace.
    pub(crate) fn forget_lost(&mut self, scope: Scope, at: u64) -> Result<Changes, Error> {
        let candidates = match scope {
            Scope::Workspace(workspace) => vec![workspace],
            Scope::Account(_) => self.workspace_ids(),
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
    pub fn forget_workspace(&mut self, workspace: Id, at: u64) -> Result<(), Error> {
        let name = self.workspace_name(workspace);
        let links: Vec<Id> = self
            .workspace(&workspace)
            .map(|view| view.log().current().links().keys().copied().collect())
            .unwrap_or_default();
        let mut removed = self.removed_workspaces()?;
        removed.retain(|entry| entry.workspace != workspace);
        removed.push(RemovedWorkspace {
            workspace,
            name,
            at,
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
                    format!("invitation.{hex}.%"),
                    format!("fork.workspace.{hex}"),
                ] {
                    transaction.execute("DELETE FROM settings WHERE name LIKE ?1", [pattern])?;
                }
                transaction.execute(
                    "DELETE FROM secrets WHERE name LIKE ?1",
                    [format!("audit.{hex}.%")],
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

    /// The workspaces this device lost, which the user has not dismissed.
    pub fn removed_workspaces(&self) -> Result<Vec<RemovedWorkspace>, Error> {
        Ok(self
            .device_setting(REMOVED)?
            .map(|bytes| decode_removed(&bytes))
            .unwrap_or_default())
    }
}

#[cfg(test)]
#[path = "forget_tests.rs"]
mod tests;
