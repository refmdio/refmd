//! Collaborative documents (key hierarchy, section 6): creating resources,
//! local edits as update batches, and importing the batches of others.

pub(crate) mod attachments;
pub(crate) mod comments;
mod commits;
pub(crate) mod forks;
pub(crate) mod history;
pub(crate) mod names;
pub(crate) mod queries;
pub(crate) mod references;
pub(crate) mod storage;
pub(crate) mod tree;

#[cfg(any(test, feature = "test-support"))]
pub use storage::search;
pub(crate) use storage::{
    forget, import, import_snapshot_unsaved, import_unsaved, index_pending, index_pending_bounded,
    is_stored, load, recover_earlier_versions, resource_key, save, store_resource_key,
};

use loro::{ExportMode, LoroDoc, LoroText, LoroValue, VersionVector};
use refmd_protocol::keys::ResourceVersion;
use refmd_protocol::wire::Id;

use crate::Error;

/// The collaborative state of a resource: its metadata and its body.
pub struct Document {
    pub(super) doc: LoroDoc,
    pub(super) peer: u64,
    /// The version up to which this device's operations have been encoded
    /// into update batches, with every other peer's operations, which this
    /// device never sends.
    pub(super) sent: VersionVector,
    /// What the local store holds of the document, once it holds it.
    pub(super) stored: Option<Stored>,
    /// Set when reconciling pre-cut offline divergence so the engine emits a
    /// healing shallow `SnapshotV2` once the outbox clears.
    pub(crate) needs_healing_snapshot: bool,
    /// Set when `import_state` replaces `doc` with a `ShallowSnapshot`, so
    /// `document::save` rewrites `document_states` and clears `document_updates`
    /// instead of appending a delta across a moved shallow cut.
    pub(super) adopted_shallow: bool,
}

/// The stored form of a document (storage, section 4.3): a snapshot of its
/// state, the updates appended since, and its metadata columns.
pub(super) struct Stored {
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
pub(super) struct Meta {
    title: String,
    kind: String,
    parent: Option<Id>,
    trashed: Option<u64>,
}

/// The number and total size of appended updates after which the stored
/// state is rewritten as one snapshot.
pub(super) const COMPACT_UPDATES: u32 = 128;
pub(super) const COMPACT_BYTES: usize = 256 * 1024;

/// How many recent changes/operations a `KIND_PLUGIN_DATA` shallow snapshot
/// retains so concurrent online peers can merge incremental `UpdateBatchV2`s
/// without hitting the shallow cut, and the maximum serialized snapshot size
/// before falling back to a tip-only shallow cut.
const PLUGIN_DATA_TAIL_CHANGES: usize = 8;
const PLUGIN_DATA_MAX_SNAPSHOT_BYTES: usize = 1024 * 1024;

/// The container names of a document's collaborative state.
const META: &str = "meta";
const BODY: &str = "body";

pub use refmd_model::{KIND_FOLDER, KIND_MARKDOWN};
/// The type of a workspace's plugin data resource, which holds one plugin's
/// data shared by the workspace's members and does not appear in the folder
/// tree (key hierarchy, section 6.8). Its title is the plugin's identifier.
pub(crate) const KIND_PLUGIN_DATA: &str = "plugin-data";
/// The map of plugin data in a document's collaborative state.
const PLUGINS: &str = "plugins";
/// The map of relative attachment paths (`attachments/<name>`) to their
/// 16-byte attachment identifiers in a document's collaborative state.
const ATTACHMENTS: &str = "attachments";

/// Normalizes a proposed attachment filename so it is safe as a single path
/// segment inside `./attachments/<name>` and valid in Markdown link targets.
pub(crate) fn sanitize_attachment_name(name: &str) -> String {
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

pub use refmd_model::splice;

pub(super) fn doc_from_snapshot(state: &[u8], peer: u64) -> Result<LoroDoc, Error> {
    let doc = LoroDoc::from_snapshot(state).map_err(|_| Error::Internal("document state"))?;
    doc.set_peer_id(peer)
        .map_err(|_| Error::Internal("peer id"))?;
    doc.set_record_timestamp(true);
    doc.set_change_merge_interval(120);
    Ok(doc)
}

/// Reads the explicitly stored `meta["type"]` string of `doc`, without
/// defaulting unset metadata to `KIND_MARKDOWN`.
pub(super) fn explicit_kind(doc: &LoroDoc) -> Option<String> {
    match doc.get_map(META).get("type") {
        Some(loro::ValueOrContainer::Value(LoroValue::String(kind))) => Some(kind.to_string()),
        _ => None,
    }
}

fn status_has_foreign(status: &loro::ImportStatus, peer: u64) -> bool {
    status.success.iter().any(|(other, _)| *other != peer)
        || status
            .pending
            .as_ref()
            .is_some_and(|pending| pending.iter().any(|(other, _)| *other != peer))
}

/// Verifies on an empty `LoroDoc` (with no pre-existing `pending_changes` that
/// could unpark into `status.success`) that `update` itself contains only
/// operations of `peer`.
fn check_update_sole_peer(update: &[u8], peer: u64) -> Result<(), Error> {
    let probe = LoroDoc::new();
    let status = probe
        .import(update)
        .map_err(|_| Error::Internal("import"))?;
    if status_has_foreign(&status, peer) {
        return Err(Error::Internal("update with operations of another peer"));
    }
    Ok(())
}

impl Document {
    pub(crate) fn new(peer: u64) -> Result<Self, Error> {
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
            needs_healing_snapshot: false,
            adopted_shallow: false,
        })
    }

    pub(super) fn load(state: &[u8], updates: &[Vec<u8>], peer: u64) -> Result<Self, Error> {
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
            needs_healing_snapshot: false,
            adopted_shallow: false,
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

    #[cfg(test)]
    pub(crate) fn is_shallow(&self) -> bool {
        self.doc.is_shallow()
    }

    #[cfg(test)]
    pub(crate) fn has_pending_updates(&self) -> bool {
        self.doc.export_pending_updates().ok().flatten().is_some()
    }

    pub(super) fn meta(&self) -> Meta {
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

    /// All plugin data stored in this resource, keyed by plugin identifier.
    pub fn all_plugin_data(&self) -> std::collections::BTreeMap<String, String> {
        let mut out = std::collections::BTreeMap::new();
        let map = self.doc.get_map(PLUGINS);
        if let Ok(entries) = map.get_deep_value().into_map() {
            for (key, value) in entries.iter() {
                if let LoroValue::String(text) = value {
                    out.insert(key.clone(), text.to_string());
                }
            }
        }
        out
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

    pub(crate) fn set_meta(&self, key: &str, value: impl Into<LoroValue>) -> Result<(), Error> {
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

    /// Registers an exact relative attachment path (`attachments/<name>`) ->
    /// `attachment` mapping (used when preserving attachment paths across
    /// workspace rebuild migration).
    pub(crate) fn set_attachment_entry(&self, key: &str, attachment: Id) -> Result<(), Error> {
        self.doc
            .get_map(ATTACHMENTS)
            .insert(key, attachment.0.to_vec())
            .map_err(|_| Error::Internal("attachment map"))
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

    /// Removes all relative-path mappings in this document that point to
    /// `attachment`, returning the removed map keys.
    pub fn remove_attachment_by_id(&self, attachment: Id) -> Result<Vec<String>, Error> {
        let keys: Vec<String> = self
            .attachments()
            .into_iter()
            .filter_map(|(k, id)| (id == attachment).then_some(k))
            .collect();
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let map = self.doc.get_map(ATTACHMENTS);
        for key in &keys {
            map.delete(key)
                .map_err(|_| Error::Internal("attachment map"))?;
        }
        Ok(keys)
    }

    /// The changes made on this device since the last batch, if any.
    pub(crate) fn take_update(&mut self) -> Result<Option<Vec<u8>>, Error> {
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
        if self.kind() == KIND_PLUGIN_DATA {
            let tip = self.doc.oplog_frontiers();
            let ids: Vec<loro::ID> = tip.iter().collect();
            let shallow_vv = self.doc.shallow_since_vv();
            let mut remaining = PLUGIN_DATA_TAIL_CHANGES;
            let mut target: Option<loro::ID> = None;
            if !ids.is_empty() {
                let _ = self.doc.travel_change_ancestors(&ids, &mut |change| {
                    let floor = shallow_vv.get(&change.id.peer).copied().unwrap_or(0);
                    let first = change.id.counter.max(floor);
                    let last = change.id.counter + change.len as i32 - 1;
                    if last >= first {
                        let avail = (last - first + 1) as usize;
                        if avail >= remaining {
                            let counter = last - (remaining - 1) as i32;
                            target = Some(loro::ID::new(change.id.peer, counter));
                            return std::ops::ControlFlow::Break(());
                        }
                        target = Some(loro::ID::new(change.id.peer, first));
                        remaining -= avail;
                    }
                    std::ops::ControlFlow::Continue(())
                });
            }
            let f_target = match target {
                Some(id) => loro::Frontiers::from_id(id),
                None => tip.clone(),
            };
            let mut bytes = self
                .doc
                .export(ExportMode::shallow_snapshot(&f_target))
                .map_err(|_| Error::Internal("snapshot"))?;
            if bytes.len() > PLUGIN_DATA_MAX_SNAPSHOT_BYTES {
                bytes = self
                    .doc
                    .export(ExportMode::shallow_snapshot(&tip))
                    .map_err(|_| Error::Internal("snapshot"))?;
            }
            return Ok(bytes);
        }
        self.doc
            .export(ExportMode::Snapshot)
            .map_err(|_| Error::Internal("snapshot"))
    }

    fn refresh_sent_after_import(&mut self) {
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
    }

    pub(super) fn apply_plugin_entries(
        &self,
        entries: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), Error> {
        let current = self.all_plugin_data();
        let map = self.doc.get_map(PLUGINS);
        for key in current.keys() {
            if !entries.contains_key(key) {
                map.delete(key)
                    .map_err(|_| Error::Internal("plugin data"))?;
            }
        }
        for (key, value) in entries {
            if current.get(key) != Some(value) {
                map.insert(key, value.as_str())
                    .map_err(|_| Error::Internal("plugin data"))?;
            }
        }
        Ok(())
    }

    pub(super) fn configure_doc(&self, doc: &LoroDoc) -> Result<(), Error> {
        doc.set_peer_id(self.peer)
            .map_err(|_| Error::Internal("peer id"))?;
        doc.set_record_timestamp(true);
        doc.set_change_merge_interval(120);
        Ok(())
    }

    /// Forks `self.doc` while preserving its local configuration and any
    /// out-of-order updates currently parked in `pending_changes` (`LoroDoc::fork`
    /// alone omits `pending_changes`). Never calls `fork_at`, so it works on
    /// both shallow and full-history documents.
    pub(crate) fn clone_doc(&self) -> Result<LoroDoc, Error> {
        let candidate = self.doc.fork();
        self.configure_doc(&candidate)?;
        if let Some(pending) = self
            .doc
            .export_pending_updates()
            .map_err(|_| Error::Internal("pending updates"))?
        {
            candidate
                .import(&pending)
                .map_err(|_| Error::Internal("pending updates"))?;
        }
        Ok(candidate)
    }

    /// Forks `self.doc` without any parked `pending_changes`. Uses `fork()` on
    /// shallow documents (where `fork_at` is unsupported) and `fork_at` when
    /// `frontiers` is supplied on a full-history document.
    fn fork_without_pending(&self, frontiers: Option<&loro::Frontiers>) -> Result<LoroDoc, Error> {
        let restored = if self.doc.is_shallow() {
            self.doc.fork()
        } else if let Some(frontiers) = frontiers {
            if frontiers.is_empty() {
                LoroDoc::new()
            } else {
                self.doc
                    .fork_at(frontiers)
                    .map_err(|_| Error::Internal("rollback"))?
            }
        } else {
            self.doc.fork()
        };
        self.configure_doc(&restored)?;
        Ok(restored)
    }

    /// Rolls a non-shallow `self.doc` back to `frontiers` and restores any
    /// pre-existing `pending_changes`. Shallow code paths never mutate
    /// `self.doc` in-place before validation because `LoroDoc::fork_at` is not
    /// supported on shallow documents.
    fn rollback_to(
        &mut self,
        frontiers: &loro::Frontiers,
        prev_pending: Option<&[u8]>,
    ) -> Result<(), Error> {
        debug_assert!(!self.doc.is_shallow());
        let restored = self.fork_without_pending(Some(frontiers))?;
        self.doc = restored;
        if let Some(pending) = prev_pending {
            self.doc
                .import(pending)
                .map_err(|_| Error::Internal("pending updates"))?;
        }
        Ok(())
    }

    /// Imports an update after checking that it contains only operations of
    /// `peer` (key hierarchy, section 6.3) and never mutates the resource's
    /// `KIND_PLUGIN_DATA` vs non-`KIND_PLUGIN_DATA` classification.
    pub(crate) fn import_from(&mut self, update: &[u8], peer: u64) -> Result<bool, Error> {
        let Ok(meta) = LoroDoc::decode_import_blob_meta(update, true) else {
            return Ok(false);
        };
        if !matches!(meta.mode, loro::EncodedBlobMode::Updates)
            || meta.partial_end_vv.iter().any(|(other, _)| *other != peer)
        {
            return Ok(false);
        }
        let before_vv = self.doc.oplog_vv();
        let local_explicit = explicit_kind(&self.doc);
        let uninitialized =
            before_vv.is_empty() && !self.doc.is_shallow() && local_explicit.is_none();
        let was_plugin_data =
            self.doc.is_shallow() || local_explicit.as_deref() == Some(KIND_PLUGIN_DATA);
        let prev_pending = self
            .doc
            .export_pending_updates()
            .map_err(|_| Error::Internal("pending updates"))?;
        if prev_pending.is_some() {
            check_update_sole_peer(update, peer)?;
        }

        if was_plugin_data {
            let candidate = self.clone_doc()?;
            let status = match candidate.import(update) {
                Ok(status) => status,
                Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
                    if prev_pending.is_some() {
                        let clean = self.fork_without_pending(None)?;
                        return match clean.import(update) {
                            Ok(clean_status) => {
                                if status_has_foreign(&clean_status, peer) {
                                    return Err(Error::Internal(
                                        "update with operations of another peer",
                                    ));
                                }
                                if explicit_kind(&clean).as_deref() != Some(KIND_PLUGIN_DATA) {
                                    return Err(Error::Internal("plugin-data kind cannot change"));
                                }
                                self.doc = clean;
                                self.refresh_sent_after_import();
                                Ok(true)
                            }
                            Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
                                Ok(false)
                            }
                            Err(_) => Err(Error::Internal("import")),
                        };
                    }
                    return Ok(false);
                }
                Err(_) => return Err(Error::Internal("import")),
            };
            if prev_pending.is_none() && status_has_foreign(&status, peer) {
                return Err(Error::Internal("update with operations of another peer"));
            }
            if explicit_kind(&candidate).as_deref() != Some(KIND_PLUGIN_DATA) {
                if prev_pending.is_some() {
                    let clean = self.fork_without_pending(None)?;
                    if let Ok(clean_status) = clean.import(update)
                        && !status_has_foreign(&clean_status, peer)
                        && !clean_status.success.is_empty()
                        && clean_status.pending.is_none()
                        && explicit_kind(&clean).as_deref() == Some(KIND_PLUGIN_DATA)
                    {
                        self.doc = clean;
                        self.refresh_sent_after_import();
                        return Ok(true);
                    }
                }
                return Err(Error::Internal("plugin-data kind cannot change"));
            }
            self.doc = candidate;
            self.refresh_sent_after_import();
            return Ok(true);
        }

        let prev_frontiers = self.doc.oplog_frontiers();
        let status = match self.doc.import(update) {
            Ok(status) => status,
            Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
                return Ok(false);
            }
            Err(_) => return Err(Error::Internal("import")),
        };
        if prev_pending.is_none() && status_has_foreign(&status, peer) {
            self.rollback_to(&prev_frontiers, None)?;
            return Err(Error::Internal("update with operations of another peer"));
        }
        if !uninitialized && explicit_kind(&self.doc).as_deref() == Some(KIND_PLUGIN_DATA) {
            if prev_pending.is_some() {
                let clean = self.fork_without_pending(Some(&prev_frontiers))?;
                if let Ok(clean_status) = clean.import(update)
                    && !status_has_foreign(&clean_status, peer)
                    && !clean_status.success.is_empty()
                    && clean_status.pending.is_none()
                    && explicit_kind(&clean).as_deref() != Some(KIND_PLUGIN_DATA)
                {
                    self.doc = clean;
                    self.refresh_sent_after_import();
                    return Ok(true);
                }
            }
            self.rollback_to(&prev_frontiers, prev_pending.as_deref())?;
            return Err(Error::Internal(
                "non-plugin-data document cannot become plugin-data",
            ));
        }
        if uninitialized && prev_pending.is_some() && !status.success.is_empty() {
            let clean = LoroDoc::new();
            self.configure_doc(&clean)?;
            if let Ok(clean_status) = clean.import(update)
                && !status_has_foreign(&clean_status, peer)
                && !clean_status.success.is_empty()
                && clean_status.pending.is_none()
            {
                let clean_is_plugin = explicit_kind(&clean).as_deref() == Some(KIND_PLUGIN_DATA);
                let merged_is_plugin =
                    explicit_kind(&self.doc).as_deref() == Some(KIND_PLUGIN_DATA);
                if clean_is_plugin != merged_is_plugin {
                    self.doc = clean;
                }
            }
        }
        self.refresh_sent_after_import();
        Ok(true)
    }
}

impl Document {
    /// Imports the state of a snapshot (key hierarchy, section 6.2). Its
    /// operations may be of any peer: the snapshot's signer, who holds
    /// `edit`, vouches for them.
    ///
    /// Shallow snapshots are strictly restricted to `KIND_PLUGIN_DATA`
    /// resources so no editor peer can ever strip version history from user
    /// Markdown, folder, or custom plugin documents.
    pub(crate) fn import_state(&mut self, state: &[u8]) -> Result<bool, Error> {
        let Ok(meta) = LoroDoc::decode_import_blob_meta(state, true) else {
            return Ok(false);
        };
        if !matches!(
            meta.mode,
            loro::EncodedBlobMode::Snapshot | loro::EncodedBlobMode::ShallowSnapshot
        ) {
            return Ok(false);
        }
        let before = self.doc.oplog_vv();
        let was_shallow = self.doc.is_shallow();
        let local_explicit_kind = explicit_kind(&self.doc);
        let uninitialized = before.is_empty() && !was_shallow && local_explicit_kind.is_none();
        let was_plugin_data =
            was_shallow || local_explicit_kind.as_deref() == Some(KIND_PLUGIN_DATA);

        let snap_doc = doc_from_snapshot(state, self.peer)?;
        let snap_kind = explicit_kind(&snap_doc);
        let snap_is_plugin_data = snap_kind.as_deref() == Some(KIND_PLUGIN_DATA);
        let snap_is_shallow =
            matches!(meta.mode, loro::EncodedBlobMode::ShallowSnapshot) || snap_doc.is_shallow();

        if snap_is_shallow || was_shallow {
            let local_allows_plugin_data =
                local_explicit_kind.as_deref() == Some(KIND_PLUGIN_DATA) || uninitialized;
            if !snap_is_plugin_data || !local_allows_plugin_data {
                return Err(Error::Internal(
                    "shallow snapshot on non-plugin-data document",
                ));
            }
        }

        if !uninitialized && was_plugin_data != snap_is_plugin_data {
            return Err(Error::Internal("snapshot kind mismatch"));
        }

        if matches!(meta.mode, loro::EncodedBlobMode::Snapshot) {
            let prev_pending = self
                .doc
                .export_pending_updates()
                .map_err(|_| Error::Internal("pending updates"))?;
            if was_shallow {
                let candidate = self.clone_doc()?;
                match candidate.import(state) {
                    Ok(_) => {
                        if explicit_kind(&candidate).as_deref() != Some(KIND_PLUGIN_DATA) {
                            if prev_pending.is_some() {
                                let clean = self.fork_without_pending(None)?;
                                if clean.import(state).is_ok()
                                    && explicit_kind(&clean).as_deref() == Some(KIND_PLUGIN_DATA)
                                {
                                    self.doc = clean;
                                    self.refresh_sent_after_import();
                                    return Ok(self.doc.oplog_vv() != before);
                                }
                            }
                            return Err(Error::Internal("snapshot kind mismatch"));
                        }
                        self.doc = candidate;
                        self.refresh_sent_after_import();
                        return Ok(self.doc.oplog_vv() != before);
                    }
                    Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {}
                    Err(_) => return Err(Error::Internal("import")),
                }
            } else {
                let prev_frontiers = self.doc.oplog_frontiers();
                match self.doc.import(state) {
                    Ok(_) => {
                        let expected_plugin_data = if uninitialized {
                            snap_is_plugin_data
                        } else {
                            was_plugin_data
                        };
                        let after_is_plugin_data =
                            explicit_kind(&self.doc).as_deref() == Some(KIND_PLUGIN_DATA);
                        if after_is_plugin_data != expected_plugin_data {
                            if prev_pending.is_some() {
                                let clean = self.fork_without_pending(Some(&prev_frontiers))?;
                                if clean.import(state).is_ok()
                                    && (explicit_kind(&clean).as_deref() == Some(KIND_PLUGIN_DATA))
                                        == expected_plugin_data
                                {
                                    self.doc = clean;
                                    self.refresh_sent_after_import();
                                    return Ok(self.doc.oplog_vv() != before);
                                }
                            }
                            self.rollback_to(&prev_frontiers, prev_pending.as_deref())?;
                            return Err(Error::Internal("snapshot kind mismatch"));
                        }
                        self.refresh_sent_after_import();
                        return Ok(self.doc.oplog_vv() != before);
                    }
                    Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
                        if !was_plugin_data {
                            return Err(Error::Internal("import"));
                        }
                    }
                    Err(_) => return Err(Error::Internal("import")),
                }
            }
        }

        // Invariant above guarantees both `snap_doc` and `self` are `KIND_PLUGIN_DATA`.
        debug_assert_eq!(snap_kind.as_deref(), Some(KIND_PLUGIN_DATA));
        let snap_vv = snap_doc.oplog_vv();
        let had_pending = self.doc.export_pending_updates().ok().flatten().is_some();

        // Fast-forward, or non-shallow `KIND_PLUGIN_DATA` doc upgrading to an
        // equivalent shallow snapshot (shedding pre-cut history, advancing the
        // shallow root, or wiping stale pending ops).
        if snap_vv.includes_vv(&before) {
            let shallow_advanced = snap_doc.shallow_since_vv() != self.doc.shallow_since_vv();
            if matches!(meta.mode, loro::EncodedBlobMode::ShallowSnapshot)
                && (snap_vv != before || !was_shallow || had_pending || shallow_advanced)
            {
                self.doc = snap_doc;
                self.sent = self.doc.oplog_vv();
                self.adopted_shallow = true;
                return Ok(snap_vv != before || !was_shallow || had_pending || shallow_advanced);
            }
            if snap_vv != before {
                self.doc = snap_doc;
                self.sent = self.doc.oplog_vv();
                self.adopted_shallow |= self.doc.is_shallow();
                return Ok(true);
            }
            return Ok(false);
        }

        // Local doc holds operations not present in `snap_vv`. When all extra
        // operations can be exported and apply cleanly onto `snap_doc` without
        // parking pending deps, they are post-cut concurrent edits; otherwise
        // they depend on pre-cut history and require counter-advancing healing.
        let can_export_extra =
            !was_shallow || snap_vv.includes_vv(&self.doc.shallow_since_vv().to_vv());
        if can_export_extra
            && matches!(meta.mode, loro::EncodedBlobMode::ShallowSnapshot)
            && let Ok(extra) = self.doc.export(ExportMode::updates(&snap_vv))
        {
            match snap_doc.import(&extra) {
                Ok(status) if status.pending.is_none() => {
                    if explicit_kind(&snap_doc).as_deref() != Some(KIND_PLUGIN_DATA) {
                        return Err(Error::Internal("plugin-data kind cannot change"));
                    }
                    let local_own = before.get(&self.peer).copied().unwrap_or(0);
                    let sent_own = self.sent.get(&self.peer).copied().unwrap_or(0);
                    self.doc = snap_doc;
                    self.sent = self.doc.oplog_vv();
                    if sent_own < local_own {
                        if sent_own > 0 {
                            self.sent.insert(self.peer, sent_own);
                        } else {
                            self.sent.remove(&self.peer);
                        }
                    }
                    self.adopted_shallow = true;
                    return Ok(self.doc.oplog_vv() != before || !was_shallow || had_pending);
                }
                Ok(_) | Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
                    return self.heal_pre_cut_divergence(state, &before);
                }
                Err(_) => return Err(Error::Internal("import")),
            }
        }

        let prev_pending = self
            .doc
            .export_pending_updates()
            .map_err(|_| Error::Internal("pending updates"))?;
        let candidate = self.clone_doc()?;
        match candidate.import(state) {
            Ok(_) => {
                if explicit_kind(&candidate).as_deref() != Some(KIND_PLUGIN_DATA) {
                    if prev_pending.is_some() {
                        let clean = self.fork_without_pending(None)?;
                        if clean.import(state).is_ok()
                            && explicit_kind(&clean).as_deref() == Some(KIND_PLUGIN_DATA)
                        {
                            self.doc = clean;
                            self.refresh_sent_after_import();
                            return Ok(self.doc.oplog_vv() != before);
                        }
                    }
                    return Err(Error::Internal("plugin-data kind cannot change"));
                }
                self.doc = candidate;
                self.refresh_sent_after_import();
                Ok(self.doc.oplog_vv() != before)
            }
            Err(loro::LoroError::ImportUpdatesThatDependsOnOutdatedVersion) => {
                if before.includes_vv(&snap_vv) {
                    return Ok(false);
                }
                self.heal_pre_cut_divergence(state, &before)
            }
            Err(_) => Err(Error::Internal("import")),
        }
    }

    /// Reconciles an offline pre-cut branch with a newer shallow snapshot by
    /// adopting the snapshot, advancing `self.peer` past any tainted pre-cut
    /// counters `[snap_own .. local_own)`, sealing those counters into a tip
    /// shallow root, re-applying any unsent local plugin entries, and flagging
    /// the document so `write_snapshot_if_due` emits a healing `SnapshotV2`.
    fn heal_pre_cut_divergence(
        &mut self,
        state: &[u8],
        local_vv: &VersionVector,
    ) -> Result<bool, Error> {
        let local_own = local_vv.get(&self.peer).copied().unwrap_or(0);
        let sent_own = self.sent.get(&self.peer).copied().unwrap_or(0);
        let unsent_entries = (sent_own < local_own).then(|| self.all_plugin_data());

        let snap_doc = doc_from_snapshot(state, self.peer)?;
        let snap_own = snap_doc.oplog_vv().get(&self.peer).copied().unwrap_or(0);
        self.doc = snap_doc;

        if local_own > snap_own {
            // Advance one counter past `local_own` (`target_own = local_own + 1`)
            // and seal shallow at the tip so every tainted pre-cut counter
            // `[snap_own .. local_own)` is absorbed below the shallow root and
            // `snap_vv` strictly dominates even peers that already applied those
            // pre-cut ops before seeing the shallow cut.
            let target_own = local_own + 1;
            let k = target_own - snap_own;
            let meta_map = self.doc.get_map(META);
            let mut next_val = match meta_map.get("_compact_seq") {
                Some(loro::ValueOrContainer::Value(LoroValue::I64(n))) => n.wrapping_add(1),
                _ => i64::from(snap_own) + 1,
            };
            for step in 0..k {
                if step + 1 == k && k > 1 {
                    meta_map
                        .delete("_compact_seq")
                        .map_err(|_| Error::Internal("metadata"))?;
                } else {
                    meta_map
                        .insert("_compact_seq", next_val)
                        .map_err(|_| Error::Internal("metadata"))?;
                    next_val = next_val.wrapping_add(1);
                }
                self.doc.commit();
            }
            debug_assert_eq!(
                self.doc.oplog_vv().get(&self.peer).copied().unwrap_or(0),
                target_own
            );
            let tip = self.doc.oplog_frontiers();
            let sealed = self
                .doc
                .export(ExportMode::shallow_snapshot(&tip))
                .map_err(|_| Error::Internal("snapshot"))?;
            self.doc = doc_from_snapshot(&sealed, self.peer)?;
            self.needs_healing_snapshot = true;
        }

        self.sent = self.doc.oplog_vv();
        if let Some(entries) = unsent_entries {
            self.apply_plugin_entries(&entries)?;
            self.doc.commit();
        }
        self.adopted_shallow = true;
        Ok(true)
    }
}

#[cfg(feature = "fuzzing")]
impl Document {
    /// Constructs a fresh document for `fuzz/` targets.
    pub fn fuzz_new(peer: u64) -> Result<Self, Error> {
        Self::new(peer)
    }

    /// Exposes `Document::import_from` to standalone `cargo-fuzz` targets.
    pub fn fuzz_import_from(&mut self, update: &[u8], peer: u64) -> Result<bool, Error> {
        self.import_from(update, peer)
    }

    /// Exposes `Document::import_state` to standalone `cargo-fuzz` targets.
    pub fn fuzz_import_state(&mut self, state: &[u8]) -> Result<bool, Error> {
        self.import_state(state)
    }

    /// Exposes `Document::load` to standalone `cargo-fuzz` targets.
    pub fn fuzz_load(state: &[u8], updates: &[Vec<u8>], peer: u64) -> Result<Self, Error> {
        Self::load(state, updates, peer)
    }

    /// Returns every peer identifier present in the document's oplog.
    pub fn fuzz_oplog_peers(&self) -> Vec<u64> {
        self.doc.oplog_vv().keys().copied().collect()
    }

    /// Exports a snapshot to verify document consistency after fuzzed imports.
    pub fn fuzz_snapshot(&self) -> Result<Vec<u8>, Error> {
        self.snapshot()
    }

    /// Exports pending local edits as a Loro update blob for corpus seeding.
    pub fn fuzz_take_update(&mut self) -> Result<Option<Vec<u8>>, Error> {
        self.take_update()
    }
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
#[path = "tests/document.rs"]
mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tests/fuzz.rs"]
mod fuzz_tests;
