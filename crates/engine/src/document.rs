//! Collaborative documents (key hierarchy, section 6): creating resources,
//! local edits as update batches, and importing the batches of others.

use loro::{ExportMode, LoroDoc, LoroText, LoroValue, VersionVector};
use refmd_protocol::content::{ContentHeader, UpdateBatch, open_update_batch, seal_update_batch};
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
}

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
        })
    }

    fn load(state: &[u8], peer: u64) -> Result<Self, Error> {
        let doc = LoroDoc::from_snapshot(state).map_err(|_| Error::Internal("document state"))?;
        doc.set_peer_id(peer)
            .map_err(|_| Error::Internal("peer id"))?;
        doc.set_record_timestamp(true);
        doc.set_change_merge_interval(120);
        let sent = doc.oplog_vv();
        Ok(Self { doc, peer, sent })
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

    fn snapshot(&self) -> Result<Vec<u8>, Error> {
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
    save(connection, workspace, resource, &document)?;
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

/// Loads the document of a resource, or a new empty one.
pub(crate) fn load(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    certificate: &Hash,
) -> Result<Document, Error> {
    let state: Option<Vec<u8>> = connection
        .query_row(
            "SELECT state FROM documents WHERE workspace = ?1 AND resource = ?2",
            params![workspace.0.to_vec(), resource.0.to_vec()],
            |row| row.get(0),
        )
        .optional()?;
    let peer = crdt_peer(resource, certificate);
    match state {
        Some(state) => Document::load(&state, peer),
        None => Document::new(peer),
    }
}

/// Stores a document's state, its metadata, and its search entry.
fn save(
    connection: &Connection,
    workspace: Id,
    resource: Id,
    document: &Document,
) -> Result<(), Error> {
    let title = document.title();
    let body = document.body().to_string();
    connection.execute(
        "INSERT INTO documents (workspace, resource, state, title, kind, parent, trashed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (workspace, resource) DO UPDATE SET
           state = excluded.state, title = excluded.title, kind = excluded.kind,
           parent = excluded.parent, trashed_at = excluded.trashed_at",
        params![
            workspace.0.to_vec(),
            resource.0.to_vec(),
            document.snapshot()?,
            title,
            document.kind(),
            document.parent().map(|parent| parent.0.to_vec()),
            document.trashed().map(|time| time as i64)
        ],
    )?;
    connection.execute(
        "DELETE FROM search WHERE workspace = ?1 AND resource = ?2",
        params![workspace.0.to_vec(), resource.0.to_vec()],
    )?;
    connection.execute(
        "INSERT INTO search (title, body, tags, workspace, resource) VALUES (?1, ?2, '', ?3, ?4)",
        params![title, body, workspace.0.to_vec(), resource.0.to_vec()],
    )?;
    Ok(())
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
