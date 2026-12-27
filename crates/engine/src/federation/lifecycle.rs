//! Persistent trash/purge events and stale-branch / eclipse warnings.

use refmd_protocol::federation::{
    AuthorizationRefV2, ResourcePurgeTombstone, ResourcePurgeTombstoneContent, ResourceTrashEvent,
    ResourceTrashEventContent, SignerV2, TrashAction,
};
use refmd_protocol::wire::label::signature as sig_label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id, Timestamp};
use rusqlite::params;

use super::{FederationWarning, STALE_BRANCH_WARNING};
use crate::account::device_keys;
use crate::secrets::{self, name};
use crate::{Engine, Error};

impl Engine {
    /// Creates a signed persistent `ResourceTrashEvent` (replaces wall-clock
    /// `ServerRequest` for trash/restore in federated v2 workspaces).
    pub(crate) fn create_trash_event(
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
    pub(crate) fn create_purge_tombstone(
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

    /// Persists a stale-branch / eclipse warning for UI display.
    pub(crate) fn record_eclipse_warning(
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
    #[cfg(test)]
    pub(crate) fn eclipse_warnings(&self, workspace: Id) -> Result<Vec<FederationWarning>, Error> {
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
}
