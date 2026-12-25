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

fn plugin_data_resource(engine: &Engine, workspace: Id, plugin: &str) -> Id {
    let bytes: Vec<u8> = engine
        .store()
        .connection()
        .query_row(
            "SELECT resource FROM documents WHERE workspace = ?1 AND kind = ?2 AND title = ?3
             ORDER BY resource LIMIT 1",
            params![
                workspace.0.to_vec(),
                crate::document::KIND_PLUGIN_DATA,
                plugin
            ],
            |row| row.get(0),
        )
        .unwrap();
    Id(bytes.try_into().unwrap())
}

fn stored_state_bytes(engine: &Engine, workspace: Id, resource: Id) -> Vec<u8> {
    engine
        .store()
        .connection()
        .query_row(
            "SELECT state FROM document_states WHERE workspace = ?1 AND resource = ?2",
            params![workspace.0.to_vec(), resource.0.to_vec()],
            |row| row.get(0),
        )
        .unwrap()
}

fn load_doc(engine: &Engine, workspace: Id, resource: Id) -> crate::document::Document {
    let cert = engine.own_certificate().unwrap().unwrap();
    crate::document::load(engine.store().connection(), workspace, resource, &cert).unwrap()
}

fn add_editor(server: &mut LocalServer, owner: &mut Engine, member: &mut Engine, workspace: Id) {
    let member_id = member.account().unwrap().unwrap();
    for record in member.account_records(member_id).unwrap() {
        owner.add_account_record(member_id, &record).unwrap();
    }
    let editor = owner
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let log = owner.account_log(&member_id).unwrap().clone();
    owner.add_member(workspace, &log, editor, 10).unwrap();
    server.sync(owner).unwrap();
    server.sync(member).unwrap();
}

fn make_50kib_git_plugin_json(rev: usize) -> String {
    let mut payload = format!(r#"{{"revision":{rev},"branch":"main","files":["#);
    let mut idx = 0usize;
    while payload.len() < 50 * 1024 {
        if idx > 0 {
            payload.push(',');
        }
        let hash = (rev as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add((idx as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
        payload.push_str(&format!(
            r#"{{"path":"docs/section-{:02}/note-{idx:04}.md","sha":"{hash:016x}{:016x}"}}"#,
            idx % 16,
            hash.rotate_left(23) ^ (rev as u64)
        ));
        idx += 1;
    }
    payload.push_str("]}");
    assert!(payload.len() >= 50 * 1024);
    payload
}

#[test]
fn plugin_data_300_plus_50kib_updates_stay_under_250kib_and_defer_on_catch_up() {
    use crate::plugins::DataPlace;
    use refmd_protocol::wire::encode;

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Engineering", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let plugin = "org.refmd.git";
    let mut max_state_len = 0usize;
    for rev in 0..305 {
        let json = make_50kib_git_plugin_json(rev);
        alice
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                plugin,
                Some(&json),
                100 + rev as u64,
            )
            .unwrap();
        let resource = plugin_data_resource(&alice, workspace, plugin);
        let state_len = stored_state_bytes(&alice, workspace, resource).len();
        max_state_len = max_state_len.max(state_len);
        assert!(
            state_len < 250 * 1024,
            "SQLite document_states bloated to {state_len} bytes at rev {rev}"
        );
    }

    let resource = plugin_data_resource(&alice, workspace, plugin);
    let alice_doc = load_doc(&alice, workspace, resource);
    assert!(alice_doc.is_shallow(), "plugin-data doc must be shallow");
    let snap_bytes = alice_doc.snapshot().unwrap();
    let final_state_len = stored_state_bytes(&alice, workspace, resource).len();
    assert!(
        snap_bytes.len() < 250 * 1024,
        "Document::snapshot() was {} bytes (>= 250 KiB)",
        snap_bytes.len()
    );
    assert!(
        final_state_len < 250 * 1024,
        "final document_states was {final_state_len} bytes (>= 250 KiB)"
    );

    // Sync twice so Alice's 320 UpdateBatchV2s are acknowledged and
    // `write_snapshot_if_due` emits and flushes a compact shallow SnapshotV2.
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();
    let emitted = snapshots(&alice, workspace, resource);
    assert_eq!(emitted.len(), 1, "expected 1 emitted SnapshotV2");
    let wire_snapshot_len = encode(&AnyObject::SnapshotV2(emitted[0].clone()).to_object()).len();
    assert!(
        wire_snapshot_len < 250 * 1024,
        "SnapshotV2 wire size was {wire_snapshot_len} bytes (>= 250 KiB)"
    );
    eprintln!(
        "[measurements] 305x50KiB (>15 MiB raw) plugin-data: Document::snapshot()={} B, max SQLite document_states={} B, final SQLite document_states={} B, SnapshotV2 wire={} B",
        snap_bytes.len(),
        max_state_len,
        final_state_len,
        wire_snapshot_len
    );

    // Post-snapshot uncovered update #305 so catch-up tests both skipping the
    // 305 covered batches AND replaying the uncovered batch after SnapshotV2.
    let post_snap_json = make_50kib_git_plugin_json(305);
    alice
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(&post_snap_json),
            500,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Newly joining Device C catches up via `plan_deferral`.
    let mut charlie = engine();
    let c_id = charlie.create_account(1).unwrap().account;
    server.sync(&mut charlie).unwrap();
    for record in charlie.account_records(c_id).unwrap() {
        alice.add_account_record(c_id, &record).unwrap();
    }
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let c_log = alice.account_log(&c_id).unwrap().clone();
    alice.add_member(workspace, &c_log, editor, 501).unwrap();
    server.sync(&mut alice).unwrap();

    // Prove `plan_deferral` actually skips decrypting/importing the 320 covered
    // UpdateBatchV2s by inspecting a second fresh member `dave` whose catch-up
    // batch has tampered AEAD ciphertext on a covered UpdateBatchV2 vs an
    // invalid SnapshotV2 that MUST replay all deferred updates!
    server.sync(&mut charlie).unwrap();
    assert_eq!(
        charlie
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(post_snap_json.as_str())
    );
    let charlie_doc = load_doc(&charlie, workspace, resource);
    assert!(charlie_doc.is_shallow());
    assert!(!charlie_doc.has_pending_updates());
    let charlie_state_len = stored_state_bytes(&charlie, workspace, resource).len();
    assert!(
        charlie_state_len < 250 * 1024,
        "Charlie's stored state was {charlie_state_len} bytes"
    );
    let stored = objects(&charlie, workspace, resource);
    assert!(
        stored
            .iter()
            .all(|(_, status, unread)| *status == 1 && *unread == 0)
    );

    // Direct proof that `plan_deferral` skips decrypting/importing the 305
    // covered UpdateBatchV2s: replace covered UpdateBatchV2 #10 with an
    // admitted batch encrypted under the WRONG AEAD key (which would become
    // `unread = 2` if `receive_update_batch` were ever called on it!), and
    // ingest on fresh member `dave` — `dave` skips it via `SnapshotV2`
    // coverage, keeps `unread = 0` on every row, and converges to `post_snap_json`!
    let mut dave = engine();
    let d_id = dave.create_account(1).unwrap().account;
    server.sync(&mut dave).unwrap();
    for record in dave.account_records(d_id).unwrap() {
        alice.add_account_record(d_id, &record).unwrap();
    }
    let d_log = alice.account_log(&d_id).unwrap().clone();
    alice.add_member(workspace, &d_log, editor, 502).unwrap();
    server.sync(&mut alice).unwrap();
    for acc in [alice.account().unwrap().unwrap(), c_id, d_id] {
        for record in alice.account_records(acc).unwrap() {
            dave.add_account_record(acc, &record).unwrap();
        }
    }
    server
        .catch_up(&mut dave, crate::Scope::Account(d_id))
        .unwrap();
    let (a_device, _) = alice.content_signer(workspace).unwrap();
    let mut ws_objects = Vec::new();
    {
        let mut stmt = alice
            .store()
            .connection()
            .prepare(
                "SELECT position, stored_at, object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 ORDER BY position",
            )
            .unwrap();
        let rows = stmt
            .query_map(params![workspace.0.to_vec()], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .unwrap();
        for row in rows {
            let (position, stored_at, bytes) = row.unwrap();
            let mut object = decode::<refmd_protocol::sync::Object>(&bytes).unwrap();
            if let Ok(AnyObject::UpdateBatchV2(batch)) = object.parse()
                && batch.tbs.header.sequence == 10
            {
                let poisoned = refmd_protocol::federation::seal_update_batch_v2(
                    batch.tbs.header.clone(),
                    b"unreadable-if-replayed",
                    &[0xEE; 32],
                    &a_device.signing,
                    77_777,
                )
                .unwrap();
                object = AnyObject::UpdateBatchV2(poisoned).to_object();
            }
            ws_objects.push(refmd_protocol::sync::StoredObject {
                position,
                stored: stored_at,
                object,
            });
        }
    }
    dave.ingest(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::ObjectBatch {
            objects: ws_objects,
            caught_up: true,
        },
    )
    .unwrap();
    assert_eq!(
        dave.plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(post_snap_json.as_str())
    );
    let dave_stored = objects(&dave, workspace, resource);
    assert!(
        dave_stored
            .iter()
            .all(|(_, status, unread)| *status == 1 && *unread == 0),
        "covered poisoned UpdateBatchV2 must be skipped by plan_deferral, not decrypted"
    );
}

#[test]
fn deferred_v2_updates_replay_if_snapshot_v2_fails_decryption_or_needs_key() {
    use crate::plugins::DataPlace;
    use refmd_protocol::federation::{ContentHeaderV2, seal_snapshot_v2};

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let mut bob = engine();
    let b_id = bob.create_account(1).unwrap().account;
    server.sync(&mut bob).unwrap();
    let mut charlie = engine();
    let c_id = charlie.create_account(1).unwrap().account;
    server.sync(&mut charlie).unwrap();
    for record in bob.account_records(b_id).unwrap() {
        alice.add_account_record(b_id, &record).unwrap();
    }
    for record in charlie.account_records(c_id).unwrap() {
        alice.add_account_record(c_id, &record).unwrap();
    }

    let workspace = alice.create_workspace("Security", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plugin = "org.refmd.git";
    for rev in 0..25 {
        let json = make_50kib_git_plugin_json(rev);
        alice
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                plugin,
                Some(&json),
                10 + rev as u64,
            )
            .unwrap();
    }
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();
    let resource = plugin_data_resource(&alice, workspace, plugin);
    let valid_snap = snapshots(&alice, workspace, resource).pop().unwrap();

    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let b_log = alice.account_log(&b_id).unwrap().clone();
    alice.add_member(workspace, &b_log, editor, 99).unwrap();
    let c_log = alice.account_log(&c_id).unwrap().clone();
    alice.add_member(workspace, &c_log, editor, 100).unwrap();
    server.sync(&mut alice).unwrap();

    let b_account = bob.account().unwrap().unwrap();
    server
        .catch_up(&mut bob, crate::Scope::Account(b_account))
        .unwrap();
    for record in alice
        .account_records(alice.account().unwrap().unwrap())
        .unwrap()
    {
        bob.add_account_record(record.tbs.account, &record).unwrap();
        charlie
            .add_account_record(record.tbs.account, &record)
            .unwrap();
    }
    for record in charlie.account_records(c_id).unwrap() {
        bob.add_account_record(c_id, &record).unwrap();
    }
    for record in bob.account_records(b_id).unwrap() {
        charlie.add_account_record(b_id, &record).unwrap();
    }

    let mut all_ws_objects = Vec::new();
    {
        let mut stmt = alice
            .store()
            .connection()
            .prepare(
                "SELECT position, stored_at, object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 ORDER BY position",
            )
            .unwrap();
        let rows = stmt
            .query_map(params![workspace.0.to_vec()], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .unwrap();
        for row in rows {
            let (position, stored, bytes) = row.unwrap();
            let object = decode::<refmd_protocol::sync::Object>(&bytes).unwrap();
            all_ws_objects.push(refmd_protocol::sync::StoredObject {
                position,
                stored,
                object,
            });
        }
    }

    // 1. `NeedsKey` invariant: withhold `WorkspaceKeyDeliveryV2` so `ResourceKeysV2`,
    //    `UpdateBatchV2`, and `SnapshotV2` are ALL admitted (`status = 1`), `plan_deferral`
    //    defers the 26 `UpdateBatchV2`s, and `receive_snapshot` returns `Read::NeedsKey`.
    //    Every single deferred `UpdateBatchV2` MUST be replayed and marked `unread = 1`
    //    (`NeedsKey`), NEVER silently dropped as `unread = 0`!
    let without_wk_delivery: Vec<_> = all_ws_objects
        .iter()
        .filter(|stored| {
            stored.object.object_type != refmd_protocol::sync::ObjectType::WorkspaceKeyDeliveryV2
        })
        .cloned()
        .collect();
    bob.ingest(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::ObjectBatch {
            objects: without_wk_delivery,
            caught_up: false,
        },
    )
    .unwrap();
    let unread_states = objects(&bob, workspace, resource);
    assert_eq!(unread_states.len(), 27); // create + 25 updates + 1 snapshot
    assert!(
        unread_states
            .iter()
            .all(|(_, status, unread)| *status == 1 && *unread == 1),
        "deferred updates must NOT be marked read when SnapshotV2 returns NeedsKey: {unread_states:?}"
    );

    // Delivering `WorkspaceKeyDeliveryV2` recovers the resource key and re-reads them.
    let only_wk_delivery: Vec<_> = all_ws_objects
        .iter()
        .filter(|stored| {
            stored.object.object_type == refmd_protocol::sync::ObjectType::WorkspaceKeyDeliveryV2
        })
        .cloned()
        .collect();
    bob.ingest(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::ObjectBatch {
            objects: only_wk_delivery,
            caught_up: true,
        },
    )
    .unwrap();
    let expected = make_50kib_git_plugin_json(24);
    assert_eq!(
        bob.plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(expected.as_str())
    );

    // 2. AEAD failure invariant: replace `SnapshotV2` in Charlie's catch-up batch
    //    with an admitted, validly-signed `SnapshotV2` encrypted under the WRONG
    //    AEAD key so `open_snapshot_v2` fails! All 26 deferred `UpdateBatchV2`s
    //    MUST be replayed and imported cleanly while only the bad `SnapshotV2` is
    //    marked `unread = 2` (`Unreadable`).
    let c_account = charlie.account().unwrap().unwrap();
    server
        .catch_up(&mut charlie, crate::Scope::Account(c_account))
        .unwrap();
    let (device, _signer) = alice.content_signer(workspace).unwrap();
    let wrong_key = [0xA5u8; 32];
    let bad_snap = seal_snapshot_v2(
        ContentHeaderV2 {
            workspace,
            resource,
            resource_key_id: valid_snap.tbs.header.resource_key_id,
            signer: valid_snap.tbs.header.signer.clone(),
            sequence: valid_snap.tbs.header.sequence,
        },
        valid_snap.tbs.covers.clone(),
        b"corrupted",
        &wrong_key,
        &device.signing,
        999,
    )
    .unwrap();
    let tampered_batch: Vec<_> = all_ws_objects
        .into_iter()
        .map(|mut stored| {
            if stored.object.object_type == refmd_protocol::sync::ObjectType::SnapshotV2 {
                stored.object = AnyObject::SnapshotV2(bad_snap.clone()).to_object();
            }
            stored
        })
        .collect();
    charlie
        .ingest(
            crate::Scope::Workspace(workspace),
            &refmd_protocol::sync::ObjectBatch {
                objects: tampered_batch,
                caught_up: true,
            },
        )
        .unwrap();
    assert_eq!(
        charlie
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(expected.as_str()),
        "Charlie must replay all deferred UpdateBatchV2s when SnapshotV2 fails AEAD"
    );
    let charlie_states = objects(&charlie, workspace, resource);
    assert_eq!(
        charlie_states
            .iter()
            .filter(|(t, s, u)| *t == 40 && *s == 1 && *u == 0)
            .count(),
        26
    );
    assert_eq!(
        charlie_states
            .iter()
            .filter(|(t, s, u)| *t == 41 && *s == 1 && *u == 2)
            .count(),
        1
    );
}

#[test]
fn legacy_full_history_plugin_data_upgrades_to_shallow_on_next_edit() {
    use crate::plugins::DataPlace;

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Upgrade", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let plugin = "org.refmd.git";
    alice
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"rev":0}"#),
            3,
        )
        .unwrap();
    let resource = plugin_data_resource(&alice, workspace, plugin);

    // Simulate a pre-existing bloated non-shallow `ExportMode::Snapshot` row in
    // SQLite `document_states` with 140 historical revisions.
    let legacy_doc = loro::LoroDoc::new();
    legacy_doc.set_peer_id(777).unwrap();
    legacy_doc.set_change_merge_interval(-1);
    legacy_doc.get_map("meta").insert("title", plugin).unwrap();
    legacy_doc
        .get_map("meta")
        .insert("type", crate::document::KIND_PLUGIN_DATA)
        .unwrap();
    legacy_doc.commit();
    for rev in 0..140 {
        let blob = format!(
            r#"{{"rev":{rev},"pad":"{}"}}"#,
            "abcdef0123456789".repeat(512)
        );
        legacy_doc
            .get_map("plugins")
            .insert(plugin, blob.as_str())
            .unwrap();
        legacy_doc.commit();
    }
    assert!(!legacy_doc.is_shallow());
    let bloated_bytes = legacy_doc.export(loro::ExportMode::Snapshot).unwrap();
    alice
        .store()
        .connection()
        .execute(
            "UPDATE document_states SET state = ?3 WHERE workspace = ?1 AND resource = ?2",
            params![workspace.0.to_vec(), resource.0.to_vec(), &bloated_bytes],
        )
        .unwrap();
    alice
        .store()
        .connection()
        .execute(
            "DELETE FROM document_updates WHERE workspace = ?1 AND resource = ?2",
            params![workspace.0.to_vec(), resource.0.to_vec()],
        )
        .unwrap();
    alice
        .store()
        .connection()
        .execute(
            "DELETE FROM plugin_data_cache WHERE workspace = ?1 AND resource = ?2",
            params![workspace.0.to_vec(), resource.0.to_vec()],
        )
        .unwrap();

    assert!(!load_doc(&alice, workspace, resource).is_shallow());

    // A single `set_plugin_data` write must immediately compact the full-history
    // `KIND_PLUGIN_DATA` row to a shallow snapshot (without waiting for 128 updates).
    alice
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"rev":141}"#),
            4,
        )
        .unwrap();

    let upgraded = load_doc(&alice, workspace, resource);
    assert!(
        upgraded.is_shallow(),
        "existing full-history plugin-data doc must compact to shallow on next write"
    );
    let compacted_bytes = stored_state_bytes(&alice, workspace, resource);
    assert!(
        compacted_bytes.len() < bloated_bytes.len() / 2,
        "expected compacted state ({}) << bloated full-history state ({})",
        compacted_bytes.len(),
        bloated_bytes.len()
    );
    let update_rows: i64 = alice
        .store()
        .connection()
        .query_row(
            "SELECT count(*) FROM document_updates WHERE workspace = ?1 AND resource = ?2",
            params![workspace.0.to_vec(), resource.0.to_vec()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(update_rows, 0);

    // Normal Markdown documents still keep full version history (`!is_shallow()`).
    let note = alice
        .create_document(workspace, "Architecture", KIND_MARKDOWN, None, 5)
        .unwrap();
    for i in 0..10 {
        alice
            .set_document_text(workspace, note, &format!("Version {i}"), 6 + i * 200_000)
            .unwrap();
    }
    assert!(!load_doc(&alice, workspace, note).is_shallow());
}

#[test]
fn plugin_data_multi_device_convergence_incremental_pruned_and_pre_cut_offline_divergence() {
    use crate::plugins::DataPlace;

    let mut server = LocalServer::default();
    let mut dev_a = engine();
    dev_a.create_account(1).unwrap();
    server.sync(&mut dev_a).unwrap();

    let mut dev_b = engine();
    dev_b.create_account(1).unwrap();
    server.sync(&mut dev_b).unwrap();

    let mut dev_c = engine();
    dev_c.create_account(1).unwrap();
    server.sync(&mut dev_c).unwrap();

    let workspace = dev_a.create_workspace("Convergence", 2).unwrap();
    server.sync(&mut dev_a).unwrap();
    add_editor(&mut server, &mut dev_a, &mut dev_b, workspace);
    add_editor(&mut server, &mut dev_a, &mut dev_c, workspace);

    let plugin = "org.refmd.git";
    dev_a
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"v":0}"#),
            20,
        )
        .unwrap();
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_c).unwrap();
    let resource = plugin_data_resource(&dev_a, workspace, plugin);

    // --- (a) Shallow Device A sending incremental UpdateBatchV2 to full-history
    //         Device B and older-shallow Device C ---
    // Convert Device B's stored state at `{v:0}` into a genuine non-shallow
    // full-history `ExportMode::Snapshot` LoroDoc so Device B holds full history
    // while Device C holds its initial shallow root and Device A re-compacts!
    {
        let full_b = loro::LoroDoc::new();
        full_b.set_peer_id(12345).unwrap();
        full_b.get_map("meta").insert("title", plugin).unwrap();
        full_b
            .get_map("meta")
            .insert("type", crate::document::KIND_PLUGIN_DATA)
            .unwrap();
        full_b
            .get_map("plugins")
            .insert(plugin, r#"{"v":0}"#)
            .unwrap();
        full_b.commit();
        // Better yet: fork full history by exporting `all_updates` from A's initial
        // state (at `{v:0}`, all ops are still retained in the 8-change tail!).
        let a_doc = load_doc(&dev_a, workspace, resource);
        let a_snap = a_doc.snapshot().unwrap();
        let tmp = loro::LoroDoc::from_snapshot(&a_snap).unwrap();
        let all_updates = tmp.export(loro::ExportMode::all_updates()).unwrap();
        let full_clone = loro::LoroDoc::new();
        full_clone.import(&all_updates).unwrap();
        assert!(!full_clone.is_shallow());
        let full_bytes = full_clone.export(loro::ExportMode::Snapshot).unwrap();
        dev_b
            .store()
            .connection()
            .execute(
                "UPDATE document_states SET state = ?3 WHERE workspace = ?1 AND resource = ?2",
                params![workspace.0.to_vec(), resource.0.to_vec(), full_bytes],
            )
            .unwrap();
        assert!(!load_doc(&dev_b, workspace, resource).is_shallow());
    }
    // Advance A by 135 small incremental updates, syncing every 5 updates to C
    // (older-shallow), and also syncing an incremental update from shallow A to
    // full-history B!
    dev_a
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"v":1}"#),
            31,
        )
        .unwrap();
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_c).unwrap();
    assert_eq!(
        dev_b
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(r#"{"v":1}"#)
    );
    // Notice B also automatically upgraded from non-shallow to shallow on save!
    assert!(load_doc(&dev_b, workspace, resource).is_shallow());

    for step in 2..=135 {
        dev_a
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                plugin,
                Some(&format!(r#"{{"v":{step}}}"#)),
                30 + step as u64,
            )
            .unwrap();
        if step % 5 == 0 {
            server.sync(&mut dev_a).unwrap();
            server.sync(&mut dev_c).unwrap();
        }
    }
    // Device A compacted at 128 updates (`updates` reset), while C only appended
    // 27 batches of 5 updates (< 128) so C still holds its OLDER initial shallow root!
    dev_a
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"v":136}"#),
            200,
        )
        .unwrap();
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_c).unwrap();
    assert_eq!(
        dev_c
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(r#"{"v":136}"#)
    );

    // --- (b) Offline Device B catching up to Device A's shallow SnapshotV2 when
    //         intermediate UpdateBatchV2s were pruned ---
    // Flush A's due SnapshotV2 (136+ batches >= BATCHES + spread).
    for step in 137..=160 {
        dev_a
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                plugin,
                Some(&format!(r#"{{"v":{step}}}"#)),
                200 + step as u64,
            )
            .unwrap();
    }
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_a).unwrap();
    let snaps_a = snapshots(&dev_a, workspace, resource);
    assert!(!snaps_a.is_empty(), "Device A must emit shallow SnapshotV2");
    let latest_snap = snaps_a.last().unwrap().clone();

    // Deliver ONLY `latest_snap` to offline `dev_b` (simulating server retention
    // pruning of all intermediate UpdateBatchV2s between `v:0` and `v:160`!).
    let b_cursor = dev_b.cursor(crate::Scope::Workspace(workspace)).unwrap();
    let pruned_batch = refmd_protocol::sync::ObjectBatch {
        objects: vec![refmd_protocol::sync::StoredObject {
            position: b_cursor + 500,
            stored: 400,
            object: AnyObject::SnapshotV2(latest_snap).to_object(),
        }],
        caught_up: false,
    };
    // Note: advance B's cursor cleanly on the real server afterwards; test pruned
    // delivery on a separate offline clone `dev_b_pruned` so `dev_b` keeps real
    // server positions for part (c)!
    let mut dev_b_pruned = engine();
    dev_b_pruned.create_account(1).unwrap();
    server.sync(&mut dev_b_pruned).unwrap();
    add_editor(&mut server, &mut dev_a, &mut dev_b_pruned, workspace);
    // `dev_b_pruned` just caught up via deferral; now advance A by 30 more 20KiB
    // edits so A emits a second shallow SnapshotV2, and feed ONLY that SnapshotV2
    // (with all 30 intermediate UpdateBatchV2s pruned!) to `dev_b_pruned`.
    for step in 161..=190 {
        let big = format!(r#"{{"v":{step},"pad":"{}"}}"#, "x".repeat(12 * 1024));
        dev_a
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                plugin,
                Some(&big),
                400 + step,
            )
            .unwrap();
    }
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_a).unwrap();
    let snaps_a2 = snapshots(&dev_a, workspace, resource);
    assert!(snaps_a2.len() >= 2);
    let second_snap = snaps_a2.last().unwrap().clone();
    let _ = pruned_batch;
    let bp_cursor = dev_b_pruned
        .cursor(crate::Scope::Workspace(workspace))
        .unwrap();
    dev_b_pruned
        .ingest(
            crate::Scope::Workspace(workspace),
            &refmd_protocol::sync::ObjectBatch {
                objects: vec![refmd_protocol::sync::StoredObject {
                    position: bp_cursor + 10_000,
                    stored: 600,
                    object: AnyObject::SnapshotV2(second_snap).to_object(),
                }],
                caught_up: true,
            },
        )
        .unwrap();
    let expected_190 = format!(r#"{{"v":190,"pad":"{}"}}"#, "x".repeat(12 * 1024));
    assert_eq!(
        dev_b_pruned
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(expected_190.as_str())
    );
    assert!(load_doc(&dev_b_pruned, workspace, resource).is_shallow());
    assert!(!load_doc(&dev_b_pruned, workspace, resource).has_pending_updates());

    // Bring A, B, and C cleanly in sync at `v:190` before testing part (c).
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_c).unwrap();
    assert_eq!(
        dev_b
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(expected_190.as_str())
    );

    // --- (c) Offline Device B authors 2 concurrent pre-cut `set_plugin_data`
    //         edits while Device A advances + compacts to shallow `SnapshotV2`,
    //         then both sync + author new post-sync `set_plugin_data` edits ---
    dev_b
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"offline_b":1}"#),
            700,
        )
        .unwrap();
    dev_b
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"offline_b":2}"#),
            701,
        )
        .unwrap();

    // Meanwhile Device A advances 30 x 15 KiB (> 256 KiB BYTES) so A's shallow
    // cut trims `v:190` and A emits a new shallow `SnapshotV2`.
    for step in 1..=30 {
        let big = format!(r#"{{"a_cut":{step},"pad":"{}"}}"#, "y".repeat(15 * 1024));
        dev_a
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                plugin,
                Some(&big),
                710 + step,
            )
            .unwrap();
    }
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_a).unwrap();

    // Now B and A sync!
    // 1st sync of B flushes B's 2 pre-cut updates, ingests A's shallow SnapshotV2,
    // heals B's pre-cut counter divergence, and queues B's healing SnapshotV2.
    server.sync(&mut dev_b).unwrap();
    // A ingests B's 2 pre-cut updates (rejecting #1 cleanly as `Ok(false)` and
    // parking #2 until B's healing SnapshotV2 arrives).
    server.sync(&mut dev_a).unwrap();
    // 2nd sync of B flushes B's healing SnapshotV2; A and C ingest it, wiping
    // all parked `pending_changes`!
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_c).unwrap();

    assert!(!load_doc(&dev_a, workspace, resource).has_pending_updates());
    assert!(!load_doc(&dev_b, workspace, resource).has_pending_updates());
    assert!(!load_doc(&dev_c, workspace, resource).has_pending_updates());

    // Now BOTH B and A author new post-sync `set_plugin_data` edits!
    dev_b
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"post_sync_from_b":1}"#),
            900,
        )
        .unwrap();
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_c).unwrap();

    assert_eq!(
        dev_a
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(r#"{"post_sync_from_b":1}"#)
    );
    assert_eq!(
        dev_b
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(r#"{"post_sync_from_b":1}"#)
    );
    assert_eq!(
        dev_c
            .plugin_data(workspace, DataPlace::Workspace, plugin)
            .unwrap()
            .as_deref(),
        Some(r#"{"post_sync_from_b":1}"#)
    );

    dev_a
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"post_sync_from_a":2}"#),
            905,
        )
        .unwrap();
    dev_b
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            plugin,
            Some(r#"{"post_sync_from_b":3}"#),
            906,
        )
        .unwrap();
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_b).unwrap();
    server.sync(&mut dev_a).unwrap();
    server.sync(&mut dev_c).unwrap();

    // Fresh Device D joining from scratch also converges 100%!
    let mut dev_d = engine();
    dev_d.create_account(1).unwrap();
    server.sync(&mut dev_d).unwrap();
    add_editor(&mut server, &mut dev_a, &mut dev_d, workspace);

    let final_a = dev_a
        .plugin_data(workspace, DataPlace::Workspace, plugin)
        .unwrap();
    assert!(final_a.is_some());
    for (label, peer_engine) in [("A", &dev_a), ("B", &dev_b), ("C", &dev_c), ("D", &dev_d)] {
        assert_eq!(
            peer_engine
                .plugin_data(workspace, DataPlace::Workspace, plugin)
                .unwrap(),
            final_a,
            "device {label} diverged from A"
        );
        let doc = load_doc(peer_engine, workspace, resource);
        assert!(doc.is_shallow(), "device {label} must be shallow");
        assert!(
            !doc.has_pending_updates(),
            "device {label} has stuck pending_changes"
        );
        let all_objects = objects(peer_engine, workspace, resource);
        assert!(
            all_objects
                .iter()
                .all(|(_, status, unread)| *status == 1 && *unread == 0),
            "device {label} had unread/unreadable objects: {all_objects:?}"
        );
    }
}

#[test]
fn shallow_snapshot_and_kind_flip_attacks_on_markdown_preserve_full_version_history() {
    use crate::plugins::DataPlace;
    use refmd_protocol::content::Coverage;
    use refmd_protocol::federation::{ContentHeaderV2, seal_snapshot_v2, seal_update_batch_v2};

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();

    let mut bob = engine();
    bob.create_account(1).unwrap();
    server.sync(&mut bob).unwrap();

    let mut mallory = engine();
    mallory.create_account(1).unwrap();
    server.sync(&mut mallory).unwrap();

    let mut charlie = engine();
    let charlie_id = charlie.create_account(1).unwrap().account;
    server.sync(&mut charlie).unwrap();

    let workspace = alice.create_workspace("Protected History", 2).unwrap();
    server.sync(&mut alice).unwrap();
    add_editor(&mut server, &mut alice, &mut bob, workspace);
    add_editor(&mut server, &mut alice, &mut mallory, workspace);

    // Create a normal KIND_MARKDOWN document AND attach per-document plugin data
    // (`DataPlace::Document(doc_id)`), then author 25 distinct historical versions
    // alternating between Alice and Bob so every edit forms its own change in
    // `document_versions()` even within 120s of wall-clock time.
    let doc_id = alice
        .create_document(workspace, "Design Spec", KIND_MARKDOWN, None, 10)
        .unwrap();
    alice
        .set_plugin_data(
            workspace,
            DataPlace::Document(doc_id),
            "org.refmd.comments-meta",
            Some(r#"{"pinned":true}"#),
            11,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // Let Bob go offline after version 3 while Alice & Mallory? No, let Alice
    // and a second device of Alice (or Bob up to v3, then Alice with distinct
    // changes) — actually let Alice and Bob alternate up to v3, then Bob stays
    // offline while Alice + Mallory? Wait: Mallory is our attacker, so let's
    // give Alice a second full device `alice_laptop` to alternate with `alice`
    // for 24 more versions so Bob stays offline at v3 and catches up 24 >= 20
    // deferred updates!
    let mut alice_laptop = engine();
    let alice_acc = alice.account().unwrap().unwrap();
    alice_laptop.prepare_device(alice_acc).unwrap();
    server.sync(&mut alice_laptop).unwrap();
    // Instead of enrollment ceremony, just add another editor `coauthor` to
    // alternate edits with Alice while Bob is offline!
    let mut coauthor = engine();
    coauthor.create_account(1).unwrap();
    server.sync(&mut coauthor).unwrap();
    add_editor(&mut server, &mut alice, &mut coauthor, workspace);

    for rev in 0..24 {
        let text = format!("Markdown historical revision #{rev}");
        if rev % 2 == 0 {
            alice
                .set_document_text(workspace, doc_id, &text, 100 + rev)
                .unwrap();
            server.sync(&mut alice).unwrap();
            server.sync(&mut coauthor).unwrap();
        } else {
            coauthor
                .set_document_text(workspace, doc_id, &text, 100 + rev)
                .unwrap();
            server.sync(&mut coauthor).unwrap();
            server.sync(&mut alice).unwrap();
        }
        if rev == 2 {
            // Bob syncs at rev 2 so Bob already holds `doc_id` locally as
            // `KIND_MARKDOWN` with `DataPlace::Document(doc_id)` plugin data,
            // and still has >20 updates ahead of him to trigger `plan_deferral`.
            server.sync(&mut bob).unwrap();
        }
    }
    drop(alice_laptop);
    server.sync(&mut mallory).unwrap();

    let alice_versions = alice.document_versions(workspace, doc_id).unwrap();
    assert!(
        alice_versions.len() >= 24,
        "expected >= 24 historical versions, got {}",
        alice_versions.len()
    );
    let alice_texts: Vec<String> = alice_versions
        .iter()
        .map(|v| {
            alice
                .document_text_at(workspace, doc_id, v)
                .unwrap()
                .unwrap()
        })
        .collect();
    assert!(
        alice_texts
            .iter()
            .any(|t| t == "Markdown historical revision #0")
    );
    assert!(
        alice_texts
            .iter()
            .any(|t| t == "Markdown historical revision #12")
    );
    assert!(
        alice_texts
            .iter()
            .any(|t| t == "Markdown historical revision #23")
    );

    // --- Attack 1: Mallory emits an admitted, validly-signed SnapshotV2 for
    //     `doc_id` containing a `ShallowSnapshot` with `meta["type"] = "markdown"`
    //     covering all of Alice's and Coauthor's updates! ---
    let rk_id = mallory
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&doc_id)
        .into_iter()
        .next()
        .unwrap();
    let rk = mallory
        .load_resource_key(workspace, doc_id, rk_id)
        .unwrap()
        .unwrap();
    let (m_device, m_signer) = mallory.content_signer(workspace).unwrap();
    let a_cert = alice.own_certificate().unwrap().unwrap();
    let co_cert = coauthor.own_certificate().unwrap().unwrap();
    let mut covers_all = vec![
        Coverage {
            sender_certificate: a_cert,
            last_sequence: 100,
        },
        Coverage {
            sender_certificate: co_cert,
            last_sequence: 100,
        },
    ];
    covers_all.sort_by_key(|c| c.sender_certificate);

    let mallory_raw = {
        let m_stored = stored_state_bytes(&mallory, workspace, doc_id);
        let mut stmt = mallory
            .store()
            .connection()
            .prepare(
                "SELECT bytes FROM document_updates WHERE workspace = ?1 AND resource = ?2 ORDER BY sequence",
            )
            .unwrap();
        let updates: Vec<Vec<u8>> = stmt
            .query_map(params![workspace.0.to_vec(), doc_id.0.to_vec()], |r| {
                r.get(0)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let d = loro::LoroDoc::from_snapshot(&m_stored).unwrap();
        if !updates.is_empty() {
            d.import_batch(&updates).unwrap();
        }
        d
    };
    let shallow_markdown_bytes = mallory_raw
        .export(loro::ExportMode::shallow_snapshot(
            &mallory_raw.oplog_frontiers(),
        ))
        .unwrap();
    let attack_snap_1 = seal_snapshot_v2(
        ContentHeaderV2 {
            workspace,
            resource: doc_id,
            resource_key_id: rk_id,
            signer: m_signer.clone(),
            sequence: 0,
        },
        covers_all.clone(),
        &shallow_markdown_bytes,
        &rk,
        &m_device.signing,
        1,
    )
    .unwrap();
    assert!(server.submit(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::Submission {
            objects: vec![AnyObject::SnapshotV2(attack_snap_1).to_object()],
        },
    ));

    // --- Attack 2: Mallory also submits a second SnapshotV2 for `doc_id`
    //     carrying a `ShallowSnapshot` with SPOOFED `meta["type"] = "plugin-data"`! ---
    let spoofed_raw = mallory_raw.fork();
    spoofed_raw.set_peer_id(999_999).unwrap();
    spoofed_raw
        .get_map("meta")
        .insert("type", crate::document::KIND_PLUGIN_DATA)
        .unwrap();
    spoofed_raw.commit();
    let shallow_spoofed_bytes = spoofed_raw
        .export(loro::ExportMode::shallow_snapshot(
            &spoofed_raw.oplog_frontiers(),
        ))
        .unwrap();
    let attack_snap_2 = seal_snapshot_v2(
        ContentHeaderV2 {
            workspace,
            resource: doc_id,
            resource_key_id: rk_id,
            signer: m_signer.clone(),
            sequence: 1,
        },
        covers_all,
        &shallow_spoofed_bytes,
        &rk,
        &m_device.signing,
        2,
    )
    .unwrap();
    assert!(server.submit(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::Submission {
            objects: vec![AnyObject::SnapshotV2(attack_snap_2).to_object()],
        },
    ));

    // Bob (who already holds `doc_id` with `DataPlace::Document(doc_id)` plugin
    // data and has >20 deferred updates ahead + a local edit!) syncs both attacks:
    bob.set_document_tags(workspace, doc_id, &["critical".to_owned()], 300)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();

    for (name, peer) in [("Alice", &alice), ("Bob", &bob)] {
        assert!(
            !load_doc(peer, workspace, doc_id).is_shallow(),
            "{name}'s markdown doc must NEVER become shallow"
        );
        assert_eq!(load_doc(peer, workspace, doc_id).kind(), KIND_MARKDOWN);
        assert_eq!(
            peer.document_text(workspace, doc_id).unwrap(),
            "Markdown historical revision #23"
        );
        assert_eq!(
            peer.plugin_data(
                workspace,
                DataPlace::Document(doc_id),
                "org.refmd.comments-meta"
            )
            .unwrap()
            .as_deref(),
            Some(r#"{"pinned":true}"#)
        );
        // Both malicious SnapshotV2s (type 41) MUST be marked `unread = 2` (Unreadable),
        // and all legitimate UpdateBatchV2s (type 40) MUST be replayed (`unread = 0`).
        let objs = objects(peer, workspace, doc_id);
        assert_eq!(
            objs.iter()
                .filter(|(t, s, u)| *t == 41 && *s == 1 && *u == 2)
                .count(),
            2,
            "{name} must mark both malicious ShallowSnapshot SnapshotV2s unreadable: {objs:?}"
        );
        assert!(
            objs.iter()
                .filter(|(t, _, _)| *t == 40)
                .all(|(_, s, u)| *s == 1 && *u == 0),
            "{name} must replay all deferred UpdateBatchV2s cleanly: {objs:?}"
        );
        // 100% of historical versions and past body texts must remain intact!
        let versions = peer.document_versions(workspace, doc_id).unwrap();
        assert!(
            versions.len() >= alice_versions.len(),
            "{name} lost version history: {} < {}",
            versions.len(),
            alice_versions.len()
        );
        let texts: Vec<String> = versions
            .iter()
            .filter_map(|v| peer.document_text_at(workspace, doc_id, v).unwrap())
            .collect();
        for rev in [0, 5, 12, 19, 23] {
            let expected = format!("Markdown historical revision #{rev}");
            assert!(
                texts.contains(&expected),
                "{name} lost historical text `{expected}`"
            );
        }
    }

    // Also test fresh joining Charlie when ONLY Attack 1 (`ShallowSnapshot` with
    // `meta["type"] = "markdown"`) is in the workspace catch-up batch: Charlie
    // rejects Attack 1 (`unread = 2`), replays all deferred UpdateBatchV2s, and
    // preserves all 24+ historical versions!
    for record in charlie.account_records(charlie_id).unwrap() {
        alice.add_account_record(charlie_id, &record).unwrap();
    }
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let c_log = alice.account_log(&charlie_id).unwrap().clone();
    alice.add_member(workspace, &c_log, editor, 310).unwrap();
    server.sync(&mut alice).unwrap();
    for acc in [
        alice_acc,
        bob.account().unwrap().unwrap(),
        coauthor.account().unwrap().unwrap(),
        mallory.account().unwrap().unwrap(),
        charlie_id,
    ] {
        for record in alice.account_records(acc).unwrap() {
            charlie.add_account_record(acc, &record).unwrap();
        }
    }
    server
        .catch_up(&mut charlie, crate::Scope::Account(charlie_id))
        .unwrap();
    let mut ws_without_spoof = Vec::new();
    {
        let mut stmt = alice
            .store()
            .connection()
            .prepare(
                "SELECT position, stored_at, object FROM objects
                 WHERE scope_kind = 1 AND scope_id = ?1 ORDER BY position",
            )
            .unwrap();
        let rows = stmt
            .query_map(params![workspace.0.to_vec()], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })
            .unwrap();
        for row in rows {
            let (position, stored, bytes) = row.unwrap();
            let object = decode::<refmd_protocol::sync::Object>(&bytes).unwrap();
            if let Ok(AnyObject::SnapshotV2(ref snap)) = object.parse()
                && snap.tbs.header.sequence == 1
            {
                continue;
            }
            ws_without_spoof.push(refmd_protocol::sync::StoredObject {
                position,
                stored,
                object,
            });
        }
    }
    charlie
        .ingest(
            crate::Scope::Workspace(workspace),
            &refmd_protocol::sync::ObjectBatch {
                objects: ws_without_spoof,
                caught_up: true,
            },
        )
        .unwrap();
    assert!(!load_doc(&charlie, workspace, doc_id).is_shallow());
    let charlie_versions = charlie.document_versions(workspace, doc_id).unwrap();
    assert!(
        charlie_versions.len() >= 25,
        "Charlie must retain full version history, got {}",
        charlie_versions.len()
    );
    let charlie_texts: Vec<String> = charlie_versions
        .iter()
        .filter_map(|v| charlie.document_text_at(workspace, doc_id, v).unwrap())
        .collect();
    for rev in 0..24 {
        let expected = format!("Markdown historical revision #{rev}");
        assert!(
            charlie_texts.contains(&expected),
            "Charlie lost historical text `{expected}`"
        );
    }
    let charlie_objs = objects(&charlie, workspace, doc_id);
    assert_eq!(
        charlie_objs
            .iter()
            .filter(|(t, s, u)| *t == 41 && *s == 1 && *u == 2)
            .count(),
        1
    );

    // --- Attack 3: Post-adoption kind-flip via `UpdateBatchV2` in BOTH directions ---
    // (3a) Mallory tries to flip `doc_id` (`KIND_MARKDOWN`) to `KIND_PLUGIN_DATA`:
    let m_peer_doc = refmd_protocol::keys::crdt_peer(doc_id, &m_signer.certificate);
    let flip_to_plugin = {
        let fork = mallory_raw.fork();
        let base_vv = fork.oplog_vv();
        fork.set_peer_id(m_peer_doc).unwrap();
        fork.get_map("meta")
            .insert("type", crate::document::KIND_PLUGIN_DATA)
            .unwrap();
        fork.commit();
        fork.export(loro::ExportMode::updates(&base_vv)).unwrap()
    };
    let bad_batch_to_plugin = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource: doc_id,
            resource_key_id: rk_id,
            signer: m_signer.clone(),
            sequence: 2,
        },
        &flip_to_plugin,
        &rk,
        &m_device.signing,
        3,
    )
    .unwrap();
    assert!(server.submit(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::Submission {
            objects: vec![AnyObject::UpdateBatchV2(bad_batch_to_plugin).to_object()],
        },
    ));
    server.sync(&mut alice).unwrap();
    assert_eq!(load_doc(&alice, workspace, doc_id).kind(), KIND_MARKDOWN);
    assert!(!load_doc(&alice, workspace, doc_id).is_shallow());

    // (3b) Mallory tries to flip a real shallow `KIND_PLUGIN_DATA` resource to `"markdown"`:
    alice
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            "org.refmd.git",
            Some(r#"{"ok":true}"#),
            400,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut mallory).unwrap();
    let plugin_res = plugin_data_resource(&alice, workspace, "org.refmd.git");
    let p_rk_id = mallory
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&plugin_res)
        .into_iter()
        .next()
        .unwrap();
    let p_rk = mallory
        .load_resource_key(workspace, plugin_res, p_rk_id)
        .unwrap()
        .unwrap();
    let m_peer_plug = refmd_protocol::keys::crdt_peer(plugin_res, &m_signer.certificate);
    let flip_to_markdown = {
        let p_doc =
            loro::LoroDoc::from_snapshot(&stored_state_bytes(&mallory, workspace, plugin_res))
                .unwrap();
        let base_vv = p_doc.oplog_vv();
        p_doc.set_peer_id(m_peer_plug).unwrap();
        p_doc.get_map("meta").insert("type", KIND_MARKDOWN).unwrap();
        p_doc.commit();
        p_doc.export(loro::ExportMode::updates(&base_vv)).unwrap()
    };
    let (_, m_signer_latest) = mallory.content_signer(workspace).unwrap();
    let bad_batch_to_md = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource: plugin_res,
            resource_key_id: p_rk_id,
            signer: m_signer_latest,
            sequence: 0,
        },
        &flip_to_markdown,
        &p_rk,
        &m_device.signing,
        1,
    )
    .unwrap();
    assert!(server.submit(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::Submission {
            objects: vec![AnyObject::UpdateBatchV2(bad_batch_to_md).to_object()],
        },
    ));
    server.sync(&mut alice).unwrap();
    assert_eq!(
        load_doc(&alice, workspace, plugin_res).kind(),
        crate::document::KIND_PLUGIN_DATA
    );
    assert!(load_doc(&alice, workspace, plugin_res).is_shallow());
    let plug_objs = objects(&alice, workspace, plugin_res);
    assert!(
        plug_objs.contains(&(40, 1, 2)),
        "kind-flipping UpdateBatchV2 on plugin-data doc must be marked unreadable: {plug_objs:?}"
    );
}

#[test]
fn out_of_order_updates_on_shallow_plugin_data_preserve_pending_changes_and_converge() {
    use crate::document::Document;
    use crate::plugins::DataPlace;
    use refmd_protocol::federation::{ContentHeaderV2, seal_update_batch_v2};

    // --- Part A: Direct `Document::import_from` out-of-order test on a shallow
    //     `KIND_PLUGIN_DATA` document (both same-peer U2-before-U1 and
    //     cross-peer C1-before-U1). ---
    let peer_a = 101_u64;
    let peer_b = 202_u64;
    let peer_c = 303_u64;

    let mut doc_a = Document::new(peer_a).unwrap();
    doc_a
        .set_meta("type", crate::document::KIND_PLUGIN_DATA)
        .unwrap();
    for i in 0..14 {
        doc_a
            .set_plugin_data("boot", Some(&format!("v{i}")))
            .unwrap();
        let _ = doc_a.take_update().unwrap();
    }
    let shallow_base = doc_a.snapshot().unwrap();

    let mut doc_b = Document::new(peer_b).unwrap();
    assert!(doc_b.import_state(&shallow_base).unwrap());
    assert!(doc_b.is_shallow());

    // Author U1 on A, C1 on C (causally depending on U1), and U2 on A (after U1).
    doc_a.set_plugin_data("sync", Some("step-1")).unwrap();
    let u1 = doc_a.take_update().unwrap().unwrap();

    let mut doc_c = Document::new(peer_c).unwrap();
    assert!(doc_c.import_state(&shallow_base).unwrap());
    assert!(doc_c.import_from(&u1, peer_a).unwrap());
    assert!(doc_c.is_shallow());
    doc_c
        .set_plugin_data("peer_c", Some("charlie-after-u1"))
        .unwrap();
    let c1 = doc_c.take_update().unwrap().unwrap();

    doc_a.set_plugin_data("sync", Some("step-2")).unwrap();
    let u2 = doc_a.take_update().unwrap().unwrap();

    // Deliver U2 first (same-peer future counter), then C1 (cross-peer future
    // dependency), and finally U1 onto shallow `doc_b`.
    assert!(doc_b.import_from(&u2, peer_a).unwrap());
    assert!(
        doc_b.has_pending_updates(),
        "U2 must be parked in pending_changes"
    );
    assert_eq!(doc_b.plugin_data("sync"), None);

    assert!(doc_b.import_from(&c1, peer_c).unwrap());
    assert!(
        doc_b.has_pending_updates(),
        "U2 and C1 must both remain parked across clone_doc()"
    );
    assert_eq!(doc_b.plugin_data("peer_c"), None);

    // Delivering U1 must preserve and unpark BOTH U2 and C1 without false
    // `foreign` rejection!
    assert!(doc_b.import_from(&u1, peer_a).unwrap());
    assert!(!doc_b.has_pending_updates());
    assert!(doc_b.is_shallow());
    assert_eq!(doc_b.plugin_data("sync").as_deref(), Some("step-2"));
    assert_eq!(
        doc_b.plugin_data("peer_c").as_deref(),
        Some("charlie-after-u1")
    );

    // --- Part B: Full `Engine::ingest` cross-peer out-of-order `UpdateBatchV2`
    //     on a shallow `KIND_PLUGIN_DATA` resource. ---
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();

    let mut bob = engine();
    bob.create_account(1).unwrap();
    server.sync(&mut bob).unwrap();

    let mut charlie = engine();
    charlie.create_account(1).unwrap();
    server.sync(&mut charlie).unwrap();

    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    add_editor(&mut server, &mut alice, &mut bob, workspace);
    add_editor(&mut server, &mut alice, &mut charlie, workspace);

    for i in 0..14_u64 {
        alice
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                "org.refmd.git",
                Some(&format!(r#"{{"n":{i}}}"#)),
                10 + i * 300,
            )
            .unwrap();
    }
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut charlie).unwrap();

    let plugin_res = plugin_data_resource(&alice, workspace, "org.refmd.git");
    assert!(load_doc(&bob, workspace, plugin_res).is_shallow());

    // Charlie authors C1 causally depending on Alice's NEXT counter and submits
    // C1 to the server BEFORE Alice submits A1!
    let a_cert = alice.own_certificate().unwrap().unwrap();
    let a_peer = refmd_protocol::keys::crdt_peer(plugin_res, &a_cert);
    let (c_device, c_signer) = charlie.content_signer(workspace).unwrap();
    let c_peer = refmd_protocol::keys::crdt_peer(plugin_res, &c_signer.certificate);
    let rk_id = charlie
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&plugin_res)
        .into_iter()
        .next()
        .unwrap();
    let rk = charlie
        .load_resource_key(workspace, plugin_res, rk_id)
        .unwrap()
        .unwrap();

    let c1_bytes = {
        let sim =
            loro::LoroDoc::from_snapshot(&stored_state_bytes(&charlie, workspace, plugin_res))
                .unwrap();
        // Simulate Alice's upcoming 1-op commit at `(a_peer, next_counter)`.
        sim.set_peer_id(a_peer).unwrap();
        sim.get_map("plugins")
            .insert("org.refmd.git", r#"{"n":999}"#)
            .unwrap();
        sim.commit();
        let after_alice_vv = sim.oplog_vv();

        // Now author Charlie's update depending on `(a_peer, next_counter)`.
        sim.set_peer_id(c_peer).unwrap();
        sim.get_map("plugins")
            .insert("org.refmd.git", r#"{"charlie":"after-alice"}"#)
            .unwrap();
        sim.commit();
        sim.export(loro::ExportMode::updates(&after_alice_vv))
            .unwrap()
    };
    let c1_batch = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource: plugin_res,
            resource_key_id: rk_id,
            signer: c_signer,
            sequence: 0,
        },
        &c1_bytes,
        &rk,
        &c_device.signing,
        1,
    )
    .unwrap();
    assert!(server.submit(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::Submission {
            objects: vec![AnyObject::UpdateBatchV2(c1_batch).to_object()],
        },
    ));

    // Now Alice authors her actual next update A1 (`(a_peer, next_counter)`)
    // and submits it AFTER C1 in the server log!
    alice
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            "org.refmd.git",
            Some(r#"{"alice":"final"}"#),
            9_000,
        )
        .unwrap();
    server
        .flush(&mut alice, crate::Scope::Workspace(workspace))
        .unwrap();

    // Shallow Bob ingests `[C1, A1]` in server order: C1 parks in
    // `pending_changes`, and A1 must preserve + unpark C1 cleanly (with C1's
    // higher causal Lamport winning over A1)!
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        bob.plugin_data(workspace, DataPlace::Workspace, "org.refmd.git")
            .unwrap()
            .as_deref(),
        Some(r#"{"charlie":"after-alice"}"#)
    );
    assert_eq!(
        alice
            .plugin_data(workspace, DataPlace::Workspace, "org.refmd.git")
            .unwrap()
            .as_deref(),
        Some(r#"{"charlie":"after-alice"}"#)
    );
    assert!(!load_doc(&bob, workspace, plugin_res).has_pending_updates());
    let bob_plug_objs = objects(&bob, workspace, plugin_res);
    assert!(
        bob_plug_objs.iter().all(|(_, _, u)| *u == 0),
        "all honest out-of-order UpdateBatchV2s must be read cleanly: {bob_plug_objs:?}"
    );
}

#[test]
fn parked_pending_changes_kind_flip_bomb_cannot_frame_honest_edits_or_corrupt_shallow_rollback() {
    use crate::document::Document;
    use crate::plugins::DataPlace;
    use refmd_protocol::federation::{ContentHeaderV2, seal_update_batch_v2};

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();

    let mut bob = engine();
    bob.create_account(1).unwrap();
    server.sync(&mut bob).unwrap();

    let mut mallory = engine();
    mallory.create_account(1).unwrap();
    server.sync(&mut mallory).unwrap();

    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    add_editor(&mut server, &mut alice, &mut bob, workspace);
    add_editor(&mut server, &mut alice, &mut mallory, workspace);

    // --- 1. Markdown cross-peer parked kind-flip framing (`markdown -> plugin-data`) ---
    let doc_id = alice
        .create_document(workspace, "Spec", KIND_MARKDOWN, None, 10)
        .unwrap();
    let mut coauthor = engine();
    coauthor.create_account(1).unwrap();
    server.sync(&mut coauthor).unwrap();
    add_editor(&mut server, &mut alice, &mut coauthor, workspace);
    for rev in 0..6_u64 {
        if rev % 2 == 0 {
            alice
                .set_document_text(workspace, doc_id, &format!("Revision #{rev}"), 20 + rev)
                .unwrap();
            server.sync(&mut alice).unwrap();
            server.sync(&mut coauthor).unwrap();
        } else {
            coauthor
                .set_document_text(workspace, doc_id, &format!("Revision #{rev}"), 20 + rev)
                .unwrap();
            server.sync(&mut coauthor).unwrap();
            server.sync(&mut alice).unwrap();
        }
    }
    server.sync(&mut bob).unwrap();
    server.sync(&mut mallory).unwrap();

    let a_cert = alice.own_certificate().unwrap().unwrap();
    let a_peer_doc = refmd_protocol::keys::crdt_peer(doc_id, &a_cert);
    let (m_device, m_signer) = mallory.content_signer(workspace).unwrap();
    let m_peer_doc = refmd_protocol::keys::crdt_peer(doc_id, &m_signer.certificate);
    let rk_id = mallory
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&doc_id)
        .into_iter()
        .next()
        .unwrap();
    let rk = mallory
        .load_resource_key(workspace, doc_id, rk_id)
        .unwrap()
        .unwrap();

    // Mallory reconstructs `doc_id`, simulates Alice's NEXT counter `(a_peer_doc, next)`,
    // and crafts an update under `m_peer_doc` waiting on `(a_peer_doc, next)` that flips
    // `meta["type"] = "plugin-data"`.
    let md_bomb_bytes = {
        let m_stored = stored_state_bytes(&mallory, workspace, doc_id);
        let mut stmt = mallory
            .store()
            .connection()
            .prepare(
                "SELECT bytes FROM document_updates WHERE workspace = ?1 AND resource = ?2 ORDER BY sequence",
            )
            .unwrap();
        let updates: Vec<Vec<u8>> = stmt
            .query_map(params![workspace.0.to_vec(), doc_id.0.to_vec()], |r| {
                r.get(0)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let sim = loro::LoroDoc::from_snapshot(&m_stored).unwrap();
        if !updates.is_empty() {
            sim.import_batch(&updates).unwrap();
        }
        sim.set_peer_id(a_peer_doc).unwrap();
        sim.get_text("body").insert(0, "x").unwrap();
        sim.commit();
        let after_alice_next = sim.oplog_vv();

        sim.set_peer_id(m_peer_doc).unwrap();
        sim.get_map("meta")
            .insert("type", crate::document::KIND_PLUGIN_DATA)
            .unwrap();
        sim.commit();
        sim.export(loro::ExportMode::updates(&after_alice_next))
            .unwrap()
    };
    let md_bomb_batch = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource: doc_id,
            resource_key_id: rk_id,
            signer: m_signer.clone(),
            sequence: 0,
        },
        &md_bomb_bytes,
        &rk,
        &m_device.signing,
        1,
    )
    .unwrap();
    // Mallory's bomb lands in the server log BEFORE Alice's next honest edit!
    assert!(server.submit(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::Submission {
            objects: vec![AnyObject::UpdateBatchV2(md_bomb_batch).to_object()],
        },
    ));

    // Honest Alice authors her next normal Markdown edit (using `(a_peer_doc, next)`).
    alice
        .set_document_text(workspace, doc_id, "Alice honest post-bomb markdown", 5_000)
        .unwrap();
    server
        .flush(&mut alice, crate::Scope::Workspace(workspace))
        .unwrap();

    // Bob syncs `[md_bomb_batch, alice_honest_batch]` in one batch:
    // Mallory's parked bomb MUST NOT frame/reject Alice's honest edit or flip `doc_id`!
    server.sync(&mut bob).unwrap();
    assert_eq!(
        bob.document_text(workspace, doc_id).unwrap(),
        "Alice honest post-bomb markdown"
    );
    let bob_md_doc = load_doc(&bob, workspace, doc_id);
    assert_eq!(bob_md_doc.kind(), KIND_MARKDOWN);
    assert!(!bob_md_doc.is_shallow());
    assert!(!bob_md_doc.has_pending_updates());
    assert!(bob.document_versions(workspace, doc_id).unwrap().len() >= 6);
    let bob_md_objs = objects(&bob, workspace, doc_id);
    assert!(
        bob_md_objs.iter().all(|(_, _, u)| *u == 0),
        "Alice's honest markdown edit must not be marked unread=2 by Mallory's bomb: {bob_md_objs:?}"
    );

    // --- 2. Shallow `KIND_PLUGIN_DATA` cross-peer parked kind-flip framing
    //        (`plugin-data -> markdown`) ---
    for i in 0..14_u64 {
        alice
            .set_plugin_data(
                workspace,
                DataPlace::Workspace,
                "org.refmd.git",
                Some(&format!(r#"{{"step":{i}}}"#)),
                10_000 + i * 300,
            )
            .unwrap();
    }
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut mallory).unwrap();

    let plugin_res = plugin_data_resource(&alice, workspace, "org.refmd.git");
    assert!(load_doc(&bob, workspace, plugin_res).is_shallow());

    let a_peer_plug = refmd_protocol::keys::crdt_peer(plugin_res, &a_cert);
    let (_, m_signer_2) = mallory.content_signer(workspace).unwrap();
    let m_peer_plug = refmd_protocol::keys::crdt_peer(plugin_res, &m_signer_2.certificate);
    let p_rk_id = mallory
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&plugin_res)
        .into_iter()
        .next()
        .unwrap();
    let p_rk = mallory
        .load_resource_key(workspace, plugin_res, p_rk_id)
        .unwrap()
        .unwrap();

    let plug_bomb_bytes = {
        let sim =
            loro::LoroDoc::from_snapshot(&stored_state_bytes(&mallory, workspace, plugin_res))
                .unwrap();
        sim.set_peer_id(a_peer_plug).unwrap();
        sim.get_map("plugins")
            .insert("org.refmd.git", r#"{"sim":1}"#)
            .unwrap();
        sim.commit();
        let after_alice_next = sim.oplog_vv();

        sim.set_peer_id(m_peer_plug).unwrap();
        sim.get_map("meta").insert("type", KIND_MARKDOWN).unwrap();
        sim.commit();
        sim.export(loro::ExportMode::updates(&after_alice_next))
            .unwrap()
    };
    let plug_bomb_batch = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource: plugin_res,
            resource_key_id: p_rk_id,
            signer: m_signer_2,
            sequence: 0,
        },
        &plug_bomb_bytes,
        &p_rk,
        &m_device.signing,
        1,
    )
    .unwrap();
    assert!(server.submit(
        crate::Scope::Workspace(workspace),
        &refmd_protocol::sync::Submission {
            objects: vec![AnyObject::UpdateBatchV2(plug_bomb_batch).to_object()],
        },
    ));

    alice
        .set_plugin_data(
            workspace,
            DataPlace::Workspace,
            "org.refmd.git",
            Some(r#"{"honest":"plugin-after-bomb"}"#),
            20_000,
        )
        .unwrap();
    server
        .flush(&mut alice, crate::Scope::Workspace(workspace))
        .unwrap();

    server.sync(&mut bob).unwrap();
    assert_eq!(
        bob.plugin_data(workspace, DataPlace::Workspace, "org.refmd.git")
            .unwrap()
            .as_deref(),
        Some(r#"{"honest":"plugin-after-bomb"}"#)
    );
    let bob_plug_doc = load_doc(&bob, workspace, plugin_res);
    assert_eq!(bob_plug_doc.kind(), crate::document::KIND_PLUGIN_DATA);
    assert!(bob_plug_doc.is_shallow());
    assert!(!bob_plug_doc.has_pending_updates());
    let bob_plug_objs = objects(&bob, workspace, plugin_res);
    assert!(
        bob_plug_objs.iter().all(|(_, _, u)| *u == 0),
        "Alice's honest plugin-data edit must not be rejected by Mallory's bomb: {bob_plug_objs:?}"
    );

    // --- 3. Shallow `Document::import_state` & `import_from` rollback safety
    //        (never calls `fork_at` on shallow docs and preserves honest `pending_changes`) ---
    let mut base_plug = Document::new(11).unwrap();
    base_plug
        .set_meta("type", crate::document::KIND_PLUGIN_DATA)
        .unwrap();
    for i in 0..12 {
        base_plug
            .set_plugin_data("k", Some(&format!("v{i}")))
            .unwrap();
        let _ = base_plug.take_update().unwrap();
    }
    let shallow_plug_bytes = base_plug.snapshot().unwrap();
    let mut victim = Document::new(22).unwrap();
    assert!(victim.import_state(&shallow_plug_bytes).unwrap());
    assert!(victim.is_shallow());

    // Park an honest out-of-order update U2 from peer 11 on `victim`.
    base_plug.set_plugin_data("k", Some("u1")).unwrap();
    let u1 = base_plug.take_update().unwrap().unwrap();
    base_plug.set_plugin_data("k", Some("u2")).unwrap();
    let u2 = base_plug.take_update().unwrap().unwrap();
    assert!(victim.import_from(&u2, 11).unwrap());
    assert!(victim.has_pending_updates());
    assert!(
        victim
            .clone_doc()
            .unwrap()
            .export_pending_updates()
            .unwrap()
            .is_some()
    );

    // A rejected direct kind-flip update from peer 33 must return `Err` without
    // losing `victim`'s parked U2 or mutating `victim`.
    let bad_update_33 = {
        let d = loro::LoroDoc::from_snapshot(&shallow_plug_bytes).unwrap();
        let vv = d.oplog_vv();
        d.set_peer_id(33).unwrap();
        d.get_map("meta").insert("type", KIND_MARKDOWN).unwrap();
        d.commit();
        d.export(loro::ExportMode::updates(&vv)).unwrap()
    };
    assert!(victim.import_from(&bad_update_33, 33).is_err());
    assert_eq!(victim.kind(), crate::document::KIND_PLUGIN_DATA);
    assert!(victim.has_pending_updates());

    // A rejected non-plugin-data full `Snapshot` on shallow `victim` must return
    // `Err` without panicking/failing `fork_at` and without losing parked U2.
    let bad_full_md_snap = {
        let md = Document::new(44).unwrap();
        md.set_meta("type", KIND_MARKDOWN).unwrap();
        md.replace_body("bad").unwrap();
        md.snapshot().unwrap()
    };
    assert!(victim.import_state(&bad_full_md_snap).is_err());
    assert_eq!(victim.kind(), crate::document::KIND_PLUGIN_DATA);
    assert!(victim.has_pending_updates());

    // Importing U1 afterwards still unparks U2 and converges to `"u2"`.
    assert!(victim.import_from(&u1, 11).unwrap());
    assert!(!victim.has_pending_updates());
    assert_eq!(victim.plugin_data("k").as_deref(), Some("u2"));

    // Also test a shallow `Document` receiving a full `EncodedBlobMode::Snapshot`
    // (`KIND_PLUGIN_DATA`) while holding a poisoned `pending_changes` kind-flip
    // bomb: `import_state` must purge the bomb without calling `fork_at`!
    let full_plug = loro::LoroDoc::new();
    full_plug.set_peer_id(55).unwrap();
    full_plug
        .get_map("meta")
        .insert("type", crate::document::KIND_PLUGIN_DATA)
        .unwrap();
    for i in 0..12 {
        full_plug
            .get_map("plugins")
            .insert("p", format!("s{i}"))
            .unwrap();
        full_plug.commit();
    }
    let shallow_55 = full_plug
        .export(loro::ExportMode::shallow_snapshot(
            &full_plug.oplog_frontiers(),
        ))
        .unwrap();
    let mut shallow_victim_2 = Document::new(66).unwrap();
    assert!(shallow_victim_2.import_state(&shallow_55).unwrap());
    assert!(shallow_victim_2.is_shallow());

    // Craft a bomb under peer 77 waiting on `(55, next)` and park it in `shallow_victim_2`.
    full_plug.get_map("plugins").insert("p", "s-final").unwrap();
    full_plug.commit();
    let full_snap_after = full_plug.export(loro::ExportMode::Snapshot).unwrap();
    let bomb_77 = {
        let sim = full_plug.fork();
        let vv = sim.oplog_vv();
        sim.set_peer_id(77).unwrap();
        sim.get_map("meta").insert("type", KIND_MARKDOWN).unwrap();
        sim.commit();
        sim.export(loro::ExportMode::updates(&vv)).unwrap()
    };
    assert!(shallow_victim_2.import_from(&bomb_77, 77).unwrap());
    assert!(shallow_victim_2.has_pending_updates());

    // Importing `full_snap_after` (`EncodedBlobMode::Snapshot`) unlocks `bomb_77`;
    // `import_state` on `was_shallow == true` must purge `bomb_77` without calling
    // `fork_at` and converge to `"s-final"` as `KIND_PLUGIN_DATA`!
    assert!(shallow_victim_2.import_state(&full_snap_after).unwrap());
    assert_eq!(shallow_victim_2.kind(), crate::document::KIND_PLUGIN_DATA);
    assert_eq!(
        shallow_victim_2.plugin_data("p").as_deref(),
        Some("s-final")
    );
    assert!(!shallow_victim_2.has_pending_updates());
}
