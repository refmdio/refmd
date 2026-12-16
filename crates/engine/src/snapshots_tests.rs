//! Tests of document snapshots.

use refmd_protocol::sync::AnyObject;
use refmd_protocol::wire::decode;
use rusqlite::params;

use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Id};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

/// (type, status, unread) of the stored content objects of a resource.
fn objects(engine: &Engine, workspace: Id, resource: Id) -> Vec<(i64, i64, i64)> {
    let mut statement = engine
        .store()
        .connection()
        .prepare(
            "SELECT object_type, status, unread FROM objects
             WHERE scope_id = ?1 AND resource = ?2 ORDER BY position",
        )
        .unwrap();
    statement
        .query_map(params![workspace.0.to_vec(), resource.0.to_vec()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn snapshots(
    engine: &Engine,
    workspace: Id,
    resource: Id,
) -> Vec<refmd_protocol::federation::SnapshotV2> {
    let mut statement = engine
        .store()
        .connection()
        .prepare(
            "SELECT object FROM objects WHERE scope_id = ?1 AND resource = ?2 AND object_type = 41",
        )
        .unwrap();
    statement
        .query_map(params![workspace.0.to_vec(), resource.0.to_vec()], |row| {
            row.get::<_, Vec<u8>>(0)
        })
        .unwrap()
        .map(|bytes| {
            match decode::<refmd_protocol::sync::Object>(&bytes.unwrap())
                .unwrap()
                .parse()
                .unwrap()
            {
                AnyObject::SnapshotV2(snapshot) => snapshot,
                _ => unreachable!(),
            }
        })
        .collect()
}

#[test]
fn editors_write_snapshots_and_new_members_start_from_them() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let mut bob = engine();
    let b = bob.create_account(1).unwrap().account;
    server.sync(&mut bob).unwrap();
    for record in bob.account_records(b).unwrap() {
        alice.add_account_record(b, &record).unwrap();
    }
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let document = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    // Three changes of 100 KiB exceed the size after which a snapshot is
    // due.
    let mut text = String::new();
    for round in 0..3 {
        text.push_str(&format!("{round} ").repeat(50 * 1024));
        alice
            .set_document_text(workspace, document, &text, 4)
            .unwrap();
    }
    // The snapshot is written once the server has returned Alice's changes,
    // and sent with the next submissions.
    server.sync(&mut alice).unwrap();
    assert!(snapshots(&alice, workspace, document).is_empty());
    server.sync(&mut alice).unwrap();
    let written = snapshots(&alice, workspace, document);
    assert_eq!(written.len(), 1, "one snapshot");
    let (_, signer) = alice.content_signer(workspace).unwrap();
    assert_eq!(written[0].tbs.covers.len(), 1);
    assert_eq!(
        written[0].tbs.covers[0].sender_certificate,
        signer.certificate
    );
    // It covers the creation and the three changes.
    assert_eq!(written[0].tbs.covers[0].last_sequence, 3);
    // No other snapshot follows while nothing changed.
    server.sync(&mut alice).unwrap();
    assert_eq!(snapshots(&alice, workspace, document).len(), 1);

    // A change after the snapshot.
    text.push_str("the end");
    alice
        .set_document_text(workspace, document, &text, 5)
        .unwrap();
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &log, editor, 6).unwrap();
    server.sync(&mut alice).unwrap();

    // Bob starts from the snapshot: the changes it covers are not read, the
    // one after it is.
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.document_text(workspace, document).unwrap(), text);
    let stored = objects(&bob, workspace, document);
    assert!(
        stored
            .iter()
            .all(|(_, status, unread)| *status == 1 && *unread == 0),
        "{stored:?}"
    );
    assert_eq!(stored.iter().filter(|(kind, ..)| *kind == 40).count(), 5);
    assert_eq!(stored.iter().filter(|(kind, ..)| *kind == 41).count(), 1);
    // He does not write a snapshot of what one already covers.
    server.sync(&mut bob).unwrap();
    assert_eq!(snapshots(&bob, workspace, document).len(), 1);
}

#[test]
fn a_document_is_taken_in_before_the_catch_up_reaches_it() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let mut bob = engine();
    let b = bob.create_account(1).unwrap().account;
    server.sync(&mut bob).unwrap();
    for record in bob.account_records(b).unwrap() {
        alice.add_account_record(b, &record).unwrap();
    }
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &log, editor, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    let cursor = bob.cursor(crate::Scope::Workspace(workspace)).unwrap();

    let first = alice
        .create_document(workspace, "First", KIND_MARKDOWN, None, 4)
        .unwrap();
    let wanted = alice
        .create_document(workspace, "Wanted", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice.set_document_text(workspace, first, "one", 4).unwrap();
    alice
        .set_document_text(workspace, wanted, "two", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Bob takes in the objects of one document only; the catch-up still
    // starts at the same position.
    let page = server.resource_objects(workspace, wanted, 0);
    let changes = bob.take_in_resource(workspace, &page.objects).unwrap();
    assert!(changes.documents.contains(&(workspace, wanted)));
    assert_eq!(bob.document_text(workspace, wanted).unwrap(), "two");
    assert_eq!(
        bob.cursor(crate::Scope::Workspace(workspace)).unwrap(),
        cursor
    );

    // The catch-up skips what it already took in and brings the rest.
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.document_text(workspace, first).unwrap(), "one");
    assert_eq!(bob.document_text(workspace, wanted).unwrap(), "two");
    assert_eq!(objects(&bob, workspace, wanted).len(), 2);
}
