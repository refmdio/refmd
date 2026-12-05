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

/// A batch of one object at `position`, as a server would serve it.
fn batch(position: u64, object: Object) -> ObjectBatch {
    ObjectBatch {
        objects: vec![StoredObject {
            position,
            stored: 20,
            object,
        }],
        caught_up: true,
    }
}

#[test]
fn a_second_entry_at_an_accepted_sequence_number_is_a_fork() {
    use refmd_protocol::authorization::KeyReplacementReason;

    use crate::{Error, Intent, outbox};

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let scope = Scope::Workspace(workspace);
    let replace = Intent::ReplaceKeys {
        reason: KeyReplacementReason::Manual,
    };

    // Two entries at the same sequence number: the server stores one and
    // later serves the other to this device.
    alice.change_members(workspace, replace, 10).unwrap();
    let first = outbox::pending(alice.store().connection(), scope)
        .unwrap()
        .remove(0);
    outbox::remove(alice.store().connection(), first.id).unwrap();
    alice.change_members(workspace, replace, 11).unwrap();
    let second = outbox::pending(alice.store().connection(), scope)
        .unwrap()
        .remove(0);
    outbox::remove(alice.store().connection(), second.id).unwrap();
    assert!(server.submit(scope, &first.submission));
    server.sync(&mut alice).unwrap();

    // The accepted entry served again is no fork.
    let changes = alice
        .ingest(scope, &batch(90, first.submission.objects[0].clone()))
        .unwrap();
    assert!(changes.forks.is_empty());
    assert!(!alice.is_forked(scope).unwrap());

    let changes = alice
        .ingest(scope, &batch(91, second.submission.objects[0].clone()))
        .unwrap();
    assert!(changes.forks.contains(&scope));
    assert_eq!(alice.forks().unwrap().len(), 1);
    assert!(alice.fork_warning(scope).contains("Notes"));

    // No keys are delivered there until the fork is dismissed.
    assert!(matches!(
        alice.change_members(workspace, replace, 12),
        Err(Error::Refused(_))
    ));
    alice.dismiss_fork(scope).unwrap();
    alice.change_members(workspace, replace, 13).unwrap();
}

#[test]
fn a_second_account_record_at_an_accepted_sequence_number_is_a_fork() {
    use refmd_protocol::account::{AccountLog, AccountRecordBody, DeviceCertificate, DeviceKind};
    use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
    use refmd_protocol::wire::label::signature as label;
    use refmd_protocol::wire::ops::signed;
    use refmd_protocol::wire::{KemPublicKey, SignaturePublicKey};

    use crate::{Error, Intent, engine::Status};

    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let records = server.account_records(account);

    // A validly signed record at sequence number 1 other than the accepted
    // one: a device certificate the account never published.
    let first = AccountLog::first(&records[0]).unwrap();
    let signing = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let encryption =
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let other = signed(
        &alice
            .account_secrets()
            .unwrap()
            .certification_key()
            .unwrap(),
        label::DEVICE_CERTIFICATE,
        first.next_content(
            5,
            AccountRecordBody::DeviceCertificate(DeviceCertificate {
                device: Id([4; 16]),
                signing_key: SignaturePublicKey(signing.verifying_key()),
                encryption_key: KemPublicKey(encryption.encapsulation_key()),
                kind: DeviceKind::Full,
                name: Vec::new(),
            }),
        ),
    )
    .unwrap();
    assert_eq!(other.tbs.sequence, records[1].tbs.sequence);

    // Another device learns of it through a lookup of the account's log.
    let mut bob = engine();
    for record in &records {
        bob.add_account_record(account, record).unwrap();
    }
    assert_eq!(
        bob.add_account_record(account, &records[1]).unwrap(),
        Status::Accepted,
        "the accepted record again"
    );
    assert_eq!(
        bob.add_account_record(account, &other).unwrap(),
        Status::Rejected
    );
    assert!(bob.is_forked(Scope::Account(account)).unwrap());

    // The account's own device sees it on its account channel, and then
    // delivers no keys anywhere.
    let object = AnyObject::AccountRecord(other).to_object();
    let changes = alice
        .ingest(Scope::Account(account), &batch(90, object))
        .unwrap();
    assert!(changes.forks.contains(&Scope::Account(account)));
    assert!(matches!(
        alice.change_members(
            workspace,
            Intent::ReplaceKeys {
                reason: refmd_protocol::authorization::KeyReplacementReason::Manual
            },
            12
        ),
        Err(Error::Refused(_))
    ));
}

#[test]
fn queued_changes_wait_while_a_fork_is_not_dismissed() {
    use refmd_protocol::authorization::KeyReplacementReason;

    use crate::document::KIND_MARKDOWN;
    use crate::{Intent, outbox};

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let scope = Scope::Workspace(workspace);
    let replace = Intent::ReplaceKeys {
        reason: KeyReplacementReason::Manual,
    };

    // An entry the server will later contradict.
    alice.change_members(workspace, replace, 10).unwrap();
    let first = outbox::pending(alice.store().connection(), scope)
        .unwrap()
        .remove(0);
    outbox::remove(alice.store().connection(), first.id).unwrap();
    alice.change_members(workspace, replace, 11).unwrap();
    let second = outbox::pending(alice.store().connection(), scope)
        .unwrap()
        .remove(0);
    outbox::remove(alice.store().connection(), second.id).unwrap();
    assert!(server.submit(scope, &first.submission));
    server.sync(&mut alice).unwrap();

    // Changes queued before the fork is detected: a key replacement, and a
    // request to the server.
    alice.change_members(workspace, replace, 12).unwrap();
    alice.trash_document(workspace, plan, 12).unwrap();
    let changes = alice
        .ingest(scope, &batch(91, second.submission.objects[0].clone()))
        .unwrap();
    assert!(changes.forks.contains(&scope));

    server.sync(&mut alice).unwrap();
    assert!(alice.has_outbox(scope).unwrap(), "held");
    assert!(alice.sendable(scope).unwrap().is_empty());
    assert!(alice.pending_requests().unwrap().is_empty());

    alice.dismiss_fork(scope).unwrap();
    assert_eq!(alice.pending_requests().unwrap().len(), 1);
    server.sync(&mut alice).unwrap();
    assert!(!alice.has_outbox(scope).unwrap(), "sent once dismissed");
}
