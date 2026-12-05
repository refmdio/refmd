//! Tests of what a client accepts from a server that misbehaves: objects of
//! another scope, and forks of logs (threat model, C2 and C4).

use refmd_protocol::sync::{AnyObject, Object, ObjectBatch, StoredObject};
use refmd_protocol::wire::{Id, decode};
use rusqlite::params;

use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Scope};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

/// The object stored at `position` of a scope on a device.
fn stored_object(engine: &Engine, scope: Scope, position: u64) -> Object {
    let (kind, id) = scope.key();
    let bytes: Vec<u8> = engine
        .store()
        .connection()
        .query_row(
            "SELECT object FROM objects WHERE scope_kind = ?1 AND scope_id = ?2 AND position = ?3",
            params![kind, id.to_vec(), position as i64],
            |row| row.get(0),
        )
        .unwrap();
    decode(&bytes).unwrap()
}

#[test]
fn a_scope_is_created_only_by_its_own_creation_entry() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let other = alice.create_workspace("Other", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let creation = stored_object(&alice, Scope::Workspace(other), 1);
    assert!(matches!(
        creation.parse(),
        Ok(AnyObject::AuthorizationEntry(_))
    ));

    // A server serves the creation of one workspace in the scope of another.
    let mut bob = engine();
    for record in server.account_records(account) {
        bob.add_account_record(account, &record).unwrap();
    }
    let scope = Id([9; 16]);
    bob.ingest(
        Scope::Workspace(scope),
        &ObjectBatch {
            objects: vec![StoredObject {
                position: 1,
                stored: 3,
                object: creation,
            }],
            caught_up: true,
        },
    )
    .unwrap();
    assert!(bob.workspace(&scope).is_none());
}
