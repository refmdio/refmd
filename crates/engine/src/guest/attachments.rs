//! Encrypted attachment reading and chunk upload/download for a share-link guest.

use super::*;

/// The resource of a content change, as stored for rereading.
pub(super) fn content_resource(object: &Object) -> Option<Id> {
    match object.parse().ok()? {
        AnyObject::UpdateBatch(batch) => Some(batch.tbs.header.resource),
        AnyObject::Snapshot(snapshot) => Some(snapshot.tbs.header.resource),
        AnyObject::AttachmentManifest(manifest) => Some(manifest.tbs.header.resource),
        AnyObject::CommentEvent(event) => Some(event.tbs.header.resource),
        AnyObject::UpdateBatchV2(batch) => Some(batch.tbs.header.resource),
        AnyObject::SnapshotV2(snapshot) => Some(snapshot.tbs.header.resource),
        AnyObject::AttachmentManifestV2(manifest) => Some(manifest.tbs.header.resource),
        AnyObject::CommentEventV2(event) => Some(event.tbs.header.resource),
        _ => None,
    }
}

impl GuestEngine {
    /// The relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for `resource`.
    pub fn document_attachments(&self, resource: Id) -> Result<BTreeMap<String, Id>, Error> {
        if !self.anchored {
            return Ok(BTreeMap::new());
        }
        let document = document::load(
            self.store.connection(),
            self.workspace,
            resource,
            &self.certificate_hash,
        )?;
        Ok(document.attachments())
    }

    /// Encrypts a file for a shared document at the edit level, keeps its
    /// chunks to upload, and returns the attachment id.
    pub fn add_attachment(
        &mut self,
        resource: Id,
        data: &[u8],
        created: Timestamp,
    ) -> Result<Id, Error> {
        if !self.anchored {
            return Err(Error::NoWorkspace);
        }
        if self.level() != ShareLevel::Edit {
            return Err(Error::Refused("the link does not allow editing"));
        }
        if self.revoked() {
            return Err(Error::Refused("the link is revoked"));
        }
        if data.len() > crate::attachments::MAX_ATTACHMENT {
            return Err(Error::Refused("too_large"));
        }
        let workspace = self.workspace;
        if self.view.as_ref().is_some_and(|v| v.is_v2()) {
            let signer = self.signer_v2()?;
            let (rk_id, key) = self.current_key_v2(resource)?;
            return crate::attachments::seal_and_store_attachment_v2(
                &mut self.store,
                workspace,
                resource,
                rk_id,
                &key,
                signer,
                &self.signing,
                data,
                created,
            );
        }
        let signer = self.signer()?;
        let (version, key) = self.current_key(resource, signer.authorization.sequence)?;
        crate::attachments::seal_and_store_attachment(
            &mut self.store,
            workspace,
            resource,
            version,
            &key,
            signer,
            &self.signing,
            data,
            created,
        )
    }

    /// Encrypts a file for a shared document and registers its relative path
    /// (`./attachments/<unique>`) inside the document's collaborative state.
    pub fn add_named_attachment(
        &mut self,
        resource: Id,
        name: &str,
        data: &[u8],
        created: Timestamp,
    ) -> Result<(Id, String), Error> {
        let attachment = self.add_attachment(resource, data, created)?;
        let mut relative_path = String::new();
        self.edit_document(resource, created, |doc| {
            relative_path = doc.register_attachment(name, attachment)?;
            Ok(())
        })?;
        Ok((attachment, relative_path))
    }

    /// The chunks that wait to be uploaded, oldest attachment first.
    pub fn pending_chunks(&self) -> Result<Vec<crate::attachments::PendingChunk>, Error> {
        crate::attachments::pending_chunks_in(self.store.connection())
    }

    /// Records that the server stored a chunk; once every chunk of an
    /// attachment is stored, queues its manifest.
    pub fn chunk_uploaded(
        &mut self,
        attachment: Id,
        index: u32,
        created: Timestamp,
    ) -> Result<(), Error> {
        crate::attachments::mark_chunk_uploaded(
            &mut self.store,
            self.workspace,
            attachment,
            index,
            created,
        )
    }

    /// The chunks of an attachment that this guest lacks, by index.
    pub fn missing_chunks(&self, attachment: Id) -> Result<Vec<u32>, Error> {
        if !self.anchored {
            return Ok(Vec::new());
        }
        let Some((manifest, _)) = self.manifest(attachment)? else {
            return Ok(Vec::new());
        };
        crate::attachments::missing_chunks_for(
            self.store.connection(),
            self.workspace,
            attachment,
            manifest.chunk_count(),
        )
    }

    /// Keeps a downloaded chunk.
    pub fn store_downloaded_chunk(
        &self,
        attachment: Id,
        index: u32,
        bytes: &[u8],
        accessed: Timestamp,
    ) -> Result<(), Error> {
        crate::attachments::store_downloaded_chunk_in(
            self.store.connection(),
            self.workspace,
            attachment,
            index,
            bytes,
            accessed,
        )
    }

    /// What this guest holds of an attachment, or `None` if its manifest
    /// isn't here.
    pub fn attachment_status(
        &self,
        attachment: Id,
    ) -> Result<Option<crate::attachments::AttachmentStatus>, Error> {
        if !self.anchored {
            return Ok(None);
        }
        let Some((manifest, _)) = self.manifest(attachment)? else {
            return Ok(None);
        };
        crate::attachments::attachment_status_for(
            self.store.connection(),
            self.workspace,
            attachment,
            manifest.chunk_count(),
        )
        .map(Some)
    }

    /// The decrypted contents of an attachment, once every chunk is held.
    pub fn attachment_data(&self, attachment: Id) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        if !self.anchored {
            return Ok(None);
        }
        let Some((manifest, signing_key)) = self.manifest(attachment)? else {
            return Ok(None);
        };
        crate::attachments::open_attachment_data(
            self.store.connection(),
            self.workspace,
            attachment,
            manifest,
            &signing_key,
        )
    }

    /// Records that the guest opened an attachment at `accessed`.
    pub fn touch_attachment(&self, attachment: Id, accessed: Timestamp) -> Result<(), Error> {
        crate::attachments::touch_attachment_in(
            self.store.connection(),
            self.workspace,
            attachment,
            accessed,
        )
    }

    fn manifest(
        &self,
        attachment: Id,
    ) -> Result<
        Option<(
            crate::attachments::AnyAttachmentManifest,
            SignaturePublicKey,
        )>,
        Error,
    > {
        crate::attachments::find_manifest_in(
            self.store.connection(),
            self.workspace,
            attachment,
            self.certificate_hash,
            &self.signing,
            self.view.as_ref(),
            crate::attachments::MAX_CHUNKS,
        )
    }
}
