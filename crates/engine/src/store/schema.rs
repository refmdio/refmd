//! The database schema and its migrations (docs/storage.md, section 4).

use rusqlite::Connection;

use super::StoreError;

/// The schema version that this client writes.
pub const SCHEMA_VERSION: u32 = 8;

const VERSION_1: &str = "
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
CREATE TABLE objects (
    scope_kind INTEGER NOT NULL,
    scope_id BLOB NOT NULL,
    position INTEGER NOT NULL,
    object_type INTEGER NOT NULL,
    object BLOB NOT NULL,
    stored_at INTEGER NOT NULL,
    resource BLOB,
    status INTEGER NOT NULL,
    reason TEXT,
    PRIMARY KEY (scope_kind, scope_id, position)
) STRICT;

CREATE INDEX objects_by_resource ON objects (scope_id, resource) WHERE resource IS NOT NULL;

CREATE TABLE cursors (
    scope_kind INTEGER NOT NULL,
    scope_id BLOB NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (scope_kind, scope_id)
) STRICT;

CREATE TABLE outbox (
    id INTEGER PRIMARY KEY,
    scope_kind INTEGER NOT NULL,
    scope_id BLOB NOT NULL,
    submission BLOB NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE documents (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    state BLOB NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL DEFAULT 'markdown',
    parent BLOB,
    tags TEXT NOT NULL DEFAULT '',
    trashed_at INTEGER,
    PRIMARY KEY (workspace, resource)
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

CREATE TABLE attachment_chunks (
    workspace BLOB NOT NULL,
    attachment BLOB NOT NULL,
    chunk INTEGER NOT NULL,
    ciphertext BLOB NOT NULL,
    uploaded INTEGER NOT NULL,
    accessed_at INTEGER NOT NULL,
    PRIMARY KEY (workspace, attachment, chunk)
) STRICT;
";

/// Version 2: the intent of queued authorization changes, which are built
/// again after a conflict.
const VERSION_2: &str = "
ALTER TABLE outbox ADD COLUMN intent BLOB;
";

/// Version 3: requests to the server about resources, such as moving one to
/// the trash, which wait until the server replies (sync, section 8.4).
const VERSION_3: &str = "
CREATE TABLE requests (
    id INTEGER PRIMARY KEY,
    workspace BLOB NOT NULL,
    event TEXT NOT NULL,
    resource BLOB NOT NULL
) STRICT;
";

/// Version 4: attachments whose chunks wait to be uploaded before their
/// manifest is submitted (sync, section 12).
const VERSION_4: &str = "
CREATE TABLE attachment_uploads (
    workspace BLOB NOT NULL,
    attachment BLOB NOT NULL,
    manifest BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (workspace, attachment)
) STRICT;
";

/// Version 5: notifications this device has opened and checked, so that
/// listing them does not open every one again.
const VERSION_5: &str = "
CREATE TABLE opened_notifications (
    hash BLOB PRIMARY KEY,
    workspace BLOB NOT NULL,
    body BLOB NOT NULL,
    sender BLOB,
    stored_at INTEGER NOT NULL
) STRICT;
";

/// Version 6: documents keep their collaborative state apart from their
/// metadata, as a snapshot with the updates appended since, and their search
/// entries are found by row identifier and indexed after the changes that
/// mark them (storage, section 4.3).
const VERSION_6: &str = "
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

CREATE TABLE search_pending (
    workspace BLOB NOT NULL,
    resource BLOB NOT NULL,
    PRIMARY KEY (workspace, resource)
) STRICT;

INSERT INTO document_states (workspace, resource, state)
    SELECT workspace, resource, state FROM documents;
ALTER TABLE documents DROP COLUMN state;
ALTER TABLE documents ADD COLUMN search_rowid INTEGER;

CREATE TEMP TABLE search_rows AS
    SELECT rowid AS id, workspace, resource FROM search;
CREATE INDEX temp.search_rows_by_resource ON search_rows (workspace, resource);
UPDATE documents SET search_rowid = (
    SELECT max(id) FROM search_rows
    WHERE search_rows.workspace = documents.workspace
      AND search_rows.resource = documents.resource
);
DROP TABLE temp.search_rows;
INSERT INTO search_pending (workspace, resource)
    SELECT workspace, resource FROM documents WHERE search_rowid IS NULL;

-- Whether the content of a stored object could not be read for lack of a
-- key, so that it is read again once the key arrives, and the reason an
-- object was not accepted.
ALTER TABLE objects ADD COLUMN unread INTEGER NOT NULL DEFAULT 0;
CREATE INDEX objects_unread ON objects (scope_id, position) WHERE unread = 1;
";

/// Version 7: an object's encoding moves to the end of its row, so that
/// reading the columns that describe it, such as its status or resource, no
/// longer walks the pages of a large encoding; objects that wait are indexed.
const VERSION_7: &str = "
CREATE TABLE objects_rebuilt (
    scope_kind INTEGER NOT NULL,
    scope_id BLOB NOT NULL,
    position INTEGER NOT NULL,
    object_type INTEGER NOT NULL,
    stored_at INTEGER NOT NULL,
    resource BLOB,
    status INTEGER NOT NULL,
    reason TEXT,
    unread INTEGER NOT NULL DEFAULT 0,
    object BLOB NOT NULL,
    PRIMARY KEY (scope_kind, scope_id, position)
) STRICT;
INSERT INTO objects_rebuilt
    (scope_kind, scope_id, position, object_type, stored_at, resource, status, reason, unread, object)
    SELECT scope_kind, scope_id, position, object_type, stored_at, resource, status, reason, unread, object
    FROM objects;
DROP TABLE objects;
ALTER TABLE objects_rebuilt RENAME TO objects;
CREATE INDEX objects_by_resource ON objects (scope_id, resource) WHERE resource IS NOT NULL;
CREATE INDEX objects_unread ON objects (scope_id, position) WHERE unread = 1;
CREATE INDEX objects_pending ON objects (scope_kind, scope_id, position) WHERE status = 0;
";

/// Version 8: several objects may share a position. The server delivers a
/// guest an excerpt of each resource key item its link covers, all at the
/// position of their key batch; each is kept, numbered by its part.
const VERSION_8: &str = "
CREATE TABLE objects_rebuilt (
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
INSERT INTO objects_rebuilt
    (scope_kind, scope_id, position, part, object_type, stored_at, resource, status, reason, unread, object)
    SELECT scope_kind, scope_id, position, 0, object_type, stored_at, resource, status, reason, unread, object
    FROM objects;
DROP TABLE objects;
ALTER TABLE objects_rebuilt RENAME TO objects;
CREATE INDEX objects_by_resource ON objects (scope_id, resource) WHERE resource IS NOT NULL;
CREATE INDEX objects_unread ON objects (scope_id, position) WHERE unread = 1;
CREATE INDEX objects_pending ON objects (scope_kind, scope_id, position) WHERE status = 0;
";

/// The statements that bring the schema from one version to the next.
const STEPS: [&str; SCHEMA_VERSION as usize] = [
    VERSION_1, VERSION_2, VERSION_3, VERSION_4, VERSION_5, VERSION_6, VERSION_7, VERSION_8,
];

/// Brings the schema to [`SCHEMA_VERSION`].
pub(super) fn migrate(connection: &mut Connection) -> Result<(), StoreError> {
    migrate_to(connection, SCHEMA_VERSION)
}

/// Brings the schema to `target`, one version per transaction.
pub(super) fn migrate_to(connection: &mut Connection, target: u32) -> Result<(), StoreError> {
    let version: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(StoreError::NewerSchema(version));
    }
    for next in (version + 1)..=target {
        let transaction = connection.transaction()?;
        transaction.execute_batch(STEPS[next as usize - 1])?;
        transaction.pragma_update(None, "user_version", next)?;
        transaction.commit()?;
    }
    Ok(())
}
