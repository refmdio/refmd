use super::*;
use crate::document::KIND_MARKDOWN;
use crate::members::Intent;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;

fn fresh_engine() -> Engine {
    let key = DatabaseKey::generate().unwrap();
    Engine::open(Store::open_in_memory(&key).unwrap()).unwrap()
}

fn sync_account(server: &mut LocalServer, engine: &mut Engine, other: &mut Engine) {
    let account = other.account().unwrap().unwrap();
    for record in server.account_records(account) {
        engine.add_account_record(account, &record).unwrap();
    }
}

#[test]
fn server_info_parses_dag_v2_capability_and_client_advertises_it() {
    assert!(crate::channel_wire::CLIENT_CAPABILITIES.contains(&"dag_v2"));
    let read_only = serde_json::json!({
        "capabilities": ["dag_v2_read"],
        "federation_enabled": false,
        "server_name": "app.refmd.io"
    });
    let info = crate::channel_wire::parse_server_info(&read_only);
    assert!(!info.dag_v2);
    assert!(!info.federation_enabled);
    assert_eq!(info.server_name.as_deref(), Some("app.refmd.io"));

    let writable = serde_json::json!({
        "capabilities": ["dag_v2", "dag_v2_read"],
        "federation_enabled": true,
        "server_name": "app.refmd.io"
    });
    let info = crate::channel_wire::parse_server_info(&writable);
    assert!(info.dag_v2);
    assert!(info.federation_enabled);
}

#[test]
fn native_v2_workspace_lifecycle_collaboration_presence_and_removal() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();

    alice.create_account(1).unwrap();
    bob.create_account(1).unwrap();
    alice.set_server_dag_v2(true).unwrap();
    bob.set_server_dag_v2(true).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    sync_account(&mut server, &mut alice, &mut bob);
    sync_account(&mut server, &mut bob, &mut alice);

    let workspace = alice.create_workspace("Notes V2", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let view = alice.workspace(&workspace).unwrap();
    assert!(
        view.is_v2(),
        "workspace created with server_dag_v2 must be v2"
    );
    assert_eq!(alice.workspace_name(workspace).as_deref(), Some("Notes V2"));

    let roles = alice.roles(workspace).unwrap();
    let editor = roles
        .iter()
        .find(|(_, name, _)| name == "Editor")
        .expect("default Editor role")
        .0;

    let doc = alice
        .create_document(workspace, "Spec", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "Hello v2 DAG", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Add Bob and verify full v2 collaboration + presence v2.
    let bob_id = bob.account().unwrap().unwrap();
    let bob_log = alice.account_log(&bob_id).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 5).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    assert!(bob.workspace(&workspace).unwrap().is_v2());
    assert_eq!(bob.workspace_name(workspace).as_deref(), Some("Notes V2"));
    assert_eq!(bob.document_text(workspace, doc).unwrap(), "Hello v2 DAG");

    // Presence v2 round-trip.
    let mut gens = crate::presence::Generations::default();
    let frame = alice
        .seal_presence(workspace, doc, 0, 5, 100, &mut gens)
        .unwrap();
    let peer = bob.open_presence(workspace, doc, &frame).unwrap();
    assert_eq!(peer.anchor, 0);
    assert_eq!(peer.head, 5);

    // Bob edits, Alice receives.
    bob.set_document_text(workspace, doc, "Hello v2 DAG from Bob", 6)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(workspace, doc).unwrap(),
        "Hello v2 DAG from Bob"
    );

    // Alice removes Bob; keys rotate and Bob forgets the workspace.
    alice
        .change_members(workspace, Intent::RemoveMember { account: bob_id }, 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .set_document_text(workspace, doc, "Post-removal secret", 8)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let changes = server.sync(&mut bob).unwrap();
    assert!(changes.removed.contains(&workspace));
    assert!(bob.workspace(&workspace).is_none());
}

#[test]
fn v1_workspace_upgrades_automatically_on_first_write_and_new_member_recovers_history() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();

    alice.create_account(1).unwrap();
    bob.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    sync_account(&mut server, &mut alice, &mut bob);
    sync_account(&mut server, &mut bob, &mut alice);

    // Start in legacy v1 mode (server_dag_v2 = false).
    assert!(!alice.server_dag_v2());
    let workspace = alice.create_workspace("Legacy WS", 2).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!alice.workspace(&workspace).unwrap().is_v2());

    let doc = alice
        .create_document(workspace, "Legacy Doc", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "v1 content", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!alice.workspace(&workspace).unwrap().is_v2());

    // Server enables dag_v2 writes: Alice's next edit automatically triggers
    // one-way ReplaceWorkspaceKeyV2(ProtocolUpgrade) + lazy ResourceKeysV2!
    alice.set_server_dag_v2(true).unwrap();
    bob.set_server_dag_v2(true).unwrap();

    alice
        .set_document_text(workspace, doc, "v1 content -> upgraded to v2", 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(
        alice.workspace(&workspace).unwrap().is_v2(),
        "first write after server advertises dag_v2 must upgrade workspace"
    );
    assert_eq!(
        alice.workspace_name(workspace).as_deref(),
        Some("Legacy WS")
    );

    // Add Bob AFTER upgrade: Bob receives ONLY the v2 workspace key delivery
    // and must recover the legacy v1 workspace & resource keys via ChainedKey!
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let bob_id = bob.account().unwrap().unwrap();
    let bob_log = alice.account_log(&bob_id).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 6).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    assert!(bob.workspace(&workspace).unwrap().is_v2());
    assert_eq!(bob.workspace_name(workspace).as_deref(), Some("Legacy WS"));
    assert_eq!(
        bob.document_text(workspace, doc).unwrap(),
        "v1 content -> upgraded to v2"
    );

    // Bob can now create a new v2 document and Alice reads it.
    let doc2 = bob
        .create_document(workspace, "Post-Upgrade Doc", KIND_MARKDOWN, None, 7)
        .unwrap();
    bob.set_document_text(workspace, doc2, "Native v2 note", 8)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(workspace, doc2).unwrap(),
        "Native v2 note"
    );
}

#[test]
fn high_availability_key_delivery_supplies_key_after_accept_invite() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();

    alice.create_account(1).unwrap();
    bob.create_account(1).unwrap();
    alice.set_server_dag_v2(true).unwrap();
    bob.set_server_dag_v2(true).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    sync_account(&mut server, &mut alice, &mut bob);
    sync_account(&mut server, &mut bob, &mut alice);

    let workspace = alice.create_workspace("Federated Team", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let bob_id = bob.account().unwrap().unwrap();
    let bob_log = alice.account_log(&bob_id).unwrap().clone();

    // Stage 1: Alice signs off-DAG FederatedInvite.
    let auth_ref = alice.workspace(&workspace).unwrap().dag().current_heads();
    let invite = alice
        .create_federated_invite(
            workspace,
            bob_id,
            &bob_log,
            None,
            editor,
            "Federated Team",
            auth_ref.clone(),
            1_000_000,
            3,
        )
        .unwrap();
    // Stage 2: Bob accepts the invite (no WorkspaceKeyDeliveryV2 yet!).
    let accept_entry = bob
        .accept_federated_invite_entry(&invite, auth_ref.heads.clone(), auth_ref.heads, 4)
        .unwrap();
    let accept_sub = Submission {
        objects: vec![AnyObject::AuthorizationEntryV2(accept_entry).to_object()],
    };
    assert!(server.submit(Scope::Workspace(workspace), &accept_sub));

    // Alice syncs, learns Bob joined via AcceptInvite, runs maintenance ->
    // high-availability deliver_missing_workspace_keys_v2 queues key delivery.
    server.sync(&mut alice).unwrap();
    alice.maintain_workspace(workspace, 5).unwrap();
    server.sync(&mut alice).unwrap();

    // Bob syncs and can now decrypt the workspace name.
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(
        bob.workspace_name(workspace).as_deref(),
        Some("Federated Team")
    );
}

#[test]
fn poisoned_chained_key_is_quarantined_and_multi_hop_chain_recovers_root_key() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();

    alice.create_account(1).unwrap();
    bob.create_account(1).unwrap();
    alice.set_server_dag_v2(true).unwrap();
    bob.set_server_dag_v2(true).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    sync_account(&mut server, &mut alice, &mut bob);
    sync_account(&mut server, &mut bob, &mut alice);

    let workspace = alice.create_workspace("Multi-Hop V2", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let wk0_id = *alice
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();

    // Two manual rotations: wk0 -> wk1 -> wk2.
    alice
        .change_members(
            workspace,
            Intent::ReplaceKeys {
                reason: refmd_protocol::authorization::KeyReplacementReason::Manual,
            },
            3,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .change_members(
            workspace,
            Intent::ReplaceKeys {
                reason: refmd_protocol::authorization::KeyReplacementReason::Manual,
            },
            4,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Now add Bob at wk2; Bob must transitively recover wk1 AND wk0 to decrypt
    // the workspace name (which was encrypted under wk0!).
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let bob_id = bob.account().unwrap().unwrap();
    let bob_log = alice.account_log(&bob_id).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 5).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    assert!(
        bob.load_workspace_key_v2(workspace, wk0_id)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        bob.workspace_name(workspace).as_deref(),
        Some("Multi-Hop V2")
    );

    // Now craft a ReplaceWorkspaceKeyV2 with a tampered ChainedKey (wrong parent key bytes)
    // and verify Bob quarantines the poisoned key instead of trusting it!
    let (device, cert, alice_id, alog) = alice.identity().unwrap();
    let alog_seq = alog.sequence();
    let view = alice.workspace(&workspace).unwrap().clone();
    let parents = view.dag().current_heads().heads;
    let wk2_id = *view
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    let bad_wk = random_key().unwrap();
    let bad_key_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace,
            auth_parents: parents.clone(),
            key_parents: vec![wk2_id],
            author_certificate: cert,
        },
        &bad_wk,
    );
    // Encrypt garbage [0xAA; 32] instead of real wk2!
    let poisoned_chain = chain_workspace_key_v2(
        &bad_wk,
        &WorkspaceKeyChainContextV2 {
            workspace,
            new_key_id: bad_key_id,
            parent_key_id: wk2_id,
        },
        &[0xAA; 32],
        &cert,
        99,
    )
    .unwrap();
    let bad_entry: AuthorizationEntryV2 = signed(
        &device.signing,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace,
            parents: parents.clone(),
            auth_parents: parents,
            created: 10,
            author_account: alice_id,
            author_certificate: cert,
            author_account_sequence: alog_seq,
            operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                reason: KeyReplacementReasonV2::Manual,
                key_id: bad_key_id,
                key_parents: vec![wk2_id],
                covered_accounts: Vec::new(),
                previous_keys: vec![poisoned_chain],
            }),
        },
    )
    .unwrap();
    let bad_h = authorization_entry_hash_v2(&bad_entry);
    let bob_enc = bob_log.usable_encryption_key().unwrap();
    let bad_delivery = deliver_workspace_key_v2(
        WorkspaceKeyContextV2 {
            workspace,
            workspace_key_id: bad_key_id,
            recipient_account: bob_id,
            encryption_generation: bob_enc.generation,
        },
        &bad_wk,
        &bob_enc.key,
        SignerV2 {
            certificate: cert,
            account_sequence: alog_seq,
            authorization: AuthorizationRefV2 { heads: vec![bad_h] },
        },
        &device.signing,
    )
    .unwrap();
    assert!(server.submit(
        Scope::Workspace(workspace),
        &Submission {
            objects: vec![
                AnyObject::AuthorizationEntryV2(bad_entry).to_object(),
                AnyObject::WorkspaceKeyDeliveryV2(bad_delivery).to_object(),
            ],
        },
    ));
    server.sync(&mut bob).unwrap();
    // Poisoned key MUST be quarantined (load_workspace_key_v2 returns None)!
    assert!(
        bob.load_workspace_key_v2(workspace, bad_key_id)
            .unwrap()
            .is_none(),
        "poisoned workspace key must be quarantined and never returned as usable"
    );

    // 2-hop transitive quarantine test: craft wk_child validly chaining to
    // poisoned `bad_key_id`, deliver ONLY `wk_child` to a fresh member (Carol)
    // who hasn't seen `bad_delivery`, and verify Carol quarantines BOTH!
    let mut carol = fresh_engine();
    carol.create_account(1).unwrap();
    carol.set_server_dag_v2(true).unwrap();
    server.sync(&mut carol).unwrap();
    sync_account(&mut server, &mut alice, &mut carol);
    sync_account(&mut server, &mut carol, &mut alice);
    let carol_id = carol.account().unwrap().unwrap();
    let carol_log = alice.account_log(&carol_id).unwrap().clone();
    let carol_enc = carol_log.usable_encryption_key().unwrap();

    let child_wk = random_key().unwrap();
    let child_key_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace,
            auth_parents: vec![bad_h],
            key_parents: vec![bad_key_id],
            author_certificate: cert,
        },
        &child_wk,
    );
    let valid_chain_to_bad = chain_workspace_key_v2(
        &child_wk,
        &WorkspaceKeyChainContextV2 {
            workspace,
            new_key_id: child_key_id,
            parent_key_id: bad_key_id,
        },
        &bad_wk,
        &cert,
        100,
    )
    .unwrap();
    let add_carol: AuthorizationEntryV2 = signed(
        &device.signing,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace,
            parents: vec![bad_h],
            auth_parents: vec![bad_h],
            created: 11,
            author_account: alice_id,
            author_certificate: cert,
            author_account_sequence: alog_seq,
            operation: OperationV2::AddMember(refmd_protocol::federation::AddMemberV2 {
                account: carol_id,
                identity_fingerprint: carol_log.fingerprint(),
                role: editor,
                home_server: None,
                address: None,
            }),
        },
    )
    .unwrap();
    let add_carol_h = authorization_entry_hash_v2(&add_carol);
    let child_entry: AuthorizationEntryV2 = signed(
        &device.signing,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace,
            parents: vec![add_carol_h],
            auth_parents: vec![bad_h],
            created: 12,
            author_account: alice_id,
            author_certificate: cert,
            author_account_sequence: alog_seq,
            operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                reason: KeyReplacementReasonV2::Manual,
                key_id: child_key_id,
                key_parents: vec![bad_key_id],
                covered_accounts: Vec::new(),
                previous_keys: vec![valid_chain_to_bad],
            }),
        },
    )
    .unwrap();
    let child_h = authorization_entry_hash_v2(&child_entry);
    let child_delivery = deliver_workspace_key_v2(
        WorkspaceKeyContextV2 {
            workspace,
            workspace_key_id: child_key_id,
            recipient_account: carol_id,
            encryption_generation: carol_enc.generation,
        },
        &child_wk,
        &carol_enc.key,
        SignerV2 {
            certificate: cert,
            account_sequence: alog_seq,
            authorization: AuthorizationRefV2 {
                heads: vec![child_h],
            },
        },
        &device.signing,
    )
    .unwrap();
    assert!(server.submit(
        Scope::Workspace(workspace),
        &Submission {
            objects: vec![
                AnyObject::AuthorizationEntryV2(add_carol).to_object(),
                AnyObject::AuthorizationEntryV2(child_entry).to_object(),
                AnyObject::WorkspaceKeyDeliveryV2(child_delivery).to_object(),
            ],
        },
    ));
    server.sync(&mut carol).unwrap();
    assert!(
        carol
            .load_workspace_key_v2(workspace, child_key_id)
            .unwrap()
            .is_none(),
        "2-hop descendant of poisoned key must be quarantined"
    );
    assert!(
        carol
            .load_workspace_key_v2(workspace, bad_key_id)
            .unwrap()
            .is_none(),
        "poisoned parent recovered via 2-hop chain must also be quarantined"
    );
}

#[test]
fn noop_edit_and_viewer_do_not_trigger_v1_to_v2_upgrade() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut viewer = fresh_engine();

    alice.create_account(1).unwrap();
    viewer.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut viewer).unwrap();
    sync_account(&mut server, &mut alice, &mut viewer);
    sync_account(&mut server, &mut viewer, &mut alice);

    let workspace = alice.create_workspace("Noop Check", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let viewer_role = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Viewer")
        .unwrap()
        .0;
    let viewer_id = viewer.account().unwrap().unwrap();
    let viewer_log = alice.account_log(&viewer_id).unwrap().clone();
    alice
        .add_member(workspace, &viewer_log, viewer_role, 3)
        .unwrap();
    let doc = alice
        .create_document(workspace, "Doc", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice.set_document_text(workspace, doc, "same", 5).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut viewer).unwrap();
    server.sync(&mut viewer).unwrap();

    alice.set_server_dag_v2(true).unwrap();
    viewer.set_server_dag_v2(true).unwrap();

    // No-op edit by owner must NOT trigger ProtocolUpgrade!
    alice.set_document_text(workspace, doc, "same", 6).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!alice.workspace(&workspace).unwrap().is_v2());

    // Viewer attempting upgrade must NOT trigger ProtocolUpgrade!
    assert!(viewer.ensure_workspace_v2(workspace, 7).unwrap().is_none());
    server.sync(&mut viewer).unwrap();
    assert!(!viewer.workspace(&workspace).unwrap().is_v2());
}

#[test]
fn v2_workspace_signs_and_verifies_server_requests_and_invitations() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    alice.set_server_dag_v2(true).unwrap();
    let alice_account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();

    let workspace = alice.create_workspace("Signed Ops", 2).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.workspace(&workspace).unwrap().is_v2());

    let doc = alice
        .create_document(workspace, "Note", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let now = 10_000;
    let trash_req = alice
        .sign_server_request(
            workspace,
            doc,
            refmd_protocol::sync::ServerOperation::Trash,
            None,
            now,
        )
        .unwrap();
    let accepted_account = alice
        .workspace(&workspace)
        .unwrap()
        .accept_server_request(&trash_req, now)
        .unwrap();
    assert_eq!(accepted_account, alice_account);

    let pub_hash = refmd_protocol::wire::Hash([0xAB; 48]);
    let publish_req = alice
        .sign_server_request(
            workspace,
            doc,
            refmd_protocol::sync::ServerOperation::Publish,
            Some(pub_hash),
            now,
        )
        .unwrap();
    assert_eq!(
        alice
            .workspace(&workspace)
            .unwrap()
            .accept_server_request(&publish_req, now)
            .unwrap(),
        alice_account
    );

    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let invite = alice
        .sign_invitation(workspace, "Bob@Example.com", editor, now)
        .unwrap();
    let grant = alice
        .workspace(&workspace)
        .unwrap()
        .accept_invitation(&invite, "bob@example.com", now)
        .unwrap();
    assert_eq!(grant.inviter, alice_account);
    assert_eq!(grant.role, editor);

    // Also verify an upgraded v1 -> v2 workspace across ProtocolUpgrade.
    alice.set_server_dag_v2(false).unwrap();
    let legacy_ws = alice.create_workspace("Upgraded Ops", 20).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!alice.workspace(&legacy_ws).unwrap().is_v2());
    let legacy_doc = alice
        .create_document(legacy_ws, "Before Upgrade", KIND_MARKDOWN, None, 21)
        .unwrap();
    server.sync(&mut alice).unwrap();

    alice.set_server_dag_v2(true).unwrap();
    alice
        .set_document_text(legacy_ws, legacy_doc, "after upgrade", 22)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.workspace(&legacy_ws).unwrap().is_v2());

    let upgraded_trash = alice
        .sign_server_request(
            legacy_ws,
            legacy_doc,
            refmd_protocol::sync::ServerOperation::Trash,
            None,
            now,
        )
        .unwrap();
    assert_eq!(
        alice
            .workspace(&legacy_ws)
            .unwrap()
            .accept_server_request(&upgraded_trash, now)
            .unwrap(),
        alice_account
    );
    let upgraded_editor = alice
        .roles(legacy_ws)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let upgraded_invite = alice
        .sign_invitation(legacy_ws, "carol@example.com", upgraded_editor, now)
        .unwrap();
    let upgraded_grant = alice
        .workspace(&legacy_ws)
        .unwrap()
        .accept_invitation(&upgraded_invite, "carol@example.com", now)
        .unwrap();
    assert_eq!(upgraded_grant.inviter, alice_account);
    assert_eq!(upgraded_grant.role, upgraded_editor);
}

fn join_guest(
    server: &mut LocalServer,
    member: &Engine,
    workspace: Id,
    link: Id,
) -> crate::guest::GuestEngine {
    use refmd_protocol::keys::{GuestCertificate, ShareLinkUrl};
    let url = member
        .share_link_url(workspace, link, "refmd.example")
        .unwrap()
        .unwrap();
    let parsed = ShareLinkUrl::parse(&url).unwrap();
    let secret = crate::guest::LinkSecret::new(parsed.workspace, parsed.link, *parsed.secret);
    let state = member.workspace(&workspace).unwrap().current_state();
    let shared = &state.links[&link];
    let guest = crate::guest::GuestEngine::create(
        Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap(),
        &secret,
        shared.level,
        shared.expires,
    )
    .unwrap();
    let certificate: GuestCertificate = decode(&guest.certificate_bytes()).unwrap();
    assert!(server.submit(
        Scope::Workspace(workspace),
        &Submission {
            objects: vec![AnyObject::GuestCertificate(certificate).to_object()],
        },
    ));
    guest
}

fn catch_up_guest(server: &LocalServer, guest: &mut crate::guest::GuestEngine) {
    let batch = server.guest_batch(
        guest.workspace(),
        guest.link(),
        guest.certificate_hash(),
        guest.cursor().unwrap(),
    );
    guest.ingest(&batch).unwrap();
    for _ in 0..4 {
        let mut accounts = guest.missing_accounts().unwrap();
        accounts.extend(
            guest
                .principal_record_counts()
                .into_iter()
                .map(|(id, _)| id),
        );
        for account in accounts {
            for record in server.account_records(account) {
                guest.add_account_record(&record).unwrap();
            }
        }
        guest.retry_pending().unwrap();
    }
}

fn flush_guest(server: &mut LocalServer, guest: &crate::guest::GuestEngine) {
    let scope = Scope::Workspace(guest.workspace());
    for item in outbox::pending(guest.store().connection(), scope).unwrap() {
        assert!(server.submit(scope, &item.submission), "the server refused");
        outbox::remove(guest.store().connection(), item.id).unwrap();
    }
}

#[test]
fn native_v2_attachments_comments_notifications_names_audit_links_and_guests() {
    use crate::document::KIND_FOLDER;
    use crate::links::LinkOptions;
    use refmd_protocol::authorization::ShareLevel;

    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();
    let alice_id = alice.create_account(1).unwrap().account;
    let bob_id = bob.create_account(1).unwrap().account;
    alice.set_server_dag_v2(true).unwrap();
    bob.set_server_dag_v2(true).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let workspace = alice.create_workspace("V2 Full", 2).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.workspace(&workspace).unwrap().is_v2());

    // Member addition with attested email + MemberProfileV2 display names.
    for rec in server.account_records(bob_id) {
        alice.add_account_record(bob_id, &rec).unwrap();
    }
    alice
        .remember_member_email(bob_id, "bob@example.com")
        .unwrap();
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    alice
        .change_members(
            workspace,
            crate::members::Intent::AddMember {
                account: bob_id,
                role: editor,
            },
            3,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    // Verify missing_accounts picks up AuthorizationEntryV2 author.
    assert_eq!(
        alice.attested_address(bob_id).map(|a| a.address),
        Some("bob@example.com".to_owned())
    );

    bob.set_display_name("Bob Builder", 4).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.person_name(bob_id).as_deref(), Some("Bob Builder"));

    // Audit key setup on native v2.
    assert!(alice.maintain_audit(workspace, 5).unwrap());
    server.sync(&mut alice).unwrap();

    // Create folder & document inside v2 workspace.
    let folder = alice
        .create_document(workspace, "Shared", KIND_FOLDER, None, 6)
        .unwrap();
    let doc = alice
        .create_document(workspace, "Spec", KIND_MARKDOWN, Some(folder), 7)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "Hello v2", 8)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.document_text(workspace, doc).unwrap(), "Hello v2");

    // Attachments (v2): Alice uploads, Bob downloads & decrypts.
    let payload = b"encrypted attachment bytes for v2";
    let attachment = alice.add_attachment(workspace, doc, payload, 9).unwrap();
    let pending = alice.pending_chunks().unwrap();
    assert_eq!(pending.len(), 1);
    let chunk_bytes = pending[0].bytes.clone();
    alice.chunk_uploaded(workspace, attachment, 0, 10).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.missing_chunks(workspace, attachment).unwrap(), vec![0]);
    bob.store_downloaded_chunk(workspace, attachment, 0, &chunk_bytes, 11)
        .unwrap();
    assert_eq!(
        bob.attachment_data(workspace, attachment)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(payload.as_slice())
    );

    // Comments & Notifications (v2): Alice mentions Bob, Bob replies, Alice resolves.
    let c1 = alice
        .post_comment(
            workspace,
            doc,
            None,
            Some(0..5),
            "Hey @bob@example.com look",
            12,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    let bob_threads = bob.comments(workspace, doc).unwrap();
    assert_eq!(bob_threads.len(), 1);
    assert_eq!(bob_threads[0].comments[0].text, "Hey @bob@example.com look");
    let bob_notifs = bob.notifications().unwrap();
    assert!(
        bob_notifs
            .iter()
            .any(|n| n.account == Some(alice_id) && n.comment == Some(c1))
    );

    let c2 = bob
        .post_comment(workspace, doc, Some(c1), None, "Looks great!", 13)
        .unwrap();
    bob.edit_comment(workspace, doc, c2, "Looks awesome!", 14)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    alice.resolve_thread(workspace, doc, c1, true, 15).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    let threads = alice.comments(workspace, doc).unwrap();
    assert!(threads[0].resolved);
    assert_eq!(threads[0].comments.len(), 2);
    assert_eq!(threads[0].comments[1].text, "Looks awesome!");

    // Audit log (v2): contains AuthorizationEntryV2 + encrypted AuditEntryV2 items.
    let audit = alice.audit_log(workspace).unwrap();
    assert!(
            audit
                .items
                .iter()
                .any(|item| matches!(item.action, crate::audit::AuditAction::Resource(ref op) if *op == refmd_protocol::content::AuditOperation::Create))
        );
    assert!(
            audit
                .items
                .iter()
                .any(|item| matches!(item.action, crate::audit::AuditAction::AddedMember { account, .. } if account == bob_id))
        );

    // Share link & Guest Engine (v2): create link with invitee name, join guest,
    // read, edit, comment, attach, set display name, exchange presence, wrap new doc, revoke!
    let link = alice
        .create_share_link_with(
            workspace,
            folder,
            ShareLevel::Edit,
            LinkOptions {
                invitee_name: Some("Guest Ada".to_owned()),
                ..LinkOptions::default()
            },
            16,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    let links = alice.share_links(workspace).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].invitee_name.as_deref(), Some("Guest Ada"));

    let mut guest = join_guest(&mut server, &alice, workspace, link);
    catch_up_guest(&server, &mut guest);
    assert!(guest.anchored());
    assert_eq!(guest.shared_resource(), Some(folder));
    assert_eq!(guest.document_text(doc).unwrap(), "Hello v2");

    // Guest edits doc, sets display name, posts comment, adds attachment.
    assert!(
        guest
            .set_document_text(doc, "Hello v2 from Ada", 17)
            .unwrap()
    );
    guest.set_display_name("Ada", 18).unwrap();
    let guest_comment = guest
        .post_comment(doc, Some(c1), None, "Guest reply", 19)
        .unwrap();
    let guest_att = guest.add_attachment(doc, b"guest bytes", 20).unwrap();
    let guest_chunks = guest.pending_chunks().unwrap();
    assert_eq!(guest_chunks.len(), 1);
    let guest_chunk_bytes = guest_chunks[0].bytes.clone();
    guest.chunk_uploaded(guest_att, 0, 21).unwrap();
    flush_guest(&mut server, &guest);
    server.sync(&mut alice).unwrap();
    catch_up_guest(&server, &mut guest);

    assert_eq!(
        alice.document_text(workspace, doc).unwrap(),
        "Hello v2 from Ada"
    );
    assert_eq!(
        alice
            .guest_name(workspace, &guest.certificate_hash())
            .as_deref(),
        Some("Ada")
    );
    assert_eq!(
        guest
            .guest_names()
            .unwrap()
            .get(&guest.certificate_hash())
            .map(String::as_str),
        Some("Ada")
    );
    let threads_after_guest = alice.comments(workspace, doc).unwrap();
    assert!(
        threads_after_guest[0]
            .comments
            .iter()
            .any(|c| c.comment == guest_comment && c.text == "Guest reply")
    );
    alice
        .store_downloaded_chunk(workspace, guest_att, 0, &guest_chunk_bytes, 22)
        .unwrap();
    assert_eq!(
        alice
            .attachment_data(workspace, guest_att)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"guest bytes".as_slice())
    );

    // Presence v2 between member and guest.
    let mut alice_gen = crate::presence::Generations::default();
    let sealed_a = alice
        .seal_presence(workspace, doc, 0, 5, 23, &mut alice_gen)
        .unwrap();
    let peer_from_a = guest.open_presence(doc, &sealed_a).unwrap();
    assert_eq!((peer_from_a.anchor, peer_from_a.head), (0, 5));
    let mut guest_gen = crate::presence::Generations::default();
    let sealed_g = guest.seal_presence(doc, 6, 6, 24, &mut guest_gen).unwrap();
    let peer_from_g = alice.open_presence(workspace, doc, &sealed_g).unwrap();
    assert_eq!(
        peer_from_g.sender,
        crate::presence::Sender::Guest {
            name: Some("Ada".to_owned())
        }
    );

    // New document created in shared folder wraps automatically for covering link.
    let notes = alice
        .create_document(workspace, "Notes", KIND_MARKDOWN, Some(folder), 25)
        .unwrap();
    alice
        .set_document_text(workspace, notes, "More v2", 26)
        .unwrap();
    server.sync(&mut alice).unwrap();
    catch_up_guest(&server, &mut guest);
    assert_eq!(guest.document_text(notes).unwrap(), "More v2");

    // Document created by Bob in shared folder gets wrapped by Alice via wrap_uncovered.
    let bob_doc = bob
        .create_document(workspace, "BobDoc", KIND_MARKDOWN, Some(folder), 27)
        .unwrap();
    bob.set_document_text(workspace, bob_doc, "From Bob", 28)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.wrap_uncovered(workspace, 29).unwrap());
    server.sync(&mut alice).unwrap();
    catch_up_guest(&server, &mut guest);
    assert_eq!(guest.document_text(bob_doc).unwrap(), "From Bob");

    // Revoking share link rotates v2 resource keys and blocks guest edits.
    alice.revoke_share_link(workspace, link, 30).unwrap();
    server.sync(&mut alice).unwrap();
    catch_up_guest(&server, &mut guest);
    assert!(guest.revoked());
    assert!(guest.set_document_text(doc, "Late edit", 31).is_err());
}

#[test]
fn upgraded_v1_to_v2_preserves_attachments_comments_names_audit_and_links() {
    use refmd_protocol::authorization::ShareLevel;

    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    alice.create_account(1).unwrap();
    alice.set_server_dag_v2(false).unwrap();
    server.sync(&mut alice).unwrap();

    let workspace = alice.create_workspace("Upgraded Full", 2).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!alice.workspace(&workspace).unwrap().is_v2());

    let doc = alice
        .create_document(workspace, "LegacyDoc", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "v1 text", 4)
        .unwrap();
    let att_v1 = alice.add_attachment(workspace, doc, b"v1 file", 5).unwrap();
    let v1_chunk = alice.pending_chunks().unwrap()[0].bytes.clone();
    alice.chunk_uploaded(workspace, att_v1, 0, 6).unwrap();
    let c_v1 = alice
        .post_comment(workspace, doc, None, Some(0..2), "v1 comment", 7)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Upgrade workspace from v1 -> v2 on write!
    alice.set_server_dag_v2(true).unwrap();
    alice
        .set_document_text(workspace, doc, "v1 text + v2 edit", 8)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.workspace(&workspace).unwrap().is_v2());

    // Add v2 attachment + v2 comment reply + share link on upgraded doc.
    let att_v2 = alice.add_attachment(workspace, doc, b"v2 file", 9).unwrap();
    alice.chunk_uploaded(workspace, att_v2, 0, 10).unwrap();
    alice
        .post_comment(workspace, doc, Some(c_v1), None, "v2 reply", 11)
        .unwrap();
    let link = alice
        .create_share_link(workspace, doc, ShareLevel::Edit, None, 12)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Both v1 and v2 attachments & comments remain readable!
    assert_eq!(
        alice
            .attachment_data(workspace, att_v1)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"v1 file".as_slice())
    );
    assert_eq!(
        alice
            .attachment_data(workspace, att_v2)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"v2 file".as_slice())
    );
    let threads = alice.comments(workspace, doc).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].comments.len(), 2);
    assert_eq!(threads[0].comments[0].text, "v1 comment");
    assert_eq!(threads[0].comments[1].text, "v2 reply");

    // Guest joining upgraded v1->v2 doc unchains v1 parent via ResourceKeyExcerptV2
    // and reads BOTH legacy v1 content/attachments/comments and new v2 content!
    let mut guest = join_guest(&mut server, &alice, workspace, link);
    catch_up_guest(&server, &mut guest);
    assert!(guest.anchored());
    assert_eq!(guest.document_text(doc).unwrap(), "v1 text + v2 edit");
    guest
        .store_downloaded_chunk(att_v1, 0, &v1_chunk, 13)
        .unwrap();
    assert_eq!(
        guest
            .attachment_data(att_v1)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"v1 file".as_slice())
    );
    let guest_threads = guest.comments(doc).unwrap();
    assert_eq!(guest_threads.len(), 1);
    assert_eq!(guest_threads[0].comments.len(), 2);
}

#[test]
fn restricted_device_receives_scoped_v2_keys_and_edits() {
    use crate::enrollment::{DeviceAccess, Enrolling};
    use refmd_protocol::account::ScopeEntry;
    use refmd_protocol::authorization::{Permission, Permissions};

    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let account = alice.create_account(1).unwrap().account;
    alice.set_server_dag_v2(true).unwrap();
    server.sync(&mut alice).unwrap();

    let ws = alice.create_workspace("Bot V2", 2).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.workspace(&ws).unwrap().is_v2());
    let doc = alice
        .create_document(ws, "BotDoc", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice.set_document_text(ws, doc, "Initial v2", 4).unwrap();
    server.sync(&mut alice).unwrap();

    let mut bot = fresh_engine();
    bot.prepare_device(account).unwrap();
    bot.set_server_dag_v2(true).unwrap();
    server.sync(&mut bot).unwrap();
    bot.request_enrollment("Automation", 100).unwrap();
    server.sync(&mut bot).unwrap();
    server.sync(&mut alice).unwrap();
    alice.answer_enrollment_requests(100).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bot).unwrap();
    let emoji = match bot.enrollment_progress(100).unwrap() {
        Enrolling::Compare { emoji } => emoji,
        other => panic!("expected Compare, got {other:?}"),
    };
    server.sync(&mut bot).unwrap();
    server.sync(&mut alice).unwrap();
    let request = alice
        .enrollment_prompts(100)
        .unwrap()
        .pop()
        .expect("prompt")
        .request;
    let scope = vec![ScopeEntry {
        workspace: ws,
        resource: None,
        permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
    }];
    alice
        .approve_enrollment(request, &emoji, DeviceAccess::Limited(scope), 101)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bot).unwrap();
    assert_eq!(bot.enrollment_progress(102).unwrap(), Enrolling::Enrolled);
    assert!(bot.is_restricted_device().unwrap());
    alice.deliver_scoped_keys(103).unwrap();
    server.sync(&mut alice).unwrap();

    server.sync(&mut bot).unwrap();
    let mut changes = crate::Changes::default();
    assert!(bot.receive_scoped_keys(&mut changes).unwrap());
    assert_eq!(bot.document_text(ws, doc).unwrap(), "Initial v2");

    bot.set_document_text(ws, doc, "Edited by bot v2", 10)
        .unwrap();
    server.sync(&mut bot).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.document_text(ws, doc).unwrap(), "Edited by bot v2");

    // Resource-scoped restricted device holds ONLY `resource_keys_v2` (no
    // workspace key) and can still read, edit, and attach files on `doc`.
    let mut doc_bot = fresh_engine();
    doc_bot.prepare_device(account).unwrap();
    doc_bot.set_server_dag_v2(true).unwrap();
    server.sync(&mut doc_bot).unwrap();
    doc_bot.request_enrollment("DocBot", 200).unwrap();
    server.sync(&mut doc_bot).unwrap();
    server.sync(&mut alice).unwrap();
    alice.answer_enrollment_requests(200).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut doc_bot).unwrap();
    let emoji2 = match doc_bot.enrollment_progress(200).unwrap() {
        Enrolling::Compare { emoji } => emoji,
        other => panic!("expected Compare, got {other:?}"),
    };
    server.sync(&mut doc_bot).unwrap();
    server.sync(&mut alice).unwrap();
    let req2 = alice
        .enrollment_prompts(200)
        .unwrap()
        .pop()
        .expect("prompt")
        .request;
    let doc_scope = vec![ScopeEntry {
        workspace: ws,
        resource: Some(doc),
        permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
    }];
    alice
        .approve_enrollment(req2, &emoji2, DeviceAccess::Limited(doc_scope), 201)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut doc_bot).unwrap();
    assert_eq!(
        doc_bot.enrollment_progress(202).unwrap(),
        Enrolling::Enrolled
    );
    alice.deliver_scoped_keys(203).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut doc_bot).unwrap();
    let mut changes2 = crate::Changes::default();
    assert!(doc_bot.receive_scoped_keys(&mut changes2).unwrap());
    assert!(doc_bot.active_workspace_key_v2(ws).unwrap().is_none());
    assert_eq!(doc_bot.document_text(ws, doc).unwrap(), "Edited by bot v2");

    doc_bot
        .set_document_text(ws, doc, "Edited by resource-scoped bot v2", 204)
        .unwrap();
    let att = doc_bot
        .add_attachment(ws, doc, b"scoped-bot-bytes", 205)
        .unwrap();
    let chunk = doc_bot.pending_chunks().unwrap()[0].bytes.clone();
    doc_bot.chunk_uploaded(ws, att, 0, 206).unwrap();
    server.sync(&mut doc_bot).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(ws, doc).unwrap(),
        "Edited by resource-scoped bot v2"
    );
    alice
        .store_downloaded_chunk(ws, att, 0, &chunk, 207)
        .unwrap();
    assert_eq!(
        alice
            .attachment_data(ws, att)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"scoped-bot-bytes".as_slice())
    );
}

#[test]
fn upgrade_workspace_if_ready_upgrades_on_sync_and_clears_concurrent_race() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();
    alice.create_account(1).unwrap();
    let bob_id = bob.create_account(1).unwrap().account;
    alice.set_server_dag_v2(false).unwrap();
    bob.set_server_dag_v2(false).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let ws = alice.create_workspace("Auto Upgrade", 2).unwrap();
    server.sync(&mut alice).unwrap();
    for rec in server.account_records(bob_id) {
        alice.add_account_record(bob_id, &rec).unwrap();
    }
    let editor = alice
        .roles(ws)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    alice
        .change_members(
            ws,
            Intent::AddMember {
                account: bob_id,
                role: editor,
            },
            3,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert!(!alice.workspace(&ws).unwrap().is_v2());
    assert!(!bob.workspace(&ws).unwrap().is_v2());

    // Server advertises dag_v2; both devices queue ProtocolUpgrade on sync.
    alice.set_server_dag_v2(true).unwrap();
    bob.set_server_dag_v2(true).unwrap();
    assert!(alice.upgrade_workspace_if_ready(ws, 4).unwrap());
    assert!(bob.upgrade_workspace_if_ready(ws, 4).unwrap());

    // Alice wins the race; Bob catches up and rebuild_stale silently drops
    // Bob's now-redundant ProtocolUpgrade submission.
    server.sync(&mut alice).unwrap();
    assert!(alice.workspace(&ws).unwrap().is_v2());
    assert!(!alice.upgrade_workspace_if_ready(ws, 5).unwrap());

    server.catch_up(&mut bob, Scope::Workspace(ws)).unwrap();
    assert!(bob.workspace(&ws).unwrap().is_v2());
    let rebuilt = bob.rebuild_stale(ws, 6).unwrap();
    assert_eq!(rebuilt, vec![crate::Rebuilt::AlreadyStored]);
    assert!(!bob.has_outbox(Scope::Workspace(ws)).unwrap());
    assert!(bob.active_workspace_key_v2(ws).unwrap().is_some());
}
