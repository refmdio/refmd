use crate::document::KIND_MARKDOWN;
use refmd_protocol::federation::{
    AuthorizationEntryContentV2, AuthorizationEntryV2, AuthorizationRefV2, KeyReplacementReasonV2,
    OperationV2, ReplaceWorkspaceKeyV2, SignerV2, WorkspaceKeyChainContextV2,
    WorkspaceKeyContextV2, WorkspaceKeyIdContext, authorization_entry_hash_v2,
    chain_workspace_key_v2, deliver_workspace_key_v2, workspace_key_id,
};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::signature as sig_label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id};

use crate::federation::*;
use crate::members::Intent;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error, Scope, outbox};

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
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    sync_account(&mut server, &mut alice, &mut bob);
    sync_account(&mut server, &mut bob, &mut alice);

    let workspace = alice.create_workspace("Notes V2", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let view = alice.workspace(&workspace).unwrap();
    assert!(
        view.is_v2() && !view.has_legacy_v1_entries(),
        "newly created workspace must be pure v2"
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
fn high_availability_key_delivery_supplies_key_after_accept_invite() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();

    alice.create_account(1).unwrap();
    bob.create_account(1).unwrap();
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
        .create_federated_invite(crate::federation::FederatedInviteParams {
            workspace,
            invitee_account: bob_id,
            invitee_log: &bob_log,
            invitee_home_server: None,
            role: editor,
            workspace_name_preview: "Federated Team",
            authorization: auth_ref.clone(),
            expires: 1_000_000,
            created: 3,
        })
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
    // high-availability deliver_missing_workspace_keys queues key delivery.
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

    assert!(bob.load_workspace_key(workspace, wk0_id).unwrap().is_some());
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
    // Poisoned key MUST be quarantined (load_workspace_key returns None)!
    assert!(
        bob.load_workspace_key(workspace, bad_key_id)
            .unwrap()
            .is_none(),
        "poisoned workspace key must be quarantined and never returned as usable"
    );

    // 2-hop transitive quarantine test: craft wk_child validly chaining to
    // poisoned `bad_key_id`, deliver ONLY `wk_child` to a fresh member (Carol)
    // who hasn't seen `bad_delivery`, and verify Carol quarantines BOTH!
    let mut carol = fresh_engine();
    carol.create_account(1).unwrap();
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
            .load_workspace_key(workspace, child_key_id)
            .unwrap()
            .is_none(),
        "2-hop descendant of poisoned key must be quarantined"
    );
    assert!(
        carol
            .load_workspace_key(workspace, bad_key_id)
            .unwrap()
            .is_none(),
        "poisoned parent recovered via 2-hop chain must also be quarantined"
    );
}

#[test]
fn v2_workspace_signs_and_verifies_server_requests_and_invitations() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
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
                .any(|item| matches!(item.action, crate::workspace::audit::AuditAction::Resource(ref op) if *op == refmd_protocol::content::AuditOperation::Create))
        );
    assert!(
            audit
                .items
                .iter()
                .any(|item| matches!(item.action, crate::workspace::audit::AuditAction::AddedMember { account, .. } if account == bob_id))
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
fn restricted_device_receives_scoped_v2_keys_and_edits() {
    use crate::enrollment::{DeviceAccess, Enrolling};
    use refmd_protocol::account::ScopeEntry;
    use refmd_protocol::authorization::{Permission, Permissions};

    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let account = alice.create_account(1).unwrap().account;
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
    assert!(doc_bot.active_workspace_key(ws).unwrap().is_none());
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

struct LegacyWorkspaceFixture {
    workspace: Id,
    doc: Id,
    trashed_doc: Id,
    attachment: Id,
    attachment_chunk: Vec<u8>,
    wk_v1: [u8; 32],
    last_v1_hash: Hash,
    wk_v1_check: Hash,
}

/// Seeds a real legacy v1 workspace directly into `LocalServer` via protocol
/// primitives (since the engine no longer writes v1 objects) to verify
/// read-only v1 decoding and pure-v2 rebuild migration.
fn seed_legacy_v1_workspace(
    server: &mut LocalServer,
    owner: &Engine,
    member: Option<&Engine>,
) -> LegacyWorkspaceFixture {
    use refmd_protocol::authorization::{
        AddMember, AuthorizationEntry, AuthorizationEntryContent, CreateWorkspace,
        EncryptedMetadata, Operation, Permission, Permissions, PrivateSettings, RoleDefinition,
        WorkspaceSettings, authorization_entry_hash,
    };
    use refmd_protocol::content::{
        CommentBody, CommentEventType, ContentHeader, seal_attachment, seal_comment_event,
        seal_update_batch,
    };
    use refmd_protocol::keys::{
        NewResourceKey, NewResourceKeys, WorkspaceEpoch, WorkspaceKeyContext, crdt_peer,
        deliver_workspace_key, workspace_key_check, workspace_metadata_key,
    };
    use refmd_protocol::wire::label::{aead, signature as sig_label};
    use refmd_protocol::wire::ops::{encrypt, signed};
    use refmd_protocol::wire::{AuthorizationRef, Signer, encode};

    let (device, cert, account, log) = owner.identity().unwrap();
    let enc = log.usable_encryption_key().unwrap();
    let workspace = Id::random().unwrap();
    let wk = [0x42u8; 32];
    let epoch = WorkspaceEpoch {
        workspace,
        epoch: 0,
    };
    let meta_key = workspace_metadata_key(&wk, &epoch).unwrap();
    let mut meta_gen = 0u32;
    let mut seal_meta = |pt: &[u8]| -> EncryptedMetadata {
        let g = meta_gen;
        meta_gen += 1;
        EncryptedMetadata {
            epoch: 0,
            ciphertext: encrypt(
                meta_key.as_slice(),
                aead::WORKSPACE_METADATA,
                &epoch,
                pt,
                &cert,
                g,
            )
            .unwrap(),
        }
    };

    let editor_role = Id::random().unwrap();
    let custom_role = Id::random().unwrap();
    let roles = vec![
        RoleDefinition {
            role: editor_role,
            permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
            name: seal_meta(b"Editor"),
        },
        RoleDefinition {
            role: custom_role,
            permissions: Permissions::of(&[Permission::Edit, Permission::Share]),
            name: seal_meta(b"Reviewer"),
        },
    ];
    let wk_check = workspace_key_check(&epoch, &wk);
    let create_entry: AuthorizationEntry = signed(
        &device.signing,
        sig_label::AUTHORIZATION_ENTRY,
        AuthorizationEntryContent {
            workspace,
            sequence: 0,
            previous: Hash::ZERO,
            created: 10,
            author_account: account,
            author_certificate: cert,
            author_account_sequence: log.sequence(),
            operation: Operation::CreateWorkspace(CreateWorkspace {
                owner_fingerprint: log.fingerprint(),
                roles,
                settings: WorkspaceSettings {
                    trash_retention_days: 45,
                    history_retention_days: 180,
                    private_settings: seal_meta(&encode(&PrivateSettings {
                        name: b"Legacy Rebuild WS".to_vec(),
                        recommended_plugins: Vec::new(),
                    })),
                },
                key_check: wk_check,
            }),
        },
    )
    .unwrap();
    let mut last_hash = authorization_entry_hash(&create_entry);
    let mut seq = 0u64;
    let mut objects = vec![AnyObject::AuthorizationEntry(create_entry).to_object()];

    if let Some(bob) = member {
        let (_, _, bob_acct, bob_log) = bob.identity().unwrap();
        let add_entry: AuthorizationEntry = signed(
            &device.signing,
            sig_label::AUTHORIZATION_ENTRY,
            AuthorizationEntryContent {
                workspace,
                sequence: 1,
                previous: last_hash,
                created: 11,
                author_account: account,
                author_certificate: cert,
                author_account_sequence: log.sequence(),
                operation: Operation::AddMember(AddMember {
                    account: bob_acct,
                    identity_fingerprint: bob_log.fingerprint(),
                    role: custom_role,
                    address: None,
                }),
            },
        )
        .unwrap();
        last_hash = authorization_entry_hash(&add_entry);
        seq = 1;
        objects.push(AnyObject::AuthorizationEntry(add_entry).to_object());
    }

    let signer = Signer {
        certificate: cert,
        account_sequence: log.sequence(),
        authorization: AuthorizationRef {
            sequence: seq,
            entry: last_hash,
        },
    };
    objects.push(
        AnyObject::WorkspaceKeyDelivery(
            deliver_workspace_key(
                WorkspaceKeyContext {
                    workspace,
                    epoch: 0,
                    recipient_account: account,
                    encryption_generation: enc.generation,
                },
                &wk,
                &enc.key,
                signer,
                &device.signing,
            )
            .unwrap(),
        )
        .to_object(),
    );
    if let Some(bob) = member {
        let (_, _, bob_acct, bob_log) = bob.identity().unwrap();
        let bob_enc = bob_log.usable_encryption_key().unwrap();
        objects.push(
            AnyObject::WorkspaceKeyDelivery(
                deliver_workspace_key(
                    WorkspaceKeyContext {
                        workspace,
                        epoch: 0,
                        recipient_account: bob_acct,
                        encryption_generation: bob_enc.generation,
                    },
                    &wk,
                    &bob_enc.key,
                    signer,
                    &device.signing,
                )
                .unwrap(),
            )
            .to_object(),
        );
    }

    let folder = Id::random().unwrap();
    let doc = Id::random().unwrap();
    let trashed_doc = Id::random().unwrap();
    let plugin_res = Id::random().unwrap();
    let attachment = Id::random().unwrap();

    let rk_folder = [0x11u8; 32];
    let rk_doc = [0x22u8; 32];
    let rk_trashed = [0x33u8; 32];
    let rk_plugin = [0x44u8; 32];

    let keys_batch = NewResourceKeys {
        workspace,
        epoch: 0,
        workspace_key: &wk,
        signer,
        keys: vec![
            NewResourceKey {
                resource: folder,
                version: 0,
                key: &rk_folder,
                previous: None,
            },
            NewResourceKey {
                resource: doc,
                version: 0,
                key: &rk_doc,
                previous: None,
            },
            NewResourceKey {
                resource: trashed_doc,
                version: 0,
                key: &rk_trashed,
                previous: None,
            },
            NewResourceKey {
                resource: plugin_res,
                version: 0,
                key: &rk_plugin,
                previous: None,
            },
        ],
        wrap_generation: 0,
        chain_generation: 0,
    }
    .sign(&device.signing)
    .unwrap();
    objects.push(AnyObject::ResourceKeys(keys_batch).to_object());

    let mut f_doc = crate::document::Document::new(crdt_peer(folder, &cert)).unwrap();
    f_doc.set_title("Projects").unwrap();
    f_doc
        .set_meta("type", crate::document::KIND_FOLDER)
        .unwrap();
    let f_upd = f_doc.take_update().unwrap().unwrap();
    crate::document::save(owner.store().connection(), workspace, folder, &mut f_doc).unwrap();
    objects.push(
        AnyObject::UpdateBatch(
            seal_update_batch(
                ContentHeader {
                    workspace,
                    resource: folder,
                    key_version: 0,
                    signer,
                    sequence: 1,
                },
                &rk_folder,
                &f_upd,
                0,
                &device.signing,
            )
            .unwrap(),
        )
        .to_object(),
    );

    let mut d_doc = crate::document::Document::new(crdt_peer(doc, &cert)).unwrap();
    d_doc.set_title("Spec").unwrap();
    d_doc.set_meta("type", KIND_MARKDOWN).unwrap();
    d_doc.set_parent(Some(folder)).unwrap();
    d_doc.replace_body("Hello legacy world!").unwrap();
    d_doc
        .set_tags(&["important".to_owned(), "v1".to_owned()])
        .unwrap();
    d_doc
        .set_attachment_entry("attachments/logo.png", attachment)
        .unwrap();
    let (c_start, c_end) = d_doc.range_cursors(0..5).unwrap();
    let d_upd = d_doc.take_update().unwrap().unwrap();
    crate::document::save(owner.store().connection(), workspace, doc, &mut d_doc).unwrap();
    objects.push(
        AnyObject::UpdateBatch(
            seal_update_batch(
                ContentHeader {
                    workspace,
                    resource: doc,
                    key_version: 0,
                    signer,
                    sequence: 1,
                },
                &rk_doc,
                &d_upd,
                0,
                &device.signing,
            )
            .unwrap(),
        )
        .to_object(),
    );

    let sealed_att = seal_attachment(
        ContentHeader {
            workspace,
            resource: doc,
            key_version: 0,
            signer,
            sequence: 2,
        },
        attachment,
        b"legacy-png-bytes",
        &rk_doc,
        0,
        &device.signing,
    )
    .unwrap();
    let attachment_chunk = encode(&sealed_att.chunks.chunks[0]);
    objects.push(AnyObject::AttachmentManifest(sealed_att.manifest).to_object());

    let comment_id = Id::random().unwrap();
    let comment_body = CommentBody {
        thread: comment_id,
        start: c_start,
        end: c_end,
        created: 15,
        text: b"Legacy comment".to_vec(),
    };
    objects.push(
        AnyObject::CommentEvent(
            seal_comment_event(
                ContentHeader {
                    workspace,
                    resource: doc,
                    key_version: 0,
                    signer,
                    sequence: 3,
                },
                CommentEventType::Post,
                comment_id,
                Some(&comment_body),
                &rk_doc,
                0,
                &device.signing,
            )
            .unwrap(),
        )
        .to_object(),
    );
    objects.push(
        AnyObject::CommentEvent(
            seal_comment_event(
                ContentHeader {
                    workspace,
                    resource: doc,
                    key_version: 0,
                    signer,
                    sequence: 4,
                },
                CommentEventType::Resolve,
                comment_id,
                None,
                &rk_doc,
                1,
                &device.signing,
            )
            .unwrap(),
        )
        .to_object(),
    );

    let mut t_doc = crate::document::Document::new(crdt_peer(trashed_doc, &cert)).unwrap();
    t_doc.set_title("Old Draft").unwrap();
    t_doc.set_meta("type", KIND_MARKDOWN).unwrap();
    t_doc.replace_body("In trash").unwrap();
    t_doc.set_trashed(Some(12)).unwrap();
    let t_upd = t_doc.take_update().unwrap().unwrap();
    crate::document::save(
        owner.store().connection(),
        workspace,
        trashed_doc,
        &mut t_doc,
    )
    .unwrap();
    objects.push(
        AnyObject::UpdateBatch(
            seal_update_batch(
                ContentHeader {
                    workspace,
                    resource: trashed_doc,
                    key_version: 0,
                    signer,
                    sequence: 1,
                },
                &rk_trashed,
                &t_upd,
                0,
                &device.signing,
            )
            .unwrap(),
        )
        .to_object(),
    );

    let ws_b64 = crate::encode_id(&workspace);
    let doc_b64 = crate::encode_id(&doc);
    let folder_b64 = crate::encode_id(&folder);
    let git_json = format!(
        r#"{{"config":{{"url":"https://example.com/notes.git","branch":"main","included_documents":["{ws_b64}.{doc_b64}"],"included_folders":["{ws_b64}.{folder_b64}"]}}}}"#
    );
    let mut p_doc = crate::document::Document::new(crdt_peer(plugin_res, &cert)).unwrap();
    p_doc.set_title("org.refmd.git").unwrap();
    p_doc
        .set_meta("type", crate::document::KIND_PLUGIN_DATA)
        .unwrap();
    p_doc
        .set_plugin_data("org.refmd.git", Some(&git_json))
        .unwrap();
    let p_upd = p_doc.take_update().unwrap().unwrap();
    crate::document::save(
        owner.store().connection(),
        workspace,
        plugin_res,
        &mut p_doc,
    )
    .unwrap();
    objects.push(
        AnyObject::UpdateBatch(
            seal_update_batch(
                ContentHeader {
                    workspace,
                    resource: plugin_res,
                    key_version: 0,
                    signer,
                    sequence: 1,
                },
                &rk_plugin,
                &p_upd,
                0,
                &device.signing,
            )
            .unwrap(),
        )
        .to_object(),
    );

    assert!(
        server.submit(Scope::Workspace(workspace), &Submission { objects }),
        "legacy v1 fixture must be admitted by server"
    );

    LegacyWorkspaceFixture {
        workspace,
        doc,
        trashed_doc,
        attachment,
        attachment_chunk,
        wk_v1: wk,
        last_v1_hash: last_hash,
        wk_v1_check: wk_check,
    }
}

#[test]
fn legacy_v1_workspace_reads_and_rebuilds_to_pure_v2_preserving_everything() {
    use crate::enrollment::{DeviceAccess, Enrolling};
    use crate::plugins::DataPlace;
    use refmd_protocol::account::ScopeEntry;
    use refmd_protocol::authorization::{Permission, Permissions};

    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();

    let alice_acct = alice.create_account(1).unwrap().account;
    bob.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    sync_account(&mut server, &mut alice, &mut bob);
    sync_account(&mut server, &mut bob, &mut alice);

    let fixture = seed_legacy_v1_workspace(&mut server, &alice, Some(&bob));
    let old_ws = fixture.workspace;
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // Legacy v1 workspace is readable by both owner and member.
    assert!(!alice.workspace(&old_ws).unwrap().is_v2());
    assert!(alice.workspace(&old_ws).unwrap().has_legacy_v1_entries());
    assert_eq!(
        alice.workspace_name(old_ws).as_deref(),
        Some("Legacy Rebuild WS")
    );
    assert_eq!(
        alice.document_text(old_ws, fixture.doc).unwrap(),
        "Hello legacy world!"
    );
    assert_eq!(
        bob.document_text(old_ws, fixture.doc).unwrap(),
        "Hello legacy world!"
    );

    // Direct writes to an unmigrated legacy v1 workspace are refused (no v1 writes).
    assert!(matches!(
        alice.set_document_text(old_ws, fixture.doc, "blocked", 20),
        Err(Error::Refused("workspace migration required"))
    ));
    // Non-owner cannot trigger rebuild migration.
    assert!(!bob.needs_legacy_migration(old_ws).unwrap());
    assert!(alice.needs_legacy_migration(old_ws).unwrap());

    // Store Git Sync credentials for old_ws on Alice's device.
    let old_b64 = crate::encode_id(&old_ws);
    alice
        .set_plugin_secret(
            "org.refmd.git",
            &format!("workspace:{old_b64}"),
            Some("ghp_secret_token"),
        )
        .unwrap();
    alice
        .set_plugin_secret(
            "org.refmd.git",
            &format!("workspace:{old_b64}:ssh_pub"),
            Some("ssh-ed25519 AAAA..."),
        )
        .unwrap();

    // Enroll a restricted device scoped to `old_ws` (and specific resource `fixture.doc`).
    let mut bot = fresh_engine();
    bot.prepare_device(alice_acct).unwrap();
    server.sync(&mut bot).unwrap();
    bot.request_enrollment("LegacyBot", 30).unwrap();
    server.sync(&mut bot).unwrap();
    server.sync(&mut alice).unwrap();
    alice.answer_enrollment_requests(30).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bot).unwrap();
    let emoji = match bot.enrollment_progress(30).unwrap() {
        Enrolling::Compare { emoji } => emoji,
        other => panic!("expected Compare, got {other:?}"),
    };
    server.sync(&mut bot).unwrap();
    server.sync(&mut alice).unwrap();
    let req = alice.enrollment_prompts(30).unwrap().pop().unwrap().request;
    alice
        .approve_enrollment(
            req,
            &emoji,
            DeviceAccess::Limited(vec![ScopeEntry {
                workspace: old_ws,
                resource: Some(fixture.doc),
                permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
            }]),
            31,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bot).unwrap();
    assert_eq!(bot.enrollment_progress(32).unwrap(), Enrolling::Enrolled);

    // Phase 1 MUST fail closed while the legacy attachment chunk is not yet downloaded!
    assert_eq!(
        alice.missing_migration_attachments(old_ws).unwrap(),
        vec![(fixture.attachment, 0)]
    );
    assert_eq!(alice.start_legacy_migration(old_ws, 40).unwrap(), None);

    // Download the chunk, then run Phase 1.
    alice
        .store_downloaded_chunk(old_ws, fixture.attachment, 0, &fixture.attachment_chunk, 41)
        .unwrap();
    assert!(
        alice
            .missing_migration_attachments(old_ws)
            .unwrap()
            .is_empty()
    );

    let new_ws = alice
        .start_legacy_migration(old_ws, 42)
        .unwrap()
        .expect("Phase 1 must create pure v2 workspace");
    assert_ne!(new_ws, old_ws);

    // Idempotency: calling Phase 1 again returns the same `new_ws` without duplicating!
    assert_eq!(
        alice.start_legacy_migration(old_ws, 43).unwrap(),
        Some(new_ws)
    );

    // Phase 2 MUST refuse to delete `old_ws` while `new_ws` has pending outbox / chunks!
    assert!(!alice.finish_legacy_migration_if_synced(old_ws, 44).unwrap());
    assert!(!alice.workspace(&old_ws).unwrap().current_state().deleted);

    // Flush `new_ws` outbox, upload its attachment chunks, and flush manifests.
    server.sync(&mut alice).unwrap();
    // Still has pending chunk upload for `new_ws` -> Phase 2 still waits!
    assert!(!alice.finish_legacy_migration_if_synced(old_ws, 45).unwrap());
    let pending_chunks = alice.pending_chunks().unwrap();
    assert_eq!(pending_chunks.len(), 1);
    assert_eq!(pending_chunks[0].workspace, new_ws);
    assert_eq!(pending_chunks[0].attachment, fixture.attachment);
    let new_chunk_bytes = pending_chunks[0].bytes.clone();
    alice
        .chunk_uploaded(new_ws, fixture.attachment, 0, 46)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Now `new_ws` is 100% synced and verified pure v2 -> Phase 2 deletes `old_ws`!
    assert!(alice.finish_legacy_migration_if_synced(old_ws, 47).unwrap());
    assert!(alice.pending_legacy_migrations().unwrap().is_empty());
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // Verify `old_ws` is deleted and forgotten, and `new_ws` has ZERO legacy v1 entries!
    assert!(alice.workspace(&old_ws).is_none());
    assert!(bob.workspace(&old_ws).is_none());
    let new_view = alice.workspace(&new_ws).unwrap();
    assert!(new_view.is_v2());
    assert!(!new_view.has_legacy_v1_entries());
    assert!(!alice.needs_legacy_migration(new_ws).unwrap());

    // Verify all data preserved with identical IDs!
    assert_eq!(
        alice.workspace_settings(new_ws).unwrap(),
        crate::settings::WorkspaceSettingsSummary {
            name: "Legacy Rebuild WS".into(),
            trash_days: 45,
            history_days: 180,
        }
    );
    assert_eq!(
        alice.document_text(new_ws, fixture.doc).unwrap(),
        "Hello legacy world!"
    );
    assert_eq!(
        bob.document_text(new_ws, fixture.doc).unwrap(),
        "Hello legacy world!"
    );
    assert_eq!(
        alice
            .attachment_data(new_ws, fixture.attachment)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"legacy-png-bytes".as_slice())
    );
    bob.store_downloaded_chunk(new_ws, fixture.attachment, 0, &new_chunk_bytes, 48)
        .unwrap();
    assert_eq!(
        bob.attachment_data(new_ws, fixture.attachment)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"legacy-png-bytes".as_slice())
    );
    let threads = alice.comments(new_ws, fixture.doc).unwrap();
    assert_eq!(threads.len(), 1);
    assert!(threads[0].resolved);
    assert_eq!(threads[0].range, Some(0..5));
    assert_eq!(threads[0].comments[0].text, "Legacy comment");
    assert!(
        alice
            .trashed_documents(new_ws)
            .unwrap()
            .iter()
            .any(|d| d.resource == fixture.trashed_doc)
    );
    assert!(
        !alice
            .workspace(&new_ws)
            .unwrap()
            .trash_event_heads(&fixture.trashed_doc)
            .is_empty()
    );
    assert!(
        alice
            .roles(new_ws)
            .unwrap()
            .iter()
            .any(|(_, name, _)| name == "Reviewer")
    );

    // Git Sync config & secrets migrated seamlessly to `new_ws`!
    let new_b64 = crate::encode_id(&new_ws);
    let migrated_git = alice
        .plugin_data(new_ws, DataPlace::Workspace, "org.refmd.git")
        .unwrap()
        .expect("git sync plugin data preserved");
    assert!(migrated_git.contains(&new_b64));
    assert!(!migrated_git.contains(&old_b64));
    assert_eq!(
        alice
            .plugin_secret("org.refmd.git", &format!("workspace:{new_b64}"))
            .unwrap()
            .as_deref(),
        Some("ghp_secret_token")
    );
    assert_eq!(
        alice
            .plugin_secret("org.refmd.git", &format!("workspace:{new_b64}:ssh_pub"))
            .unwrap()
            .as_deref(),
        Some("ssh-ed25519 AAAA...")
    );

    // Restricted device automatically updated to `new_ws` and can read & edit!
    alice.deliver_scoped_keys(49).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bot).unwrap();
    let mut bot_changes = crate::Changes::default();
    assert!(bot.receive_scoped_keys(&mut bot_changes).unwrap());
    assert_eq!(bot.scope_workspaces(), Some(vec![new_ws]));
    assert_eq!(
        bot.document_text(new_ws, fixture.doc).unwrap(),
        "Hello legacy world!"
    );
    bot.set_document_text(new_ws, fixture.doc, "Bot edited pure v2!", 50)
        .unwrap();
    server.sync(&mut bot).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(new_ws, fixture.doc).unwrap(),
        "Bot edited pure v2!"
    );
}

#[test]
fn upgraded_v1_plus_v2_workspace_also_rebuilds_to_pure_v2() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();

    let fixture = seed_legacy_v1_workspace(&mut server, &alice, None);
    let old_ws = fixture.workspace;
    server.sync(&mut alice).unwrap();

    // Append a `ProtocolUpgrade` v2 entry on top of the legacy v1 workspace
    // (matching already-upgraded hybrid v1+v2 workspaces in production).
    let (device, cert, account, log) = alice.identity().unwrap();
    let enc = log.usable_encryption_key().unwrap();
    let wk_v2 = [0x99u8; 32];
    let auth_parents = vec![fixture.last_v1_hash];
    let key_parents = vec![fixture.wk_v1_check];
    let key_id = workspace_key_id(
        &WorkspaceKeyIdContext {
            workspace: old_ws,
            auth_parents: auth_parents.clone(),
            key_parents: key_parents.clone(),
            author_certificate: cert,
        },
        &wk_v2,
    );
    let chained = chain_workspace_key_v2(
        &wk_v2,
        &WorkspaceKeyChainContextV2 {
            workspace: old_ws,
            new_key_id: key_id,
            parent_key_id: fixture.wk_v1_check,
        },
        &fixture.wk_v1,
        &cert,
        0,
    )
    .unwrap();
    let upgrade_entry: AuthorizationEntryV2 = signed(
        &device.signing,
        sig_label::AUTHORIZATION_ENTRY_V2,
        AuthorizationEntryContentV2 {
            workspace: old_ws,
            parents: auth_parents.clone(),
            auth_parents,
            created: 20,
            author_account: account,
            author_certificate: cert,
            author_account_sequence: log.sequence(),
            operation: OperationV2::ReplaceWorkspaceKey(ReplaceWorkspaceKeyV2 {
                reason: KeyReplacementReasonV2::ProtocolUpgrade,
                key_id,
                key_parents,
                previous_keys: vec![chained],
                covered_accounts: Vec::new(),
            }),
        },
    )
    .unwrap();
    let up_hash = authorization_entry_hash_v2(&upgrade_entry);
    let delivery = deliver_workspace_key_v2(
        WorkspaceKeyContextV2 {
            workspace: old_ws,
            workspace_key_id: key_id,
            recipient_account: account,
            encryption_generation: enc.generation,
        },
        &wk_v2,
        &enc.key,
        SignerV2 {
            authorization: AuthorizationRefV2 {
                heads: vec![up_hash],
            },
            account_sequence: log.sequence(),
            certificate: cert,
        },
        &device.signing,
    )
    .unwrap();
    assert!(server.submit(
        Scope::Workspace(old_ws),
        &Submission {
            objects: vec![
                AnyObject::AuthorizationEntryV2(upgrade_entry).to_object(),
                AnyObject::WorkspaceKeyDeliveryV2(delivery).to_object(),
            ],
        },
    ));
    server.sync(&mut alice).unwrap();

    // Hybrid v1+v2 workspace has BOTH `is_v2()` AND `has_legacy_v1_entries()`!
    let hybrid_view = alice.workspace(&old_ws).unwrap();
    assert!(hybrid_view.is_v2());
    assert!(hybrid_view.has_legacy_v1_entries());
    assert!(alice.needs_legacy_migration(old_ws).unwrap());

    alice
        .store_downloaded_chunk(old_ws, fixture.attachment, 0, &fixture.attachment_chunk, 21)
        .unwrap();
    let new_ws = alice
        .start_legacy_migration(old_ws, 22)
        .unwrap()
        .expect("hybrid v1+v2 workspace must rebuild into pure v2");
    server.sync(&mut alice).unwrap();
    alice
        .chunk_uploaded(new_ws, fixture.attachment, 0, 23)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.finish_legacy_migration_if_synced(old_ws, 24).unwrap());
    server.sync(&mut alice).unwrap();

    assert!(alice.workspace(&old_ws).is_none());
    let pure_view = alice.workspace(&new_ws).unwrap();
    assert!(pure_view.is_v2());
    assert!(!pure_view.has_legacy_v1_entries());
    assert!(!alice.needs_legacy_migration(new_ws).unwrap());
    assert_eq!(
        alice.document_text(new_ws, fixture.doc).unwrap(),
        "Hello legacy world!"
    );
}

#[test]
fn federated_invites_home_server_and_refusal_boundaries() {
    let mut server = LocalServer::default();
    let mut alice = fresh_engine();
    let mut bob = fresh_engine();
    let mut carol = fresh_engine();

    // No account yet -> home_server is None, set_home_server fails.
    assert_eq!(alice.home_server().unwrap(), None);
    assert!(alice.set_home_server("local.example", 1).is_err());

    let alice_id = alice.create_account(1).unwrap().account;
    let bob_id = bob.create_account(1).unwrap().account;
    let carol_id = carol.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut carol).unwrap();
    sync_account(&mut server, &mut alice, &mut bob);
    sync_account(&mut server, &mut alice, &mut carol);
    sync_account(&mut server, &mut bob, &mut alice);

    // Invalid server names rejected; valid canonicalized.
    for bad in [
        "",
        "localhost",
        "127.0.0.1",
        "bad..example.com",
        "ex.com:80",
    ] {
        assert!(matches!(
            alice.set_home_server(bad, 2),
            Err(Error::Refused("invalid server name"))
        ));
    }
    alice.set_home_server("  Local.Example:8448  ", 2).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.home_server().unwrap().as_deref(),
        Some("local.example:8448")
    );

    // Pending workspace_auth_ref works before first sync; unknown workspace returns NoWorkspace.
    assert!(matches!(
        alice.workspace_auth_ref(Id([0xEE; 16])),
        Err(Error::NoWorkspace)
    ));
    let workspace = alice.create_workspace("Fed Invites", 3).unwrap();
    assert!(
        !alice
            .workspace_auth_ref(workspace)
            .unwrap()
            .heads
            .is_empty()
    );
    server.sync(&mut alice).unwrap();

    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let bob_log = alice.account_log(&bob_id).unwrap().clone();
    let carol_log = alice.account_log(&carol_id).unwrap().clone();
    let auth_ref = alice.workspace_auth_ref(workspace).unwrap();

    // Mismatched invitee_account vs invitee_log -> Refused.
    assert!(
        alice
            .create_federated_invite(FederatedInviteParams {
                workspace,
                invitee_account: carol_id,
                invitee_log: &bob_log,
                invitee_home_server: None,
                role: editor,
                workspace_name_preview: "Fed Invites",
                authorization: auth_ref.clone(),
                expires: 1_000_000,
                created: 10,
            })
            .is_err()
    );

    // Unknown role -> Refused.
    assert!(
        alice
            .create_federated_invite(FederatedInviteParams {
                workspace,
                invitee_account: bob_id,
                invitee_log: &bob_log,
                invitee_home_server: None,
                role: Id([0x99; 16]),
                workspace_name_preview: "",
                authorization: auth_ref.clone(),
                expires: 1_000_000,
                created: 10,
            })
            .is_err()
    );

    // Valid invite with preview vs without preview.
    let invite_with_preview = alice
        .create_federated_invite(FederatedInviteParams {
            workspace,
            invitee_account: bob_id,
            invitee_log: &bob_log,
            invitee_home_server: Some("Remote.Example"),
            role: editor,
            workspace_name_preview: "Fed Invites",
            authorization: auth_ref.clone(),
            expires: 1_000,
            created: 10,
        })
        .unwrap();
    assert_eq!(
        bob.open_federated_invite_preview(&invite_with_preview)
            .as_deref(),
        Some("Fed Invites")
    );
    // Wrong account cannot decrypt preview.
    assert_eq!(
        carol.open_federated_invite_preview(&invite_with_preview),
        None
    );

    let invite_no_preview = alice
        .create_federated_invite(FederatedInviteParams {
            workspace,
            invitee_account: bob_id,
            invitee_log: &bob_log,
            invitee_home_server: None,
            role: editor,
            workspace_name_preview: "",
            authorization: auth_ref.clone(),
            expires: 1_000,
            created: 10,
        })
        .unwrap();
    assert_eq!(bob.open_federated_invite_preview(&invite_no_preview), None);

    // accept_federated_invite_entry refusals: wrong invitee, expired, empty parents, fingerprint mismatch.
    assert!(
        carol
            .accept_federated_invite_entry(
                &invite_with_preview,
                auth_ref.heads.clone(),
                auth_ref.heads.clone(),
                20
            )
            .is_err()
    );
    assert!(
        bob.accept_federated_invite_entry(
            &invite_with_preview,
            auth_ref.heads.clone(),
            auth_ref.heads.clone(),
            1_001
        )
        .is_err()
    );
    assert!(
        bob.accept_federated_invite_entry(&invite_with_preview, vec![], vec![], 20)
            .is_err()
    );
    let mut bad_fp = invite_with_preview.clone();
    bad_fp.tbs.invitee_fingerprint = Hash([0xFF; 48]);
    assert!(
        bob.accept_federated_invite_entry(
            &bad_fp,
            auth_ref.heads.clone(),
            auth_ref.heads.clone(),
            20
        )
        .is_err()
    );

    // Add Bob as Editor -> Bob lacks ManageMembers so cannot create federated invites.
    alice.add_member(workspace, &bob_log, editor, 11).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    sync_account(&mut server, &mut bob, &mut carol);
    assert!(
        bob.create_federated_invite(FederatedInviteParams {
            workspace,
            invitee_account: carol_id,
            invitee_log: &carol_log,
            invitee_home_server: None,
            role: editor,
            workspace_name_preview: "Fed Invites",
            authorization: bob.workspace_auth_ref(workspace).unwrap(),
            expires: 1_000,
            created: 12,
        })
        .is_err()
    );
    let _ = alice_id;
}
