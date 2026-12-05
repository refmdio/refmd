//! The database schema and its migrations (docs/storage.md, section 4).

use rusqlite::Connection;

use super::StoreError;

/// The schema version that this client writes.
pub const SCHEMA_VERSION: u32 = 5;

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

/// Brings the schema to [`SCHEMA_VERSION`].
pub(super) fn migrate(connection: &mut Connection) -> Result<(), StoreError> {
    let version: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(StoreError::NewerSchema(version));
    }
    if version < 1 {
        let transaction = connection.transaction()?;
        transaction.execute_batch(VERSION_1)?;
        transaction.pragma_update(None, "user_version", 1)?;
        transaction.commit()?;
    }
    if version < 2 {
        let transaction = connection.transaction()?;
        transaction.execute_batch(VERSION_2)?;
        transaction.pragma_update(None, "user_version", 2)?;
        transaction.commit()?;
    }
    if version < 3 {
        let transaction = connection.transaction()?;
        transaction.execute_batch(VERSION_3)?;
        transaction.pragma_update(None, "user_version", 3)?;
        transaction.commit()?;
    }
    if version < 4 {
        let transaction = connection.transaction()?;
        transaction.execute_batch(VERSION_4)?;
        transaction.pragma_update(None, "user_version", 4)?;
        transaction.commit()?;
    }
    if version < 5 {
        let transaction = connection.transaction()?;
        transaction.execute_batch(VERSION_5)?;
        transaction.pragma_update(None, "user_version", 5)?;
        transaction.commit()?;
    }
    Ok(())
}
