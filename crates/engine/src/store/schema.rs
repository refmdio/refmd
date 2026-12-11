//! The database schema (docs/storage.md, section 4).

use rusqlite::Connection;

use super::StoreError;

/// The version of the store: its tables and the encodings of what they hold.
/// A store of another version is refused as incompatible (storage, section
/// 1). A later version that changes either brings stores of this version to
/// it with a migration.
pub const SCHEMA_VERSION: u32 = 1;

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

CREATE INDEX objects_by_resource ON objects (scope_id, resource) WHERE resource IS NOT NULL;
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
    intent BLOB
) STRICT;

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

-- Tags and intra-workspace document links indexed alongside search.
CREATE TABLE document_tags (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    tag TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (workspace, resource, tag)
);
CREATE INDEX document_tags_by_tag ON document_tags (tag, workspace);

CREATE TABLE document_links (
    workspace BLOB NOT NULL,
    source BLOB NOT NULL,
    target BLOB NOT NULL,
    PRIMARY KEY (workspace, source, target)
);
CREATE INDEX document_links_by_target ON document_links (workspace, target);
";

/// Creates the schema in a new store, and refuses a store of another
/// version.
pub(super) fn prepare(connection: &mut Connection) -> Result<(), StoreError> {
    let version: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        0 => {
            let transaction = connection.transaction()?;
            transaction.execute_batch(SCHEMA)?;
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            transaction.commit()?;
            Ok(())
        }
        SCHEMA_VERSION => {
            crate::references::ensure_tables(connection)?;
            Ok(())
        }
        _ => Err(StoreError::Incompatible),
    }
}
