//! Encrypted attachment reading and chunk upload/download for a share-link guest.

use super::*;

/// The resource of a content change, as stored for rereading.
pub(super) fn content_resource(object: &Object) -> Option<Id> {
    match object.parse().ok()? {
        AnyObject::UpdateBatch(batch) => Some(batch.tbs.header.resource),
        AnyObject::Snapshot(snapshot) => Some(snapshot.tbs.header.resource),
        AnyObject::AttachmentManifest(manifest) => Some(manifest.tbs.header.resource),
        AnyObject::CommentEvent(event) => Some(event.tbs.header.resource),
        _ => None,
    }
}

impl GuestEngine {
    /// The relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for `resource`.
    pub fn document_attachments(&self, resource: Id) -> Result<BTreeMap<String, Id>, Error> {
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
        use refmd_protocol::content::{ContentHeader, seal_attachment};

        if self.level() != ShareLevel::Edit {
            return Err(Error::Refused("the link does not allow editing"));
        }
        if self.revoked() {
            return Err(Error::Refused("the link is revoked"));
        }
        if data.len() > crate::attachments::MAX_ATTACHMENT {
            return Err(Error::Refused("too_large"));
        }
        let signer = self.signer()?;
        let (version, key) = self.current_key(resource, signer.authorization.sequence)?;
        let workspace = self.workspace;
        let attachment = Id::random()?;
        let count = data
            .len()
            .div_ceil(refmd_protocol::content::CHUNK_SIZE)
            .max(1) as u32;
        let signing = &self.signing;
        self.store.transaction(|transaction| -> Result<(), Error> {
            let sequence = counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
            let mut base = b"attachment".to_vec();
            base.extend_from_slice(&workspace.0);
            base.extend_from_slice(&resource.0);
            base.extend_from_slice(&version.to_be_bytes());
            let generation =
                counters::reserve(transaction, &base, aead::ATTACHMENT_CHUNK.as_str(), count)?;
            let header = ContentHeader {
                workspace,
                resource,
                key_version: version,
                signer,
                sequence,
            };
            let sealed = seal_attachment(header, attachment, data, &key, generation, signing)?;
            for (index, chunk) in sealed.chunks.chunks.iter().enumerate() {
                crate::attachments::store_chunk(
                    transaction,
                    workspace,
                    attachment,
                    index as u32,
                    chunk,
                    false,
                    created,
                )?;
            }
            transaction.execute(
                "INSERT INTO attachment_uploads (workspace, attachment, manifest, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    workspace.0.to_vec(),
                    attachment.0.to_vec(),
                    encode(&sealed.manifest),
                    created as i64
                ],
            )?;
            Ok(())
        })?;
        Ok(attachment)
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
        let mut statement = self.store.connection().prepare(
            "SELECT c.workspace, c.attachment, c.chunk, c.ciphertext FROM attachment_chunks c
             JOIN attachment_uploads u ON u.workspace = c.workspace AND u.attachment = c.attachment
             WHERE c.uploaded = 0 ORDER BY u.created_at, c.chunk",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        let mut chunks = Vec::new();
        for row in rows {
            let (workspace, attachment, index, bytes) = row?;
            if let (Ok(workspace), Ok(attachment)) = (workspace.try_into(), attachment.try_into()) {
                chunks.push(crate::attachments::PendingChunk {
                    workspace: Id(workspace),
                    attachment: Id(attachment),
                    index: index as u32,
                    bytes,
                });
            }
        }
        Ok(chunks)
    }

    /// Records that the server stored a chunk; once every chunk of an
    /// attachment is stored, queues its manifest.
    pub fn chunk_uploaded(
        &mut self,
        attachment: Id,
        index: u32,
        created: Timestamp,
    ) -> Result<(), Error> {
        use refmd_protocol::content::AttachmentManifest;

        let workspace = self.workspace;
        let connection = self.store.connection();
        connection.execute(
            "UPDATE attachment_chunks SET uploaded = 1
             WHERE workspace = ?1 AND attachment = ?2 AND chunk = ?3",
            params![workspace.0.to_vec(), attachment.0.to_vec(), index as i64],
        )?;
        let remaining: i64 = connection.query_row(
            "SELECT count(*) FROM attachment_chunks
             WHERE workspace = ?1 AND attachment = ?2 AND uploaded = 0",
            params![workspace.0.to_vec(), attachment.0.to_vec()],
            |row| row.get(0),
        )?;
        if remaining > 0 {
            return Ok(());
        }
        let manifest: Option<Vec<u8>> = connection
            .query_row(
                "SELECT manifest FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
                params![workspace.0.to_vec(), attachment.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(manifest) = manifest else {
            return Ok(());
        };
        let manifest: AttachmentManifest = decode(&manifest)?;
        self.store.transaction(|transaction| -> Result<(), Error> {
            outbox::queue(
                transaction,
                Scope::Workspace(workspace),
                &Submission {
                    objects: vec![AnyObject::AttachmentManifest(manifest).to_object()],
                },
                created,
            )?;
            transaction.execute(
                "DELETE FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
                params![workspace.0.to_vec(), attachment.0.to_vec()],
            )?;
            Ok(())
        })
    }

    /// The chunks of an attachment that this guest lacks, by index.
    pub fn missing_chunks(&self, attachment: Id) -> Result<Vec<u32>, Error> {
        let Some((manifest, _)) = self.manifest(attachment)? else {
            return Ok(Vec::new());
        };
        let mut missing = Vec::new();
        for index in 0..manifest.tbs.chunk_count {
            if crate::attachments::load_chunk(
                self.store.connection(),
                self.workspace,
                attachment,
                index,
            )?
            .is_none()
            {
                missing.push(index);
            }
        }
        Ok(missing)
    }

    /// Keeps a downloaded chunk.
    pub fn store_downloaded_chunk(
        &self,
        attachment: Id,
        index: u32,
        bytes: &[u8],
        accessed: Timestamp,
    ) -> Result<(), Error> {
        let chunk: refmd_protocol::wire::AeadCiphertext = decode(bytes)?;
        crate::attachments::store_chunk(
            self.store.connection(),
            self.workspace,
            attachment,
            index,
            &chunk,
            true,
            accessed,
        )
    }

    /// What this guest holds of an attachment, or `None` if its manifest
    /// isn't here.
    pub fn attachment_status(
        &self,
        attachment: Id,
    ) -> Result<Option<crate::attachments::AttachmentStatus>, Error> {
        let Some((manifest, _)) = self.manifest(attachment)? else {
            return Ok(None);
        };
        let chunks = manifest.tbs.chunk_count;
        let mut held = 0;
        let mut size = 0u64;
        for index in 0..chunks {
            if let Some(chunk) = crate::attachments::load_chunk(
                self.store.connection(),
                self.workspace,
                attachment,
                index,
            )? {
                held += 1;
                size += chunk
                    .ciphertext
                    .len()
                    .saturating_sub(crate::attachments::TAG_LENGTH) as u64;
            }
        }
        Ok(Some(crate::attachments::AttachmentStatus {
            chunks,
            held,
            size: (held == chunks).then_some(size),
        }))
    }

    /// The decrypted contents of an attachment, once every chunk is held.
    pub fn attachment_data(&self, attachment: Id) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        use refmd_protocol::content::{AttachmentChunks, SealedAttachment, open_attachment};

        let Some((manifest, signing_key)) = self.manifest(attachment)? else {
            return Ok(None);
        };
        let mut chunks = Vec::with_capacity(manifest.tbs.chunk_count as usize);
        for index in 0..manifest.tbs.chunk_count {
            match crate::attachments::load_chunk(
                self.store.connection(),
                self.workspace,
                attachment,
                index,
            )? {
                Some(chunk) => chunks.push(chunk),
                None => return Ok(None),
            }
        }
        let header = &manifest.tbs.header;
        let key = document::resource_key(
            self.store.connection(),
            self.workspace,
            header.resource,
            header.key_version,
        )?
        .ok_or(Error::NoWorkspace)?;
        let sealed = SealedAttachment {
            manifest,
            chunks: AttachmentChunks { chunks },
        };
        Ok(Some(open_attachment(&sealed, &signing_key, &key)?))
    }

    /// Records that the guest opened an attachment at `accessed`.
    pub fn touch_attachment(&self, attachment: Id, accessed: Timestamp) -> Result<(), Error> {
        self.store.connection().execute(
            "UPDATE attachment_chunks SET accessed_at = max(accessed_at, ?3)
             WHERE workspace = ?1 AND attachment = ?2",
            params![
                self.workspace.0.to_vec(),
                attachment.0.to_vec(),
                accessed as i64
            ],
        )?;
        Ok(())
    }

    fn manifest(
        &self,
        attachment: Id,
    ) -> Result<
        Option<(
            refmd_protocol::content::AttachmentManifest,
            SignaturePublicKey,
        )>,
        Error,
    > {
        let found = self.find_manifest(attachment)?;
        if let Some((manifest, _)) = &found
            && manifest.tbs.chunk_count > crate::attachments::MAX_CHUNKS
        {
            return Err(Error::Refused("attachment larger than 100 MiB"));
        }
        Ok(found)
    }

    fn find_manifest(
        &self,
        attachment: Id,
    ) -> Result<
        Option<(
            refmd_protocol::content::AttachmentManifest,
            SignaturePublicKey,
        )>,
        Error,
    > {
        use refmd_protocol::content::AttachmentManifest;

        let own = |manifest: AttachmentManifest| {
            Some((manifest, SignaturePublicKey(self.signing.verifying_key())))
        };
        let connection = self.store.connection();
        let pending: Option<Vec<u8>> = connection
            .query_row(
                "SELECT manifest FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
                params![self.workspace.0.to_vec(), attachment.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(pending) = pending {
            return Ok(own(decode(&pending)?));
        }
        let mut found = None;
        {
            let mut statement = connection.prepare(
                "SELECT object FROM objects WHERE scope_kind = 1 AND scope_id = ?1
                 AND object_type = 27 AND status = ?2 ORDER BY position",
            )?;
            let rows = statement.query_map(
                params![self.workspace.0.to_vec(), Status::Accepted as i64],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            for row in rows {
                if let Ok(AnyObject::AttachmentManifest(manifest)) =
                    decode::<Object>(&row?).and_then(|object| object.parse())
                    && manifest.tbs.attachment == attachment
                {
                    found = Some(manifest);
                    break;
                }
            }
        }
        if found.is_none() {
            for queued in outbox::pending(connection, Scope::Workspace(self.workspace))? {
                for object in &queued.submission.objects {
                    if let Ok(AnyObject::AttachmentManifest(manifest)) = object.parse()
                        && manifest.tbs.attachment == attachment
                    {
                        found = Some(manifest);
                    }
                }
            }
        }
        let Some(manifest) = found else {
            return Ok(None);
        };
        if manifest.tbs.header.signer.certificate == self.certificate_hash {
            return Ok(own(manifest));
        }
        let Some(view) = &self.view else {
            return Ok(None);
        };
        let signer = Context::new(view.log(), view.directory())
            .signer(&manifest.tbs.header.signer)
            .ok()
            .map(|signer| signer.signing_key.clone());
        Ok(signer.map(|key| (manifest, key)))
    }
}
