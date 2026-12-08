//! Collaborative documents (key hierarchy, section 6): creating resources,
//! local edits as update batches, and importing the batches of others.

use loro::{ExportMode, LoroDoc, LoroText, LoroValue, VersionVector};
use refmd_protocol::content::{
    ContentHeader, Coverage, Snapshot, UpdateBatch, open_snapshot, open_update_batch,
    seal_snapshot, seal_update_batch,
};
use refmd_protocol::keys::{
    NewResourceKey, NewResourceKeys, ResourceVersion, crdt_peer, random_key,
};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Hash, Id, Signer, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Scope, counters, outbox};

/// The collaborative state of a resource: its metadata and its body.
pub struct Document {
    doc: LoroDoc,
    peer: u64,
    /// The version up to which this device's operations have been encoded
    /// into update batches, with every other peer's operations, which this
    /// device never sends.
    sent: VersionVector,
    /// What the local store holds of the document, once it holds it.
    stored: Option<Stored>,
}

/// The stored form of a document (storage, section 4.3): a snapshot of its
/// state, the updates appended since, and its metadata columns.
struct Stored {
    /// The version of the stored state with its appended updates.
    version: VersionVector,
    /// The number and size of the updates appended since the snapshot.
    updates: u32,
    update_bytes: usize,
    /// The sequence number of the next appended update.
    next: i64,
    meta: Meta,
}

/// The metadata columns of a stored document.
#[derive(Clone, PartialEq, Eq)]
struct Meta {
    title: String,
    kind: String,
    parent: Option<Id>,
    trashed: Option<u64>,
}

/// The number and total size of appended updates after which the stored
/// state is rewritten as one snapshot.
const COMPACT_UPDATES: u32 = 128;
const COMPACT_BYTES: usize = 256 * 1024;

/// The container names of a document's collaborative state.
const META: &str = "meta";
const BODY: &str = "body";

/// The type of a Markdown document.
pub const KIND_MARKDOWN: &str = "markdown";
/// The type of a folder.
pub const KIND_FOLDER: &str = "folder";
/// The type of a workspace's plugin data resource, which holds one plugin's
/// data shared by the workspace's members and does not appear in the folder
/// tree (key hierarchy, section 6.8). Its title is the plugin's identifier.
pub const KIND_PLUGIN_DATA: &str = "plugin-data";
/// The map of plugin data in a document's collaborative state.
const PLUGINS: &str = "plugins";
/// The map of relative attachment paths (`attachments/<name>`) to their
/// 16-byte attachment identifiers in a document's collaborative state.
const ATTACHMENTS: &str = "attachments";

/// Normalizes a proposed attachment filename so it is safe as a single path
/// segment inside `./attachments/<name>` and valid in Markdown link targets.
pub fn sanitize_attachment_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '[' | ']' | '(' | ')' | '<' | '>' | '#' | '?' | '%' | '"' | '\'' | '`' | ':' | '*'
            | '|' | '/' | '\\' => '-',
            c if c.is_control() => '-',
            c if c.is_whitespace() => '-',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', '-']);
    if trimmed.is_empty() {
        "attachment".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The span that turns `old` into `new`: the byte offset where they start to
/// differ, the number of bytes of `old` to remove there, and the text to
/// insert. Offsets fall on character boundaries.
pub fn splice<'a>(old: &str, new: &'a str) -> Option<(usize, usize, &'a str)> {
    if old == new {
        return None;
    }
    let mut prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let mut suffix = old[prefix..]
        .bytes()
        .rev()
        .zip(new[prefix..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    Some((
        prefix,
        old.len() - suffix - prefix,
        &new[prefix..new.len() - suffix],
    ))
}

impl Document {
    fn new(peer: u64) -> Result<Self, Error> {
        let doc = LoroDoc::new();
        doc.set_peer_id(peer)
            .map_err(|_| Error::Internal("peer id"))?;
        // Changes carry their time, for the document's history, and edits
        // within two minutes form one version.
        doc.set_record_timestamp(true);
        doc.set_change_merge_interval(120);
        Ok(Self {
            doc,
            peer,
            sent: VersionVector::default(),
            stored: None,
        })
    }

    fn load(state: &[u8], updates: &[Vec<u8>], peer: u64) -> Result<Self, Error> {
        let doc = LoroDoc::from_snapshot(state).map_err(|_| Error::Internal("document state"))?;
        if !updates.is_empty() {
            doc.import_batch(updates)
                .map_err(|_| Error::Internal("document updates"))?;
        }
        doc.set_peer_id(peer)
            .map_err(|_| Error::Internal("peer id"))?;
        doc.set_record_timestamp(true);
        doc.set_change_merge_interval(120);
        let sent = doc.oplog_vv();
        let mut document = Self {
            doc,
            peer,
            sent,
            stored: None,
        };
        document.stored = Some(Stored {
            version: document.doc.oplog_vv(),
            updates: updates.len() as u32,
            update_bytes: updates.iter().map(Vec::len).sum(),
            next: 0,
            meta: document.meta(),
        });
        Ok(document)
    }

    fn meta(&self) -> Meta {
        Meta {
            title: self.title(),
            kind: self.kind(),
            parent: self.parent(),
            trashed: self.trashed(),
        }
    }

    /// The changes of the document, as (peer, last operation counter,
    /// seconds since the Unix epoch or 0 if unrecorded, Lamport time).
    pub fn changes(&self) -> Vec<(u64, i32, i64, u32)> {
        let frontiers = self.doc.oplog_frontiers();
        let ids: Vec<loro::ID> = frontiers.iter().collect();
        let mut changes = Vec::new();
        let _ = self.doc.travel_change_ancestors(&ids, &mut |change| {
            changes.push((
                change.id.peer,
                change.id.counter + change.len as i32 - 1,
                change.timestamp,
                change.lamport,
            ));
            std::ops::ControlFlow::Continue(())
        });
        changes
    }

    /// The text as it was right after the change ending at `peer`'s operation
    /// `counter`, with everything that change depended on.
    pub fn body_at(&self, peer: u64, counter: i32) -> Option<String> {
        let frontiers = loro::Frontiers::from_id(loro::ID::new(peer, counter));
        let past = self.doc.fork_at(&frontiers).ok()?;
        Some(past.get_text(BODY).to_string())
    }

    /// The Markdown text.
    pub fn body(&self) -> LoroText {
        self.doc.get_text(BODY)
    }

    /// The title.
    pub fn title(&self) -> String {
        match self.doc.get_map(META).get("title") {
            Some(loro::ValueOrContainer::Value(LoroValue::String(title))) => title.to_string(),
            _ => String::new(),
        }
    }

    /// The type of the resource: `markdown` for a document, `folder` for a
    /// folder, or the type of a plugin.
    pub fn kind(&self) -> String {
        match self.doc.get_map(META).get("type") {
            Some(loro::ValueOrContainer::Value(LoroValue::String(kind))) => kind.to_string(),
            _ => KIND_MARKDOWN.to_owned(),
        }
    }

    /// The data a plugin keeps in this resource, as JSON text.
    pub fn plugin_data(&self, plugin: &str) -> Option<String> {
        match self.doc.get_map(PLUGINS).get(plugin) {
            Some(loro::ValueOrContainer::Value(LoroValue::String(value))) => {
                Some(value.to_string())
            }
            _ => None,
        }
    }

    /// Replaces the data a plugin keeps in this resource, or removes it.
    pub fn set_plugin_data(&self, plugin: &str, value: Option<&str>) -> Result<(), Error> {
        let map = self.doc.get_map(PLUGINS);
        match value {
            Some(value) => map.insert(plugin, value),
            None => map.delete(plugin),
        }
        .map_err(|_| Error::Internal("plugin data"))
    }

    /// The document's tags (requirement F-ORG-2), in order. They are keys
    /// of a map in the metadata, so concurrent additions and removals merge.
    pub fn tags(&self) -> Vec<String> {
        match self.doc.get_map(META).get("tags") {
            Some(loro::ValueOrContainer::Container(loro::Container::Map(map))) => {
                let mut tags: Vec<String> = map.keys().map(|key| key.to_string()).collect();
                tags.sort();
                tags
            }
            _ => Vec::new(),
        }
    }

    /// Replaces the document's tags, adding and removing only what changed.
    /// The map is a mergeable child, so devices that add the first tags at
    /// the same time share one map.
    pub fn set_tags(&self, tags: &[String]) -> Result<(), Error> {
        let map = self
            .doc
            .get_map(META)
            .ensure_mergeable_map("tags")
            .map_err(|_| Error::Internal("tags"))?;
        let current: Vec<String> = map.keys().map(|key| key.to_string()).collect();
        for tag in &current {
            if !tags.contains(tag) {
                map.delete(tag).map_err(|_| Error::Internal("tags"))?;
            }
        }
        for tag in tags {
            if !current.contains(tag) {
                map.insert(tag, true).map_err(|_| Error::Internal("tags"))?;
            }
        }
        Ok(())
    }

    /// The folder that contains the resource, if any.
    pub fn parent(&self) -> Option<Id> {
        match self.doc.get_map(META).get("parent") {
            Some(loro::ValueOrContainer::Value(LoroValue::Binary(parent))) => {
                parent.as_slice().try_into().ok().map(Id)
            }
            _ => None,
        }
    }

    /// Replaces the body with `text`, changing only the span that differs, so
    /// that concurrent edits elsewhere merge.
    pub fn replace_body(&self, text: &str) -> Result<bool, Error> {
        let body = self.body();
        let current = body.to_string();
        let Some((start, removed, inserted)) = splice(&current, text) else {
            return Ok(false);
        };
        if removed > 0 {
            body.delete_utf8(start, removed)
                .map_err(|_| Error::Internal("delete"))?;
        }
        if !inserted.is_empty() {
            body.insert_utf8(start, inserted)
                .map_err(|_| Error::Internal("insert"))?;
        }
        Ok(true)
    }

    pub fn set_title(&self, title: &str) -> Result<(), Error> {
        self.doc
            .get_map(META)
            .insert("title", title)
            .map_err(|_| Error::Internal("title"))
    }

    /// A stable position in the body at a character offset, which follows
    /// the text around it through later edits, encoded.
    pub fn cursor_at(&self, offset: usize) -> Option<Vec<u8>> {
        let body = self.body();
        let offset = offset.min(body.len_unicode());
        body.get_cursor(offset, loro::cursor::Side::Middle)
            .map(|cursor| cursor.encode())
    }

    /// The character offset of an encoded stable position, now.
    pub fn cursor_offset(&self, cursor: &[u8]) -> Option<usize> {
        let cursor = loro::cursor::Cursor::decode(cursor).ok()?;
        self.doc
            .get_cursor_pos(&cursor)
            .ok()
            .map(|position| position.current.pos)
    }

    /// Stable positions of a range of characters: of its first character and
    /// of its last, so that text typed at either edge stays outside it.
    /// `None` for an empty range.
    pub fn range_cursors(&self, range: std::ops::Range<usize>) -> Option<(Vec<u8>, Vec<u8>)> {
        let body = self.body();
        let length = body.len_unicode();
        let (start, end) = (range.start.min(length), range.end.min(length));
        if start >= end {
            return None;
        }
        let first = body.get_cursor(start, loro::cursor::Side::Middle)?;
        let last = body.get_cursor(end - 1, loro::cursor::Side::Middle)?;
        Some((first.encode(), last.encode()))
    }

    /// The characters a range of [`Document::range_cursors`] covers now: it
    /// shrinks as its text is deleted, to an empty range where all of it was.
    pub fn cursor_range(&self, first: &[u8], last: &[u8]) -> Option<std::ops::Range<usize>> {
        let position = |cursor: &[u8]| {
            let cursor = loro::cursor::Cursor::decode(cursor).ok()?;
            self.doc.get_cursor_pos(&cursor).ok()
        };
        let (first, last) = (position(first)?, position(last)?);
        let start = first.current.pos;
        // A last character that is gone leaves its place, which ends the
        // range; one that is there ends it after itself.
        let end = last.current.pos + usize::from(last.update.is_none());
        Some(start..end.max(start))
    }

    /// Moves the resource into `parent`, or to the top level.
    pub fn set_parent(&self, parent: Option<Id>) -> Result<(), Error> {
        match parent {
            Some(parent) => self.set_meta("parent", parent.0.to_vec()),
            None => self
                .doc
                .get_map(META)
                .delete("parent")
                .map_err(|_| Error::Internal("metadata")),
        }
    }

    /// When the resource was moved to the trash, if it is there
    /// (sync, section 8.4).
    pub fn trashed(&self) -> Option<u64> {
        match self.doc.get_map(META).get("trashed") {
            Some(loro::ValueOrContainer::Value(LoroValue::I64(time))) => Some(time as u64),
            _ => None,
        }
    }

    /// Moves the resource to the trash at `time`, or restores it.
    pub fn set_trashed(&self, time: Option<u64>) -> Result<(), Error> {
        match time {
            Some(time) => self.set_meta("trashed", time as i64),
            None => self
                .doc
                .get_map(META)
                .delete("trashed")
                .map_err(|_| Error::Internal("metadata")),
        }
    }

    fn set_meta(&self, key: &str, value: impl Into<LoroValue>) -> Result<(), Error> {
        self.doc
            .get_map(META)
            .insert(key, value)
            .map_err(|_| Error::Internal("metadata"))
    }

    /// Relative attachment paths (`attachments/<name>`) mapped to their
    /// encrypted attachment identifiers in this document.
    pub fn attachments(&self) -> std::collections::BTreeMap<String, Id> {
        let mut out = std::collections::BTreeMap::new();
        let map = self.doc.get_map(ATTACHMENTS);
        if let Ok(entries) = map.get_deep_value().into_map() {
            for (key, value) in entries.iter() {
                if let LoroValue::Binary(bytes) = value
                    && let Ok(id) = bytes.as_slice().try_into()
                {
                    out.insert(key.clone(), Id(id));
                }
            }
        }
        out
    }

    /// Registers `attachment` under a unique `./attachments/<filename>` path
    /// derived from `preferred_name`, returning the Markdown relative path
    /// (`./attachments/<unique>`).
    pub fn register_attachment(
        &self,
        preferred_name: &str,
        attachment: Id,
    ) -> Result<String, Error> {
        let existing = self.attachments();
        let clean = sanitize_attachment_name(preferred_name);
        let (stem, ext) = match clean.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 8 => (s, Some(e)),
            _ => (clean.as_str(), None),
        };
        let mut candidate = clean.clone();
        let mut suffix = 2u32;
        while existing.contains_key(&format!("attachments/{candidate}")) {
            candidate = match ext {
                Some(e) => format!("{stem}-{suffix}.{e}"),
                None => format!("{stem}-{suffix}"),
            };
            suffix += 1;
        }
        let key = format!("attachments/{candidate}");
        self.doc
            .get_map(ATTACHMENTS)
            .insert(&key, attachment.0.to_vec())
            .map_err(|_| Error::Internal("attachment map"))?;
        Ok(format!("./{key}"))
    }

    /// The changes made on this device since the last batch, if any.
    fn take_update(&mut self) -> Result<Option<Vec<u8>>, Error> {
        self.doc.commit();
        let current = self.doc.oplog_vv();
        if current == self.sent {
            return Ok(None);
        }
        let update = self
            .doc
            .export(ExportMode::updates(&self.sent))
            .map_err(|_| Error::Internal("export"))?;
        self.sent = current;
        Ok(Some(update))
    }

    pub(crate) fn snapshot(&self) -> Result<Vec<u8>, Error> {
        self.doc
            .export(ExportMode::Snapshot)
            .map_err(|_| Error::Internal("snapshot"))
    }

    /// Imports an update after checking that it contains only operations of
    /// `peer` (key hierarchy, section 6.3).
    fn import_from(&mut self, update: &[u8], peer: u64) -> Result<bool, Error> {
        let Ok(meta) = LoroDoc::decode_import_blob_meta(update, true) else {
            return Ok(false);
        };
        if !matches!(meta.mode, loro::EncodedBlobMode::Updates)
            || meta.partial_end_vv.iter().any(|(other, _)| *other != peer)
        {
            return Ok(false);
        }
        let status = self
            .doc
            .import(update)
            .map_err(|_| Error::Internal("import"))?;
        let foreign = status.success.iter().any(|(other, _)| *other != peer);
        if foreign {
            return Err(Error::Internal("update with operations of another peer"));
        }
        // Other peers' operations are never sent by this device.
        let own = self.sent.get(&self.peer).copied();
        self.sent = self.doc.oplog_vv();
        match own {
            Some(counter) => {
                self.sent.insert(self.peer, counter);
            }
            None => {
                self.sent.remove(&self.peer);
            }
        }
        Ok(true)
    }
}

impl Document {
    /// Imports the state of a snapshot (key hierarchy, section 6.2). Its
    /// operations may be of any peer: the snapshot's signer, who holds
    /// `edit`, vouches for them.
    fn import_state(&mut self, state: &[u8]) -> Result<bool, Error> {
        let Ok(meta) = LoroDoc::decode_import_blob_meta(state, true) else {
            return Ok(false);
        };
        if !matches!(meta.mode, loro::EncodedBlobMode::Snapshot) {
            return Ok(false);
        }
        let before = self.doc.oplog_vv();
        self.doc
            .import(state)
            .map_err(|_| Error::Internal("import"))?;
        let own = self.sent.get(&self.peer).copied();
        self.sent = self.doc.oplog_vv();
        match own {
            Some(counter) => {
                self.sent.insert(self.peer, counter);
            }
            None => {
                self.sent.remove(&self.peer);
            }
        }
        Ok(self.doc.oplog_vv() != before)
    }
}

/// A version of a resource with its key.
pub(crate) struct KeyedResource {
    pub workspace: Id,
    pub resource: Id,
    pub version: u64,
    pub key: [u8; 32],
}

/// The signer of this device in a workspace's latest verified state.
pub(crate) struct ContentSigner<'a> {
    pub signer: Signer,
    pub signing: &'a refmd_protocol::suite::signature::SigningKey,
}

/// Creates a resource with an empty body: its first key version wrapped under
/// the current workspace key, and its initial metadata as the first update
/// batch, queued together.
#[allow(clippy::too_many_arguments)]
pub(crate) fn create(
    connection: &Connection,
    workspace: Id,
    epoch: u64,
    workspace_key: &[u8; 32],
    signer: &ContentSigner<'_>,
    title: &str,
    kind: &str,
    parent: Option<Id>,
    created: Timestamp,
) -> Result<(Id, Document), Error> {
    let resource = Id::random()?;
    let key = random_key()?;
    let wrap_generation = counters::reserve(
        connection,
        &key_base(b"workspace", workspace, epoch),
        aead::RESOURCE_KEY.as_str(),
        1,
    )?;
    let keys = NewResourceKeys {
        workspace,
        epoch,
        workspace_key,
        signer: signer.signer,
        keys: vec![NewResourceKey {
            resource,
            version: 0,
            key: &key,
            previous: None,
        }],
        wrap_generation,
        chain_generation: 0,
    }
    .sign(signer.signing)?;
    store_resource_key(connection, workspace, resource, 0, &key)?;

    let mut document = Document::new(crdt_peer(resource, &signer.signer.certificate))?;
    document.set_title(title)?;
    document.set_meta("type", kind)?;
    if let Some(parent) = parent {
        document.set_meta("parent", parent.0.to_vec())?;
    }
    let update = document.take_update()?.expect("initial metadata");
    let batch = seal(
        connection,
        &KeyedResource {
            workspace,
            resource,
            version: 0,
            key: *key,
        },
        signer,
        &update,
    )?;
    let submission = Submission {
        objects: vec![
            AnyObject::ResourceKeys(keys).to_object(),
            AnyObject::UpdateBatch(batch).to_object(),
        ],
    };
    outbox::queue(
        connection,
        Scope::Workspace(workspace),
        &submission,
        created,
    )?;
    save(connection, workspace, resource, &mut document)?;
    Ok((resource, document))
}

/// Encrypts and signs an update of a resource with this device's next header
/// sequence number.
fn seal(
    connection: &Connection,
    target: &KeyedResource,
    signer: &ContentSigner<'_>,
    update: &[u8],
) -> Result<UpdateBatch, Error> {
    let KeyedResource {
        workspace,
        resource,
        version,
        ref key,
    } = *target;
    let sequence = counters::next_header_sequence(connection, &workspace.0, &resource.0)?;
    let generation = counters::reserve(
        connection,
        &content_base(workspace, resource, version),
        aead::UPDATE_BATCH.as_str(),
        1,
    )?;
    let header = ContentHeader {
        workspace,
        resource,
        key_version: version,
        signer: signer.signer,
        sequence,
    };
    Ok(seal_update_batch(
        header,
        key,
        update,
        generation,
        signer.signing,
    )?)
}

/// Queues the changes made to a document since its last batch.
pub(crate) fn commit(
    connection: &Connection,
    target: &KeyedResource,
    document: &mut Document,
    signer: &ContentSigner<'_>,
    created: Timestamp,
) -> Result<bool, Error> {
    let (workspace, resource) = (target.workspace, target.resource);
    let Some(update) = document.take_update()? else {
        return Ok(false);
    };
    let batch = seal(connection, target, signer, &update)?;
    outbox::queue(
        connection,
        Scope::Workspace(workspace),
        &Submission {
            objects: vec![AnyObject::UpdateBatch(batch).to_object()],
        },
        created,
    )?;
    save(connection, workspace, resource, document)?;
    Ok(true)
}

/// Imports an accepted update batch of another sender.
pub(crate) fn import(
    connection: &Connection,
    document: &mut Document,
    batch: &UpdateBatch,
    signing_key: &refmd_protocol::wire::SignaturePublicKey,
    key: &[u8; 32],
) -> Result<bool, Error> {
    let header = &batch.tbs.header;
    let update = open_update_batch(batch, signing_key, key)?;
    let peer = crdt_peer(header.resource, &header.signer.certificate);
    if !document.import_from(&update, peer)? {
        return Ok(false);
    }
    save(connection, header.workspace, header.resource, document)?;
    Ok(true)
}

/// Imports an update batch of another sender that the workspace view
/// accepted, without storing the document, for a caller that imports several
/// and stores it once. Returns whether the batch brought operations.
pub(crate) fn import_unsaved(
    document: &mut Document,
    batch: &UpdateBatch,
    signing_key: &refmd_protocol::wire::SignaturePublicKey,
    key: &[u8; 32],
) -> Result<bool, Error> {
    let header = &batch.tbs.header;
    // The workspace view verified the signature when it accepted the batch.
    let update =
        refmd_protocol::wire::ops::replay_verified(|| open_update_batch(batch, signing_key, key))?;
    let peer = crdt_peer(header.resource, &header.signer.certificate);
    let before = document.doc.oplog_vv();
    if !document.import_from(&update, peer)? {
        return Ok(false);
    }
    Ok(document.doc.oplog_vv() != before)
}

/// Imports an accepted snapshot of another sender without storing the
/// document. Returns whether it brought operations.
pub(crate) fn import_snapshot_unsaved(
    document: &mut Document,
    snapshot: &Snapshot,
    signing_key: &refmd_protocol::wire::SignaturePublicKey,
    key: &[u8; 32],
) -> Result<bool, Error> {
    // The workspace view verified the signature when it accepted the
    // snapshot.
    let state =
        refmd_protocol::wire::ops::replay_verified(|| open_snapshot(snapshot, signing_key, key))?;
    document.import_state(&state)
}

/// Encrypts and signs the state of a document as a snapshot covering
/// `covers`, with this device's next header sequence number.
pub(crate) fn seal_state(
    connection: &Connection,
    target: &KeyedResource,
    signer: &ContentSigner<'_>,
    covers: Vec<Coverage>,
    document: &Document,
) -> Result<Snapshot, Error> {
    let KeyedResource {
        workspace,
        resource,
        version,
        ref key,
    } = *target;
    let sequence = counters::next_header_sequence(connection, &workspace.0, &resource.0)?;
    let generation = counters::reserve(
        connection,
        &content_base(workspace, resource, version),
        aead::SNAPSHOT.as_str(),
        1,
    )?;
    let header = ContentHeader {
        workspace,
        resource,
        key_version: version,
        signer: signer.signer,
        sequence,
    };
    Ok(seal_snapshot(
        header,
        covers,
        key,
        &document.snapshot()?,
        generation,
        signer.signing,
    )?)
}

/// Loads the document of a resource, or a new empty one.
pub(crate) fn load(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    certificate: &Hash,
) -> Result<Document, Error> {
    let peer = crdt_peer(resource, certificate);
    match load_stored(connection, workspace, resource, peer)? {
        Some(document) => Ok(document),
        None => Document::new(peer),
    }
}

/// Whether the store holds the collaborative state of a resource.
pub(crate) fn is_stored(
    connection: &Connection,
    workspace: Id,
    resource: Id,
) -> rusqlite::Result<bool> {
    connection
        .prepare_cached("SELECT 1 FROM document_states WHERE workspace = ?1 AND resource = ?2")?
        .exists(params![workspace.0.to_vec(), resource.0.to_vec()])
}

fn load_stored(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    peer: u64,
) -> Result<Option<Document>, Error> {
    let key = params![workspace.0.to_vec(), resource.0.to_vec()];
    let state: Option<Vec<u8>> = connection
        .query_row(
            "SELECT state FROM document_states WHERE workspace = ?1 AND resource = ?2",
            key,
            |row| row.get(0),
        )
        .optional()?;
    let Some(state) = state else {
        return Ok(None);
    };
    let mut statement = connection.prepare_cached(
        "SELECT sequence, bytes FROM document_updates
         WHERE workspace = ?1 AND resource = ?2 ORDER BY sequence",
    )?;
    let mut next = 0;
    let mut updates = Vec::new();
    for row in statement.query_map(key, |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
    })? {
        let (sequence, bytes) = row?;
        next = sequence + 1;
        updates.push(bytes);
    }
    let mut document = Document::load(&state, &updates, peer)?;
    if let Some(stored) = &mut document.stored {
        stored.next = next;
    }
    Ok(Some(document))
}

/// Stores the changes of a document since it was loaded or last stored:
/// a snapshot of a document the store does not hold yet, then appended
/// updates, rewritten as one snapshot from time to time, and its metadata
/// columns when they changed. Its search entry is brought up to date later
/// (see [`index_pending`]).
pub(crate) fn save(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    document: &mut Document,
) -> Result<(), Error> {
    document.doc.commit();
    let version = document.doc.oplog_vv();
    let meta = document.meta();
    let key = (workspace.0.to_vec(), resource.0.to_vec());
    let (content_changed, meta_changed) = match &document.stored {
        None => (true, true),
        Some(stored) => (stored.version != version, stored.meta != meta),
    };
    if !content_changed && !meta_changed {
        return Ok(());
    }
    if content_changed {
        let compact = match &document.stored {
            None => true,
            Some(stored) => {
                stored.updates + 1 >= COMPACT_UPDATES || stored.update_bytes >= COMPACT_BYTES
            }
        };
        if compact {
            write_snapshot(connection, workspace, resource, document)?;
        } else if let Some(stored) = &mut document.stored {
            let update = document
                .doc
                .export(ExportMode::updates(&stored.version))
                .map_err(|_| Error::Internal("export"))?;
            connection
                .prepare_cached(
                    "INSERT INTO document_updates (workspace, resource, sequence, bytes)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![key.0, key.1, stored.next, update])?;
            stored.next += 1;
            stored.updates += 1;
            stored.update_bytes += update.len();
            stored.version = version;
        }
    }
    if meta_changed {
        connection
            .prepare_cached(
                "INSERT INTO documents (workspace, resource, title, kind, parent, trashed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (workspace, resource) DO UPDATE SET
                   title = excluded.title, kind = excluded.kind,
                   parent = excluded.parent, trashed_at = excluded.trashed_at",
            )?
            .execute(params![
                key.0,
                key.1,
                meta.title,
                meta.kind,
                meta.parent.map(|parent| parent.0.to_vec()),
                meta.trashed.map(|time| time as i64)
            ])?;
        if let Some(stored) = &mut document.stored {
            stored.meta = meta;
        }
    }
    connection
        .prepare_cached(
            "INSERT OR IGNORE INTO search_pending (workspace, resource) VALUES (?1, ?2)",
        )?
        .execute(params![key.0, key.1])?;
    Ok(())
}

/// Replaces the stored state of a document with one snapshot.
fn write_snapshot(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    document: &mut Document,
) -> Result<(), Error> {
    let key = params![workspace.0.to_vec(), resource.0.to_vec()];
    connection
        .prepare_cached(
            "INSERT INTO document_states (workspace, resource, state) VALUES (?1, ?2, ?3)
             ON CONFLICT (workspace, resource) DO UPDATE SET state = excluded.state",
        )?
        .execute(params![
            workspace.0.to_vec(),
            resource.0.to_vec(),
            document.snapshot()?
        ])?;
    connection
        .prepare_cached("DELETE FROM document_updates WHERE workspace = ?1 AND resource = ?2")?
        .execute(key)?;
    let meta = match &document.stored {
        Some(stored) => stored.meta.clone(),
        // A document stored for the first time gets its metadata row with
        // the rest of the first save.
        None => Meta {
            title: String::new(),
            kind: String::new(),
            parent: None,
            trashed: None,
        },
    };
    document.stored = Some(Stored {
        version: document.doc.oplog_vv(),
        updates: 0,
        update_bytes: 0,
        next: 0,
        meta,
    });
    Ok(())
}

/// Removes everything stored of a resource's document: its state, its
/// metadata, and its search entry.
pub(crate) fn forget(connection: &Connection, workspace: Id, resource: Id) -> rusqlite::Result<()> {
    let key = params![workspace.0.to_vec(), resource.0.to_vec()];
    let rowid: Option<Option<i64>> = connection
        .query_row(
            "SELECT search_rowid FROM documents WHERE workspace = ?1 AND resource = ?2",
            key,
            |row| row.get(0),
        )
        .optional()?;
    if let Some(Some(rowid)) = rowid {
        connection.execute("DELETE FROM search WHERE rowid = ?1", [rowid])?;
    }
    crate::references::forget(connection, workspace, resource)?;
    for table in [
        "documents",
        "document_states",
        "document_updates",
        "search_pending",
    ] {
        connection.execute(
            &format!("DELETE FROM {table} WHERE workspace = ?1 AND resource = ?2"),
            key,
        )?;
    }
    Ok(())
}

/// Brings the search entries of documents changed since they were last
/// indexed up to date. Saving a document only marks it, since indexing the
/// whole text on every change would dominate the cost of editing.
/// At most `limit` documents are indexed, if a limit is given; returns how
/// many were.
pub fn index_pending(connection: &Connection, limit: Option<usize>) -> Result<usize, Error> {
    let pending: Vec<(Vec<u8>, Vec<u8>)> = {
        let mut statement =
            connection.prepare("SELECT workspace, resource FROM search_pending LIMIT ?1")?;
        statement
            .query_map([limit.map_or(-1, |limit| limit as i64)], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?
    };
    if pending.is_empty() {
        return Ok(0);
    }
    let transaction = connection
        .is_autocommit()
        .then(|| connection.unchecked_transaction())
        .transpose()?;
    for (workspace, resource) in &pending {
        let key = params![workspace, resource];
        let row: Option<Option<i64>> = connection
            .query_row(
                "SELECT search_rowid FROM documents WHERE workspace = ?1 AND resource = ?2",
                key,
                |row| row.get(0),
            )
            .optional()?;
        if let Some(Some(rowid)) = row {
            connection.execute("DELETE FROM search WHERE rowid = ?1", [rowid])?;
        }
        // A forgotten document has no row any more.
        if row.is_some()
            && let (Ok(workspace_id), Ok(resource_id)) = (
                <[u8; 16]>::try_from(workspace.as_slice()),
                <[u8; 16]>::try_from(resource.as_slice()),
            )
            && let Some(document) = load_stored(connection, Id(workspace_id), Id(resource_id), 0)?
        {
            connection.execute(
                "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, ?2, ?5, ?3, ?4)",
                params![document.title(), document.body().to_string(), workspace, resource, crate::references::tag_text(&document)],
            )?;
            connection.execute(
                "UPDATE documents SET search_rowid = ?3 WHERE workspace = ?1 AND resource = ?2",
                params![workspace, resource, connection.last_insert_rowid()],
            )?;
            crate::references::index(connection, Id(workspace_id), Id(resource_id), &document)?;
        }
        connection.execute(
            "DELETE FROM search_pending WHERE workspace = ?1 AND resource = ?2",
            key,
        )?;
    }
    if let Some(transaction) = transaction {
        transaction.commit()?;
    }
    Ok(pending.len())
}

/// Recovers earlier versions of resource keys from the chain that each
/// version carries (key hierarchy, section 5.2): a device that holds a
/// version, such as a guest or a restricted device given only the current
/// one, opens the previous version with it from the version's accepted key
/// item, checks it against the key check of the previous version, and goes
/// on down. `items` are accepted key items; `key_check` gives the accepted
/// key check of a version. Returns the resources it recovered keys of.
pub(crate) fn recover_earlier_versions<'a>(
    connection: &Connection,
    workspace: Id,
    items: impl IntoIterator<Item = &'a refmd_protocol::keys::ResourceKeyItem>,
    key_check: impl Fn(Id, u64) -> Option<Hash>,
) -> Result<std::collections::BTreeSet<Id>, Error> {
    let items: std::collections::BTreeMap<(Id, u64), &refmd_protocol::keys::ResourceKeyItem> =
        items
            .into_iter()
            .map(|item| ((item.resource, item.version), item))
            .collect();
    let mut recovered = std::collections::BTreeSet::new();
    // From the newest version of each resource down, so that one pass walks
    // a whole chain.
    for ((resource, version), item) in items.iter().rev() {
        if *version == 0 || resource_key(connection, workspace, *resource, version - 1)?.is_some() {
            continue;
        }
        let Some(key) = resource_key(connection, workspace, *resource, *version)? else {
            continue;
        };
        let Ok(Some(previous)) = item.previous_key(workspace, &key) else {
            continue;
        };
        let earlier = ResourceVersion {
            workspace,
            resource: *resource,
            version: version - 1,
        };
        if key_check(*resource, version - 1)
            != Some(refmd_protocol::keys::resource_key_check(
                &earlier, &previous,
            ))
        {
            continue;
        }
        store_resource_key(connection, workspace, *resource, version - 1, &previous)?;
        recovered.insert(*resource);
    }
    Ok(recovered)
}

pub(crate) fn store_resource_key(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    version: u64,
    key: &[u8; 32],
) -> rusqlite::Result<()> {
    connection.execute(
        // A verified key replaces one this device created for a change that
        // the server did not store.
        "INSERT INTO resource_keys (workspace, resource, version, key) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (workspace, resource, version) DO UPDATE SET key = excluded.key",
        params![
            workspace.0.to_vec(),
            resource.0.to_vec(),
            version as i64,
            key.to_vec()
        ],
    )?;
    Ok(())
}

pub(crate) fn resource_key(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    version: u64,
) -> rusqlite::Result<Option<[u8; 32]>> {
    let key: Option<Vec<u8>> = connection
        .query_row(
            "SELECT key FROM resource_keys WHERE workspace = ?1 AND resource = ?2 AND version = ?3",
            params![workspace.0.to_vec(), resource.0.to_vec(), version as i64],
            |row| row.get(0),
        )
        .optional()?;
    Ok(key.and_then(|key| key.try_into().ok()))
}

pub(crate) fn key_base(kind: &[u8], workspace: Id, version: u64) -> Vec<u8> {
    let mut base = kind.to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&version.to_be_bytes());
    base
}

fn content_base(workspace: Id, resource: Id, version: u64) -> Vec<u8> {
    let mut base = b"content".to_vec();
    base.extend_from_slice(&workspace.0);
    base.extend_from_slice(&resource.0);
    base.extend_from_slice(&version.to_be_bytes());
    base
}

/// The search hits for `query`, as (workspace, resource, title).
pub fn search(connection: &Connection, query: &str) -> rusqlite::Result<Vec<(Id, Id, String)>> {
    let mut statement = connection
        .prepare("SELECT workspace, resource, title FROM search WHERE search MATCH ?1 LIMIT 50")?;
    let quoted = format!("\"{}\"", query.replace('"', "\"\""));
    let rows = statement.query_map([quoted], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut hits = Vec::new();
    for row in rows {
        let (workspace, resource, title) = row?;
        if let (Ok(workspace), Ok(resource)) = (workspace.try_into(), resource.try_into()) {
            hits.push((Id(workspace), Id(resource), title));
        }
    }
    Ok(hits)
}

/// The resource of an encoded version, for callers that hold one.
pub fn version(workspace: Id, resource: Id, version: u64) -> ResourceVersion {
    ResourceVersion {
        workspace,
        resource,
        version,
    }
}

// The tests use files; the web client is tested in tests/web.rs.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "document_tests.rs"]
mod tests;
