//! The database schema (docs/storage.md, section 4).

use rusqlite::Connection;

use super::StoreError;

/// The version of the store: its tables and the encodings of what they hold.
/// A store of another version is refused as incompatible (storage, section
/// 1). Version 1 stores are migrated atomically in place to version 2.
pub const SCHEMA_VERSION: u32 = 2;

const SCHEMA: &str = "
CREATE TABLE settings (
    name TEXT PRIMARY KEY,
    value BLOB NOT NULL
) STRICT;

-- Device keys, account secrets, link secrets, and audit key seeds.
CREATE TABLE secrets (
    name TEXT PRIMARY KEY,
    value BLOB NOT NULL
) STRICT;

CREATE TABLE workspace_keys (
    workspace BLOB NOT NULL,
    epoch INTEGER NOT NULL,
    key BLOB NOT NULL,
    PRIMARY KEY (workspace, epoch)
) STRICT;

CREATE TABLE resource_keys (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    version INTEGER NOT NULL,
    key BLOB NOT NULL,
    PRIMARY KEY (workspace, resource, version)
) STRICT;

-- Sender counters per base key and label (wire format, section 3.2). The
-- count is reserved in blocks; `reserved` is the end of the current block.
CREATE TABLE sender_counters (
    base BLOB NOT NULL,
    label TEXT NOT NULL,
    generation INTEGER NOT NULL,
    reserved INTEGER NOT NULL,
    PRIMARY KEY (base, label)
) STRICT;

CREATE TABLE header_sequences (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    next INTEGER NOT NULL,
    PRIMARY KEY (workspace, resource)
) STRICT;

-- Records of every account log the client has verified.
CREATE TABLE account_records (
    account BLOB NOT NULL,
    sequence INTEGER NOT NULL,
    record BLOB NOT NULL,
    PRIMARY KEY (account, sequence)
) STRICT;

-- Objects received from the server, with their acceptance results.
-- Several objects may share a position: the server delivers a guest an
-- excerpt of each resource key item its link covers, all at the position of
-- their key batch, numbered by `part`. `unread` marks an object whose content
-- could not be read for lack of a key, to read again once the key arrives;
-- `reason` is why an object was not accepted. The encoding is last, so that
-- reading the columns that describe an object does not walk the pages of a
-- large encoding.
CREATE TABLE objects (
    scope_kind INTEGER NOT NULL,
    scope_id BLOB NOT NULL,
    position INTEGER NOT NULL,
    part INTEGER NOT NULL DEFAULT 0,
    object_type INTEGER NOT NULL,
    stored_at INTEGER NOT NULL,
    resource BLOB,
    status INTEGER NOT NULL,
    reason TEXT,
    unread INTEGER NOT NULL DEFAULT 0,
    object BLOB NOT NULL,
    PRIMARY KEY (scope_kind, scope_id, position, part)
) STRICT;

CREATE INDEX objects_by_scope_type_pos ON objects (scope_kind, scope_id, object_type, status, position, part);
CREATE INDEX objects_by_scope_type_pos_all ON objects (scope_kind, scope_id, object_type, position, part);
CREATE INDEX objects_by_kind_type_pos ON objects (scope_kind, object_type, status, position);
CREATE INDEX objects_by_resource_pos ON objects (scope_kind, scope_id, resource, position, part) WHERE resource IS NOT NULL;
CREATE INDEX objects_by_resource_type_pos ON objects (scope_kind, scope_id, resource, object_type, status, position, part) WHERE resource IS NOT NULL;
CREATE INDEX objects_unread ON objects (scope_id, position) WHERE unread = 1;
CREATE INDEX objects_pending ON objects (scope_kind, scope_id, position) WHERE status = 0;

CREATE TABLE cursors (
    scope_kind INTEGER NOT NULL,
    scope_id BLOB NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (scope_kind, scope_id)
) STRICT;

-- Submissions waiting to be sent, with the intent of authorization changes,
-- which are built again after a conflict.
CREATE TABLE outbox (
    id INTEGER PRIMARY KEY,
    scope_kind INTEGER NOT NULL,
    scope_id BLOB NOT NULL,
    submission BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    intent BLOB,
    is_control INTEGER NOT NULL DEFAULT 1
) STRICT;

CREATE INDEX outbox_by_scope ON outbox (scope_kind, scope_id, id);
CREATE INDEX outbox_control_by_scope ON outbox (scope_kind, scope_id, id) WHERE is_control = 1;

-- Requests to the server about resources, such as moving one to the trash,
-- which wait until the server replies (sync, section 8.4).
CREATE TABLE requests (
    id INTEGER PRIMARY KEY,
    workspace BLOB NOT NULL,
    event TEXT NOT NULL,
    resource BLOB NOT NULL
) STRICT;

-- Documents' metadata, with the row of their search entry. Their
-- collaborative state is a snapshot with the updates appended since
-- (storage, section 4.3).
CREATE TABLE documents (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL DEFAULT 'markdown',
    parent BLOB,
    tags TEXT NOT NULL DEFAULT '',
    trashed_at INTEGER,
    search_rowid INTEGER,
    PRIMARY KEY (workspace, resource)
) STRICT;

CREATE INDEX documents_by_kind_title ON documents (workspace, kind, title, resource);

CREATE TABLE document_states (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    state BLOB NOT NULL,
    PRIMARY KEY (workspace, resource)
) STRICT;

CREATE TABLE document_updates (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    sequence INTEGER NOT NULL,
    bytes BLOB NOT NULL,
    PRIMARY KEY (workspace, resource, sequence)
) STRICT;

CREATE TABLE links (
    workspace BLOB NOT NULL,
    source BLOB NOT NULL,
    target BLOB NOT NULL,
    PRIMARY KEY (workspace, source, target)
) STRICT;

CREATE VIRTUAL TABLE search USING fts5(
    title, body, tags,
    workspace UNINDEXED, resource UNINDEXED,
    tokenize = 'trigram'
);

-- Documents whose search entries wait to be indexed after the changes that
-- mark them.
CREATE TABLE search_pending (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    PRIMARY KEY (workspace, resource)
) STRICT;

CREATE TABLE attachment_chunks (
    workspace BLOB NOT NULL,
    attachment BLOB NOT NULL,
    chunk INTEGER NOT NULL,
    ciphertext BLOB NOT NULL,
    uploaded INTEGER NOT NULL,
    accessed_at INTEGER NOT NULL,
    PRIMARY KEY (workspace, attachment, chunk)
) STRICT;

CREATE INDEX attachment_chunks_pending ON attachment_chunks (workspace, attachment) WHERE uploaded = 0;

-- Attachments whose chunks wait to be uploaded before their manifest is
-- submitted (sync, section 12).
CREATE TABLE attachment_uploads (
    workspace BLOB NOT NULL,
    attachment BLOB NOT NULL,
    manifest BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (workspace, attachment)
) STRICT;

-- Notifications this device has opened and checked, so that listing them
-- does not open every one again.
CREATE TABLE opened_notifications (
    hash BLOB PRIMARY KEY,
    workspace BLOB NOT NULL,
    body BLOB NOT NULL,
    sender BLOB,
    stored_at INTEGER NOT NULL
) STRICT;

CREATE INDEX opened_notifications_by_ws_stored ON opened_notifications (workspace, stored_at DESC);

";

/// Audit bookkeeping tables (single source of truth shared with `forget.rs`).
const AUDIT_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS audit_titles (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    title TEXT NOT NULL,
    PRIMARY KEY (workspace, resource)
);
CREATE TABLE IF NOT EXISTS audit_renames (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (workspace, resource)
);
CREATE TABLE IF NOT EXISTS audit_deliveries (
    workspace BLOB NOT NULL,
    key BLOB NOT NULL,
    recipient BLOB NOT NULL,
    encryption_generation INTEGER NOT NULL,
    PRIMARY KEY (workspace, key, recipient, encryption_generation)
);
";

/// Tags and intra-workspace document links indexed alongside search.
const REFERENCE_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS document_tags (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    tag TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (workspace, resource, tag)
);
CREATE INDEX IF NOT EXISTS document_tags_by_tag ON document_tags (tag, workspace);

CREATE TABLE IF NOT EXISTS document_links (
    workspace BLOB NOT NULL,
    source BLOB NOT NULL,
    target BLOB NOT NULL,
    PRIMARY KEY (workspace, source, target)
);
CREATE INDEX IF NOT EXISTS document_links_by_target ON document_links (workspace, target);
";

/// Read-through cache of plugin key-value payloads stored inside a resource's
/// Loro `plugins` map so `plugin_data()` / `data.get` completes in O(1) SQLite
/// time without replaying large Loro snapshots.
pub(crate) const PLUGIN_DATA_CACHE_SQL: &str = "
CREATE TABLE IF NOT EXISTS plugin_data_cache (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    plugin TEXT NOT NULL,
    value TEXT,
    PRIMARY KEY (workspace, resource, plugin)
);
";

/// Read-through cache of parsed front matter, tags, timestamps, and body byte
/// length per document so `documents.query` (`plugin_query`) avoids loading
/// Loro snapshots and re-parsing unchanged documents.
pub(crate) const DOCUMENT_QUERY_CACHE_SQL: &str = "
CREATE TABLE IF NOT EXISTS document_query_cache (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    front_matter TEXT NOT NULL,
    tags TEXT NOT NULL,
    created_ms INTEGER,
    modified_ms INTEGER,
    body_len INTEGER NOT NULL,
    PRIMARY KEY (workspace, resource)
) STRICT;
";

/// Verified binary checkpoints of [`refmd_protocol::federation::FederatedWorkspaceView`]
/// keyed by workspace ID and the gap-free `cursors.position` they cover, so
/// `Engine::open` restores workspace views in O(1) without scanning `objects`.
pub(crate) const WORKSPACE_CHECKPOINTS_SQL: &str = "
CREATE TABLE IF NOT EXISTS workspace_checkpoints (
    workspace BLOB PRIMARY KEY,
    position INTEGER NOT NULL,
    checkpoint BLOB NOT NULL
) STRICT;
";

/// Indexes added in place on existing `SCHEMA_VERSION` stores so type-filtered,
/// resource-filtered, notification-pruning, attachment-upload, and plugin-data
/// queries run in O(log N) with zero full table scans or temp B-tree sorts.
const QUERY_ACCELERATION_INDEXES_SQL: &str = "
DROP INDEX IF EXISTS objects_by_resource;
CREATE INDEX IF NOT EXISTS objects_by_scope_type_pos ON objects (scope_kind, scope_id, object_type, status, position, part);
CREATE INDEX IF NOT EXISTS objects_by_scope_type_pos_all ON objects (scope_kind, scope_id, object_type, position, part);
CREATE INDEX IF NOT EXISTS objects_by_kind_type_pos ON objects (scope_kind, object_type, status, position);
CREATE INDEX IF NOT EXISTS objects_by_resource_pos ON objects (scope_kind, scope_id, resource, position, part) WHERE resource IS NOT NULL;
CREATE INDEX IF NOT EXISTS objects_by_resource_type_pos ON objects (scope_kind, scope_id, resource, object_type, status, position, part) WHERE resource IS NOT NULL;
CREATE INDEX IF NOT EXISTS opened_notifications_by_ws_stored ON opened_notifications (workspace, stored_at DESC);
CREATE INDEX IF NOT EXISTS attachment_chunks_pending ON attachment_chunks (workspace, attachment) WHERE uploaded = 0;
CREATE INDEX IF NOT EXISTS documents_by_kind_title ON documents (workspace, kind, title, resource);
";

/// Ensures tables added to existing `SCHEMA_VERSION` stores exist, queueing
/// a re-index if reference tables were freshly created.
fn ensure_auxiliary_tables(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(AUDIT_TABLES_SQL)?;
    connection.execute_batch(PLUGIN_DATA_CACHE_SQL)?;
    connection.execute_batch(DOCUMENT_QUERY_CACHE_SQL)?;
    connection.execute_batch(WORKSPACE_CHECKPOINTS_SQL)?;
    connection.execute_batch(QUERY_ACCELERATION_INDEXES_SQL)?;
    let has_is_control: bool = connection.query_row(
        "SELECT count(*) > 0 FROM pragma_table_info('outbox') WHERE name = 'is_control'",
        [],
        |row| row.get(0),
    )?;
    if !has_is_control {
        connection.execute(
            "ALTER TABLE outbox ADD COLUMN is_control INTEGER NOT NULL DEFAULT 1",
            [],
        )?;
    }
    connection.execute_batch(
        "CREATE INDEX IF NOT EXISTS outbox_by_scope ON outbox (scope_kind, scope_id, id);
         CREATE INDEX IF NOT EXISTS outbox_control_by_scope ON outbox (scope_kind, scope_id, id) WHERE is_control = 1;",
    )?;
    let existed: bool = connection.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'document_links'",
        [],
        |row| row.get(0),
    )?;
    if !existed {
        connection.execute_batch(REFERENCE_TABLES_SQL)?;
        connection.execute(
            "INSERT OR IGNORE INTO search_pending (workspace, resource)
             SELECT workspace, resource FROM documents",
            [],
        )?;
    }
    let inline_tags_indexed: bool = connection.query_row(
        "SELECT count(*) > 0 FROM settings WHERE name = 'inline_tags_indexed_v1'",
        [],
        |row| row.get(0),
    )?;
    if !inline_tags_indexed {
        connection.execute(
            "INSERT OR IGNORE INTO search_pending (workspace, resource)
             SELECT workspace, resource FROM documents",
            [],
        )?;
        connection.execute(
            "INSERT OR REPLACE INTO settings (name, value) VALUES ('inline_tags_indexed_v1', X'01')",
            [],
        )?;
    }
    Ok(())
}

/// V2 content-addressed key storage and federation warning tables added in
/// `SCHEMA_VERSION = 2` (single source of truth shared with `forget.rs`).
pub(crate) const V2_FEDERATION_TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS workspace_keys_v2 (
    workspace BLOB NOT NULL,
    key_id BLOB NOT NULL,
    key BLOB NOT NULL,
    poisoned INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (workspace, key_id)
) STRICT;

CREATE TABLE IF NOT EXISTS resource_keys_v2 (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    key_id BLOB NOT NULL,
    key BLOB NOT NULL,
    poisoned INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (workspace, resource, key_id)
) STRICT;

CREATE TABLE IF NOT EXISTS federation_warnings (
    workspace BLOB NOT NULL,
    warning_kind TEXT NOT NULL,
    detail TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (workspace, warning_kind)
) STRICT;
";

/// Creates the schema in a new store, migrates v1 -> v2 in place, and refuses
/// stores written by newer versions.
pub(super) fn prepare(connection: &mut Connection) -> Result<(), StoreError> {
    let version: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        0 => {
            let transaction = connection.transaction()?;
            transaction.execute_batch(SCHEMA)?;
            transaction.execute_batch(REFERENCE_TABLES_SQL)?;
            transaction.execute_batch(AUDIT_TABLES_SQL)?;
            transaction.execute_batch(PLUGIN_DATA_CACHE_SQL)?;
            transaction.execute_batch(DOCUMENT_QUERY_CACHE_SQL)?;
            transaction.execute_batch(WORKSPACE_CHECKPOINTS_SQL)?;
            transaction.execute_batch(V2_FEDERATION_TABLES_SQL)?;
            transaction.execute(
                "INSERT OR REPLACE INTO settings (name, value) VALUES ('inline_tags_indexed_v1', X'01')",
                [],
            )?;
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            transaction.commit()?;
            Ok(())
        }
        1 => {
            let transaction = connection.transaction()?;
            transaction.execute_batch(V2_FEDERATION_TABLES_SQL)?;
            // If a previous v1 client silently skipped unknown v2 objects via
            // `ObjectBatch::decode_lossy`, reset cursors back to 0 so the v2
            // client re-syncs all skipped objects cleanly.
            let had_skipped: bool = transaction
                .query_row(
                    "SELECT count(*) > 0 FROM settings WHERE name LIKE 'skipped-objects%'",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if had_skipped {
                transaction.execute("UPDATE cursors SET position = 0", [])?;
                transaction.execute(
                    "DELETE FROM settings WHERE name LIKE 'skipped-objects%'",
                    [],
                )?;
            }
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            transaction.commit()?;
            ensure_auxiliary_tables(connection)?;
            Ok(())
        }
        SCHEMA_VERSION => {
            ensure_auxiliary_tables(connection)?;
            connection.execute_batch(V2_FEDERATION_TABLES_SQL)?;
            Ok(())
        }
        _ => Err(StoreError::Incompatible),
    }
}
