//! Attachments (sync, section 12): files embedded in documents, encrypted in
//! chunks of at most 1 MiB under the attachment key of the document's key
//! version. Chunks are uploaded over HTTPS before the signed manifest is
//! submitted, and downloaded on demand into the local chunk cache, whose
//! least recently opened attachments are evicted beyond a size limit
//! (docs/storage.md, section 6).

use refmd_protocol::acceptance::Context;
use refmd_protocol::content::{
    AttachmentChunks, AttachmentManifest, SealedAttachment, open_attachment,
};
use refmd_protocol::federation::{
    AttachmentManifestV2, ContentHeaderV2, FederatedWorkspaceView, SealedAttachmentV2, SignerV2,
    open_attachment_v2, seal_attachment_v2,
};
use refmd_protocol::sync::{AnyObject, Object, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{
    AeadCiphertext, Hash, Id, SignaturePublicKey, Timestamp, decode, encode,
};
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use crate::federation::load_resource_key_in;
use crate::{Engine, Error, Scope, counters, document, outbox};

/// Either a legacy v1 or a v2 attachment manifest.
#[derive(Clone, Debug)]
pub(crate) enum AnyAttachmentManifest {
    V1(AttachmentManifest),
    V2(AttachmentManifestV2),
}

impl AnyAttachmentManifest {
    pub(crate) fn chunk_count(&self) -> u32 {
        match self {
            Self::V1(m) => m.tbs.chunk_count,
            Self::V2(m) => m.tbs.chunk_count,
        }
    }

    pub(crate) fn signer_certificate(&self) -> Hash {
        match self {
            Self::V1(m) => m.tbs.header.signer.certificate,
            Self::V2(m) => m.tbs.header.signer.certificate,
        }
    }
}

/// The largest attachment a client sends.
pub const MAX_ATTACHMENT: usize = 100 * 1024 * 1024;

/// The most chunks an attachment has: 100 MiB in chunks of 1 MiB. A manifest
/// naming more is refused before anything is allocated or fetched for it.
pub const MAX_CHUNKS: u32 = 100;

/// The length of the authentication tag that each encrypted chunk carries
/// after its plaintext (AES-256-GCM).
pub(crate) const TAG_LENGTH: usize = 16;

/// The default size of the attachment chunk cache of a native client.
#[cfg(not(target_arch = "wasm32"))]
pub const DEFAULT_CACHE_LIMIT: u64 = 1024 * 1024 * 1024;

/// The device setting that changes the cache's size limit, in bytes.
pub const CACHE_LIMIT_SETTING: &str = "attachment-cache-limit";

/// One attachment referenced by a document in a workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceAttachmentSummary {
    pub resource: Id,
    pub document_title: String,
    pub attachment: Id,
    pub path: String,
    pub chunks: u32,
    pub size: Option<u64>,
}

/// What this device holds of an attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachmentStatus {
    /// The chunks the signed manifest names.
    pub chunks: u32,
    /// The chunks this device holds.
    pub held: u32,
    /// The size of the contents, once every chunk is here.
    pub size: Option<u64>,
}

/// A chunk that waits to be uploaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingChunk {
    pub workspace: Id,
    pub attachment: Id,
    pub index: u32,
    pub bytes: Vec<u8>,
}

impl Engine {
    /// Encrypts a file for a document, keeps its chunks to upload, and
    /// returns the attachment, which the document refers to as
    /// `attachment:{id}`.
    pub fn add_attachment(
        &mut self,
        workspace: Id,
        resource: Id,
        data: &[u8],
        created: Timestamp,
    ) -> Result<Id, Error> {
        if data.len() > self.max_attachment_bytes() {
            return Err(Error::Refused("too_large"));
        }
        if let Some((rk_id, rk)) = self.reusable_resource_key(workspace, resource)? {
            let (keys, signer) = self.content_signer(workspace)?;
            return seal_and_store_attachment(
                self.store_mut(),
                workspace,
                resource,
                rk_id,
                &rk,
                signer,
                &keys.signing,
                data,
                created,
            );
        }
        let (wk_id, wk) = self
            .active_workspace_key(workspace)?
            .ok_or(Error::Refused("workspace migration required"))?;
        let (rk_id, rk) = self.ensure_resource_key(workspace, resource, wk_id, &wk, created)?;
        let (keys, signer) = self.content_signer(workspace)?;
        seal_and_store_attachment(
            self.store_mut(),
            workspace,
            resource,
            rk_id,
            &rk,
            signer,
            &keys.signing,
            data,
            created,
        )
    }

    /// Encrypts a file for a document and registers its relative path
    /// (`./attachments/<unique>`) inside the document's collaborative state.
    pub fn add_named_attachment(
        &mut self,
        workspace: Id,
        resource: Id,
        name: &str,
        data: &[u8],
        created: Timestamp,
    ) -> Result<(Id, String), Error> {
        let attachment = self.add_attachment(workspace, resource, data, created)?;
        let mut relative_path = String::new();
        self.edit_document(workspace, resource, created, |doc| {
            relative_path = doc.register_attachment(name, attachment)?;
            Ok(())
        })?;
        Ok((attachment, relative_path))
    }

    /// The relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers for `resource`.
    pub fn document_attachments(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<std::collections::BTreeMap<String, Id>, Error> {
        let certificate = self.own_certificate()?.ok_or(Error::NoAccount)?;
        let document =
            document::load(self.store().connection(), workspace, resource, &certificate)?;
        Ok(document.attachments())
    }

    /// Lists every attachment referenced by documents in `workspace`, largest
    /// known size first.
    pub fn workspace_attachments(
        &self,
        workspace: Id,
    ) -> Result<Vec<WorkspaceAttachmentSummary>, Error> {
        let documents = self.documents(workspace)?;
        let mut referenced = Vec::new();
        for doc in documents {
            if doc.kind == crate::document::KIND_FOLDER {
                continue;
            }
            let Ok(map) = self.document_attachments(workspace, doc.resource) else {
                continue;
            };
            for (path, attachment) in map {
                referenced.push((doc.resource, doc.title.clone(), path, attachment));
            }
        }
        if referenced.is_empty() {
            return Ok(Vec::new());
        }
        // Load all manifests of `workspace` once up front via
        // `objects_by_scope_type_pos` instead of scanning per attachment.
        let manifests = self.workspace_manifest_chunk_counts(workspace)?;
        let connection = self.store().connection();
        let mut items = Vec::with_capacity(referenced.len());
        for (resource, document_title, path, attachment) in referenced {
            let status = manifests.get(&attachment).and_then(|&chunk_count| {
                attachment_status_for(connection, workspace, attachment, chunk_count).ok()
            });
            items.push(WorkspaceAttachmentSummary {
                resource,
                document_title,
                attachment,
                path,
                chunks: status.map_or(0, |s| s.chunks),
                size: status.and_then(|s| s.size),
            });
        }
        items.sort_by(|a, b| {
            b.size
                .unwrap_or(0)
                .cmp(&a.size.unwrap_or(0))
                .then(b.chunks.cmp(&a.chunks))
                .then(a.path.cmp(&b.path))
        });
        Ok(items)
    }

    /// Resolves valid manifest chunk counts for all attachments in `workspace`
    /// in a single indexed pass over `attachment_uploads`, `objects`, and `outbox`.
    fn workspace_manifest_chunk_counts(
        &self,
        workspace: Id,
    ) -> Result<std::collections::BTreeMap<Id, u32>, Error> {
        let mut counts = std::collections::BTreeMap::new();
        let Ok((_, own_certificate, _, _)) = self.identity() else {
            return Ok(counts);
        };
        let connection = self.store().connection();
        let view = self.workspace(&workspace);
        let max_chunks = self.max_attachment_chunks();

        let valid_chunks = |manifest: &AnyAttachmentManifest| -> Option<u32> {
            let count = manifest.chunk_count();
            if count > max_chunks {
                return None;
            }
            if manifest.signer_certificate() == own_certificate {
                return Some(count);
            }
            let view = view?;
            let has_signer = match manifest {
                AnyAttachmentManifest::V1(m) => view.frozen_legacy_v1().is_some_and(|legacy| {
                    Context::new(legacy.log(), legacy.directory())
                        .signer(&m.tbs.header.signer)
                        .is_ok()
                }),
                AnyAttachmentManifest::V2(m) => {
                    view.signer_public_key_v2(&m.tbs.header.signer).is_some()
                }
            };
            has_signer.then_some(count)
        };

        // 1. Local pending uploads take first precedence (matching `find_manifest_in`).
        {
            let mut stmt = connection.prepare_cached(
                "SELECT attachment, manifest FROM attachment_uploads WHERE workspace = ?1",
            )?;
            let rows = stmt.query_map([workspace.0.as_slice()], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?;
            for row in rows {
                let (raw_att, raw_manifest) = row?;
                if let (Ok(arr), Ok(manifest)) = (
                    <[u8; 16]>::try_from(raw_att.as_slice()),
                    parse_stored_upload_manifest(&raw_manifest),
                ) && manifest.chunk_count() <= max_chunks
                {
                    counts.insert(Id(arr), manifest.chunk_count());
                }
            }
        }

        // 2. Accepted manifests in `objects` via `objects_by_scope_type_pos`,
        //    sorted by position so the earliest accepted manifest wins.
        {
            let mut stmt = connection.prepare_cached(
                "SELECT position, part, object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1
                   AND object_type IN (?2, ?3) AND status = ?4",
            )?;
            let rows = stmt.query_map(
                params![
                    workspace.0.as_slice(),
                    refmd_protocol::sync::ObjectType::AttachmentManifest.value() as i64,
                    refmd_protocol::sync::ObjectType::AttachmentManifestV2.value() as i64,
                    crate::engine::Status::Accepted as i64,
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )?;
            let mut raw_rows = Vec::new();
            for row in rows {
                raw_rows.push(row?);
            }
            raw_rows.sort_by_key(|(pos, part, _)| (*pos, *part));
            for (_, _, bytes) in raw_rows {
                let parsed = match decode::<Object>(&bytes).and_then(|o| o.parse()) {
                    Ok(AnyObject::AttachmentManifest(m)) => {
                        Some((m.tbs.attachment, AnyAttachmentManifest::V1(m)))
                    }
                    Ok(AnyObject::AttachmentManifestV2(m)) => {
                        Some((m.tbs.attachment, AnyAttachmentManifest::V2(m)))
                    }
                    _ => None,
                };
                if let Some((att, manifest)) = parsed
                    && !counts.contains_key(&att)
                    && let Some(c) = valid_chunks(&manifest)
                {
                    counts.insert(att, c);
                }
            }
        }

        // 3. Queued manifests in `outbox`.
        for queued in outbox::pending(connection, Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                let parsed = match object.parse() {
                    Ok(AnyObject::AttachmentManifest(m)) => {
                        Some((m.tbs.attachment, AnyAttachmentManifest::V1(m)))
                    }
                    Ok(AnyObject::AttachmentManifestV2(m)) => {
                        Some((m.tbs.attachment, AnyAttachmentManifest::V2(m)))
                    }
                    _ => None,
                };
                if let Some((att, manifest)) = parsed
                    && !counts.contains_key(&att)
                    && let Some(c) = valid_chunks(&manifest)
                {
                    counts.insert(att, c);
                }
            }
        }

        Ok(counts)
    }

    /// Detaches `attachment` from `resource`'s collaborative attachment map and
    /// removes its locally cached chunks when no document in `workspace`
    /// references it anymore. Returns `true` if the attachment was detached.
    pub fn delete_attachment(
        &mut self,
        workspace: Id,
        resource: Id,
        attachment: Id,
        created: Timestamp,
    ) -> Result<bool, Error> {
        let mut removed_keys = Vec::new();
        self.edit_document(workspace, resource, created, |doc| {
            removed_keys = doc.remove_attachment_by_id(attachment)?;
            Ok(())
        })?;
        if removed_keys.is_empty() {
            return Ok(false);
        }
        if !self.is_attachment_referenced(workspace, attachment)? {
            let conn = self.store().connection();
            conn.execute(
                "DELETE FROM attachment_chunks WHERE workspace = ?1 AND attachment = ?2",
                params![workspace.0.to_vec(), attachment.0.to_vec()],
            )?;
            conn.execute(
                "DELETE FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
                params![workspace.0.to_vec(), attachment.0.to_vec()],
            )?;
        }
        Ok(true)
    }

    /// Garbage-collects locally cached uploaded attachment chunks in `workspace`
    /// that are no longer referenced by any active or trashed document, returning
    /// the number of cached ciphertext bytes reclaimed.
    pub fn gc_attachment_cache(&mut self, workspace: Id) -> Result<u64, Error> {
        let referenced = self.referenced_attachments(workspace)?;
        let conn = self.store().connection();
        let mut stmt = conn.prepare(
            "SELECT attachment, SUM(length(ciphertext))
             FROM attachment_chunks
             WHERE workspace = ?1 AND uploaded = 1
             GROUP BY attachment",
        )?;
        let rows = stmt.query_map(params![workspace.0.to_vec()], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut unreferenced: Vec<(Vec<u8>, u64)> = Vec::new();
        for row in rows {
            let (raw_id, bytes) = row?;
            let is_ref = <[u8; 16]>::try_from(raw_id.as_slice())
                .ok()
                .is_some_and(|arr| referenced.contains(&Id(arr)));
            if !is_ref {
                unreferenced.push((raw_id, bytes.max(0) as u64));
            }
        }
        drop(stmt);
        let mut reclaimed = 0u64;
        for (raw_id, bytes) in unreferenced {
            conn.execute(
                "DELETE FROM attachment_chunks WHERE workspace = ?1 AND attachment = ?2 AND uploaded = 1",
                params![workspace.0.to_vec(), raw_id],
            )?;
            reclaimed = reclaimed.saturating_add(bytes);
        }
        Ok(reclaimed)
    }

    fn is_attachment_referenced(&self, workspace: Id, attachment: Id) -> Result<bool, Error> {
        Ok(self
            .referenced_attachments(workspace)?
            .contains(&attachment))
    }

    fn referenced_attachments(
        &self,
        workspace: Id,
    ) -> Result<std::collections::BTreeSet<Id>, Error> {
        let mut referenced = std::collections::BTreeSet::new();
        let mut docs = self.documents(workspace)?;
        docs.extend(self.trashed_documents(workspace)?);
        for doc in docs {
            if doc.kind == crate::document::KIND_FOLDER {
                continue;
            }
            let map = self.document_attachments(workspace, doc.resource)?;
            referenced.extend(map.into_values());
        }
        Ok(referenced)
    }

    /// The chunks that wait to be uploaded, oldest attachment first.
    pub fn pending_chunks(&self) -> Result<Vec<PendingChunk>, Error> {
        pending_chunks_in(self.store().connection())
    }

    /// Whether `workspace` still has any unuploaded attachment chunks or
    /// pending attachment manifests awaiting chunk upload completion.
    pub(crate) fn has_pending_chunks_for_workspace(&self, workspace: Id) -> Result<bool, Error> {
        let pending: i64 = self.store().connection().query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM attachment_uploads WHERE workspace = ?1
                 UNION ALL
                 SELECT 1 FROM attachment_chunks WHERE workspace = ?1 AND uploaded = 0
             )",
            params![workspace.0.to_vec()],
            |row| row.get(0),
        )?;
        Ok(pending != 0)
    }

    /// Records that the server stored a chunk; once every chunk of an
    /// attachment is stored, queues its manifest.
    pub fn chunk_uploaded(
        &mut self,
        workspace: Id,
        attachment: Id,
        index: u32,
        created: Timestamp,
    ) -> Result<(), Error> {
        mark_chunk_uploaded(self.store_mut(), workspace, attachment, index, created)
    }

    /// The chunks of an attachment that this device lacks, by index.
    pub fn missing_chunks(&self, workspace: Id, attachment: Id) -> Result<Vec<u32>, Error> {
        let Some((manifest, _)) = self.manifest(workspace, attachment)? else {
            return Ok(Vec::new());
        };
        missing_chunks_for(
            self.store().connection(),
            workspace,
            attachment,
            manifest.chunk_count(),
        )
    }

    /// Keeps a downloaded chunk.
    pub(crate) fn store_downloaded_chunk(
        &self,
        workspace: Id,
        attachment: Id,
        index: u32,
        bytes: &[u8],
        accessed: Timestamp,
    ) -> Result<(), Error> {
        store_downloaded_chunk_in(
            self.store().connection(),
            workspace,
            attachment,
            index,
            bytes,
            accessed,
        )
    }

    /// What this device holds of an attachment, or `None` if its manifest
    /// isn't here.
    pub fn attachment_status(
        &self,
        workspace: Id,
        attachment: Id,
    ) -> Result<Option<AttachmentStatus>, Error> {
        let Some((manifest, _)) = self.manifest(workspace, attachment)? else {
            return Ok(None);
        };
        attachment_status_for(
            self.store().connection(),
            workspace,
            attachment,
            manifest.chunk_count(),
        )
        .map(Some)
    }

    /// The bytes the attachment chunk cache holds.
    pub(crate) fn attachment_cache_size(&self) -> Result<u64, Error> {
        let size: i64 = self.store().connection().query_row(
            "SELECT coalesce(sum(length(ciphertext)), 0) FROM attachment_chunks",
            [],
            |row| row.get(0),
        )?;
        Ok(size as u64)
    }

    /// Deletes the chunks of the least recently opened attachments until the
    /// cache holds at most `limit` bytes (docs/storage.md, section 6). Chunks
    /// not yet uploaded, attachments that wait for their upload, and the
    /// attachments in `keep`, such as those shown or being opened, stay.
    /// Returns the bytes freed.
    pub(crate) fn evict_attachments(&self, limit: u64, keep: &[(Id, Id)]) -> Result<u64, Error> {
        let mut size = self.attachment_cache_size()?;
        if size <= limit {
            return Ok(0);
        }
        let connection = self.store().connection();
        let candidates: Vec<(Vec<u8>, Vec<u8>, i64)> = {
            let mut statement = connection.prepare(
                "SELECT c.workspace, c.attachment, coalesce(sum(length(c.ciphertext)), 0)
                 FROM attachment_chunks c
                 WHERE NOT EXISTS (
                     SELECT 1 FROM attachment_chunks p
                     WHERE p.workspace = c.workspace AND p.attachment = c.attachment
                       AND p.uploaded = 0)
                   AND NOT EXISTS (
                     SELECT 1 FROM attachment_uploads u
                     WHERE u.workspace = c.workspace AND u.attachment = c.attachment)
                 GROUP BY c.workspace, c.attachment
                 ORDER BY max(c.accessed_at), c.workspace, c.attachment",
            )?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut freed = 0;
        for (workspace, attachment, bytes) in candidates {
            if size <= limit {
                break;
            }
            if keep
                .iter()
                .any(|(w, a)| w.0[..] == workspace[..] && a.0[..] == attachment[..])
            {
                continue;
            }
            connection.execute(
                "DELETE FROM attachment_chunks WHERE workspace = ?1 AND attachment = ?2
                   AND uploaded = 1",
                params![workspace, attachment],
            )?;
            size = size.saturating_sub(bytes as u64);
            freed += bytes as u64;
        }
        Ok(freed)
    }

    /// The contents of an attachment, once its manifest and every chunk are
    /// on this device; checked against the signed manifest.
    pub fn attachment_data(
        &self,
        workspace: Id,
        attachment: Id,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        let Some((manifest, signing_key)) = self.manifest(workspace, attachment)? else {
            return Ok(None);
        };
        open_attachment_data(
            self.store().connection(),
            workspace,
            attachment,
            manifest,
            &signing_key,
        )
    }

    /// Records that the user opened an attachment at `accessed`, for the
    /// cache's eviction order.
    pub fn touch_attachment(
        &self,
        workspace: Id,
        attachment: Id,
        accessed: Timestamp,
    ) -> Result<(), Error> {
        touch_attachment_in(self.store().connection(), workspace, attachment, accessed)
    }

    /// The manifest of an attachment and its signer's key: accepted from the
    /// server, or this device's own, uploaded or not.
    pub(crate) fn manifest(
        &self,
        workspace: Id,
        attachment: Id,
    ) -> Result<Option<(AnyAttachmentManifest, SignaturePublicKey)>, Error> {
        let (keys, own_certificate, _, _) = self.identity()?;
        find_manifest_in(
            self.store().connection(),
            workspace,
            attachment,
            own_certificate,
            &keys.signing,
            self.workspace(&workspace),
            self.max_attachment_chunks(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn seal_and_store_attachment(
    store: &mut crate::store::Store,
    workspace: Id,
    resource: Id,
    resource_key_id: Hash,
    key: &[u8; 32],
    signer: SignerV2,
    signing: &refmd_protocol::suite::signature::SigningKey,
    data: &[u8],
    created: Timestamp,
) -> Result<Id, Error> {
    let attachment = Id::random()?;
    seal_and_store_attachment_with_id(
        store,
        workspace,
        resource,
        attachment,
        resource_key_id,
        key,
        signer,
        signing,
        data,
        created,
    )?;
    Ok(attachment)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn seal_and_store_attachment_with_id(
    store: &mut crate::store::Store,
    workspace: Id,
    resource: Id,
    attachment: Id,
    resource_key_id: Hash,
    key: &[u8; 32],
    signer: SignerV2,
    signing: &refmd_protocol::suite::signature::SigningKey,
    data: &[u8],
    created: Timestamp,
) -> Result<(), Error> {
    let count = data
        .len()
        .div_ceil(refmd_protocol::content::CHUNK_SIZE)
        .max(1) as u32;
    store.transaction(|transaction| -> Result<(), Error> {
        let sequence = counters::next_header_sequence(transaction, &workspace.0, &resource.0)?;
        let mut base = b"attachment-v2:".to_vec();
        base.extend_from_slice(&workspace.0);
        base.extend_from_slice(&resource.0);
        base.extend_from_slice(&resource_key_id.0);
        let generation = counters::reserve(
            transaction,
            &base,
            aead::ATTACHMENT_CHUNK_V2.as_str(),
            count,
        )?;
        let header = ContentHeaderV2 {
            workspace,
            resource,
            resource_key_id,
            signer,
            sequence,
        };
        let sealed = seal_attachment_v2(header, attachment, data, key, generation, signing)?;
        for (index, chunk) in sealed.chunks.chunks.iter().enumerate() {
            store_chunk(
                transaction,
                workspace,
                attachment,
                index as u32,
                chunk,
                false,
                created,
            )?;
        }
        let manifest_object = AnyObject::AttachmentManifestV2(sealed.manifest).to_object();
        transaction.execute(
            "INSERT INTO attachment_uploads (workspace, attachment, manifest, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                workspace.0.to_vec(),
                attachment.0.to_vec(),
                encode(&manifest_object),
                created as i64
            ],
        )?;
        Ok(())
    })
}

pub(crate) fn pending_chunks_in(
    connection: &rusqlite::Connection,
) -> Result<Vec<PendingChunk>, Error> {
    let mut statement = connection.prepare(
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
            chunks.push(PendingChunk {
                workspace: Id(workspace),
                attachment: Id(attachment),
                index: index as u32,
                bytes,
            });
        }
    }
    Ok(chunks)
}

pub(crate) fn mark_chunk_uploaded(
    store: &mut crate::store::Store,
    workspace: Id,
    attachment: Id,
    index: u32,
    created: Timestamp,
) -> Result<(), Error> {
    let connection = store.connection();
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
    let Some(manifest_bytes) = manifest else {
        return Ok(());
    };
    let manifest_object = decode_stored_upload_manifest(&manifest_bytes)?;
    store.transaction(|transaction| -> Result<(), Error> {
        outbox::queue(
            transaction,
            Scope::Workspace(workspace),
            &Submission {
                objects: vec![manifest_object],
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

fn decode_stored_upload_manifest(bytes: &[u8]) -> Result<Object, Error> {
    if let Ok(object) = decode::<Object>(bytes)
        && matches!(
            object.parse(),
            Ok(AnyObject::AttachmentManifest(_) | AnyObject::AttachmentManifestV2(_))
        )
    {
        return Ok(object);
    }
    let manifest: AttachmentManifest = decode(bytes)?;
    Ok(AnyObject::AttachmentManifest(manifest).to_object())
}

fn parse_stored_upload_manifest(bytes: &[u8]) -> Result<AnyAttachmentManifest, Error> {
    if let Ok(object) = decode::<Object>(bytes) {
        match object.parse() {
            Ok(AnyObject::AttachmentManifestV2(m)) => return Ok(AnyAttachmentManifest::V2(m)),
            Ok(AnyObject::AttachmentManifest(m)) => return Ok(AnyAttachmentManifest::V1(m)),
            _ => {}
        }
    }
    Ok(AnyAttachmentManifest::V1(decode(bytes)?))
}

pub(crate) fn missing_chunks_for(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    chunk_count: u32,
) -> Result<Vec<u32>, Error> {
    let mut missing = Vec::new();
    for index in 0..chunk_count {
        if load_chunk(connection, workspace, attachment, index)?.is_none() {
            missing.push(index);
        }
    }
    Ok(missing)
}

pub(crate) fn store_downloaded_chunk_in(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    index: u32,
    bytes: &[u8],
    accessed: Timestamp,
) -> Result<(), Error> {
    let chunk: AeadCiphertext = decode(bytes)?;
    store_chunk(
        connection, workspace, attachment, index, &chunk, true, accessed,
    )
}

pub(crate) fn attachment_status_for(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    chunks: u32,
) -> Result<AttachmentStatus, Error> {
    let mut held = 0;
    let mut size = 0u64;
    for index in 0..chunks {
        if let Some(chunk) = load_chunk(connection, workspace, attachment, index)? {
            held += 1;
            size += chunk.ciphertext.len().saturating_sub(TAG_LENGTH) as u64;
        }
    }
    Ok(AttachmentStatus {
        chunks,
        held,
        size: (held == chunks).then_some(size),
    })
}

pub(crate) fn open_attachment_data(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    manifest: AnyAttachmentManifest,
    signing_key: &SignaturePublicKey,
) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
    let count = manifest.chunk_count();
    let mut chunks = Vec::with_capacity(count as usize);
    for index in 0..count {
        match load_chunk(connection, workspace, attachment, index)? {
            Some(chunk) => chunks.push(chunk),
            None => return Ok(None),
        }
    }
    match manifest {
        AnyAttachmentManifest::V1(manifest) => {
            let header = &manifest.tbs.header;
            let key =
                document::resource_key(connection, workspace, header.resource, header.key_version)?
                    .ok_or(Error::NoWorkspace)?;
            let sealed = SealedAttachment {
                manifest,
                chunks: AttachmentChunks { chunks },
            };
            Ok(Some(open_attachment(&sealed, signing_key, &key)?))
        }
        AnyAttachmentManifest::V2(manifest) => {
            let header = &manifest.tbs.header;
            let key = load_resource_key_in(
                connection,
                workspace,
                header.resource,
                header.resource_key_id,
            )?
            .ok_or(Error::NoWorkspace)?;
            let sealed = SealedAttachmentV2 {
                manifest,
                chunks: AttachmentChunks { chunks },
            };
            Ok(Some(open_attachment_v2(&sealed, signing_key, &key)?))
        }
    }
}

pub(crate) fn touch_attachment_in(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    accessed: Timestamp,
) -> Result<(), Error> {
    connection.execute(
        "UPDATE attachment_chunks SET accessed_at = max(accessed_at, ?3)
         WHERE workspace = ?1 AND attachment = ?2",
        params![workspace.0.to_vec(), attachment.0.to_vec(), accessed as i64],
    )?;
    Ok(())
}

pub(crate) fn find_manifest_in(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    own_certificate: refmd_protocol::wire::Hash,
    own_signing: &refmd_protocol::suite::signature::SigningKey,
    view: Option<&FederatedWorkspaceView>,
    max_chunks: u32,
) -> Result<Option<(AnyAttachmentManifest, SignaturePublicKey)>, Error> {
    let own = |manifest: AnyAttachmentManifest| {
        Some((manifest, SignaturePublicKey(own_signing.verifying_key())))
    };
    let check_limit = |found: Option<(AnyAttachmentManifest, SignaturePublicKey)>| {
        if let Some((manifest, _)) = &found
            && manifest.chunk_count() > max_chunks
        {
            return Err(Error::Refused("attachment larger than 100 MiB"));
        }
        Ok(found)
    };
    let pending: Option<Vec<u8>> = connection
        .query_row(
            "SELECT manifest FROM attachment_uploads WHERE workspace = ?1 AND attachment = ?2",
            params![workspace.0.to_vec(), attachment.0.to_vec()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(pending) = pending {
        return check_limit(own(parse_stored_upload_manifest(&pending)?));
    }
    let mut found: Option<AnyAttachmentManifest> = None;
    {
        let mut statement = connection.prepare_cached(
            "SELECT position, part, object FROM objects
             WHERE scope_kind = 1 AND scope_id = ?1
               AND object_type IN (?2, ?3) AND status = ?4",
        )?;
        let rows = statement.query_map(
            params![
                workspace.0.as_slice(),
                refmd_protocol::sync::ObjectType::AttachmentManifest.value() as i64,
                refmd_protocol::sync::ObjectType::AttachmentManifestV2.value() as i64,
                crate::engine::Status::Accepted as i64,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )?;
        let mut raw_rows = Vec::new();
        for row in rows {
            raw_rows.push(row?);
        }
        raw_rows.sort_by_key(|(pos, part, _)| (*pos, *part));
        for (_, _, bytes) in raw_rows {
            match decode::<Object>(&bytes).and_then(|object| object.parse()) {
                Ok(AnyObject::AttachmentManifest(manifest))
                    if manifest.tbs.attachment == attachment =>
                {
                    found = Some(AnyAttachmentManifest::V1(manifest));
                    break;
                }
                Ok(AnyObject::AttachmentManifestV2(manifest))
                    if manifest.tbs.attachment == attachment =>
                {
                    found = Some(AnyAttachmentManifest::V2(manifest));
                    break;
                }
                _ => {}
            }
        }
    }
    if found.is_none() {
        for queued in outbox::pending(connection, Scope::Workspace(workspace))? {
            for object in &queued.submission.objects {
                match object.parse() {
                    Ok(AnyObject::AttachmentManifest(manifest))
                        if manifest.tbs.attachment == attachment =>
                    {
                        found = Some(AnyAttachmentManifest::V1(manifest));
                    }
                    Ok(AnyObject::AttachmentManifestV2(manifest))
                        if manifest.tbs.attachment == attachment =>
                    {
                        found = Some(AnyAttachmentManifest::V2(manifest));
                    }
                    _ => {}
                }
            }
        }
    }
    let Some(manifest) = found else {
        return Ok(None);
    };
    if manifest.signer_certificate() == own_certificate {
        return check_limit(own(manifest));
    }
    let Some(view) = view else {
        return Ok(None);
    };
    let key = match &manifest {
        AnyAttachmentManifest::V1(m) => view.frozen_legacy_v1().and_then(|legacy| {
            Context::new(legacy.log(), legacy.directory())
                .signer(&m.tbs.header.signer)
                .ok()
                .map(|signer| signer.signing_key.clone())
        }),
        AnyAttachmentManifest::V2(m) => view.signer_public_key_v2(&m.tbs.header.signer),
    };
    check_limit(key.map(|key| (manifest, key)))
}

pub(crate) fn store_chunk(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    index: u32,
    chunk: &AeadCiphertext,
    uploaded: bool,
    accessed: Timestamp,
) -> Result<(), Error> {
    connection.execute(
        "INSERT INTO attachment_chunks (workspace, attachment, chunk, ciphertext, uploaded, accessed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (workspace, attachment, chunk) DO NOTHING",
        params![
            workspace.0.to_vec(),
            attachment.0.to_vec(),
            index as i64,
            encode(chunk),
            uploaded as i64,
            accessed as i64
        ],
    )?;
    Ok(())
}

pub(crate) fn load_chunk(
    connection: &rusqlite::Connection,
    workspace: Id,
    attachment: Id,
    index: u32,
) -> Result<Option<AeadCiphertext>, Error> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT ciphertext FROM attachment_chunks WHERE workspace = ?1 AND attachment = ?2 AND chunk = ?3",
            params![workspace.0.to_vec(), attachment.0.to_vec(), index as i64],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match bytes {
        Some(bytes) => Some(decode(&bytes)?),
        None => None,
    })
}

#[cfg(test)]
#[path = "tests/attachments.rs"]
mod tests;
