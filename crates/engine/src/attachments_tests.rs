//! Tests of attachments.

use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

#[test]
fn attachments_upload_in_chunks_before_their_manifest_and_download_on_demand() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let created = alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let data: Vec<u8> = (0..2_500_000u32).map(|value| (value % 251) as u8).collect();
    let attachment = alice.add_attachment(workspace, plan, &data, 4).unwrap();
    assert_eq!(
        alice
            .attachment_data(workspace, attachment)
            .unwrap()
            .unwrap()
            .as_slice(),
        data.as_slice()
    );
    // The manifest waits for the chunks.
    let chunks = alice.pending_chunks().unwrap();
    assert_eq!(chunks.len(), 3);
    assert!(
        !alice
            .has_outbox(crate::Scope::Workspace(workspace))
            .unwrap()
    );
    let mut uploaded = Vec::new();
    for chunk in &chunks {
        uploaded.push((chunk.index, chunk.bytes.clone()));
        alice
            .chunk_uploaded(workspace, attachment, chunk.index, 5)
            .unwrap();
    }
    assert!(alice.pending_chunks().unwrap().is_empty());
    assert!(
        alice
            .has_outbox(crate::Scope::Workspace(workspace))
            .unwrap()
    );
    server.sync(&mut alice).unwrap();

    // Another device of the account downloads the chunks it lacks.
    let mut laptop = engine();
    laptop.prepare_device(created.account).unwrap();
    server.sync(&mut laptop).unwrap();
    laptop
        .restore_with_recovery_key(&created.recovery_key, 6)
        .unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.missing_chunks(workspace, attachment).unwrap(),
        vec![0, 1, 2]
    );
    assert!(
        laptop
            .attachment_data(workspace, attachment)
            .unwrap()
            .is_none()
    );
    for (index, bytes) in &uploaded {
        laptop
            .store_downloaded_chunk(workspace, attachment, *index, bytes, 7)
            .unwrap();
    }
    assert!(
        laptop
            .missing_chunks(workspace, attachment)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        laptop
            .attachment_data(workspace, attachment)
            .unwrap()
            .unwrap()
            .as_slice(),
        data.as_slice()
    );
    // A tampered chunk is refused.
    let mut other = engine();
    other.prepare_device(created.account).unwrap();
    server.sync(&mut other).unwrap();
    other
        .restore_with_recovery_key(&created.recovery_key, 8)
        .unwrap();
    server.sync(&mut other).unwrap();
    server.sync(&mut other).unwrap();
    for (index, bytes) in &uploaded {
        let bytes = if *index == 1 { &uploaded[0].1 } else { bytes };
        other
            .store_downloaded_chunk(workspace, attachment, *index, bytes, 9)
            .unwrap();
    }
    assert!(matches!(
        other.attachment_data(workspace, attachment),
        Err(Error::Protocol(_))
    ));
}

#[test]
fn a_manifest_naming_too_many_chunks_is_refused() {
    use refmd_protocol::sync::{AnyObject, Object};
    use refmd_protocol::wire::{decode, encode};
    use rusqlite::params;

    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let attachment = alice.add_attachment(workspace, plan, b"tiny", 4).unwrap();

    // A manifest that claims a million chunks of an attachment.
    let connection = alice.store().connection();
    let stored: Vec<u8> = connection
        .query_row(
            "SELECT manifest FROM attachment_uploads WHERE attachment = ?1",
            params![attachment.0.to_vec()],
            |row| row.get(0),
        )
        .unwrap();
    let object: Object = decode(&stored).unwrap();
    let AnyObject::AttachmentManifestV2(mut manifest) = object.parse().unwrap() else {
        panic!("expected v2 attachment manifest");
    };
    manifest.tbs.chunk_count = 1_000_000;
    let tampered = AnyObject::AttachmentManifestV2(manifest).to_object();
    connection
        .execute(
            "UPDATE attachment_uploads SET manifest = ?1 WHERE attachment = ?2",
            params![encode(&tampered), attachment.0.to_vec()],
        )
        .unwrap();
    assert!(matches!(
        alice.missing_chunks(workspace, attachment),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        alice.attachment_data(workspace, attachment),
        Err(Error::Refused(_))
    ));
}

/// Uploads every pending chunk of `engine` to `server` and syncs it.
fn upload(engine: &mut Engine, server: &mut LocalServer, workspace: crate::Id, created: u64) {
    for chunk in engine.pending_chunks().unwrap() {
        engine
            .chunk_uploaded(workspace, chunk.attachment, chunk.index, created)
            .unwrap();
    }
    server.sync(engine).unwrap();
}

#[test]
fn the_status_of_an_attachment_says_what_this_device_holds() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let data = vec![7u8; 1_500_000];
    let attachment = alice.add_attachment(workspace, plan, &data, 4).unwrap();
    let status = alice
        .attachment_status(workspace, attachment)
        .unwrap()
        .unwrap();
    assert_eq!(status.chunks, 2);
    assert_eq!(status.held, 2);
    assert_eq!(status.size, Some(data.len() as u64));
    assert_eq!(
        alice
            .attachment_status(workspace, crate::Id([9; 16]))
            .unwrap(),
        None
    );
}

#[test]
fn the_cache_evicts_the_least_recently_opened_attachments_first() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let first = alice
        .add_attachment(workspace, plan, &[1u8; 100_000], 10)
        .unwrap();
    let second = alice
        .add_attachment(workspace, plan, &[2u8; 100_000], 11)
        .unwrap();
    let third = alice
        .add_attachment(workspace, plan, &[3u8; 100_000], 12)
        .unwrap();

    // Chunks not yet uploaded are never evicted.
    assert_eq!(alice.evict_attachments(0, &[]).unwrap(), 0);
    assert!(alice.attachment_data(workspace, first).unwrap().is_some());

    upload(&mut alice, &mut server, workspace, 13);
    // The first is opened last, so the second goes first; the kept one
    // stays even when the limit is exceeded.
    alice.touch_attachment(workspace, first, 20).unwrap();
    let total = alice.attachment_cache_size().unwrap();
    let one = total / 3;
    let freed = alice
        .evict_attachments(total - one, &[(workspace, third)])
        .unwrap();
    assert!(freed >= one);
    let held = |engine: &Engine, attachment| {
        engine
            .attachment_status(workspace, attachment)
            .unwrap()
            .unwrap()
            .held
    };
    assert_eq!(held(&alice, second), 0);
    assert_eq!(held(&alice, first), 1);
    assert_eq!(held(&alice, third), 1);

    // Down to nothing, only the kept attachment stays.
    alice.evict_attachments(0, &[(workspace, third)]).unwrap();
    assert_eq!(held(&alice, first), 0);
    assert_eq!(held(&alice, third), 1);
    // Evicted chunks are missing again, to be downloaded when opened.
    assert_eq!(alice.missing_chunks(workspace, first).unwrap(), vec![0]);
}

#[test]
fn delete_attachment_and_gc_reclaim_unreferenced_chunks() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let (att_a, _) = alice
        .add_named_attachment(workspace, plan, "a.bin", &[5u8; 4096], 4)
        .unwrap();
    let (att_b, _) = alice
        .add_named_attachment(workspace, plan, "b.bin", &[6u8; 4096], 5)
        .unwrap();
    let orphan = alice
        .add_attachment(workspace, plan, &[7u8; 4096], 6)
        .unwrap();
    upload(&mut alice, &mut server, workspace, 7);

    // Unregistered attachment `orphan` is reclaimed by GC while referenced `att_a` and `att_b` stay.
    let reclaimed = alice.gc_attachment_cache(workspace).unwrap();
    assert!(
        reclaimed >= 4096,
        "expected reclaimed >= 4096, got {reclaimed}"
    );
    assert_eq!(
        alice
            .attachment_status(workspace, orphan)
            .unwrap()
            .unwrap()
            .held,
        0
    );
    assert_eq!(
        alice
            .attachment_status(workspace, att_a)
            .unwrap()
            .unwrap()
            .held,
        1
    );

    // Deleting `att_a` removes it from the document map and purges its local cache.
    assert!(alice.delete_attachment(workspace, plan, att_a, 8).unwrap());
    assert!(!alice.delete_attachment(workspace, plan, att_a, 9).unwrap());
    let remaining = alice.document_attachments(workspace, plan).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining.get("attachments/b.bin"), Some(&att_b));
    assert_eq!(
        alice
            .attachment_status(workspace, att_a)
            .unwrap()
            .unwrap()
            .held,
        0
    );
}

#[test]
fn ingesting_attachment_manifest_reports_document_change() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let mut bob = engine();
    let bob_created = bob.create_account(1).unwrap();
    server.sync(&mut bob).unwrap();
    for record in &server.account_records(bob_created.account) {
        alice
            .add_account_record(bob_created.account, record)
            .unwrap();
    }
    let bob_log = alice.account_log(&bob_created.account).unwrap().clone();
    let role = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    alice.add_member(workspace, &bob_log, role, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 4)
        .unwrap();
    let (attachment, path) = alice
        .add_named_attachment(workspace, plan, "photo.png", b"\x89PNGdata", 5)
        .unwrap();
    alice
        .set_document_text(workspace, plan, &format!("![photo]({path})"), 6)
        .unwrap();
    // Simulate the document link syncing BEFORE chunks/manifest finish uploading.
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert!(
        bob.attachment_status(workspace, attachment)
            .unwrap()
            .is_none()
    );

    // Now Alice finishes uploading chunks and submits the AttachmentManifestV2.
    upload(&mut alice, &mut server, workspace, 7);
    let changes = server.sync(&mut bob).unwrap();
    assert!(
        changes.documents.contains(&(workspace, plan)),
        "ingesting AttachmentManifestV2 must notify the document's listeners: {changes:?}"
    );
    assert!(
        bob.attachment_status(workspace, attachment)
            .unwrap()
            .is_some(),
        "Bob must see the attachment status immediately after syncing the manifest"
    );
}

#[test]
fn sendable_delivers_attachment_manifest_before_update_batches() {
    use refmd_protocol::sync::ObjectType;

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

    let (attachment, path) = alice
        .add_named_attachment(workspace, plan, "photo.png", b"\x89PNGdata", 4)
        .unwrap();
    alice
        .set_document_text(workspace, plan, &format!("![photo]({path})"), 5)
        .unwrap();
    for chunk in alice.pending_chunks().unwrap() {
        alice
            .chunk_uploaded(workspace, attachment, chunk.index, 6)
            .unwrap();
    }

    let queued = alice.sendable(crate::Scope::Workspace(workspace)).unwrap();
    let types: Vec<ObjectType> = queued
        .iter()
        .flat_map(|q| q.submission.objects.iter().map(|o| o.object_type))
        .collect();
    let manifest_pos = types
        .iter()
        .position(|t| *t == ObjectType::AttachmentManifestV2)
        .expect("AttachmentManifestV2 must be queued");
    let first_update_pos = types
        .iter()
        .position(|t| *t == ObjectType::UpdateBatchV2)
        .expect("UpdateBatchV2 must be queued");
    assert!(
        manifest_pos < first_update_pos,
        "AttachmentManifestV2 must be submitted before UpdateBatchV2: {types:?}"
    );
}
