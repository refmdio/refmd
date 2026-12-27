use refmd_protocol::federation::{ContentHeaderV2, seal_update_batch_v2};
use refmd_protocol::sync::{AnyObject, Rejection, Submission};

use crate::Engine;
use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;

#[test]
fn reopen_preserves_sequence_tracking_and_rejects_equivocated_update_batch() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("reopen_seq.db");
    let db_key = DatabaseKey::generate().unwrap();
    let mut server = LocalServer::default();

    let (workspace, doc) = {
        let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();
        let ws = engine.create_workspace("SeqTrack", 2).unwrap();
        server.sync(&mut engine).unwrap();
        let d = engine
            .create_document(ws, "Doc", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine
            .set_document_text(ws, d, "initial content", 4)
            .unwrap();
        server.sync(&mut engine).unwrap();
        (ws, d)
    };

    // Reopen Engine from SQLite and craft an equivocated UpdateBatchV2
    // reusing sequence = 1 (which create_document already used).
    let mut reopened = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
    let (device, signer) = reopened.content_signer(workspace).unwrap();
    let (rk_id, rk) = reopened
        .reusable_resource_key(workspace, doc)
        .unwrap()
        .expect("active resource key");
    let equivocated = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource: doc,
            resource_key_id: rk_id,
            signer,
            sequence: 1,
        },
        b"forged-equivocation",
        &rk,
        &device.signing,
        999,
    )
    .unwrap();
    let view = reopened.workspace_mut(&workspace).unwrap();
    let result = view.apply(&Submission {
        objects: vec![AnyObject::UpdateBatchV2(equivocated).to_object()],
    });
    assert_eq!(result, Err((0, Rejection::Duplicate)));
}

fn checkpoint_row(engine: &Engine, workspace: crate::Id) -> Option<(i64, Vec<u8>)> {
    use rusqlite::OptionalExtension;
    engine
        .store()
        .connection()
        .query_row(
            "SELECT position, checkpoint FROM workspace_checkpoints WHERE workspace = ?1",
            [workspace.0.as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .unwrap()
}

#[test]
fn first_open_populates_checkpoint_and_reopen_preserves_full_view_state() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cp_full_state.db");
    let db_key = DatabaseKey::generate().unwrap();
    let mut server = LocalServer::default();

    let (workspace, live_doc, trashed_doc, purged_doc, poisoned_doc, poisoned_kid) = {
        let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();
        let ws = engine.create_workspace("Checkpointed", 2).unwrap();
        server.sync(&mut engine).unwrap();

        // Create >= 32 workspace objects so auto-checkpoint threshold is exceeded.
        let live = engine
            .create_document(ws, "Live Doc", KIND_MARKDOWN, None, 3)
            .unwrap();
        for step in 0..35u64 {
            engine
                .set_document_text(ws, live, &format!("revision-{step}"), 10 + step)
                .unwrap();
        }
        let trashed = engine
            .create_document(ws, "Trashed Doc", KIND_MARKDOWN, None, 50)
            .unwrap();
        let purged = engine
            .create_document(ws, "Purged Doc", KIND_MARKDOWN, None, 51)
            .unwrap();
        let poisoned = engine
            .create_document(ws, "Poisoned Doc", KIND_MARKDOWN, None, 52)
            .unwrap();
        server.sync(&mut engine).unwrap();

        engine.trash_document(ws, trashed, 60).unwrap();
        engine.trash_document(ws, purged, 61).unwrap();
        server.sync(&mut engine).unwrap();
        engine.purge_document(ws, purged).unwrap();
        server.sync(&mut engine).unwrap();

        let p_kid = *engine
            .workspace(&ws)
            .unwrap()
            .active_resource_key_ids(&poisoned)
            .iter()
            .next()
            .unwrap();
        engine
            .mark_resource_key_poisoned(ws, poisoned, p_kid)
            .unwrap();
        assert!(
            !engine
                .workspace(&ws)
                .unwrap()
                .active_resource_key_ids(&poisoned)
                .contains(&p_kid),
            "in-memory view must immediately exclude poisoned resource key"
        );

        // Simulate upgrading an older uncheckpointed store by deleting the checkpoint row.
        engine
            .store()
            .connection()
            .execute("DELETE FROM workspace_checkpoints", [])
            .unwrap();
        assert!(checkpoint_row(&engine, ws).is_none());
        (ws, live, trashed, purged, poisoned, p_kid)
    };

    // 1st reopen: replays >= 32 objects, emits strictly increasing progress
    // ending at 100, and auto-populates `workspace_checkpoints`.
    let mut progress_steps = Vec::new();
    let first_reopen = Engine::open_with_progress(Store::open(&db_path, &db_key).unwrap(), |pct| {
        progress_steps.push(pct)
    })
    .unwrap();
    assert!(!progress_steps.is_empty());
    assert_eq!(*progress_steps.last().unwrap(), 100);
    for pair in progress_steps.windows(2) {
        assert!(
            pair[0] < pair[1],
            "progress must be strictly monotonic: {progress_steps:?}"
        );
    }
    let cursor = first_reopen
        .cursor(crate::Scope::Workspace(workspace))
        .unwrap() as i64;
    let (cp_pos, cp_bytes) =
        checkpoint_row(&first_reopen, workspace).expect("auto-checkpoint written on first open");
    assert_eq!(cp_pos, cursor);
    assert!(!cp_bytes.is_empty());
    let expected_workspaces = first_reopen.workspaces().unwrap();
    let expected_docs = first_reopen.documents(workspace).unwrap();
    let expected_perms = first_reopen.permissions(workspace);
    let expected_trash_heads = first_reopen
        .workspace(&workspace)
        .unwrap()
        .trash_event_heads(&trashed_doc);
    drop(first_reopen);

    // 2nd reopen: restores from `workspace_checkpoints` with zero delta replay.
    let mut second_reopen = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
    assert_eq!(second_reopen.workspaces().unwrap(), expected_workspaces);
    assert_eq!(second_reopen.documents(workspace).unwrap(), expected_docs);
    assert_eq!(
        second_reopen.document_text(workspace, live_doc).unwrap(),
        "revision-34"
    );
    assert_eq!(second_reopen.permissions(workspace), expected_perms);
    let view = second_reopen.workspace(&workspace).unwrap();
    assert!(view.is_resource_purged(&purged_doc));
    assert_eq!(view.trash_event_heads(&trashed_doc), expected_trash_heads);
    assert!(!view.trash_event_heads(&trashed_doc).is_empty());
    assert!(
        !view
            .active_resource_key_ids(&poisoned_doc)
            .contains(&poisoned_kid)
    );

    // Verify sequence-reuse equivocation rejection still works after checkpoint restore.
    let (device, signer) = second_reopen.content_signer(workspace).unwrap();
    let (rk_id, rk) = second_reopen
        .reusable_resource_key(workspace, live_doc)
        .unwrap()
        .expect("active resource key");
    let equivocated = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace,
            resource: live_doc,
            resource_key_id: rk_id,
            signer,
            sequence: 1,
        },
        b"forged-after-checkpoint",
        &rk,
        &device.signing,
        999,
    )
    .unwrap();
    let res = second_reopen
        .workspace_mut(&workspace)
        .unwrap()
        .apply(&Submission {
            objects: vec![AnyObject::UpdateBatchV2(equivocated).to_object()],
        });
    assert_eq!(res, Err((0, Rejection::Duplicate)));
}

#[test]
fn three_condition_guard_protects_pending_and_out_of_order_gaps_across_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let bob_path = dir.path().join("bob_gaps.db");
    let bob_key = DatabaseKey::generate().unwrap();
    let mut server = LocalServer::default();

    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let alice_created = alice.create_account(1).unwrap();
    let a_id = alice_created.account;
    server.sync(&mut alice).unwrap();

    let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
    let b_id = bob.create_account(1).unwrap().account;
    server.sync(&mut bob).unwrap();
    for rec in bob.account_records(b_id).unwrap() {
        alice.add_account_record(b_id, &rec).unwrap();
    }

    let ws = alice.create_workspace("GapFree", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = alice
        .roles(ws)
        .unwrap()
        .into_iter()
        .find(|(_, r, _)| r == "Editor")
        .unwrap()
        .0;
    let bob_log = alice.account_log(&b_id).unwrap().clone();
    alice.add_member(ws, &bob_log, editor, 3).unwrap();
    let doc = alice
        .create_document(ws, "Shared", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice.set_document_text(ws, doc, "v1", 5).unwrap();
    server.sync(&mut alice).unwrap();

    // Bob catches up WITH Alice's initial account records so baseline checkpoint exists.
    for rec in alice.account_records(a_id).unwrap() {
        bob.add_account_record(a_id, &rec).unwrap();
    }
    server.sync(&mut bob).unwrap();
    let base_cursor = bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
    assert_eq!(checkpoint_row(&bob, ws).map(|(p, _)| p), Some(base_cursor));

    // --- Guard 1: Pending object (`signer.account_sequence > known`) prevents advancing checkpoint ---
    // Enroll a second full device on Alice's account, advancing Alice's AccountLog sequence,
    // and edit `doc` before Bob learns Alice's new AccountRecord!
    let mut alice2 =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    alice2.prepare_device(a_id).unwrap();
    server.sync(&mut alice2).unwrap();
    alice2
        .restore_with_recovery_key(&alice_created.recovery_key, 6)
        .unwrap();
    server.sync(&mut alice2).unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .set_document_text(ws, doc, "from-alice-ahead", 8)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Bob catches up on workspace `ws` before learning Alice's newer AccountRecord:
    // Alice's edit cites `signer.account_sequence > bob_known_seq`, so it enters `Status::Pending`!
    server
        .catch_up(&mut bob, crate::Scope::Workspace(ws))
        .unwrap();
    let cursor_with_pending = bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
    assert!(cursor_with_pending > base_cursor);
    assert_eq!(bob.document_text(ws, doc).unwrap(), "v1");
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(base_cursor),
        "checkpoint MUST NOT advance while pending objects exist"
    );

    // Reload Bob while pending object exists, then deliver Alice's new AccountRecord + retry_pending.
    drop(bob);
    let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
    assert_eq!(bob.document_text(ws, doc).unwrap(), "v1");
    for rec in alice.account_records(a_id).unwrap() {
        bob.add_account_record(a_id, &rec).unwrap();
    }
    bob.retry_pending(ws).unwrap();
    assert_eq!(bob.document_text(ws, doc).unwrap(), "from-alice-ahead");
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(cursor_with_pending),
        "retry_pending must save checkpoint once pending objects resolve"
    );

    // --- Guard 2: Out-of-order `acknowledge` (`position > cursor`) prevents checkpointing across gap ---
    // Alice pushes an intermediate edit on the server that Bob hasn't caught up on yet.
    alice.set_document_text(ws, doc, "alice-gap", 9).unwrap();
    server
        .flush(&mut alice, crate::Scope::Workspace(ws))
        .unwrap();
    // Bob locally creates a new doc and flushes (`acknowledge` stores at `position > cursor + 1`
    // WITHOUT advancing Bob's cursor!).
    let bob_doc = bob
        .create_document(ws, "Bob OutOfOrder", KIND_MARKDOWN, None, 10)
        .unwrap();
    bob.set_document_text(ws, bob_doc, "bob-local-ack", 11)
        .unwrap();
    server.flush(&mut bob, crate::Scope::Workspace(ws)).unwrap();
    assert_eq!(
        bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64,
        cursor_with_pending,
        "flush/acknowledge does not advance cursor"
    );
    // Even if `maybe_save_workspace_checkpoint` is called explicitly, `position > cursor` blocks it.
    assert!(!bob.maybe_save_workspace_checkpoint(ws).unwrap());
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(cursor_with_pending)
    );

    // Reload Bob mid-gap: checkpoint at `cursor_with_pending` + delta replay of acknowledged
    // objects at `position > cursor_with_pending`, then catch up the missing Alice object in the gap!
    drop(bob);
    let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
    assert_eq!(bob.document_text(ws, bob_doc).unwrap(), "bob-local-ack");
    server
        .catch_up(&mut bob, crate::Scope::Workspace(ws))
        .unwrap();
    let final_cursor = bob.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
    assert!(final_cursor > cursor_with_pending + 1);
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(final_cursor),
        "once catch-up closes the cursor gap, checkpoint advances cleanly"
    );
    assert_eq!(bob.document_text(ws, bob_doc).unwrap(), "bob-local-ack");
    assert_eq!(bob.document_text(ws, doc).unwrap(), "alice-gap");
}

#[test]
fn account_record_added_after_checkpoint_overlays_device_revocation_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let bob_path = dir.path().join("bob_acct_overlay.db");
    let bob_key = DatabaseKey::generate().unwrap();
    let mut server = LocalServer::default();

    let mut alice_desktop =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let alice_created = alice_desktop.create_account(1).unwrap();
    let a_id = alice_created.account;
    server.sync(&mut alice_desktop).unwrap();

    // Enroll a second full device (`alice_lost`) on Alice's account.
    let mut alice_lost =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    alice_lost.prepare_device(a_id).unwrap();
    server.sync(&mut alice_lost).unwrap();
    alice_lost
        .restore_with_recovery_key(&alice_created.recovery_key, 2)
        .unwrap();
    server.sync(&mut alice_lost).unwrap();
    server.sync(&mut alice_desktop).unwrap();
    let lost_device_id = alice_lost.devices().unwrap()[0].device;

    let mut bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
    let b_id = bob.create_account(3).unwrap().account;
    server.sync(&mut bob).unwrap();
    for rec in bob.account_records(b_id).unwrap() {
        alice_desktop.add_account_record(b_id, &rec).unwrap();
    }

    let ws = alice_desktop.create_workspace("OverlayAuth", 4).unwrap();
    server.sync(&mut alice_desktop).unwrap();
    let editor = alice_desktop
        .roles(ws)
        .unwrap()
        .into_iter()
        .find(|(_, r, _)| r == "Editor")
        .unwrap()
        .0;
    let bob_log = alice_desktop.account_log(&b_id).unwrap().clone();
    alice_desktop.add_member(ws, &bob_log, editor, 5).unwrap();
    let doc = alice_desktop
        .create_document(ws, "Doc", KIND_MARKDOWN, None, 6)
        .unwrap();
    server.sync(&mut alice_desktop).unwrap();
    server.sync(&mut alice_lost).unwrap();

    for rec in alice_desktop.account_records(a_id).unwrap() {
        bob.add_account_record(a_id, &rec).unwrap();
    }
    server.sync(&mut bob).unwrap();
    assert!(
        checkpoint_row(&bob, ws).is_some(),
        "Bob saved checkpoint pre-revocation"
    );
    let seq_before = bob
        .workspace(&ws)
        .unwrap()
        .directory()
        .accounts
        .get(&a_id)
        .unwrap()
        .sequence();

    // Alice revokes `alice_lost`, producing newer AccountRecords on `a_id`.
    alice_desktop
        .revoke_device(lost_device_id, Some(&alice_created.recovery_key), 7)
        .unwrap();
    let latest_records = alice_desktop.account_records(a_id).unwrap();
    let new_seq = latest_records.last().unwrap().tbs.sequence;
    assert!(new_seq > seq_before);

    // Bob receives ONLY `add_account_record` (no workspace objects ingested, so
    // `workspace_checkpoints` on disk still holds the pre-revocation snapshot!).
    let cp_before = checkpoint_row(&bob, ws).unwrap();
    for rec in &latest_records {
        bob.add_account_record(a_id, rec).unwrap();
    }
    assert_eq!(
        checkpoint_row(&bob, ws).unwrap(),
        cp_before,
        "checkpoint bytes on disk unchanged prior to reopen"
    );
    drop(bob);

    // Reopen Bob: `from_checkpoint_bytes` MUST overlay `fresh_accounts` from `account_records`!
    let mut reopened_bob = Engine::open(Store::open(&bob_path, &bob_key).unwrap()).unwrap();
    let restored_alice_log = reopened_bob
        .workspace(&ws)
        .unwrap()
        .directory()
        .accounts
        .get(&a_id)
        .unwrap();
    assert_eq!(restored_alice_log.sequence(), new_seq);

    // Craft an UpdateBatchV2 signed by `alice_lost` claiming `account_sequence = new_seq`
    // (at which `alice_lost` is revoked!): restored view MUST reject it as `Forbidden`!
    let (lost_keys, mut lost_signer) = alice_lost.content_signer(ws).unwrap();
    lost_signer.account_sequence = new_seq;
    let (rk_id, rk) = alice_lost
        .reusable_resource_key(ws, doc)
        .unwrap()
        .expect("resource key");
    let post_revoke_batch = seal_update_batch_v2(
        ContentHeaderV2 {
            workspace: ws,
            resource: doc,
            resource_key_id: rk_id,
            signer: lost_signer,
            sequence: 77,
        },
        b"revoked-device-write",
        &rk,
        &lost_keys.signing,
        100,
    )
    .unwrap();
    let res = reopened_bob.workspace_mut(&ws).unwrap().apply(&Submission {
        objects: vec![AnyObject::UpdateBatchV2(post_revoke_batch).to_object()],
    });
    assert_eq!(res, Err((0, Rejection::Forbidden)));
}

#[test]
fn forget_workspace_deletes_checkpoint_and_corrupt_checkpoint_self_heals() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("corrupt_and_forget.db");
    let db_key = DatabaseKey::generate().unwrap();
    let mut server = LocalServer::default();

    let (ws_keep, ws_forget, doc_keep) = {
        let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();
        let keep = engine.create_workspace("Keep", 2).unwrap();
        let forget = engine.create_workspace("ForgetMe", 3).unwrap();
        server.sync(&mut engine).unwrap();
        let d = engine
            .create_document(keep, "Note", KIND_MARKDOWN, None, 4)
            .unwrap();
        for i in 0..35u64 {
            engine
                .set_document_text(keep, d, &format!("hello-{i}"), 10 + i)
                .unwrap();
        }
        server.sync(&mut engine).unwrap();
        assert!(checkpoint_row(&engine, keep).is_some());
        assert!(checkpoint_row(&engine, forget).is_some());

        // `forget_workspace` MUST wipe the `workspace_checkpoints` row!
        engine.forget_workspace(forget, 100).unwrap();
        assert!(
            checkpoint_row(&engine, forget).is_none(),
            "forget_workspace must delete workspace_checkpoints row"
        );

        // Corrupt the remaining workspace's checkpoint bytes on disk.
        engine
            .store()
            .connection()
            .execute(
                "UPDATE workspace_checkpoints SET checkpoint = X'DEADBEEF001122' WHERE workspace = ?1",
                [keep.0.as_slice()],
            )
            .unwrap();
        (keep, forget, d)
    };

    // Reopen: corrupt checkpoint must NOT fail with `Incompatible`; it must delete the
    // corrupt row, fall back to full replay, restore state, and write a fresh valid checkpoint!
    let reopened = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
    assert!(reopened.workspace(&ws_forget).is_none());
    assert!(checkpoint_row(&reopened, ws_forget).is_none());
    assert_eq!(
        reopened.document_text(ws_keep, doc_keep).unwrap(),
        "hello-34"
    );
    let (healed_pos, healed_bytes) =
        checkpoint_row(&reopened, ws_keep).expect("self-healed checkpoint re-saved");
    assert!(healed_pos >= 36);
    assert_ne!(healed_bytes, vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22]);
}

#[test]
fn pending_workspace_offline_lifecycle_before_sync_produces_zero_duplicates() {
    use refmd_protocol::authorization::Permissions;

    use crate::document::KIND_FOLDER;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("pending_ws_lifecycle.db");
    let db_key = DatabaseKey::generate().unwrap();
    let mut server = LocalServer::default();

    let mut engine = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
    engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();

    // Locally create a workspace WITHOUT syncing first.
    let ws = engine.create_workspace("Pending Offline", 2).unwrap();
    assert!(engine.workspace(&ws).is_none());
    assert!(engine.has_pending_workspace_creation(ws).unwrap());
    assert_eq!(
        engine.permissions(ws),
        None,
        "verified permissions remain None until the server acknowledges CreateWorkspace"
    );
    assert!(!engine.can_share(ws));

    let summaries = engine.workspaces().unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].workspace, ws);
    assert!(summaries[0].pending);
    assert!(summaries[0].can_edit);

    // Create top-level folders + child markdown doc with `Some(folder)` parent
    // (regression test for `wrap_for_covering_links` failing after committing!).
    let folder_a = engine
        .create_document(ws, "Folder A", KIND_FOLDER, None, 3)
        .unwrap();
    let folder_b = engine
        .create_document(ws, "Folder B", KIND_FOLDER, None, 4)
        .unwrap();
    let child = engine
        .create_document(ws, "Draft Child", KIND_MARKDOWN, Some(folder_a), 5)
        .unwrap();

    // Edit body, rename, post + read + delete own pending comments, move, trash, restore.
    engine
        .set_document_text(ws, child, "Hello pre-sync world", 6)
        .unwrap();
    engine
        .rename_document(ws, child, "Renamed Child", 7)
        .unwrap();

    let c1 = engine
        .post_comment(ws, child, None, Some(0..5), "Offline note", 8)
        .unwrap();
    let reply = engine
        .post_comment(ws, child, Some(c1), None, "Temporary reply", 9)
        .unwrap();
    let threads_before_delete = engine.comments(ws, child).unwrap();
    assert_eq!(threads_before_delete.len(), 1);
    assert_eq!(threads_before_delete[0].comments.len(), 2);
    assert!(threads_before_delete[0].comments[0].mine);
    assert!(threads_before_delete[0].comments[0].pending);
    assert_eq!(threads_before_delete[0].comments[0].text, "Offline note");
    assert_eq!(threads_before_delete[0].range, Some(0..5));

    engine.delete_comment(ws, child, reply, 10).unwrap();
    let threads_after_delete = engine.comments(ws, child).unwrap();
    assert!(threads_after_delete[0].comments[1].deleted);

    engine.move_document(ws, child, Some(folder_b), 11).unwrap();
    engine.trash_document(ws, child, 12).unwrap();
    assert_eq!(engine.documents(ws).unwrap().len(), 2);
    assert_eq!(engine.trashed_documents(ws).unwrap().len(), 1);

    engine.restore_document(ws, child, 13).unwrap();
    let pre_sync_docs = engine.documents(ws).unwrap();
    assert_eq!(pre_sync_docs.len(), 3);

    // Also create, trash, and permanently purge a document offline on the
    // pending workspace so `ResourcePurgeTombstone` emission is verified.
    let purged_doc = engine
        .create_document(ws, "Purged Offline", KIND_MARKDOWN, Some(folder_a), 14)
        .unwrap();
    engine.trash_document(ws, purged_doc, 15).unwrap();
    engine.purge_document(ws, purged_doc).unwrap();

    // Now sync everything with LocalServer and verify zero duplicate docs,
    // causal `ResourceTrashEvent` chain + `ResourcePurgeTombstone` state,
    // verified permissions, and valid persisted checkpoint.
    server.sync(&mut engine).unwrap();
    assert!(engine.workspace(&ws).is_some());
    assert!(!engine.has_pending_workspace_creation(ws).unwrap());
    assert_eq!(engine.permissions(ws), Some(Permissions::ALL));
    assert!(engine.can_share(ws));
    assert!(
        !engine
            .workspace(&ws)
            .unwrap()
            .trash_event_heads(&child)
            .is_empty(),
        "back-to-back offline trash + restore must emit causally chained ResourceTrashEvents"
    );
    assert!(
        engine
            .workspace(&ws)
            .unwrap()
            .is_resource_purged(&purged_doc),
        "offline purge_document on pending workspace must emit ResourcePurgeTombstone"
    );
    assert!(engine.trashed_documents(ws).unwrap().is_empty());

    let post_sync_docs = engine.documents(ws).unwrap();
    assert_eq!(
        post_sync_docs.len(),
        3,
        "sync must produce zero duplicate documents and forget purged_doc: {post_sync_docs:?}"
    );
    assert!(!post_sync_docs.iter().any(|d| d.resource == purged_doc));
    let synced_child = post_sync_docs
        .iter()
        .find(|d| d.resource == child)
        .expect("child doc exists");
    assert_eq!(synced_child.title, "Renamed Child");
    assert_eq!(synced_child.parent, Some(folder_b));
    assert_eq!(synced_child.trashed, None);
    assert_eq!(
        engine.document_text(ws, child).unwrap(),
        "Hello pre-sync world"
    );

    let synced_threads = engine.comments(ws, child).unwrap();
    assert_eq!(synced_threads.len(), 1);
    assert_eq!(synced_threads[0].comments[0].text, "Offline note");
    assert!(!synced_threads[0].comments[0].pending);
    assert!(synced_threads[0].comments[1].deleted);

    let cursor = engine.cursor(crate::Scope::Workspace(ws)).unwrap() as i64;
    assert!(cursor > 0);
    assert_eq!(checkpoint_row(&engine, ws).map(|(p, _)| p), Some(cursor));

    drop(engine);
    let reopened = Engine::open(Store::open(&db_path, &db_key).unwrap()).unwrap();
    assert_eq!(reopened.documents(ws).unwrap(), post_sync_docs);
    assert_eq!(
        reopened.document_text(ws, child).unwrap(),
        "Hello pre-sync world"
    );
    assert_eq!(reopened.permissions(ws), Some(Permissions::ALL));
    assert!(
        !reopened
            .workspace(&ws)
            .unwrap()
            .trash_event_heads(&child)
            .is_empty()
    );
    assert!(
        reopened
            .workspace(&ws)
            .unwrap()
            .is_resource_purged(&purged_doc)
    );
}

#[test]
fn ingest_channel_batch_throttles_live_checkpoints_until_threshold_or_flush() {
    use refmd_protocol::sync::ObjectBatch;

    use crate::Scope;
    use crate::engine::bootstrap::AUTO_CHECKPOINT_REPLAY_THRESHOLD;

    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let a_id = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();

    let mut bob =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let b_id = bob.create_account(2).unwrap().account;
    server.sync(&mut bob).unwrap();
    for rec in bob.account_records(b_id).unwrap() {
        alice.add_account_record(b_id, &rec).unwrap();
    }
    for rec in alice.account_records(a_id).unwrap() {
        bob.add_account_record(a_id, &rec).unwrap();
    }

    let ws = alice.create_workspace("LiveStream", 3).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = alice
        .roles(ws)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let bob_log = alice.account_log(&b_id).unwrap().clone();
    alice.add_member(ws, &bob_log, editor, 4).unwrap();
    let doc = alice
        .create_document(ws, "LiveDoc", KIND_MARKDOWN, None, 5)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let scope = Scope::Workspace(ws);
    assert!(checkpoint_row(&bob, ws).is_none());

    // 1. `live_after_catchup = true` MUST still save immediately when
    //    `existing_pos.is_none()` (no baseline checkpoint exists yet), even
    //    when `cursor_pos < 32`!
    let initial_batch = server.scope_batch(scope, 0, true);
    let initial_cursor = initial_batch.objects.last().unwrap().position as i64;
    assert!(initial_cursor < AUTO_CHECKPOINT_REPLAY_THRESHOLD as i64);
    bob.ingest_channel_batch(scope, &initial_batch, &[], true)
        .unwrap();
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(initial_cursor),
        "live_after_catchup = true must save immediately when no checkpoint row exists yet"
    );

    // 2. `live_after_catchup = false` always saves immediately, even for a
    //    1-object advance above an existing checkpoint.
    alice
        .set_document_text(ws, doc, "catchup-exact", 6)
        .unwrap();
    server.flush(&mut alice, scope).unwrap();
    let exact_batch = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
    assert_eq!(exact_batch.objects.len(), 1);
    bob.ingest_channel_batch(scope, &exact_batch, &[], false)
        .unwrap();
    let base_cp = bob.cursor(scope).unwrap() as i64;
    assert_eq!(base_cp, initial_cursor + 1);
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(base_cp),
        "live_after_catchup = false must save immediately"
    );

    // 3. `live_after_catchup = true` throttles checkpoint writes while
    //    `cursor_pos - existing_pos < 32`, then saves automatically at delta == 32.
    let threshold = AUTO_CHECKPOINT_REPLAY_THRESHOLD as u64;
    for step in 1..threshold {
        let text = format!("live-step-{step}");
        alice.set_document_text(ws, doc, &text, 10 + step).unwrap();
        server.flush(&mut alice, scope).unwrap();
        let live_one: ObjectBatch = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
        assert_eq!(live_one.objects.len(), 1);
        bob.ingest_channel_batch(scope, &live_one, &[], true)
            .unwrap();
        assert_eq!(bob.document_text(ws, doc).unwrap(), text);
        assert_eq!(bob.cursor(scope).unwrap() as i64, base_cp + step as i64);
        assert_eq!(
            checkpoint_row(&bob, ws).map(|(p, _)| p),
            Some(base_cp),
            "checkpoint must remain throttled at delta {step} (< {threshold})"
        );
    }

    // Step 32 (`delta == 32`): automatically saves checkpoint!
    alice
        .set_document_text(ws, doc, "live-step-32", 10 + threshold)
        .unwrap();
    server.flush(&mut alice, scope).unwrap();
    let threshold_batch = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
    assert_eq!(threshold_batch.objects.len(), 1);
    bob.ingest_channel_batch(scope, &threshold_batch, &[], true)
        .unwrap();
    let second_cp = base_cp + threshold as i64;
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(second_cp),
        "checkpoint must advance automatically once delta reaches {threshold}"
    );

    // 4. Push 5 more live edits (< 32 delta), then call
    //    `save_all_workspace_checkpoints()` (idle / shutdown hook) and verify
    //    the exact latest cursor is flushed.
    for extra in 1..=5u64 {
        alice
            .set_document_text(ws, doc, &format!("tail-{extra}"), 100 + extra)
            .unwrap();
        server.flush(&mut alice, scope).unwrap();
        let live_tail = server.scope_batch(scope, bob.cursor(scope).unwrap(), true);
        bob.ingest_channel_batch(scope, &live_tail, &[], true)
            .unwrap();
    }
    let latest_cursor = bob.cursor(scope).unwrap() as i64;
    assert_eq!(latest_cursor, second_cp + 5);
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(second_cp),
        "tail live edits remain throttled prior to explicit idle/shutdown flush"
    );

    bob.save_all_workspace_checkpoints().unwrap();
    assert_eq!(
        checkpoint_row(&bob, ws).map(|(p, _)| p),
        Some(latest_cursor),
        "save_all_workspace_checkpoints must flush the exact latest cursor"
    );
}
