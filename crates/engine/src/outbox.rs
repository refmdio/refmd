//! Submissions that await the server's reply (docs/storage.md, sections 4
//! and 5).

use refmd_protocol::sync::Submission;
use refmd_protocol::wire::{Timestamp, decode, encode};
use rusqlite::{Connection, params};

use crate::Scope;

/// A queued submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub id: i64,
    pub scope: Scope,
    pub submission: Submission,
    /// The change as the user asked for it, for changes that are built again
    /// on a newer log head after a conflict (`members::Intent`).
    pub intent: Option<Vec<u8>>,
}

/// Queues a submission. It is sent with exactly these bytes until the server
/// replies.
pub fn queue(
    connection: &Connection,
    scope: Scope,
    submission: &Submission,
    created: Timestamp,
) -> rusqlite::Result<i64> {
    queue_with_intent(connection, scope, submission, None, created)
}

/// Queues a submission together with the intent it was built from.
pub fn queue_with_intent(
    connection: &Connection,
    scope: Scope,
    submission: &Submission,
    intent: Option<&[u8]>,
    created: Timestamp,
) -> rusqlite::Result<i64> {
    let (kind, id) = scope.key();
    connection.execute(
        "INSERT INTO outbox (scope_kind, scope_id, submission, created_at, intent) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![kind, id.to_vec(), encode(submission), created as i64, intent],
    )?;
    Ok(connection.last_insert_rowid())
}

/// Replaces a queued submission with one built again, keeping its place.
pub fn replace(connection: &Connection, id: i64, submission: &Submission) -> rusqlite::Result<()> {
    connection.execute(
        "UPDATE outbox SET submission = ?1 WHERE id = ?2",
        params![encode(submission), id],
    )?;
    Ok(())
}

/// The queued submissions of a scope, oldest first.
pub fn pending(connection: &Connection, scope: Scope) -> rusqlite::Result<Vec<Queued>> {
    let (kind, id) = scope.key();
    let mut statement = connection.prepare(
        "SELECT id, submission, intent FROM outbox WHERE scope_kind = ?1 AND scope_id = ?2 ORDER BY id",
    )?;
    let rows = statement.query_map(params![kind, id.to_vec()], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, Option<Vec<u8>>>(2)?,
        ))
    })?;
    let mut queued = Vec::new();
    for row in rows {
        let (row_id, bytes, intent) = row?;
        // The outbox holds only submissions this client encoded.
        if let Ok(submission) = decode(&bytes) {
            queued.push(Queued {
                id: row_id,
                scope,
                submission,
                intent,
            });
        }
    }
    Ok(queued)
}

/// Removes a submission once the server has replied to it.
pub fn remove(connection: &Connection, id: i64) -> rusqlite::Result<()> {
    connection.execute("DELETE FROM outbox WHERE id = ?1", [id])?;
    Ok(())
}
