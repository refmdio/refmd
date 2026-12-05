//! Tests of member changes, key replacement, and rebuilding after conflicts.

use crate::document::KIND_MARKDOWN;
use crate::members::{Intent, Rebuilt};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error, Id, Scope, outbox};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

/// An engine with an account that the server has stored.
fn person(server: &mut LocalServer) -> (Engine, Id) {
    let mut engine = engine();
    let created = engine.create_account(1).unwrap();
    server.sync(&mut engine).unwrap();
    (engine, created.account)
}

/// Teaches `engine` the account log of `other`.
fn learn(engine: &mut Engine, other: &Engine) {
    let account = other.account().unwrap().unwrap();
    let log = other.account_log(&account).unwrap();
    for sequence in 0..=log.sequence() {
        let record: Vec<u8> = other
            .store()
            .connection()
            .query_row(
                "SELECT record FROM account_records WHERE account = ?1 AND sequence = ?2",
                rusqlite::params![account.0.to_vec(), sequence as i64],
                |row| row.get(0),
            )
            .unwrap();
        let record = refmd_protocol::wire::decode(&record).unwrap();
        engine.add_account_record(account, &record).unwrap();
    }
}

fn role(engine: &Engine, workspace: Id, name: &str) -> Id {
    engine
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, role, _)| role == name)
        .unwrap()
        .0
}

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

    // Both admins add someone on the same last entry.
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
    assert!(
        carol.has_outbox(Scope::Workspace(workspace)).unwrap(),
        "conflict"
    );

    // Before catching up, nothing is stale yet.
    assert!(carol.rebuild_stale(workspace, 5).unwrap().is_empty());
    server
        .catch_up(&mut carol, Scope::Workspace(workspace))
        .unwrap();
    assert_eq!(
        carol.rebuild_stale(workspace, 5).unwrap(),
        vec![Rebuilt::Rebuilt]
    );
    server.sync(&mut carol).unwrap();
    assert!(!carol.has_outbox(Scope::Workspace(workspace)).unwrap());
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

    alice
        .change_members(workspace, Intent::RemoveMember { account: b }, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!members(&alice, workspace).contains(&b));
    let view = alice.workspace(&workspace).unwrap();
    assert_eq!(view.log().current().epoch(), 1);
    assert!(!view.log().current().needs_key_replacement());
    let versions = view.resource_keys(&document).unwrap();
    assert_eq!(versions.versions.iter().map(|v| v.version).max(), Some(1));

    // Edits continue under the new key, which the removed member lacks;
    // its device deleted what it held of the workspace (storage, section 7).
    alice
        .set_document_text(workspace, document, "after", 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let _ = server.catch_up(&mut bob, Scope::Workspace(workspace));
    assert_eq!(bob.workspace_key(workspace, 1).unwrap_or(None), None);
    assert_eq!(bob.workspace_key(workspace, 0).unwrap_or(None), None);
    assert!(
        bob.document_text(workspace, document)
            .unwrap_or_default()
            .is_empty()
    );

    // A member added later recovers the earlier epoch from the chain.
    let eve_log = alice.account_log(&e).unwrap().clone();
    alice.add_member(workspace, &eve_log, editor, 6).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut eve).unwrap();
    assert!(eve.workspace_key(workspace, 0).unwrap().is_some());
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

#[test]
fn invited_addresses_receive_the_remembered_role() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = role(&alice, workspace, "Editor");
    let viewer = role(&alice, workspace, "Viewer");
    assert_eq!(
        alice.invitation_role(workspace, "a@example.com").unwrap(),
        Some(editor)
    );
    alice
        .remember_invitation(workspace, "A@example.com ", viewer)
        .unwrap();
    assert_eq!(
        alice.invitation_role(workspace, "a@example.com").unwrap(),
        Some(viewer)
    );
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

    // Bob leaves without replacing keys he would then know.
    bob.change_members(workspace, Intent::RemoveMember { account: b }, 4)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    let state = alice.workspace(&workspace).unwrap().log().current().clone();
    assert!(state.needs_key_replacement());
    assert!(alice.replace_pending_keys(workspace, 5).unwrap());
    assert!(
        !alice.replace_pending_keys(workspace, 5).unwrap(),
        "queued once"
    );
    server.sync(&mut alice).unwrap();
    let state = alice.workspace(&workspace).unwrap().log().current();
    assert!(!state.needs_key_replacement());
    assert_eq!(state.epoch(), 1);
    assert_eq!(bob.workspace_key(workspace, 1).unwrap(), None);
    alice.remember_member_email(b, "bob@example.com").unwrap();
    assert_eq!(alice.member_email(b).as_deref(), Some("bob@example.com"));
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
