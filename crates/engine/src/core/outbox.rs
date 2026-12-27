//! Submissions that await the server's reply (docs/storage.md, sections 4
//! and 5).

use refmd_protocol::sync::{ObjectType, Submission};
use refmd_protocol::wire::{Timestamp, decode, encode};
use rusqlite::{Connection, params};

use crate::Scope;

/// A queued submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub id: i64,
    pub scope: Scope,
    pub submission: Submission,
    pub created: Timestamp,
    /// The change as the user asked for it, for changes that are built again
    /// on a newer log head after a conflict (`members::Intent`).
    pub intent: Option<Vec<u8>>,
}

/// Whether `submission` carries any view-changing object or workspace/audit key
/// delivery that control-plane lookups inspect while queued.
fn is_control_submission(submission: &Submission) -> bool {
    submission.objects.iter().any(|object| {
        object.object_type.changes_view()
            || matches!(
                object.object_type,
                ObjectType::WorkspaceKeyDelivery
                    | ObjectType::AuditKeyDelivery
                    | ObjectType::WorkspaceKeyDeliveryV2
                    | ObjectType::AuditKeyDeliveryV2
            )
    })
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
pub(crate) fn queue_with_intent(
    connection: &Connection,
    scope: Scope,
    submission: &Submission,
    intent: Option<&[u8]>,
    created: Timestamp,
) -> rusqlite::Result<i64> {
    let (kind, id) = scope.key();
    let is_control = i64::from(is_control_submission(submission));
    connection
        .prepare_cached(
            "INSERT INTO outbox (scope_kind, scope_id, submission, created_at, intent, is_control)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            kind,
            id.to_vec(),
            encode(submission),
            created as i64,
            intent,
            is_control
        ])?;
    Ok(connection.last_insert_rowid())
}

/// Replaces a queued submission with one built again, keeping its place.
pub fn replace(connection: &Connection, id: i64, submission: &Submission) -> rusqlite::Result<()> {
    let is_control = i64::from(is_control_submission(submission));
    connection
        .prepare_cached("UPDATE outbox SET submission = ?1, is_control = ?2 WHERE id = ?3")?
        .execute(params![encode(submission), is_control, id])?;
    Ok(())
}

/// The queued submissions of a scope, oldest first.
pub fn pending(connection: &Connection, scope: Scope) -> rusqlite::Result<Vec<Queued>> {
    query_queued(
        connection,
        scope,
        "SELECT id, submission, created_at, intent FROM outbox
         WHERE scope_kind = ?1 AND scope_id = ?2
         ORDER BY id",
    )
}

/// The queued control and key-management submissions (`is_control = 1`) of a
/// scope, oldest first, using the partial `outbox_control_by_scope` index so
/// bulk queued content edits are skipped in O(1).
pub(crate) fn pending_control(
    connection: &Connection,
    scope: Scope,
) -> rusqlite::Result<Vec<Queued>> {
    query_queued(
        connection,
        scope,
        "SELECT id, submission, created_at, intent FROM outbox
         WHERE scope_kind = ?1 AND scope_id = ?2 AND is_control = 1
         ORDER BY id",
    )
}

fn query_queued(connection: &Connection, scope: Scope, sql: &str) -> rusqlite::Result<Vec<Queued>> {
    let (kind, id) = scope.key();
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement.query_map(params![kind, id.to_vec()], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, Option<Vec<u8>>>(3)?,
        ))
    })?;
    let mut queued = Vec::new();
    for row in rows {
        let (row_id, bytes, created_at, intent) = row?;
        // The outbox holds only submissions this client encoded.
        if let Ok(submission) = decode(&bytes) {
            queued.push(Queued {
                id: row_id,
                scope,
                submission,
                created: created_at.max(0) as Timestamp,
                intent,
            });
        }
    }
    Ok(queued)
}

/// Removes a submission once the server has replied to it.
pub fn remove(connection: &Connection, id: i64) -> rusqlite::Result<()> {
    connection
        .prepare_cached("DELETE FROM outbox WHERE id = ?1")?
        .execute([id])?;
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use refmd_protocol::sync::{Object, ObjectType, Submission};
    use refmd_protocol::wire::Id;

    use super::*;
    use crate::store::{DatabaseKey, Store};

    fn plan_has_full_scan(connection: &Connection, sql: &str) -> (bool, String) {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = connection.prepare(&explain).unwrap();
        let rows: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let joined = rows.join(" | ");
        let scan = rows.iter().any(|detail| {
            detail.starts_with("SCAN ")
                && !detail.contains("USING COVERING INDEX")
                && !detail.contains("USING INDEX")
        });
        (scan, joined)
    }

    #[test]
    fn outbox_indexes_eliminate_table_scans_and_pending_control_filters_content() {
        let store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
        let conn = store.connection();
        let (scan_all, plan_all) = plan_has_full_scan(
            conn,
            "SELECT id, submission FROM outbox WHERE scope_kind = 1 AND scope_id = X'00' ORDER BY id",
        );
        assert!(!scan_all, "expected indexed outbox lookup, got: {plan_all}");
        assert!(plan_all.contains("outbox_by_scope"), "{plan_all}");

        let (scan_ctrl, plan_ctrl) = plan_has_full_scan(
            conn,
            "SELECT id, submission, intent FROM outbox WHERE scope_kind = 1 AND scope_id = X'00' AND is_control = 1 ORDER BY id",
        );
        assert!(
            !scan_ctrl,
            "expected partial control index lookup, got: {plan_ctrl}"
        );
        assert!(plan_ctrl.contains("outbox_control_by_scope"), "{plan_ctrl}");

        let ws = Scope::Workspace(Id([0x22; 16]));
        let content_sub = Submission {
            objects: vec![Object {
                object_type: ObjectType::UpdateBatchV2,
                bytes: vec![1, 2, 3],
            }],
        };
        let key_sub = Submission {
            objects: vec![Object {
                object_type: ObjectType::ResourceKeysV2,
                bytes: vec![4, 5, 6],
            }],
        };
        let delivery_sub = Submission {
            objects: vec![Object {
                object_type: ObjectType::WorkspaceKeyDeliveryV2,
                bytes: vec![7, 8, 9],
            }],
        };

        let id_content = queue(conn, ws, &content_sub, 10).unwrap();
        let id_key = queue(conn, ws, &key_sub, 11).unwrap();
        let id_delivery = queue(conn, ws, &delivery_sub, 12).unwrap();

        assert_eq!(pending(conn, ws).unwrap().len(), 3);
        let ctrl_ids: Vec<i64> = pending_control(conn, ws)
            .unwrap()
            .into_iter()
            .map(|q| q.id)
            .collect();
        assert_eq!(ctrl_ids, vec![id_key, id_delivery]);

        // Replacing a content row with a control submission updates `is_control` to 1,
        // and replacing a control row with content updates `is_control` to 0.
        replace(conn, id_content, &key_sub).unwrap();
        replace(conn, id_key, &content_sub).unwrap();
        let ctrl_ids_after: Vec<i64> = pending_control(conn, ws)
            .unwrap()
            .into_iter()
            .map(|q| q.id)
            .collect();
        assert_eq!(ctrl_ids_after, vec![id_content, id_delivery]);
    }

    #[test]
    fn legacy_outbox_table_without_is_control_migrates_idempotently_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy_outbox.db");
        let key = DatabaseKey::generate().unwrap();
        {
            let store = Store::open(&path, &key).unwrap();
            let conn = store.connection();
            conn.execute_batch(
                "DROP INDEX outbox_control_by_scope;
                 DROP INDEX outbox_by_scope;
                 DROP TABLE outbox;
                 CREATE TABLE outbox (
                     id INTEGER PRIMARY KEY,
                     scope_kind INTEGER NOT NULL,
                     scope_id BLOB NOT NULL,
                     submission BLOB NOT NULL,
                     created_at INTEGER NOT NULL,
                     intent BLOB
                 ) STRICT;",
            )
            .unwrap();
        }
        // Reopening runs `ensure_auxiliary_tables()` twice (and must be idempotent).
        let reopened = Store::open(&path, &key).unwrap();
        let has_col: bool = reopened
            .connection()
            .query_row(
                "SELECT count(*) > 0 FROM pragma_table_info('outbox') WHERE name = 'is_control'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_col);
        drop(reopened);
        let reopened_again = Store::open(&path, &key).unwrap();
        let (scan_ctrl, plan_ctrl) = plan_has_full_scan(
            reopened_again.connection(),
            "SELECT id, submission, intent FROM outbox WHERE scope_kind = 1 AND scope_id = X'00' AND is_control = 1 ORDER BY id",
        );
        assert!(!scan_ctrl, "{plan_ctrl}");
        assert!(plan_ctrl.contains("outbox_control_by_scope"), "{plan_ctrl}");
    }
}
