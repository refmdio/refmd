//! Custom workspace role definitions, updates, and deletion.

use refmd_protocol::authorization::{Permissions, RoleDefinition};
use refmd_protocol::wire::{Id, Timestamp};
use rusqlite::params;

use super::Intent;
use crate::{Engine, Error};

impl Engine {
    /// Defines a new custom role with `name` and `permissions` in `workspace`.
    pub fn define_role(
        &mut self,
        workspace: Id,
        name: &str,
        permissions: Permissions,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Refused("empty role name"));
        }
        let role = Id::random()?;
        self.store_pending_role(workspace, role, name, permissions)?;
        self.change_members(workspace, Intent::DefineRole { role }, created)?;
        Ok(role)
    }

    /// Updates an existing role's `name` and `permissions` in `workspace`.
    pub fn change_role(
        &mut self,
        workspace: Id,
        role: Id,
        name: &str,
        permissions: Permissions,
        created: Timestamp,
    ) -> Result<(), Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Refused("empty role name"));
        }
        self.store_pending_role(workspace, role, name, permissions)?;
        self.change_members(workspace, Intent::ChangeRole { role }, created)
    }

    /// Deletes a custom role from `workspace` (must not be assigned to any member).
    pub fn delete_role(
        &mut self,
        workspace: Id,
        role: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.change_members(workspace, Intent::DeleteRole { role }, created)
    }

    fn store_pending_role(
        &self,
        workspace: Id,
        role: Id,
        name: &str,
        permissions: Permissions,
    ) -> Result<(), Error> {
        let mut payload = Vec::with_capacity(2 + name.len());
        payload.extend_from_slice(&permissions.bits().to_be_bytes());
        payload.extend_from_slice(name.as_bytes());
        self.store().connection().execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = excluded.value",
            params![pending_role_key(workspace, role), payload],
        )?;
        Ok(())
    }

    pub(super) fn role_definition_operation(
        &self,
        workspace: Id,
        role: Id,
    ) -> Result<RoleDefinition, Error> {
        let stored: Vec<u8> = self
            .store()
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE name = ?1",
                [pending_role_key(workspace, role)],
                |row| row.get(0),
            )
            .map_err(|_| Error::Refused("no role change"))?;
        if stored.len() < 3 {
            return Err(Error::Refused("no role change"));
        }
        let bits = u16::from_be_bytes([stored[0], stored[1]]);
        let permissions =
            Permissions::from_bits(bits).map_err(|_| Error::Refused("invalid permissions"))?;
        let name = self.encrypt_workspace_metadata(workspace, &stored[2..])?;
        Ok(RoleDefinition {
            role,
            permissions,
            name,
        })
    }
}

fn pending_role_key(workspace: Id, role: Id) -> String {
    let hex = |id: Id| -> String { id.0.iter().map(|b| format!("{b:02x}")).collect() };
    format!("role.{}.{}", hex(workspace), hex(role))
}
