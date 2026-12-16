//! Moving documents and folders, the trash, and permanent deletion
//! (sync, section 8.4; key hierarchy, section 5.5).

use refmd_protocol::authorization::Permission;
use refmd_protocol::federation::TrashAction;
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::{Id, Timestamp};
use rusqlite::params;

use crate::document::KIND_FOLDER;
use crate::{DocumentSummary, Engine, Error, Scope, outbox};

/// A request about a resource that the server must receive on the workspace
/// channel: `trash`, `restore`, or `purge`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerRequest {
    pub id: i64,
    pub workspace: Id,
    pub event: String,
    pub resource: Id,
}

impl ServerRequest {
    /// The operation the request names.
    pub fn operation(&self) -> Option<refmd_protocol::sync::ServerOperation> {
        use refmd_protocol::sync::ServerOperation;
        match self.event.as_str() {
            "trash" => Some(ServerOperation::Trash),
            "restore" => Some(ServerOperation::Restore),
            "purge" => Some(ServerOperation::Purge),
            _ => None,
        }
    }
}

/// How many trash-state pushes after a restore may predate it.
const STALE_PUSHES: u8 = 3;

impl Engine {
    /// Moves a document or folder into the folder `parent`, or to the top
    /// level. A folder cannot move into itself or a folder beneath it.
    pub fn move_document(
        &mut self,
        workspace: Id,
        resource: Id,
        parent: Option<Id>,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.require(workspace, Permission::Edit)?;
        let documents = self.all_documents(workspace)?;
        if let Some(parent) = parent {
            let folder = documents
                .iter()
                .find(|document| document.resource == parent)
                .ok_or(Error::NoWorkspace)?;
            if folder.kind != KIND_FOLDER {
                return Err(Error::Refused("not a folder"));
            }
            // Walk up from the new parent; meeting the resource means a cycle.
            let mut current = Some(parent);
            let mut steps = 0;
            while let Some(id) = current {
                if id == resource {
                    return Err(Error::Refused("a folder cannot move into itself"));
                }
                steps += 1;
                if steps > 1024 {
                    break;
                }
                current = documents
                    .iter()
                    .find(|document| document.resource == id)
                    .and_then(|document| document.parent);
            }
        }
        let before = self.covering_links(workspace, resource)?;
        self.edit_document(workspace, resource, created, |document| {
            document.set_parent(parent)
        })?;
        // A move under different share links replaces the keys of what moved
        // (key hierarchy, sections 5.4 and 5.5), and wraps them for the links
        // that cover it now.
        let after = self.covering_links(workspace, resource)?;
        if before != after {
            let moved = self.subtree(workspace, resource)?;
            self.replace_resource_keys(workspace, &moved, created)?;
            for item in moved {
                self.wrap_for_covering_links(workspace, item, created)?;
            }
        }
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Move,
            resource,
            created,
        )?;
        Ok(())
    }

    /// Moves a document or folder to the trash, with everything beneath it.
    pub fn trash_document(
        &mut self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.require(workspace, Permission::Delete)?;
        self.edit_document(workspace, resource, created, |document| {
            document.set_trashed(Some(created))
        })?;
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Trash,
            resource,
            created,
        )?;
        self.queue_v2_trash_event(workspace, resource, TrashAction::Trash, created)?;
        self.queue_request(workspace, "trash", resource)
    }

    /// Restores a document or folder from the trash.
    pub fn restore_document(
        &mut self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.require(workspace, Permission::Delete)?;
        self.edit_document(workspace, resource, created, |document| {
            document.set_trashed(None)
        })?;
        self.restoring.insert((workspace, resource), STALE_PUSHES);
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Restore,
            resource,
            created,
        )?;
        self.queue_v2_trash_event(workspace, resource, TrashAction::Restore, created)?;
        self.queue_request(workspace, "restore", resource)
    }

    /// Asks the server to delete a document or folder in the trash now. The
    /// server deletes it for members holding `purge`.
    pub fn purge_document(&mut self, workspace: Id, resource: Id) -> Result<(), Error> {
        self.require(workspace, Permission::Purge)?;
        let trashed = self
            .trashed_documents(workspace)?
            .iter()
            .any(|document| document.resource == resource);
        if !trashed {
            return Err(Error::Refused("not in the trash"));
        }
        // What is beneath a folder goes with it. The server deletes only
        // resources marked as in the trash, so each one beneath is moved to
        // the trash with a signed change first, then purged before the
        // folder.
        let descendants = self.descendants(workspace, resource)?;
        let created = self
            .all_documents(workspace)?
            .iter()
            .find(|document| document.resource == resource)
            .and_then(|document| document.trashed)
            .unwrap_or(0);
        for document in &descendants {
            if document.trashed.is_none() {
                self.trash_document(workspace, document.resource, created)?;
            }
        }
        for document in descendants.iter().rev() {
            self.queue_v2_purge_tombstone(workspace, document.resource, created)?;
            self.queue_request(workspace, "purge", document.resource)?;
        }
        self.queue_v2_purge_tombstone(workspace, resource, created)?;
        self.queue_request(workspace, "purge", resource)
    }

    fn queue_v2_trash_event(
        &mut self,
        workspace: Id,
        resource: Id,
        action: TrashAction,
        created: Timestamp,
    ) -> Result<(), Error> {
        let Some(parents) = self
            .workspace(&workspace)
            .filter(|v| v.is_v2())
            .map(|v| v.trash_event_heads(&resource))
        else {
            return Ok(());
        };
        let auth_ref = self.workspace_auth_ref_v2(workspace)?;
        let event =
            self.create_trash_event(workspace, resource, action, parents, auth_ref, created)?;
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![AnyObject::ResourceTrashEvent(event).to_object()],
            },
            created,
        )?;
        Ok(())
    }

    fn queue_v2_purge_tombstone(
        &mut self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
    ) -> Result<(), Error> {
        if !self.workspace(&workspace).is_some_and(|v| v.is_v2()) {
            return Ok(());
        }
        let auth_ref = self.workspace_auth_ref_v2(workspace)?;
        let tombstone = self.create_purge_tombstone(workspace, resource, auth_ref, created)?;
        outbox::queue(
            self.store().connection(),
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![AnyObject::ResourcePurgeTombstone(tombstone).to_object()],
            },
            created,
        )?;
        Ok(())
    }

    /// The resources beneath a folder, as this device knows them, nearest
    /// first.
    fn descendants(&self, workspace: Id, folder: Id) -> Result<Vec<DocumentSummary>, Error> {
        let all = self.all_documents(workspace)?;
        let mut found: Vec<DocumentSummary> = Vec::new();
        let mut frontier = vec![folder];
        while let Some(parent) = frontier.pop() {
            for document in all
                .iter()
                .filter(|document| document.parent == Some(parent))
            {
                if document.resource != folder
                    && !found
                        .iter()
                        .any(|known| known.resource == document.resource)
                {
                    frontier.push(document.resource);
                    found.push(document.clone());
                }
            }
        }
        Ok(found)
    }

    /// The documents and folders in the trash.
    pub fn trashed_documents(&self, workspace: Id) -> Result<Vec<DocumentSummary>, Error> {
        Ok(self
            .all_documents(workspace)?
            .into_iter()
            .filter(|document| document.trashed.is_some())
            .collect())
    }

    /// Forgets a purged resource on this device.
    pub fn forget_document(&mut self, workspace: Id, resource: Id) -> Result<(), Error> {
        // Whatever is still known beneath a purged folder goes with it.
        let mut resources = vec![resource];
        resources.extend(
            self.descendants(workspace, resource)?
                .into_iter()
                .map(|document| document.resource),
        );
        for &r in &resources {
            self.evict_document_batch_state(workspace, r);
        }
        let connection = self.store().connection();
        for resource in resources {
            crate::document::forget(connection, workspace, resource)?;
            connection.execute(
                "DELETE FROM resource_keys WHERE workspace = ?1 AND resource = ?2",
                params![workspace.0.to_vec(), resource.0.to_vec()],
            )?;
            connection.execute(
                "DELETE FROM resource_keys_v2 WHERE workspace = ?1 AND resource = ?2",
                params![workspace.0.as_slice(), resource.0.as_slice()],
            )?;
        }
        Ok(())
    }

    /// Reconciles the server's trash marks with the documents' signed
    /// metadata (sync, section 8.4): a resource the server marks as trashed
    /// whose metadata says it is not is restored on the server, since the
    /// mark alone would let retention delete it. Returns the resources
    /// restored, with the account the server says marked each, if this
    /// account may restore them.
    pub fn reconcile_trash(
        &mut self,
        workspace: Id,
        marked: &[(Id, Id)],
    ) -> Result<Vec<(Id, Id)>, Error> {
        if self.require(workspace, Permission::Delete).is_err() {
            return Ok(Vec::new());
        }
        let documents = self.all_documents(workspace)?;
        let queued: Vec<ServerRequest> = self.pending_requests()?;
        // A restore the server has handled is no longer listed; until then,
        // a few pushes queued before it may still list the resource.
        self.restoring.retain(|(restored_in, resource), _| {
            *restored_in != workspace || marked.iter().any(|(marked, _)| marked == resource)
        });
        let mut restored = Vec::new();
        for (resource, by) in marked {
            let Some(document) = documents
                .iter()
                .find(|document| document.resource == *resource)
            else {
                continue;
            };
            let pending = queued
                .iter()
                .any(|request| request.workspace == workspace && request.resource == *resource);
            if document.trashed.is_none() && !pending {
                if let Some(remaining) = self.restoring.get_mut(&(workspace, *resource))
                    && *remaining > 0
                {
                    // Probably a push from before this device's restore.
                    *remaining -= 1;
                    continue;
                }
                self.queue_request(workspace, "restore", *resource)?;
                restored.push((*resource, *by));
            }
        }
        Ok(restored)
    }

    /// Signs a request for an operation the server enforces, at `created`,
    /// with this device's signer in the latest verified state (wire format,
    /// section 8.8). `content` is the publication hash for `publish`.
    pub fn sign_server_request(
        &self,
        workspace: Id,
        resource: Id,
        operation: refmd_protocol::sync::ServerOperation,
        content: Option<refmd_protocol::wire::Hash>,
        created: Timestamp,
    ) -> Result<refmd_protocol::sync::ServerRequest, Error> {
        let (keys, signer) = self.request_signer(workspace)?;
        Ok(refmd_protocol::sync::ServerRequestContent {
            workspace,
            resource,
            operation,
            created,
            content: content.unwrap_or(refmd_protocol::wire::Hash::ZERO),
            signer,
        }
        .sign(&keys.signing)?)
    }

    /// The requests that wait to be sent to the server, oldest first; those
    /// of a forked workspace wait until the fork is dismissed (forks.rs).
    pub fn pending_requests(&self) -> Result<Vec<ServerRequest>, Error> {
        let mut requests = self.queued_requests()?;
        let mut held = Vec::new();
        for request in &requests {
            held.push(self.holds(crate::Scope::Workspace(request.workspace))?);
        }
        let mut held = held.into_iter();
        requests.retain(|_| !held.next().unwrap_or(true));
        Ok(requests)
    }

    fn queued_requests(&self) -> Result<Vec<ServerRequest>, Error> {
        let mut statement = self
            .store()
            .connection()
            .prepare("SELECT id, workspace, event, resource FROM requests ORDER BY id")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        let mut requests = Vec::new();
        for row in rows {
            let (id, workspace, event, resource) = row?;
            if let (Ok(workspace), Ok(resource)) = (workspace.try_into(), resource.try_into()) {
                requests.push(ServerRequest {
                    id,
                    workspace: Id(workspace),
                    event,
                    resource: Id(resource),
                });
            }
        }
        Ok(requests)
    }

    /// Removes a request the server has replied to.
    pub fn remove_request(&mut self, id: i64) -> Result<(), Error> {
        self.store()
            .connection()
            .execute("DELETE FROM requests WHERE id = ?1", [id])?;
        Ok(())
    }

    fn queue_request(&mut self, workspace: Id, event: &str, resource: Id) -> Result<(), Error> {
        self.store().connection().execute(
            "INSERT INTO requests (workspace, event, resource) VALUES (?1, ?2, ?3)",
            params![workspace.0.to_vec(), event, resource.0.to_vec()],
        )?;
        Ok(())
    }

    fn require(&self, workspace: Id, permission: Permission) -> Result<(), Error> {
        let permitted = self
            .permissions(workspace)
            .is_some_and(|permissions| permissions.contains(permission));
        if permitted {
            Ok(())
        } else {
            Err(Error::Refused("permission"))
        }
    }
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
