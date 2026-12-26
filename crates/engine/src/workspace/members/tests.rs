//! Tests of member changes, key replacement, and rebuilding after conflicts.

use crate::document::KIND_MARKDOWN;
use crate::members::{Intent, Rebuilt};
use crate::testing::{LocalServer, learn, person, role};
use crate::{Engine, Error, Id, Scope, outbox};

fn members(engine: &Engine, workspace: Id) -> Vec<Id> {
    let mut accounts: Vec<Id> = engine
        .members(workspace)
        .unwrap()
        .into_iter()
        .map(|member| member.account)
        .collect();
    accounts.sort();
    accounts
}

#[test]
fn a_change_whose_place_was_taken_is_built_again() {
    let mut server = LocalServer::default();
    let (mut alice, a) = person(&mut server);
    let (mut carol, c) = person(&mut server);
    let (bob, b) = person(&mut server);
    let (dave, d) = person(&mut server);
    for other in [&carol, &bob, &dave] {
        learn(&mut alice, other);
    }
    learn(&mut carol, &dave);

    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let admin = role(&alice, workspace, "Admin");
    let carol_log = alice.account_log(&c).unwrap().clone();
    alice.add_member(workspace, &carol_log, admin, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut carol).unwrap();
    assert!(carol.permissions(workspace).is_some());

    // Both admins add someone concurrently on the same DAG heads: both are
    // admitted without linear conflict and merge via state resolution.
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 4).unwrap();
    let dave_log = carol.account_log(&d).unwrap().clone();
    carol.add_member(workspace, &dave_log, editor, 4).unwrap();
    server
        .flush(&mut alice, Scope::Workspace(workspace))
        .unwrap();
    server
        .flush(&mut carol, Scope::Workspace(workspace))
        .unwrap();
    assert!(!carol.has_outbox(Scope::Workspace(workspace)).unwrap());
    server.sync(&mut carol).unwrap();
    server.sync(&mut alice).unwrap();
    let mut expected = vec![a, b, c, d];
    expected.sort();
    assert_eq!(members(&alice, workspace), expected);
    assert_eq!(members(&carol, workspace), expected);
    let _ = dave;
}

#[test]
fn a_change_stored_without_a_reply_is_not_repeated() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    // The server stores the change, and the reply is lost.
    let scope = Scope::Workspace(workspace);
    for item in outbox::pending(alice.store().connection(), scope).unwrap() {
        assert!(server.submit(scope, &item.submission));
    }
    server.catch_up(&mut alice, scope).unwrap();
    assert_eq!(
        alice.rebuild_stale(workspace, 4).unwrap(),
        vec![Rebuilt::AlreadyStored]
    );
    assert!(!alice.has_outbox(scope).unwrap());
    assert!(members(&alice, workspace).contains(&b));
}

#[test]
fn removing_a_member_replaces_the_keys_it_held() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    let (mut eve, e) = person(&mut server);
    learn(&mut alice, &bob);
    learn(&mut alice, &eve);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let document = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, document, "before", 3)
        .unwrap();
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.document_text(workspace, document).unwrap(), "before");

    let initial_ws_key = *alice
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    let initial_res_keys = alice
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&document);

    alice
        .change_members(workspace, Intent::RemoveMember { account: b }, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!members(&alice, workspace).contains(&b));
    let view = alice.workspace(&workspace).unwrap();
    let new_ws_key = *view
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    assert_ne!(new_ws_key, initial_ws_key);
    assert!(!view.current_state().needs_key_replacement);
    assert_ne!(view.active_resource_key_ids(&document), initial_res_keys);

    // Edits continue under the new key, which the removed member lacks;
    // its device deleted what it held of the workspace (storage, section 7).
    alice
        .set_document_text(workspace, document, "after", 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let _ = server.catch_up(&mut bob, Scope::Workspace(workspace));
    assert_eq!(
        bob.load_workspace_key(workspace, new_ws_key)
            .unwrap_or(None),
        None
    );
    assert_eq!(
        bob.load_workspace_key(workspace, initial_ws_key)
            .unwrap_or(None),
        None
    );
    assert!(
        bob.document_text(workspace, document)
            .unwrap_or_default()
            .is_empty()
    );

    // A member added later recovers the earlier workspace key from the chain.
    let eve_log = alice.account_log(&e).unwrap().clone();
    alice.add_member(workspace, &eve_log, editor, 6).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut eve).unwrap();
    assert!(
        eve.load_workspace_key(workspace, initial_ws_key)
            .unwrap()
            .is_some()
    );
    assert_eq!(eve.workspace_name(workspace).as_deref(), Some("Team"));
    assert_eq!(role(&eve, workspace, "Editor"), editor);
    assert_eq!(eve.document_text(workspace, document).unwrap(), "after");
}

#[test]
fn a_change_the_state_does_not_permit_is_refused() {
    let mut server = LocalServer::default();
    let (mut alice, a) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    // An editor cannot remove the owner.
    assert!(matches!(
        bob.change_members(workspace, Intent::RemoveMember { account: a }, 4),
        Err(Error::Refused(_))
    ));
    // The members list names roles and the owner.
    let listed = alice.members(workspace).unwrap();
    assert!(listed[0].owner && listed[0].you);
    assert_eq!(listed[1].role_name, "Editor");
}

/// Alice owns a workspace in which Carol is an admin; Bob has an account
/// that both know.
fn team(server: &mut LocalServer) -> (Engine, Engine, Engine, Id, Id) {
    let (mut alice, _) = person(server);
    let (mut carol, c) = person(server);
    let (bob, b) = person(server);
    learn(&mut alice, &carol);
    learn(&mut alice, &bob);
    learn(&mut carol, &bob);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let admin = role(&alice, workspace, "Admin");
    let carol_log = alice.account_log(&c).unwrap().clone();
    alice.add_member(workspace, &carol_log, admin, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut carol).unwrap();
    let _ = b;
    (alice, carol, bob, workspace, b)
}

#[test]
fn any_device_that_may_add_members_adds_an_invited_account_with_the_signed_role() {
    use crate::invitations::{AcceptedInvitation, InvitationAction};
    let mut server = LocalServer::default();
    let (alice, mut carol, bob, workspace, b) = team(&mut server);
    let viewer = role(&alice, workspace, "Viewer");
    // Alice invites an address; its account is created later, while Alice is
    // offline, and Carol's device adds it with the role Alice chose.
    let invitation = alice
        .sign_invitation(workspace, "Bob@Example.com", viewer, 10)
        .unwrap();
    assert_eq!(
        carol.invitation_action(workspace, "bob@example.com", b, &invitation, 20),
        InvitationAction::Add { role: viewer }
    );
    let accepted = AcceptedInvitation {
        email: "bob@example.com".into(),
        account: b,
        workspace,
    };
    carol.add_invited(&accepted, viewer, 20).unwrap();
    server.sync(&mut carol).unwrap();
    let added = carol
        .members(workspace)
        .unwrap()
        .into_iter()
        .find(|member| member.account == b)
        .unwrap();
    assert_eq!(added.role, viewer);
    assert_eq!(carol.member_email(b).as_deref(), Some("bob@example.com"));
    // Once added, the invitation is done everywhere.
    assert_eq!(
        carol.invitation_action(workspace, "bob@example.com", b, &invitation, 30),
        InvitationAction::Done
    );
    // The audit log names Carol as having added Bob.
    let log = carol.audit_log(workspace).unwrap();
    let c = carol.account().unwrap().unwrap();
    assert!(log.items.iter().any(|item| item.actor == crate::workspace::audit::AuditActor::Account(c)
        && matches!(item.action, crate::workspace::audit::AuditAction::AddedMember { account, .. } if account == b)));
    let _ = bob;

    // The server cannot reuse the invitation for another address, nor act on
    // it after thirty days.
    assert_eq!(
        carol.invitation_action(workspace, "eve@example.com", Id([9; 16]), &invitation, 30),
        InvitationAction::Drop
    );
    let late = 10 + refmd_protocol::acceptance::INVITATION_LIFETIME + 1;
    assert_eq!(
        carol.invitation_action(workspace, "eve@example.com", Id([9; 16]), &invitation, late),
        InvitationAction::Drop
    );
}

#[test]
fn members_see_the_invitations_the_server_holds_as_signed() {
    let mut server = LocalServer::default();
    let (alice, carol, _bob, workspace, _b) = team(&mut server);
    let a = alice.account().unwrap().unwrap();
    let viewer = role(&alice, workspace, "Viewer");
    let invitation = alice
        .sign_invitation(workspace, "dora@example.com", viewer, 10)
        .unwrap();
    let held = vec![
        ("dora@example.com".to_owned(), invitation.clone(), false),
        // The server cannot pass an invitation off as another address's.
        ("eve@example.com".to_owned(), invitation.clone(), false),
    ];
    let pending = carol.pending_invitations(workspace, &held, 20);
    assert_eq!(
        pending,
        vec![crate::PendingInvitation {
            email: "dora@example.com".into(),
            role: viewer,
            role_name: "Viewer".into(),
            inviter: Some(a),
            created: 10,
            lapsed: false,
            accepted: false,
        }]
    );
    // An expired invitation is listed as lapsed, so that it can be cancelled.
    let late = 10 + refmd_protocol::acceptance::INVITATION_LIFETIME + 1;
    assert!(carol.pending_invitations(workspace, &held, late)[0].lapsed);
    // Cancelled on this device, it is hidden until the server forgets it.
    carol
        .queue_dismissal(workspace, "dora@example.com")
        .unwrap();
    assert!(carol.pending_invitations(workspace, &held, 20).is_empty());
}

#[test]
fn the_number_of_waiting_invitations_is_kept() {
    let mut server = LocalServer::default();
    let (alice, _) = person(&mut server);
    assert_eq!(alice.waiting_invitations(), 0);
    assert!(alice.set_waiting_invitations(2).unwrap());
    assert!(!alice.set_waiting_invitations(2).unwrap(), "unchanged");
    assert_eq!(alice.waiting_invitations(), 2);
    assert!(alice.set_waiting_invitations(0).unwrap());
    assert_eq!(alice.waiting_invitations(), 0);
}

#[test]
fn members_who_may_not_add_members_neither_invite_nor_add() {
    use crate::invitations::InvitationAction;
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut dave, d) = person(&mut server);
    learn(&mut alice, &dave);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let viewer = role(&alice, workspace, "Viewer");
    let dave_log = alice.account_log(&d).unwrap().clone();
    alice.add_member(workspace, &dave_log, editor, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut dave).unwrap();
    assert!(
        dave.sign_invitation(workspace, "x@example.com", viewer, 4)
            .is_err()
    );
    let invitation = alice
        .sign_invitation(workspace, "x@example.com", viewer, 4)
        .unwrap();
    // Dave's device leaves it to a device that may add members.
    assert_eq!(
        dave.invitation_action(workspace, "x@example.com", Id([5; 16]), &invitation, 5),
        InvitationAction::Leave
    );
}

#[test]
fn two_devices_adding_one_invited_account_add_it_once() {
    use crate::invitations::{AcceptedInvitation, InvitationAction};
    let mut server = LocalServer::default();
    let (mut alice, mut carol, _bob, workspace, b) = team(&mut server);
    let viewer = role(&alice, workspace, "Viewer");
    let invitation = alice
        .sign_invitation(workspace, "bob@example.com", viewer, 10)
        .unwrap();
    let accepted = AcceptedInvitation {
        email: "bob@example.com".into(),
        account: b,
        workspace,
    };
    // Both devices hear of the account at once and add it.
    for engine in [&mut alice, &mut carol] {
        assert_eq!(
            engine.invitation_action(workspace, "bob@example.com", b, &invitation, 20),
            InvitationAction::Add { role: viewer }
        );
        engine.add_invited(&accepted, viewer, 20).unwrap();
    }
    let scope = Scope::Workspace(workspace);
    server.flush(&mut alice, scope).unwrap();
    // Carol's device catches up before flushing: its addition is not needed
    // any more, and rebuild_stale drops it.
    server.catch_up(&mut carol, scope).unwrap();
    let rebuilt = carol.rebuild_stale(workspace, 21).unwrap();
    assert_eq!(rebuilt, vec![Rebuilt::NoLongerNeeded]);
    assert!(!carol.has_outbox(scope).unwrap());
    server.sync(&mut carol).unwrap();
    server.sync(&mut alice).unwrap();
    for engine in [&alice, &carol] {
        assert_eq!(
            members(engine, workspace)
                .iter()
                .filter(|account| **account == b)
                .count(),
            1
        );
    }
}

#[test]
fn verification_marks_name_the_identity_key_they_were_made_for() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    assert!(!alice.identity_verified(b));
    alice.set_identity_verified(b, true).unwrap();
    assert!(alice.identity_verified(b));
    alice.set_identity_verified(b, false).unwrap();
    assert!(!alice.identity_verified(b));

    // A mark made for another identity key does not hold: if the account
    // presents a key other than the one the user compared, it is unverified
    // again.
    alice.set_identity_verified(b, true).unwrap();
    alice
        .store()
        .connection()
        .execute(
            "UPDATE settings SET value = ?1 WHERE name LIKE 'verified.%'",
            [vec![0u8; 48]],
        )
        .unwrap();
    assert!(!alice.identity_verified(b));
    // Accounts whose log this device does not hold cannot be marked.
    assert!(alice.set_identity_verified(Id([3; 16]), true).is_err());
}

#[test]
fn a_remaining_member_replaces_the_keys_after_a_member_leaves() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let initial_ws_key = *alice
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();

    // Bob leaves without replacing keys he would then know.
    bob.change_members(workspace, Intent::RemoveMember { account: b }, 4)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    let state = alice.workspace(&workspace).unwrap().current_state();
    assert!(state.needs_key_replacement);
    assert!(alice.replace_pending_keys(workspace, 5).unwrap());
    assert!(
        !alice.replace_pending_keys(workspace, 5).unwrap(),
        "queued once"
    );
    server.sync(&mut alice).unwrap();
    let state = alice.workspace(&workspace).unwrap().current_state();
    assert!(!state.needs_key_replacement);
    let new_ws_key = *state.active_workspace_keys.iter().next().unwrap();
    assert_ne!(new_ws_key, initial_ws_key);
    assert_eq!(bob.load_workspace_key(workspace, new_ws_key).unwrap(), None);
}

/// Search on the device of a member who was removed finds nothing of the
/// workspace: not titles, bodies, or tags, which the device still holds.
#[test]
fn a_removed_member_s_search_finds_nothing_of_the_workspace() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Zanzibar plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Meet at the quay in zanzibar", 3)
        .unwrap();
    alice
        .set_document_tags(workspace, plan, &["secret".to_owned()], 3)
        .unwrap();
    let editor = role(&alice, workspace, "Editor");
    let log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &log, editor, 4).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();
    let found = |engine: &Engine, query: &str| engine.search(query).unwrap().len();
    assert_eq!(found(&bob, "zanzibar"), 1);
    assert_eq!(found(&bob, "Za"), 1);
    assert_eq!(found(&bob, "#secret"), 1);

    alice
        .change_members(workspace, Intent::RemoveMember { account: b }, 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert!(bob.workspace(&workspace).is_none());
    for query in ["zanzibar", "Za", "quay", "#secret"] {
        assert_eq!(found(&bob, query), 0, "{query}");
    }
    // Alice still finds it.
    assert_eq!(found(&alice, "zanzibar"), 1);
}

#[test]
fn a_member_added_after_a_key_replacement_reads_earlier_documents() {
    let mut server = LocalServer::default();
    let mut alice = crate::Engine::open(
        crate::store::Store::open_in_memory(&crate::store::DatabaseKey::generate().unwrap())
            .unwrap(),
    )
    .unwrap();
    let created = alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let document = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, document, "before", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    // Another full device of Alice's is removed, which replaces the keys.
    let mut lost = crate::Engine::open(
        crate::store::Store::open_in_memory(&crate::store::DatabaseKey::generate().unwrap())
            .unwrap(),
    )
    .unwrap();
    lost.prepare_device(created.account).unwrap();
    server.sync(&mut lost).unwrap();
    lost.restore_with_recovery_key(&created.recovery_key, 4)
        .unwrap();
    server.sync(&mut lost).unwrap();
    server.sync(&mut alice).unwrap();
    let lost_id = lost.devices().unwrap()[0].device;
    alice
        .revoke_device(lost_id, Some(&created.recovery_key), 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();

    // Bob is added afterwards and reads what was written before.
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 6).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(
        bob.documents(workspace).unwrap().len(),
        1,
        "the document is listed"
    );
    assert_eq!(bob.document_text(workspace, document).unwrap(), "before");
}

#[test]
fn a_member_added_again_after_removal_reads_what_was_written() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    let document = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, document, "before", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.document_text(workspace, document).unwrap(), "before");

    // Removing Bob replaces the keys; what is written then is under them.
    alice
        .change_members(workspace, Intent::RemoveMember { account: b }, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .set_document_text(workspace, document, "before and after", 5)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Added again, Bob reads both, and a new device of his would too.
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 6).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(
        bob.document_text(workspace, document).unwrap(),
        "before and after"
    );
}

#[test]
fn invited_personal_workspace_exposes_owner_metadata_and_sorts_after_own_personal() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);

    let alice_personal = alice.create_workspace("個人用", 2).unwrap();
    server.sync(&mut alice).unwrap();
    alice.set_display_name("Alice", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let bob_personal = bob.create_workspace("個人用", 2).unwrap();
    server.sync(&mut bob).unwrap();

    let editor = role(&alice, alice_personal, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice
        .add_member(alice_personal, &bob_log, editor, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    let workspaces = bob.workspaces().unwrap();
    assert_eq!(workspaces.len(), 2);
    // Bob's own personal workspace comes first, followed by Alice's shared one.
    assert_eq!(workspaces[0].workspace, bob_personal);
    assert!(workspaces[0].personal);
    assert!(!workspaces[0].owned_by_other);
    assert_eq!(workspaces[0].owner_name, None);

    assert_eq!(workspaces[1].workspace, alice_personal);
    assert!(!workspaces[1].personal);
    assert!(workspaces[1].owned_by_other);
    assert_eq!(workspaces[1].owner_name.as_deref(), Some("Alice"));
}

#[rstest::rstest]
#[case::empty("")]
#[case::whitespace("   \t\n  ")]
fn custom_role_rejects_empty_or_whitespace_name(#[case] bad_name: &str) {
    use refmd_protocol::authorization::{Permission, Permissions};

    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Roles", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let perms = Permissions::of(&[Permission::Edit, Permission::Comment]);
    assert!(matches!(
        alice.define_role(workspace, bad_name, perms, 3),
        Err(Error::Refused("empty role name"))
    ));
    let editor = role(&alice, workspace, "Editor");
    assert!(matches!(
        alice.change_role(workspace, editor, bad_name, perms, 3),
        Err(Error::Refused("empty role name"))
    ));
}

#[test]
fn custom_role_define_change_assign_delete_and_refusals() {
    use refmd_protocol::authorization::{Permission, Permissions};

    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);

    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();

    // Unknown workspace is refused.
    assert!(matches!(
        alice.define_role(Id([0xEE; 16]), "Reviewer", Permissions::NONE, 3),
        Err(Error::Refused(_))
    ));

    // Define a custom role with trimmed name and specific permissions.
    let reviewer_perms = Permissions::of(&[Permission::Comment, Permission::Export]);
    let reviewer = alice
        .define_role(workspace, "  Reviewer  ", reviewer_perms, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let roles = alice.roles(workspace).unwrap();
    assert!(roles.iter().any(|(id, name, perms)| *id == reviewer
        && name == "Reviewer"
        && *perms == reviewer_perms));

    // Assign the custom role to Bob and verify Bob's permissions.
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, reviewer, 4).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.permissions(workspace), Some(reviewer_perms));

    // Non-admin (Reviewer) cannot define, change, or delete roles.
    assert!(matches!(
        bob.define_role(workspace, "Rogue", Permissions::NONE, 5),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        bob.change_role(workspace, reviewer, "Hacked", Permissions::ALL, 5),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        bob.delete_role(workspace, reviewer, 5),
        Err(Error::Refused(_))
    ));

    // Deleting a role still assigned to a member is refused.
    assert!(matches!(
        alice.delete_role(workspace, reviewer, 6),
        Err(Error::Refused(_))
    ));

    // Deleting OWNER_ROLE or an unknown role is refused.
    assert!(matches!(
        alice.delete_role(workspace, Id::OWNER_ROLE, 6),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        alice.delete_role(workspace, Id([0x99; 16]), 6),
        Err(Error::Refused(_))
    ));

    // Update the custom role's name and permissions via change_role.
    let updated_perms =
        Permissions::of(&[Permission::Edit, Permission::Comment, Permission::Export]);
    alice
        .change_role(workspace, reviewer, "Senior Reviewer", updated_perms, 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(bob.permissions(workspace), Some(updated_perms));
    assert!(
        alice
            .roles(workspace)
            .unwrap()
            .iter()
            .any(|(id, name, perms)| {
                *id == reviewer && name == "Senior Reviewer" && *perms == updated_perms
            })
    );

    // Reassign Bob to Viewer, then delete the now-unused custom role.
    let viewer = role(&alice, workspace, "Viewer");
    alice
        .change_members(
            workspace,
            Intent::ChangeMemberRole {
                account: b,
                role: viewer,
            },
            8,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();

    alice.delete_role(workspace, reviewer, 9).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(
        !alice
            .roles(workspace)
            .unwrap()
            .iter()
            .any(|(id, _, _)| *id == reviewer)
    );
}

#[test]
fn pending_role_raw_rejects_missing_truncated_and_invalid_permission_bits() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let bogus_role = Id([0xAB; 16]);

    // Missing entry -> Refused("no role change").
    assert!(matches!(
        alice.pending_role_raw(workspace, bogus_role),
        Err(Error::Refused("no role change"))
    ));

    let hex = |id: Id| -> String { id.0.iter().map(|b| format!("{b:02x}")).collect() };
    let key = format!("role.{}.{}", hex(workspace), hex(bogus_role));

    // Truncated (< 3 bytes) -> Refused("no role change").
    alice
        .store()
        .connection()
        .execute(
            "INSERT INTO settings (name, value) VALUES (?1, ?2)",
            rusqlite::params![&key, &[0x00u8, 0x01u8][..]],
        )
        .unwrap();
    assert!(matches!(
        alice.pending_role_raw(workspace, bogus_role),
        Err(Error::Refused("no role change"))
    ));

    // Reserved high bit (0x8000) -> Refused("invalid permissions").
    alice
        .store()
        .connection()
        .execute(
            "UPDATE settings SET value = ?1 WHERE name = ?2",
            rusqlite::params![&[0x80u8, 0x00u8, b'X'][..], &key],
        )
        .unwrap();
    assert!(matches!(
        alice.pending_role_raw(workspace, bogus_role),
        Err(Error::Refused("invalid permissions"))
    ));
}

#[test]
fn reread_with_new_key_unlocks_resource_keys_snapshots_and_updates_in_one_pass() {
    use refmd_protocol::sync::{AnyObject, ObjectBatch};

    let mut server = LocalServer::default();
    let (mut alice, a) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    learn(&mut alice, &bob);
    learn(&mut bob, &alice);

    let workspace = alice.create_workspace("Delayed Keys", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    let doc = alice
        .create_document(workspace, "Spec", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "First version", 5)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "Second version", 7)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Split workspace objects into everything EXCEPT Bob's WorkspaceKeyDeliveryV2,
    // and the delivery itself.
    let full = server.scope_batch(Scope::Workspace(workspace), 0, true);
    let (deliveries, without_deliveries): (Vec<_>, Vec<_>) =
        full.objects.into_iter().partition(|s| {
            matches!(
                s.object.parse(),
                Ok(AnyObject::WorkspaceKeyDeliveryV2(ref d))
                    if d.tbs.context.recipient_account == b
            )
        });
    assert!(!deliveries.is_empty());

    // Bob ingests auth, resource keys, snapshot, and updates BEFORE his key delivery.
    bob.ingest(
        Scope::Workspace(workspace),
        &ObjectBatch {
            objects: without_deliveries,
            caught_up: false,
        },
    )
    .unwrap();
    assert!(bob.document_text(workspace, doc).unwrap().is_empty());

    // Now deliver Bob's WorkspaceKeyDeliveryV2: reread_with_new_key unlocks everything.
    let changes = bob
        .ingest(
            Scope::Workspace(workspace),
            &ObjectBatch {
                objects: deliveries,
                caught_up: true,
            },
        )
        .unwrap();
    assert!(changes.documents.contains(&(workspace, doc)));
    assert_eq!(bob.document_text(workspace, doc).unwrap(), "Second version");
    let _ = a;
}
