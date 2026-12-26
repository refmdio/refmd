//! Tests of taking in objects from the server.

use refmd_protocol::federation::{ContentHeaderV2, seal_update_batch_v2};
use refmd_protocol::keys::random_key;
use refmd_protocol::sync::{AnyObject, ObjectBatch, StoredObject, Submission};
use rusqlite::params;

use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Id, Scope, counters};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

/// Alice's workspace with Bob as an editor and a document both hold.
fn shared() -> (LocalServer, Engine, Engine, Id, Id) {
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
    let document = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, document, "Hello", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.document_text(workspace, document).unwrap(), "Hello");
    (server, alice, bob, workspace, document)
}

fn row(engine: &Engine, workspace: Id, object_type: u16) -> Vec<(i64, Option<String>, i64)> {
    let mut statement = engine
        .store()
        .connection()
        .prepare(
            "SELECT status, reason, unread FROM objects
             WHERE scope_id = ?1 AND object_type = ?2 ORDER BY position",
        )
        .unwrap();
    statement
        .query_map(params![workspace.0.to_vec(), object_type], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn an_unreadable_update_is_recorded_and_the_rest_is_taken_in() {
    let (mut server, mut alice, mut bob, workspace, document) = shared();

    // Alice's device signs a batch whose ciphertext no key opens: the server
    // stores it, as its signature and permissions are valid.
    let (keys, signer) = alice.content_signer(workspace).unwrap();
    let key_id = *alice
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&document)
        .iter()
        .next()
        .unwrap();
    let connection = alice.store().connection();
    let header = ContentHeaderV2 {
        workspace,
        resource: document,
        resource_key_id: key_id,
        signer,
        sequence: counters::next_header_sequence(connection, &workspace.0, &document.0).unwrap(),
    };
    let poison =
        seal_update_batch_v2(header, b"junk", &random_key().unwrap(), &keys.signing, 0).unwrap();
    assert!(server.submit(
        Scope::Workspace(workspace),
        &Submission {
            objects: vec![AnyObject::UpdateBatchV2(poison).to_object()],
        },
    ));
    alice
        .set_document_text(workspace, document, "Hello world", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Bob takes in the edit after it, and does not read the batch again.
    server.sync(&mut bob).unwrap();
    assert_eq!(
        bob.document_text(workspace, document).unwrap(),
        "Hello world"
    );
    let batches = row(&bob, workspace, 40);
    assert!(
        batches.contains(&(1, Some("unreadable".into()), 2)),
        "{batches:?}"
    );
    let cursor = bob.cursor(Scope::Workspace(workspace)).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.cursor(Scope::Workspace(workspace)).unwrap(), cursor);
}

#[test]
fn invalid_objects_are_rejected_for_good() {
    let (_server, alice, mut bob, workspace, document) = shared();
    // A batch that claims Alice's device but carries Bob's signature.
    let (_, signer) = alice.content_signer(workspace).unwrap();
    let (bob_keys, _) = bob.content_signer(workspace).unwrap();
    let key_id = *alice
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&document)
        .iter()
        .next()
        .unwrap();
    let header = ContentHeaderV2 {
        workspace,
        resource: document,
        resource_key_id: key_id,
        signer,
        sequence: 99,
    };
    let forged = seal_update_batch_v2(
        header,
        b"junk",
        &random_key().unwrap(),
        &bob_keys.signing,
        0,
    )
    .unwrap();
    let position = bob.cursor(Scope::Workspace(workspace)).unwrap() + 1;
    bob.ingest(
        Scope::Workspace(workspace),
        &ObjectBatch {
            objects: vec![StoredObject {
                position,
                stored: 5,
                object: AnyObject::UpdateBatchV2(forged).to_object(),
            }],
            caught_up: true,
        },
    )
    .unwrap();
    let batches = row(&bob, workspace, 40);
    assert_eq!(batches.last(), Some(&(2, Some("invalid".into()), 0)));
    // It is not evaluated again.
    assert!(bob.retry_pending(workspace).unwrap().is_empty());
    assert_eq!(bob.cursor(Scope::Workspace(workspace)).unwrap(), position);
}
