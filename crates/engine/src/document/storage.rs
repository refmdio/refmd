//! SQLite persistence (`document_states`, `document_updates`, `resource_keys`),
//! version-chain recovery, and FTS5 full-text search indexing for [`Document`].

use loro::{ExportMode, LoroDoc};
use refmd_protocol::content::{Snapshot, UpdateBatch, open_snapshot, open_update_batch};
use refmd_protocol::keys::{ResourceVersion, crdt_peer};
use refmd_protocol::wire::{Hash, Id};
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    COMPACT_BYTES, COMPACT_UPDATES, Document, KIND_PLUGIN_DATA, Meta, Stored, doc_from_snapshot,
    explicit_kind,
};
use crate::Error;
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
pub(crate) fn index_pending(connection: &Connection, limit: Option<usize>) -> Result<usize, Error> {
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
#[cfg(any(test, feature = "test-support"))]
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
