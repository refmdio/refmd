use refmd_protocol::federation::{
    ContentHeaderV2, ResourceKeysV2, build_resource_key_item_v2, seal_update_batch_v2,
};
use refmd_protocol::keys::crdt_peer;
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{AuthorizationRef, Hash, Id, Signer, Timestamp};
use rusqlite::params;

use crate::federation::{random_key, resource_wrap_base};
use crate::{Error, Scope, counters, document, outbox};

use super::{Engine, Read};

impl Engine {
    /// This device's keys and `Signer` for protocol-shared signed requests
    /// (`ServerRequest`, `Invitation`) on both legacy v1 and v2 workspaces.
    pub(crate) fn request_signer(
        &self,
        workspace: Id,
    ) -> Result<(crate::account::DeviceKeys, Signer), Error> {
        let (keys, certificate, _account, log) = self.identity()?;
        let authorization = if let Some(view) = self.workspaces.get(&workspace) {
            if let Some(legacy) = view.legacy_v1_active() {
                legacy.log().current_ref()
            } else {
                AuthorizationRef {
                    sequence: 0,
                    entry: view
                        .dag()
                        .current_heads()
                        .heads
                        .first()
                        .copied()
                        .unwrap_or(Hash::ZERO),
                }
            }
        } else if let Some(head) = self.pending_auth_head(workspace)? {
            AuthorizationRef {
                sequence: 0,
                entry: head,
            }
        } else {
            return Err(Error::NoWorkspace);
        };
        let signer = Signer {
            certificate,
            account_sequence: log.sequence(),
            authorization,
        };
        Ok((keys, signer))
    }

    /// Creates a document or folder in a workspace and returns its resource.
    pub fn create_document(
        &mut self,
        workspace: Id,
        title: &str,
        kind: &str,
        parent: Option<Id>,
        created: Timestamp,
    ) -> Result<Id, Error> {
        let (wk_id, wk) = self
            .active_workspace_key(workspace)?
            .ok_or(Error::Refused("workspace migration required"))?;
        let (device, signer) = self.content_signer(workspace)?;
        let resource = Id::random()?;
        let new_rk = random_key()?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                let wrap_gen = counters::reserve(
                    transaction,
                    &resource_wrap_base(workspace, wk_id),
                    aead::RESOURCE_KEY_V2.as_str(),
                    1,
                )?;
                let item = build_resource_key_item_v2(
                    workspace,
                    resource,
                    wk_id,
                    &wk,
                    &new_rk,
                    &[],
                    &signer.certificate,
                    wrap_gen,
                    0,
                )?;
                let rk_id = item.key_id;
                let keys_batch = ResourceKeysV2::sign(
                    workspace,
                    wk_id,
                    signer.clone(),
                    vec![item],
                    &device.signing,
                )?;

                let mut doc = document::Document::new(crdt_peer(resource, &signer.certificate))?;
                doc.set_title(title)?;
                doc.set_meta("type", kind)?;
                if let Some(parent) = parent {
                    doc.set_meta("parent", parent.0.to_vec())?;
                }
                let updates = doc.take_update()?.expect("initial metadata");
                let sequence =
                    counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
                let mut base = b"update-v2:".to_vec();
                base.extend_from_slice(&workspace.0);
                base.extend_from_slice(&resource.0);
                base.extend_from_slice(&rk_id.0);
                let generation =
                    counters::reserve(transaction, &base, aead::UPDATE_BATCH_V2.as_str(), 1)?;
                let header = ContentHeaderV2 {
                    workspace,
                    resource,
                    resource_key_id: rk_id,
                    signer: signer.clone(),
                    sequence,
                };
                let batch =
                    seal_update_batch_v2(header, &updates, &new_rk, &device.signing, generation)?;
                transaction.execute(
                "INSERT OR IGNORE INTO resource_keys_v2 (workspace, resource, key_id, key, poisoned)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![
                    workspace.0.as_slice(),
                    resource.0.as_slice(),
                    rk_id.0.as_slice(),
                    new_rk.as_slice()
                ],
            )?;
                document::save(transaction, workspace, resource, &mut doc)?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![
                            AnyObject::ResourceKeysV2(keys_batch).to_object(),
                            AnyObject::UpdateBatchV2(batch).to_object(),
                        ],
                    },
                    created,
                )?;
                Ok(())
            })?;
        if parent.is_some() {
            self.wrap_for_covering_links(workspace, resource, created)?;
        }
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Create,
            resource,
            created,
        )?;
        Ok(resource)
    }

    /// Edits a document's body with `edit` and queues the change.
    pub fn edit_document(
        &mut self,
        workspace: Id,
        resource: Id,
        created: Timestamp,
        edit: impl FnOnce(&crate::document::Document) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let (_, own_cert, _, _) = self.identity()?;
        let mut document = self.take_hot_document(workspace, resource, &own_cert)?;
        edit(&document)?;
        let Some(update) = document.take_update()? else {
            self.put_hot_document(workspace, resource, own_cert, document);
            return Ok(());
        };
        let result = if let Some((rk_id, rk)) = self.reusable_resource_key(workspace, resource)? {
            self.commit_document_with_key(
                workspace,
                resource,
                rk_id,
                &rk,
                created,
                &mut document,
                &update,
            )
        } else {
            let (wk_id, wk) = self
                .active_workspace_key(workspace)?
                .ok_or(Error::Refused("workspace migration required"))?;
            self.commit_document_updates(
                workspace,
                resource,
                wk_id,
                &wk,
                created,
                &mut document,
                &update,
            )
        };
        if result.is_ok() {
            self.put_hot_document(workspace, resource, own_cert, document);
        }
        result
    }

    /// Replaces the body of a document with `text`, queuing only the span
    /// that changed. Returns whether anything changed.
    pub fn set_document_text(
        &mut self,
        workspace: Id,
        resource: Id,
        text: &str,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let mut changed = false;
        self.edit_document(workspace, resource, created, |document| {
            changed = document.replace_body(text)?;
            Ok(())
        })?;
        Ok(changed)
    }

    /// Renames a document or folder.
    pub fn rename_document(
        &mut self,
        workspace: Id,
        resource: Id,
        title: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        self.edit_document(workspace, resource, created, |document| {
            document.set_title(title)
        })?;
        self.record_audit(
            workspace,
            refmd_protocol::content::AuditOperation::Rename,
            resource,
            created,
        )?;
        Ok(())
    }

    /// The body of a document as stored on this device.
    pub fn document_text(&self, workspace: Id, resource: Id) -> Result<String, Error> {
        let (_, certificate, _, _) = self.identity()?;
        self.with_hot_document(workspace, resource, &certificate, |doc| {
            Ok(doc.body().to_string())
        })
    }

    /// Unwraps the resource keys of an admitted batch with the workspace keys
    /// this device holds.
    pub(crate) fn receive_legacy_resource_keys(
        &mut self,
        workspace: Id,
        keys: &refmd_protocol::keys::ResourceKeys,
    ) -> Result<Vec<Id>, Error> {
        let epoch = keys.batch.tbs.epoch;
        let Some(workspace_key) = self.workspace_key(workspace, epoch)? else {
            return Ok(Vec::new());
        };
        let mut resources = Vec::new();
        for item in &keys.items {
            if let Ok(key) = item.unwrap_key(workspace, &workspace_key) {
                crate::document::store_resource_key(
                    self.store.connection(),
                    workspace,
                    item.resource,
                    item.version,
                    &key,
                )?;
                resources.push(item.resource);
            }
        }
        Ok(resources)
    }

    /// Imports an admitted update batch of another sender. While a batch of
    /// objects is taken in, the document is kept to be stored at its end.
    pub(crate) fn receive_legacy_update_batch(
        &mut self,
        workspace: Id,
        batch: &refmd_protocol::content::UpdateBatch,
    ) -> Result<Read, Error> {
        let header = &batch.tbs.header;
        // A device waiting to be added reads updates once it is added.
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(Read::NeedsKey);
        };
        if header.signer.certificate == own_certificate {
            return Ok(Read::Unchanged);
        }
        let Some(key) = crate::document::resource_key(
            self.store.connection(),
            workspace,
            header.resource,
            header.key_version,
        )?
        else {
            return Ok(Read::NeedsKey);
        };
        let Some(legacy) = self
            .workspaces
            .get(&workspace)
            .and_then(|view| view.frozen_legacy_v1())
        else {
            return Ok(Read::NeedsKey);
        };
        let context = refmd_protocol::acceptance::Context::new(legacy.log(), legacy.directory());
        let signing_key = context
            .signer(&header.signer)
            .map_err(|_| Error::Internal("signer"))?
            .signing_key
            .clone();
        let mut document = self.take_document(workspace, header.resource, &own_certificate)?;
        let imported = crate::document::import_unsaved(&mut document, batch, &signing_key, &key);
        self.put_document(
            workspace,
            header.resource,
            document,
            matches!(imported, Ok(true)),
        )?;
        Ok(if imported? {
            Read::Imported
        } else {
            Read::Unchanged
        })
    }

    /// The document of a resource, from the batch being taken in or the
    /// store.
    pub(crate) fn take_document(
        &mut self,
        workspace: Id,
        resource: Id,
        own_certificate: &Hash,
    ) -> Result<crate::document::Document, Error> {
        self.invalidate_hot_document(workspace, resource);
        match self
            .batch_documents
            .as_mut()
            .and_then(|documents| documents.remove(&(workspace, resource)))
        {
            Some(document) => Ok(document),
            None => crate::document::load(
                self.store.connection(),
                workspace,
                resource,
                own_certificate,
            ),
        }
    }

    /// Keeps a document for the end of the batch being taken in, or stores
    /// it at once if it `changed` outside a batch.
    pub(crate) fn put_document(
        &mut self,
        workspace: Id,
        resource: Id,
        mut document: crate::document::Document,
        changed: bool,
    ) -> Result<(), Error> {
        self.invalidate_hot_document(workspace, resource);
        if document.needs_healing_snapshot {
            document.needs_healing_snapshot = false;
            self.healing_snapshots.insert((workspace, resource));
            self.snapshot_candidates.insert((workspace, resource));
        }
        match &mut self.batch_documents {
            Some(documents) => {
                documents.insert((workspace, resource), document);
            }
            None if changed => {
                crate::document::save(self.store.connection(), workspace, resource, &mut document)?;
            }
            None => {}
        }
        Ok(())
    }
}
