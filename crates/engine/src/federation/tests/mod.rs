use super::*;
use crate::Engine;
use crate::store::{DatabaseKey, Store};

#[test]
fn invite_target_disambiguates_handles_emails_and_protocol_ids() {
    assert!(matches!(
        InviteTarget::parse("@alice:refmd.io"),
        Some(InviteTarget::FederatedHandle(h)) if h.localpart == "alice" && h.server_name == "refmd.io"
    ));
    assert!(matches!(
        InviteTarget::parse("alice@example.com"),
        Some(InviteTarget::Email(e)) if e == "alice@example.com"
    ));
    // Protocol ID `@<22-char-base64url>` without `:` is NOT a federated handle.
    assert!(InviteTarget::parse("@AAAAAAAAAAAAAAAAAAAAAA").is_none());
    assert!(InviteTarget::parse("not-an-email").is_none());
    assert!(InviteTarget::parse("a@b@c").is_none());
    assert!(InviteTarget::parse("alice@").is_none());
    assert!(InviteTarget::parse("@").is_none());
}

#[test]
fn v2_key_quarantine_and_eclipse_warnings_round_trip() {
    let store = Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap();
    let mut engine = Engine::open(store).unwrap();
    let ws = Id::random().unwrap();
    let res = Id::random().unwrap();
    let wk_id = Hash([0x11; 48]);
    let rk_id = Hash([0x22; 48]);
    let key = [0xaa; 32];

    engine.store_workspace_key(ws, wk_id, &key).unwrap();
    assert_eq!(*engine.load_workspace_key(ws, wk_id).unwrap().unwrap(), key);
    engine.mark_workspace_key_poisoned(ws, wk_id).unwrap();
    assert!(engine.load_workspace_key(ws, wk_id).unwrap().is_none());
    // Poisoning before storing must block subsequent insertion.
    let wk_id_pre = Hash([0x33; 48]);
    engine.mark_workspace_key_poisoned(ws, wk_id_pre).unwrap();
    engine.store_workspace_key(ws, wk_id_pre, &key).unwrap();
    assert!(engine.load_workspace_key(ws, wk_id_pre).unwrap().is_none());

    engine.store_resource_key(ws, res, rk_id, &key).unwrap();
    assert_eq!(
        *engine.load_resource_key(ws, res, rk_id).unwrap().unwrap(),
        key
    );
    engine.mark_resource_key_poisoned(ws, res, rk_id).unwrap();
    assert!(engine.load_resource_key(ws, res, rk_id).unwrap().is_none());

    engine
        .record_eclipse_warning(
            ws,
            "stale_branch",
            "Peer editing with pre-revocation key",
            1234,
        )
        .unwrap();
    let warnings = engine.eclipse_warnings(ws).unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].warning_kind, "stale_branch");
    engine.clear_eclipse_warning(ws, "stale_branch").unwrap();
    assert!(engine.eclipse_warnings(ws).unwrap().is_empty());
}

#[test]
fn v2_trash_restore_and_purge_emit_and_propagate_persistent_events() {
    use crate::document::KIND_MARKDOWN;
    use crate::testing::LocalServer;

    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let mut bob =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();

    let _ = alice.create_account(1).unwrap();
    let _ = bob.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let bob_acct = bob.account().unwrap().unwrap();
    for rec in server.account_records(bob_acct) {
        alice.add_account_record(bob_acct, &rec).unwrap();
    }
    let alice_acct = alice.account().unwrap().unwrap();
    for rec in server.account_records(alice_acct) {
        bob.add_account_record(alice_acct, &rec).unwrap();
    }

    let ws = alice.create_workspace("Fed Trash", 2).unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .add_member_by_address(ws, bob_acct, "bob@example.com", Id::OWNER_ROLE, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let doc = alice
        .create_document(ws, KIND_MARKDOWN, "Notes", None, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert!(
        bob.all_documents(ws)
            .unwrap()
            .iter()
            .any(|d| d.resource == doc)
    );

    // Trash emits a persistent ResourceTrashEvent(Trash) that syncs to Bob.
    alice.trash_document(ws, doc, 5).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert!(
        !bob.workspace(&ws)
            .unwrap()
            .trash_event_heads(&doc)
            .is_empty()
    );
    assert!(
        bob.trashed_documents(ws)
            .unwrap()
            .iter()
            .any(|d| d.resource == doc)
    );

    // Restore chains onto the Trash event's causal head.
    let trash_heads = alice.workspace(&ws).unwrap().trash_event_heads(&doc);
    alice.restore_document(ws, doc, 6).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    let restore_heads = bob.workspace(&ws).unwrap().trash_event_heads(&doc);
    assert_ne!(restore_heads, trash_heads);
    assert!(bob.trashed_documents(ws).unwrap().is_empty());

    // Trash again and purge: ResourcePurgeTombstone propagates to Bob and
    // immediately forgets the purged document locally.
    alice.trash_document(ws, doc, 7).unwrap();
    server.sync(&mut alice).unwrap();
    alice.purge_document(ws, doc).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    assert!(bob.workspace(&ws).unwrap().is_resource_purged(&doc));
    assert!(
        !bob.all_documents(ws)
            .unwrap()
            .iter()
            .any(|d| d.resource == doc),
        "Bob must forget the document upon ingesting ResourcePurgeTombstone"
    );
}

#[test]
fn v2_stale_branch_change_records_and_clears_eclipse_warning() {
    use crate::document::KIND_MARKDOWN;
    use crate::members::Intent;
    use crate::testing::LocalServer;

    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let mut bob =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let mut carol =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();

    let _ = alice.create_account(1).unwrap();
    let _ = bob.create_account(1).unwrap();
    let _ = carol.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut carol).unwrap();

    let alice_acct = alice.account().unwrap().unwrap();
    let bob_acct = bob.account().unwrap().unwrap();
    let carol_acct = carol.account().unwrap().unwrap();
    for acct in [alice_acct, bob_acct, carol_acct] {
        for rec in server.account_records(acct) {
            alice.add_account_record(acct, &rec).unwrap();
            bob.add_account_record(acct, &rec).unwrap();
            carol.add_account_record(acct, &rec).unwrap();
        }
    }

    let ws = alice.create_workspace("Eclipse Test", 2).unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .add_member_by_address(ws, bob_acct, "bob@example.com", Id::OWNER_ROLE, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .add_member_by_address(ws, carol_acct, "carol@example.com", Id::OWNER_ROLE, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(ws, KIND_MARKDOWN, "Doc", None, 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut carol).unwrap();

    // Carol edits offline BEFORE learning Bob was removed (stale branch).
    carol
        .edit_document(ws, doc, 6, |d| {
            d.replace_body("offline edit")?;
            Ok(())
        })
        .unwrap();

    // Alice removes Bob (and auto-rotates keys) and syncs with the server.
    alice
        .change_members(ws, Intent::RemoveMember { account: bob_acct }, 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.eclipse_warnings(ws).unwrap().is_empty());

    // Now Carol reconnects and submits her stale-branch UpdateBatchV2; Alice ingests it.
    server.sync(&mut carol).unwrap();
    server.sync(&mut alice).unwrap();

    let warnings = alice.eclipse_warnings(ws).unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].warning_kind, STALE_BRANCH_WARNING);
    assert_eq!(alice.all_eclipse_warnings().unwrap().len(), 1);

    // Once a new DAG entry converges on the single head (and keys are clean),
    // the stale-branch warning clears automatically.
    let mut settings = alice.workspace_settings(ws).unwrap();
    settings.name = "Eclipse Converged".to_owned();
    alice.change_workspace_settings(ws, &settings, 10).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.eclipse_warnings(ws).unwrap().is_empty());
}
