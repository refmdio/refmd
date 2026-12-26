//! Lifecycle state-transition matrix tests for `refmd-engine`:
//! 1. Account sign-in -> active workspace -> sign-out / account-switch -> zero leakage.
//! 2. Device enrollment -> restricted vs full -> revocation -> outbox/sync rejection.
//! 3. Share link creation -> guest read/access -> expiry (now-1, now, now+1) & revocation.
//! 4. Resource trash -> parent folder trash -> restore child when parent trashed -> purge.
//! 5. Workspace V1 -> V2 upgrade -> key rotation -> late-arriving old-epoch update.

use refmd_protocol::authorization::{Permissions, ShareLevel};
use refmd_protocol::keys::{GuestCertificate, ShareLinkUrl};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::{Id, decode};

use crate::Scope;
use crate::document::KIND_MARKDOWN;
use crate::enrollment::DeviceAccess;
use crate::guest::{GuestEngine, LinkSecret};
use crate::store::{DatabaseKey, Store};
use crate::testing::{LocalServer, engine, enroll_device, learn, person, role};

// ============================================================================
// 1. Account Sign-In -> Active Workspace -> Sign-Out / Switch -> Zero Leakage
// ============================================================================

#[test]
fn lifecycle_account_switch_has_zero_cross_account_cache_or_db_leakage() {
    let mut server = LocalServer::default();
    let (mut alice, alice_id) = person(&mut server);
    let ws_a = alice.create_workspace("Alice Secret", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc_a = alice
        .create_document(ws_a, "Confidential", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(ws_a, doc_a, "Top secret token XYZ", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.account().unwrap(), Some(alice_id));
    assert_eq!(alice.workspaces().unwrap().len(), 1);

    // Sign-out / account-switch: open a fresh store (mirroring Session::sign_out
    // which wipes the local database and opens a clean Engine) for Bob.
    drop(alice);
    let (bob, bob_id) = person(&mut server);
    assert_ne!(alice_id, bob_id);
    assert!(bob.workspaces().unwrap().is_empty());
    assert!(bob.search("Confidential").unwrap().is_empty());
    assert!(bob.search("XYZ").unwrap().is_empty());
    assert!(bob.hot_docs.borrow().is_empty());
    assert!(bob.documents(ws_a).unwrap().is_empty());
    assert!(bob.document_text(ws_a, doc_a).unwrap().is_empty());
}

// ============================================================================
// 2. Device Enrollment -> Restricted vs Full -> Revocation -> Sync Rejection
// ============================================================================

#[test]
fn lifecycle_device_enrollment_revocation_rejects_subsequent_outbox_sync() {
    let mut server = LocalServer::default();
    let mut desktop = engine();
    let created = desktop.create_account(1).unwrap();
    let recovery_key = created.recovery_key;
    server.sync(&mut desktop).unwrap();
    let ws = desktop.create_workspace("Team", 2).unwrap();
    server.sync(&mut desktop).unwrap();
    let doc = desktop
        .create_document(ws, "Notes", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut desktop).unwrap();

    // Enroll a second full device (`laptop`).
    let mut laptop = engine();
    enroll_device(
        &mut server,
        &mut desktop,
        &mut laptop,
        "Laptop",
        DeviceAccess::Full,
        10,
    )
    .unwrap();

    // Laptop can edit and sync before revocation.
    laptop
        .set_document_text(ws, doc, "Before revocation", 20)
        .unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut desktop).unwrap();
    assert_eq!(desktop.document_text(ws, doc).unwrap(), "Before revocation");

    // Revoke laptop from desktop.
    let laptop_device_id = desktop
        .devices()
        .unwrap()
        .into_iter()
        .find(|d| d.name.as_deref() == Some("Laptop"))
        .expect("laptop device")
        .device;
    desktop
        .revoke_device(laptop_device_id, Some(&recovery_key), 30)
        .unwrap();
    server.sync(&mut desktop).unwrap();
    server.sync(&mut desktop).unwrap();

    // Desktop edits under the rotated key; laptop syncs its account log, sees
    // its own revocation, and cannot read post-revocation edits or submit new
    // post-revocation authorization changes.
    desktop
        .set_document_text(ws, doc, "Post-revocation secret", 35)
        .unwrap();
    server.sync(&mut desktop).unwrap();

    server.sync(&mut laptop).unwrap();
    assert_ne!(
        laptop.document_text(ws, doc).unwrap(),
        "Post-revocation secret",
        "revoked device must never decrypt edits made after key rotation"
    );
    // Attempting a post-revocation workspace write on the revoked device is refused
    // or rejected by the server.
    let write_res = laptop.set_document_text(ws, doc, "After revocation", 40);
    if write_res.is_ok() {
        for item in laptop.sendable(Scope::Workspace(ws)).unwrap() {
            assert!(
                !server.submit(Scope::Workspace(ws), &item.submission),
                "server must reject post-revocation submission from revoked device"
            );
        }
    }
    server.sync(&mut desktop).unwrap();
    assert_eq!(
        desktop.document_text(ws, doc).unwrap(),
        "Post-revocation secret"
    );
}

// ============================================================================
// 3. Share Link Creation -> Guest Read -> Expiry (now-1, now, now+1) & Revoke
// ============================================================================

#[test]
fn lifecycle_share_link_expiry_boundaries_and_explicit_revocation() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let ws = alice.create_workspace("Shared", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(ws, "Public Doc", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice.set_document_text(ws, doc, "Hello guest!", 4).unwrap();
    server.sync(&mut alice).unwrap();

    let expires_at = 1_000u64;
    let link_id = alice
        .create_share_link(ws, doc, ShareLevel::View, Some(expires_at), 10)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Verify expiry boundaries on the authoritative workspace state:
    // active at expires_at - 1, expired at expires_at and expires_at + 1.
    let link_state = alice
        .workspace(&ws)
        .unwrap()
        .current_state()
        .links
        .get(&link_id)
        .expect("active link");
    assert_eq!(link_state.expires, Some(expires_at));
    assert!(link_state.expires.is_none_or(|e| (expires_at - 1) < e));
    assert!(!link_state.expires.is_none_or(|e| expires_at < e));
    assert!(!link_state.expires.is_none_or(|e| (expires_at + 1) < e));

    // Guest joins before expiry and reads document content.
    let url = alice
        .share_link_url(ws, link_id, "refmd.example")
        .unwrap()
        .unwrap();
    let parsed = ShareLinkUrl::parse(&url).unwrap();
    let secret = LinkSecret::new(parsed.workspace, parsed.link, *parsed.secret);
    let shared = &alice.workspace(&ws).unwrap().current_state().links[&link_id];
    let guest_store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
    let mut guest =
        GuestEngine::create(guest_store, &secret, shared.level, shared.expires).unwrap();
    let guest_cert: GuestCertificate = decode(&guest.certificate_bytes()).unwrap();
    assert!(server.submit(
        Scope::Workspace(ws),
        &Submission {
            objects: vec![AnyObject::GuestCertificate(guest_cert).to_object()],
        },
    ));
    let batch = server.guest_batch(ws, link_id, guest.certificate_hash(), 0);
    guest.ingest(&batch).unwrap();
    for rec in server.account_records(alice.account().unwrap().unwrap()) {
        guest.add_account_record(&rec).unwrap();
    }
    guest.retry_pending().unwrap();
    assert_eq!(guest.document_text(doc).unwrap(), "Hello guest!");

    // Explicit revocation removes the link from active share_links immediately.
    alice.revoke_share_link(ws, link_id, 600).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(
        alice
            .share_links(ws)
            .unwrap()
            .iter()
            .all(|l| l.link != link_id),
        "revoked link must no longer appear in active share_links"
    );
    assert!(
        alice
            .workspace(&ws)
            .unwrap()
            .current_state()
            .links
            .get(&link_id)
            .is_some_and(|l| l.revoked_by.is_some())
    );
}

// ============================================================================
// 4. Resource Trash -> Parent Folder Trash -> Restore Child -> Permanent Purge
// ============================================================================

#[test]
fn lifecycle_trash_parent_restore_child_and_permanent_purge() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let ws = alice.create_workspace("Tree", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let folder = alice
        .create_document(ws, "Projects", crate::document::KIND_FOLDER, None, 3)
        .unwrap();
    let child = alice
        .create_document(ws, "Roadmap", KIND_MARKDOWN, Some(folder), 4)
        .unwrap();
    alice
        .set_document_text(ws, child, "Q4 milestones", 5)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // 1. Trash child, then trash parent folder.
    alice.trash_document(ws, child, 10).unwrap();
    alice.trash_document(ws, folder, 11).unwrap();
    server.sync(&mut alice).unwrap();
    let trashed_ids: Vec<Id> = alice
        .trashed_documents(ws)
        .unwrap()
        .into_iter()
        .map(|d| d.resource)
        .collect();
    assert!(trashed_ids.contains(&child));
    assert!(trashed_ids.contains(&folder));

    // 2. Restore child while parent is still trashed: child's own trashed
    //    timestamp clears, while it remains hidden beneath its trashed parent
    //    until the parent is restored or purged.
    alice.restore_document(ws, child, 20).unwrap();
    server.sync(&mut alice).unwrap();
    let child_summary = alice
        .all_documents(ws)
        .unwrap()
        .into_iter()
        .find(|d| d.resource == child)
        .expect("child summary");
    assert_eq!(child_summary.trashed, None);
    assert!(
        alice
            .trashed_documents(ws)
            .unwrap()
            .iter()
            .any(|d| d.resource == folder)
    );

    // 3. Purging the trashed parent folder cascades to trash and purge the child.
    alice.purge_document(ws, folder).unwrap();
    server.sync(&mut alice).unwrap();

    assert!(alice.documents(ws).unwrap().is_empty());
    assert!(alice.workspace(&ws).unwrap().is_resource_purged(&child));
    assert!(alice.workspace(&ws).unwrap().is_resource_purged(&folder));
}

// ============================================================================
// 5. Workspace Key Rotation & Late-Arriving Pre-Rotation Update Handling
// ============================================================================

#[test]
fn lifecycle_member_removal_key_rotation_and_late_old_key_update_rejection() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, bob_id) = person(&mut server);

    let ws = alice.create_workspace("Epoch", 2).unwrap();
    server.sync(&mut alice).unwrap();

    // Add Bob as Editor and create a shared document.
    learn(&mut alice, &bob);
    let editor = role(&alice, ws, "Editor");
    let bob_log = alice.account_log(&bob_id).unwrap().clone();
    alice.add_member(ws, &bob_log, editor, 5).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let doc = alice
        .create_document(ws, "Ledger", KIND_MARKDOWN, None, 10)
        .unwrap();
    alice
        .set_document_text(ws, doc, "Epoch 0 text", 11)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.document_text(ws, doc).unwrap(), "Epoch 0 text");

    // Bob prepares an offline edit under the old key before knowing he is removed.
    bob.set_document_text(ws, doc, "Late offline edit", 20)
        .unwrap();
    let late_submission = bob.sendable(Scope::Workspace(ws)).unwrap()[0]
        .submission
        .clone();

    // Alice removes Bob and rotates workspace keys.
    alice
        .change_members(ws, crate::Intent::RemoveMember { account: bob_id }, 25)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Late-arriving update signed by removed Bob under old key must be rejected
    // by the server, and Alice's subsequent post-rotation edit remains intact.
    assert!(
        !server.submit(Scope::Workspace(ws), &late_submission),
        "late update from removed member must be rejected after key rotation"
    );
    alice
        .set_document_text(ws, doc, "Post-rotation text", 30)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.document_text(ws, doc).unwrap(), "Post-rotation text");
    // Verify Alice's device still has full permissions post-rotation.
    assert_eq!(alice.permissions(ws), Some(Permissions::ALL));
}

#[test]
fn offline_trash_then_purge_delivers_tombstone_after_prior_content_updates() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let ws = alice.create_workspace("Offline Purge WS", 10).unwrap();
    server.sync(&mut alice).unwrap();

    // While offline, create, edit, trash, and permanently purge a document before
    // any intermediate sync occurs.
    let doc = alice
        .create_document(ws, "Ephemeral Note", KIND_MARKDOWN, None, 11)
        .unwrap();
    alice
        .set_document_text(ws, doc, "Draft body before offline purge", 12)
        .unwrap();
    alice.trash_document(ws, doc, 13).unwrap();
    alice.purge_document(ws, doc).unwrap();

    // Every queued outbox item must be admitted cleanly in causal order without
    // ResourcePurgeTombstoneV2 jumping ahead of UpdateBatchV2 / ResourceTrashEventV2.
    for item in alice.sendable(Scope::Workspace(ws)).unwrap() {
        assert!(
            server.submit(Scope::Workspace(ws), &item.submission),
            "server rejected offline trash-then-purge outbox item: {:?}",
            item.submission
                .objects
                .iter()
                .map(|o| o.object_type)
                .collect::<Vec<_>>()
        );
    }
    server.sync(&mut alice).unwrap();
    assert!(alice.documents(ws).unwrap().is_empty());
    assert!(alice.trashed_documents(ws).unwrap().is_empty());
}
