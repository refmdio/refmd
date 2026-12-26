//! Custom workspace role definitions, updates, and deletion.

use refmd_protocol::authorization::Permissions;
use refmd_protocol::federation::{
    AuthorizationEntryContentV2, AuthorizationEntryV2, OperationV2, RoleDefinitionV2,
    derive_role_id,
};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::signature as sig_label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Id, Timestamp};
use rusqlite::params;

use super::Intent;
use crate::federation::random_salt;
use crate::{Engine, Error, Scope, outbox};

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
        if !self.workspace(&workspace).is_some_and(|v| v.is_v2()) {
            return Err(Error::Refused("workspace migration required"));
        }
        let (device, certificate, account, log) = self.identity()?;
        let account_sequence = log.sequence();
        let (wk_id, wk) = self
            .active_workspace_key(workspace)?
            .ok_or(Error::NoWorkspace)?;
        let view = self
            .workspace(&workspace)
            .ok_or(Error::NoWorkspace)?
            .clone();
        let parents = view.dag().current_heads().heads;
        let salt = random_salt()?;
        let role = derive_role_id(workspace, account, certificate, salt);
        let submission =
            self.store_mut()
                .transaction(|transaction| -> Result<Submission, Error> {
                    let enc_name = Self::seal_workspace_metadata(
                        transaction,
                        workspace,
                        wk_id,
                        &wk,
                        &certificate,
                        name.as_bytes(),
                    )?;
                    let entry: AuthorizationEntryV2 = signed(
                        &device.signing,
                        sig_label::AUTHORIZATION_ENTRY_V2,
                        AuthorizationEntryContentV2 {
                            workspace,
                            parents: parents.clone(),
                            auth_parents: parents.clone(),
                            created,
                            author_account: account,
                            author_certificate: certificate,
                            author_account_sequence: account_sequence,
                            operation: OperationV2::DefineRole(RoleDefinitionV2 {
                                role,
                                salt,
                                permissions,
                                name: enc_name,
                            }),
                        },
                    )?;
                    let submission = Submission {
                        objects: vec![AnyObject::AuthorizationEntryV2(entry).to_object()],
                    };
                    if let Err((_, rejection)) = view.clone().apply(&submission) {
                        return Err(Error::Refused(rejection.reason()));
                    }
                    outbox::queue(
                        transaction,
                        Scope::Workspace(workspace),
                        &submission,
                        created,
                    )?;
                    Ok(submission)
                })?;
        let _ = submission;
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

    pub(crate) fn pending_role_raw(
        &self,
        workspace: Id,
        role: Id,
    ) -> Result<(Permissions, Vec<u8>), Error> {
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
        Ok((permissions, stored[2..].to_vec()))
    }
}

fn pending_role_key(workspace: Id, role: Id) -> String {
    let hex = |id: Id| -> String { id.0.iter().map(|b| format!("{b:02x}")).collect() };
    format!("role.{}.{}", hex(workspace), hex(role))
}
