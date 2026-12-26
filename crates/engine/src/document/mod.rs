//! Collaborative documents (key hierarchy, section 6): creating resources,
//! local edits as update batches, and importing the batches of others.

pub(crate) mod attachments;
pub(crate) mod comments;
pub(crate) mod forks;
pub(crate) mod history;
pub(crate) mod names;
pub(crate) mod queries;
pub(crate) mod references;
pub(crate) mod tree;

use loro::{ExportMode, LoroDoc, LoroText, LoroValue, VersionVector};
use refmd_protocol::content::{Snapshot, UpdateBatch, open_snapshot, open_update_batch};
use refmd_protocol::federation::{
    ContentHeaderV2, ResourceKeyIdContext, ResourceKeysV2, UpdateBatchV2,
    build_resource_key_item_v2, open_update_batch_v2, seal_update_batch_v2,
};
use refmd_protocol::keys::{ResourceVersion, crdt_peer};
use refmd_protocol::sync::{AnyObject, ObjectType, Submission};
use refmd_protocol::wire::Timestamp;
use refmd_protocol::wire::label::aead;
use refmd_protocol::wire::{Hash, Id};
use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use crate::engine::Read;
use crate::federation::{KeyPair, random_key, resource_chain_base, resource_wrap_base};
use crate::{Engine, Error, Scope, counters, document, outbox};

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
    /// Set when reconciling pre-cut offline divergence so the engine emits a
    /// healing shallow `SnapshotV2` once the outbox clears.
    pub(crate) needs_healing_snapshot: bool,
    /// Set when `import_state` replaces `doc` with a `ShallowSnapshot`, so
    /// `document::save` rewrites `document_states` and clears `document_updates`
    /// instead of appending a delta across a moved shallow cut.
    adopted_shallow: bool,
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

pub use refmd_model::splice;

fn doc_from_snapshot(state: &[u8], peer: u64) -> Result<LoroDoc, Error> {
    let doc = LoroDoc::from_snapshot(state).map_err(|_| Error::Internal("document state"))?;
    doc.set_peer_id(peer)
        .map_err(|_| Error::Internal("peer id"))?;
    doc.set_record_timestamp(true);
    doc.set_change_merge_interval(120);
    Ok(doc)
}

/// Reads the explicitly stored `meta["type"]` string of `doc`, without
/// defaulting unset metadata to `KIND_MARKDOWN`.
fn explicit_kind(doc: &LoroDoc) -> Option<String> {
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

    fn apply_plugin_entries(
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

    fn configure_doc(&self, doc: &LoroDoc) -> Result<(), Error> {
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
    let meta =
        LoroDoc::decode_import_blob_meta(&state, true).map_err(|_| Error::Internal("snapshot"))?;
    if !matches!(meta.mode, loro::EncodedBlobMode::Snapshot) {
        return Err(Error::Internal("snapshot"));
    }
    document.import_state(&state)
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
    let is_plugin_data = meta.kind == KIND_PLUGIN_DATA;
    let key = (workspace.0.to_vec(), resource.0.to_vec());
    let (content_changed, meta_changed) = match &document.stored {
        None => (true, true),
        Some(stored) => (stored.version != version, stored.meta != meta),
    };
    if !content_changed && !meta_changed {
        return Ok(());
    }
    connection
        .prepare_cached("DELETE FROM document_query_cache WHERE workspace = ?1 AND resource = ?2")?
        .execute(params![key.0, key.1])?;
    if content_changed {
        let compact = match &document.stored {
            None => true,
            Some(stored) => {
                document.adopted_shallow
                    || (is_plugin_data && !document.doc.is_shallow())
                    || !stored
                        .version
                        .includes_vv(&document.doc.shallow_since_vv().to_vv())
                    || stored.updates + 1 >= COMPACT_UPDATES
                    || stored.update_bytes >= COMPACT_BYTES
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
        connection
            .prepare_cached("DELETE FROM plugin_data_cache WHERE workspace = ?1 AND resource = ?2")?
            .execute(params![key.0, key.1])?;
        for (plugin, value) in document.all_plugin_data() {
            connection
                .prepare_cached(
                    "INSERT INTO plugin_data_cache (workspace, resource, plugin, value)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![key.0, key.1, plugin, value])?;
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
    if !is_plugin_data {
        connection
            .prepare_cached(
                "INSERT OR IGNORE INTO search_pending (workspace, resource) VALUES (?1, ?2)",
            )?
            .execute(params![key.0, key.1])?;
    }
    Ok(())
}

/// Replaces the stored state of a document with one snapshot.
fn write_snapshot(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    document: &mut Document,
) -> Result<(), Error> {
    let pre_vv = document.doc.oplog_vv();
    let is_plugin_data = document.kind() == KIND_PLUGIN_DATA;
    let prev_pending = if is_plugin_data && !document.adopted_shallow {
        document.doc.export_pending_updates().ok().flatten()
    } else {
        None
    };
    let sent_own = document.sent.get(&document.peer).copied().unwrap_or(0);
    let pre_own = pre_vv.get(&document.peer).copied().unwrap_or(0);
    let unsent_entries = (is_plugin_data && document.sent != pre_vv && sent_own < pre_own)
        .then(|| document.all_plugin_data());
    let mut bytes = document.snapshot()?;
    if is_plugin_data {
        let fresh = doc_from_snapshot(&bytes, document.peer)?;
        let fresh_shallow_own = fresh
            .shallow_since_vv()
            .get(&document.peer)
            .copied()
            .unwrap_or(0);
        document.doc = fresh;
        document.sent = document.doc.oplog_vv();
        if let Some(entries) = unsent_entries {
            if sent_own >= fresh_shallow_own {
                if sent_own > 0 {
                    document.sent.insert(document.peer, sent_own);
                } else {
                    document.sent.remove(&document.peer);
                }
            } else {
                document.apply_plugin_entries(&entries)?;
                document.doc.commit();
                if document.doc.oplog_vv() != pre_vv {
                    bytes = document.snapshot()?;
                }
            }
        }
        if let Some(pending) = prev_pending {
            let candidate = document.doc.fork();
            document.configure_doc(&candidate)?;
            if candidate.import(&pending).is_ok()
                && explicit_kind(&candidate).as_deref() == Some(KIND_PLUGIN_DATA)
            {
                document.doc = candidate;
            }
        }
    }
    let key = params![workspace.0.to_vec(), resource.0.to_vec()];
    connection
        .prepare_cached(
            "INSERT INTO document_states (workspace, resource, state) VALUES (?1, ?2, ?3)
             ON CONFLICT (workspace, resource) DO UPDATE SET state = excluded.state",
        )?
        .execute(params![workspace.0.to_vec(), resource.0.to_vec(), bytes])?;
    connection
        .prepare_cached("DELETE FROM document_updates WHERE workspace = ?1 AND resource = ?2")?
        .execute(key)?;
    connection
        .prepare_cached("DELETE FROM document_query_cache WHERE workspace = ?1 AND resource = ?2")?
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
    document.adopted_shallow = false;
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
        "plugin_data_cache",
        "document_query_cache",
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
    index_pending_bounded(connection, limit, None)
}

/// Indexes up to `limit` pending documents and stops once cumulative indexed
/// body bytes reach `max_body_bytes` (always indexing at least 1 document so
/// oversized notes make guaranteed forward progress).
pub(crate) fn index_pending_bounded(
    connection: &Connection,
    limit: Option<usize>,
    max_body_bytes: Option<usize>,
) -> Result<usize, Error> {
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
    let mut indexed_count = 0usize;
    let mut cumulative_body_bytes = 0usize;
    for (workspace, resource) in &pending {
        if indexed_count > 0
            && let Some(budget) = max_body_bytes
            && cumulative_body_bytes >= budget
        {
            break;
        }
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
            let body = document.body().to_string();
            cumulative_body_bytes = cumulative_body_bytes.saturating_add(body.len());
            connection.execute(
                "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, ?2, ?5, ?3, ?4)",
                params![
                    document.title(),
                    body,
                    workspace,
                    resource,
                    crate::references::tag_text(&document)
                ],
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
        indexed_count += 1;
    }
    if let Some(transaction) = transaction {
        transaction.commit()?;
    }
    Ok(indexed_count)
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

impl Engine {
    /// Returns the active v2 `(resource_key_id, key)` for `resource`, creating
    /// a chained v2 `ResourceKeysV2` batch when:
    /// - a legacy v1 resource is edited for the first time in an upgraded v2
    ///   workspace, OR
    /// - `ResourceKeyDag::needs_new_version` indicates forward-secrecy rotation
    ///   is required (after link revocation, member removal, or device revocation).
    ///
    /// Fails closed if existing active parent keys are not held locally so this
    /// device never forges an unchained root key.
    pub(crate) fn ensure_resource_key(
        &mut self,
        workspace: Id,
        resource: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        created: Timestamp,
    ) -> Result<KeyPair, Error> {
        let needs_rotation = self.workspace(&workspace).is_some_and(|view| {
            view.resource_keys_v2(&resource).is_some_and(|dag| {
                dag.needs_new_version(view.dag(), view.current_state(), resource)
            })
        });

        // 1. Check for a locally queued ResourceKeysV2 in outbox for the current `wk_id` first.
        let mut queued_rk = None;
        for queued in
            outbox::pending_control(self.store().connection(), Scope::Workspace(workspace))?
        {
            for object in &queued.submission.objects {
                if object.object_type == ObjectType::ResourceKeysV2
                    && let Ok(AnyObject::ResourceKeysV2(batch)) = object.parse()
                    && batch.batch.tbs.workspace_key_id == wk_id
                {
                    for item in &batch.items {
                        if item.resource == resource {
                            queued_rk = Some(item.key_id);
                        }
                    }
                }
            }
        }
        if let Some(rk_id) = queued_rk
            && let Some(key) = self.load_resource_key(workspace, resource, rk_id)?
        {
            return Ok((rk_id, key));
        }

        // 2. Reuse an active non-poisoned v2 key ONLY if forward-secrecy rotation
        //    is not required.
        if !needs_rotation && let Some(view) = self.workspace(&workspace) {
            for rk_id in view.active_resource_key_ids(&resource) {
                if let Some(key) = self.load_resource_key(workspace, resource, rk_id)? {
                    return Ok((rk_id, key));
                }
            }
        }

        // 3. Mint a fresh v2 resource key chaining ALL active parent keys (v2
        //    and/or legacy v1). Fail closed if any active parent key is missing!
        let (device, signer) = self.content_signer(workspace)?;
        let mut owned_parents: Vec<KeyPair> = Vec::new();
        if let Some(view) = self.workspace(&workspace) {
            let active_v2_ids = view.active_resource_key_ids(&resource);
            for &rk_id in &active_v2_ids {
                if view
                    .resource_keys_v2(&resource)
                    .and_then(|dag| dag.node(&rk_id))
                    .is_some_and(|node| node.is_legacy_v1)
                {
                    continue;
                }
                let Some(key) = self.load_resource_key(workspace, resource, rk_id)? else {
                    return Err(Error::NoWorkspace);
                };
                owned_parents.push((rk_id, key));
            }
            if let Some((ver, check)) = view.latest_legacy_resource_key_check(&resource) {
                let legacy_is_active = active_v2_ids.contains(&check);
                if legacy_is_active && !owned_parents.iter().any(|(h, _)| *h == check) {
                    let Some(old_k) = document::resource_key(
                        self.store().connection(),
                        workspace,
                        resource,
                        ver,
                    )?
                    else {
                        return Err(Error::NoWorkspace);
                    };
                    owned_parents.push((check, Zeroizing::new(old_k)));
                }
            }
            // Never forge an empty-parent root for a resource that already has keys.
            if owned_parents.is_empty() && view.resource_keys_v2(&resource).is_some() {
                return Err(Error::NoWorkspace);
            }
        }
        let new_rk = random_key()?;
        let new_rk_id = self
            .store_mut()
            .transaction(|transaction| -> Result<Hash, Error> {
                let wrap_gen = counters::reserve(
                    transaction,
                    &resource_wrap_base(workspace, wk_id),
                    aead::RESOURCE_KEY_V2.as_str(),
                    1,
                )?;
                let parents_vec: Vec<(Hash, &[u8; 32])> =
                    owned_parents.iter().map(|(h, k)| (*h, &**k)).collect();
                let chain_gen = if parents_vec.is_empty() {
                    0
                } else {
                    let mut sorted_parents: Vec<Hash> =
                        parents_vec.iter().map(|(h, _)| *h).collect();
                    sorted_parents.sort();
                    let temp_id = refmd_protocol::federation::resource_key_id(
                        &ResourceKeyIdContext {
                            workspace,
                            resource,
                            workspace_key_id: wk_id,
                            key_parents: sorted_parents,
                            author_certificate: signer.certificate,
                        },
                        &new_rk,
                    );
                    counters::reserve(
                        transaction,
                        &resource_chain_base(workspace, resource, temp_id),
                        aead::RESOURCE_KEY_CHAIN_V2.as_str(),
                        parents_vec.len() as u32,
                    )?
                };
                let item = build_resource_key_item_v2(
                    workspace,
                    resource,
                    wk_id,
                    wk,
                    &new_rk,
                    &parents_vec,
                    &signer.certificate,
                    wrap_gen,
                    chain_gen,
                )?;
                let rk_id = item.key_id;
                let batch = ResourceKeysV2::sign(
                    workspace,
                    wk_id,
                    signer.clone(),
                    vec![item],
                    &device.signing,
                )?;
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
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![AnyObject::ResourceKeysV2(batch).to_object()],
                    },
                    created,
                )?;
                Ok(rk_id)
            })?;
        Ok((new_rk_id, new_rk))
    }

    /// Returns an existing active non-poisoned native v2 resource key for
    /// `resource` when it can be reused directly without needing a workspace
    /// key (e.g., for resource-scoped restricted devices or when no rotation is
    /// required).
    pub(crate) fn reusable_resource_key(
        &self,
        workspace: Id,
        resource: Id,
    ) -> Result<Option<KeyPair>, Error> {
        let mut queued_rk = None;
        for queued in
            outbox::pending_control(self.store().connection(), Scope::Workspace(workspace))?
        {
            for object in &queued.submission.objects {
                if object.object_type == ObjectType::ResourceKeysV2
                    && let Ok(AnyObject::ResourceKeysV2(batch)) = object.parse()
                {
                    for item in &batch.items {
                        if item.resource == resource {
                            queued_rk = Some(item.key_id);
                        }
                    }
                }
            }
        }
        if let Some(rk_id) = queued_rk
            && let Some(key) = self.load_resource_key(workspace, resource, rk_id)?
        {
            return Ok(Some((rk_id, key)));
        }
        let Some(view) = self.workspace(&workspace) else {
            return Ok(None);
        };
        if !view.is_v2() {
            return Ok(None);
        }
        let needs_rotation = view
            .resource_keys_v2(&resource)
            .is_some_and(|dag| dag.needs_new_version(view.dag(), view.current_state(), resource));
        if needs_rotation {
            return Ok(None);
        }
        for rk_id in view.active_resource_key_ids(&resource) {
            if view
                .resource_keys_v2(&resource)
                .and_then(|dag| dag.node(&rk_id))
                .is_some_and(|node| node.is_legacy_v1)
            {
                continue;
            }
            if let Some(key) = self.load_resource_key(workspace, resource, rk_id)? {
                return Ok(Some((rk_id, key)));
            }
        }
        Ok(None)
    }

    /// Commits a pre-extracted CRDT update to a v2 workspace using an explicit
    /// `(rk_id, rk)` pair (allowing resource-scoped restricted devices to edit
    /// without holding a workspace key).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_document_with_key(
        &mut self,
        workspace: Id,
        resource: Id,
        rk_id: Hash,
        rk: &[u8; 32],
        created: Timestamp,
        doc: &mut document::Document,
        updates: &[u8],
    ) -> Result<(), Error> {
        let (device, signer) = self.content_signer(workspace)?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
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
                let batch = seal_update_batch_v2(header, updates, rk, &device.signing, generation)?;
                document::save(transaction, workspace, resource, doc)?;
                outbox::queue(
                    transaction,
                    Scope::Workspace(workspace),
                    &Submission {
                        objects: vec![AnyObject::UpdateBatchV2(batch).to_object()],
                    },
                    created,
                )?;
                Ok(())
            })
    }

    /// Commits a pre-extracted CRDT update to a v2 workspace (lazily upgrading
    /// or rotating the resource key via `ensure_resource_key` only after a
    /// non-empty update is confirmed, then emitting `UpdateBatchV2`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_document_updates(
        &mut self,
        workspace: Id,
        resource: Id,
        wk_id: Hash,
        wk: &[u8; 32],
        created: Timestamp,
        doc: &mut document::Document,
        updates: &[u8],
    ) -> Result<(), Error> {
        let (rk_id, rk) = self.ensure_resource_key(workspace, resource, wk_id, wk, created)?;
        self.commit_document_with_key(workspace, resource, rk_id, &rk, created, doc, updates)
    }

    /// Imports an admitted v2 `UpdateBatchV2` from another sender.
    pub(crate) fn receive_update_batch(
        &mut self,
        workspace: Id,
        batch: &UpdateBatchV2,
    ) -> Result<Read, Error> {
        let header = &batch.tbs.header;
        let Some(own_certificate) = self.own_certificate()? else {
            return Ok(Read::NeedsKey);
        };
        if header.signer.certificate == own_certificate {
            return Ok(Read::Unchanged);
        }
        let Some(key) =
            self.load_resource_key(workspace, header.resource, header.resource_key_id)?
        else {
            return Ok(Read::NeedsKey);
        };
        let Some(signing_key) = self
            .workspace(&workspace)
            .and_then(|v| v.signer_public_key_v2(&header.signer))
        else {
            return Ok(Read::NeedsKey);
        };
        let plaintext = open_update_batch_v2(batch, &signing_key, &key)?;
        let peer = crdt_peer(header.resource, &header.signer.certificate);
        let mut doc = self.take_document(workspace, header.resource, &own_certificate)?;
        let imported = doc.import_from(&plaintext, peer);
        self.put_document(
            workspace,
            header.resource,
            doc,
            matches!(imported, Ok(true)),
        )?;
        Ok(if imported? {
            Read::Imported
        } else {
            Read::Unchanged
        })
    }
}

// The tests use files; the web client is tested in tests/web.rs.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tests/document.rs"]
mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "tests/fuzz.rs"]
mod fuzz_tests;
