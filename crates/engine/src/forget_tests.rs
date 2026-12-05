//! Tests of deleting a workspace this device lost.

use refmd_protocol::authorization::ShareLevel;

use crate::document::KIND_MARKDOWN;
use crate::members::Intent;
use crate::notifications::NotificationKind;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Id};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

/// Alice's workspace "Team" with a document, a tag, a share link, and an
/// audit seed, and a second workspace "Other"; Bob is a member of both.
struct Setup {
    server: LocalServer,
    alice: Engine,
    bob: Engine,
    b: Id,
    team: Id,
    other: Id,
    plan: Id,
}

fn setup() -> Setup {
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
    let mut workspaces = Vec::new();
    for name in ["Team", "Other"] {
        let workspace = alice.create_workspace(name, 2).unwrap();
        server.sync(&mut alice).unwrap();
        let editor = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, role, _)| role == "Editor")
            .unwrap()
            .0;
        let log = alice.account_log(&b).unwrap().clone();
        alice.add_member(workspace, &log, editor, 3).unwrap();
        server.sync(&mut alice).unwrap();
        workspaces.push(workspace);
    }
    let (team, other) = (workspaces[0], workspaces[1]);
    let plan = alice
        .create_document(team, "Zanzibar plan", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice
        .set_document_text(team, plan, "Meet at the quay in zanzibar", 4)
        .unwrap();
    alice
        .set_document_tags(team, plan, &["secret".to_owned()], 4)
        .unwrap();
    let notes = alice
        .create_document(other, "Other notes", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice
        .set_document_text(other, notes, "Unrelated zanzibar notes", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    for _ in 0..2 {
        server.sync(&mut bob).unwrap();
    }
    // Bob shares a link of his own, so that he holds its secret.
    bob.create_share_link(team, plan, ShareLevel::View, None, 5)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(bob.search("zanzibar").unwrap().len(), 2);
    Setup {
        server,
        alice,
        bob,
        b,
        team,
        other,
        plan,
    }
}

/// The rows the device still holds of a workspace, by table.
fn held(engine: &Engine, workspace: Id) -> Vec<(String, i64)> {
    let connection = engine.store().connection();
    let id = workspace.0.to_vec();
    let mut tables: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND sql LIKE '%workspace BLOB%'",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables.retain(|table| table != "header_sequences");
    let mut held: Vec<(String, i64)> = tables
        .into_iter()
        .map(|table| {
            let count = connection
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE workspace = ?1"),
                    [&id],
                    |row| row.get(0),
                )
                .unwrap();
            (table, count)
        })
        .collect();
    for table in ["objects", "cursors", "outbox"] {
        let count = connection
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE scope_kind = 1 AND scope_id = ?1"),
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        held.push((table.to_owned(), count));
    }
    let search = connection
        .query_row(
            "SELECT count(*) FROM search WHERE workspace = ?1",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    held.push(("search".to_owned(), search));
    held.retain(|(_, count)| *count > 0);
    held
}

fn link_secrets(engine: &Engine) -> i64 {
    engine
        .store()
        .connection()
        .query_row(
            "SELECT count(*) FROM secrets WHERE name LIKE 'link.%'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn a_removed_member_s_device_deletes_the_workspace_and_says_so_once() {
    let Setup {
        mut server,
        mut alice,
        mut bob,
        b,
        team,
        other,
        plan,
    } = setup();
    assert!(!held(&bob, team).is_empty());
    assert_eq!(link_secrets(&bob), 1);

    alice
        .change_members(team, Intent::RemoveMember { account: b }, 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let changes = server.sync(&mut bob).unwrap();
    assert!(changes.removed.contains(&team), "{changes:?}");
    assert!(changes.workspaces.contains(&team));

    // Nothing of the workspace is left, and nothing of it is found.
    assert_eq!(held(&bob, team), Vec::<(String, i64)>::new());
    assert_eq!(link_secrets(&bob), 0);
    assert!(bob.workspace(&team).is_none());
    let names: Vec<_> = bob
        .workspaces()
        .unwrap()
        .into_iter()
        .map(|workspace| workspace.workspace)
        .collect();
    assert_eq!(names, vec![other]);
    let found = bob.search("zanzibar").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].workspace, other);
    assert!(bob.document_text(team, plan).unwrap_or_default().is_empty());

    // The other workspace is untouched.
    assert!(!held(&bob, other).is_empty());

    // The user is told once, by the workspace's name.
    let told = |engine: &Engine| {
        engine
            .notifications()
            .unwrap()
            .into_iter()
            .filter(|item| item.kind == NotificationKind::RemovedFromWorkspace)
            .collect::<Vec<_>>()
    };
    let notices = told(&bob);
    assert_eq!(notices.len(), 1);
    assert_eq!(
        (notices[0].excerpt.as_str(), notices[0].read),
        ("Team", false)
    );
    bob.mark_notifications_read(&[notices[0].id.clone()])
        .unwrap();
    assert!(told(&bob)[0].read);
    // Synchronizing again changes nothing.
    assert!(server.sync(&mut bob).unwrap().removed.is_empty());

    // Added again, the device starts from nothing and catches up.
    let editor = alice
        .roles(team)
        .unwrap()
        .into_iter()
        .find(|(_, role, _)| role == "Editor")
        .unwrap()
        .0;
    let log = alice.account_log(&b).unwrap().clone();
    alice.add_member(team, &log, editor, 7).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();
    for _ in 0..3 {
        server.sync(&mut bob).unwrap();
    }
    assert!(bob.workspace(&team).is_some());
    assert_eq!(
        bob.document_text(team, plan).unwrap(),
        "Meet at the quay in zanzibar"
    );
    assert_eq!(bob.search("zanzibar").unwrap().len(), 2);
}

#[test]
fn a_member_who_leaves_deletes_the_workspace() {
    let Setup {
        mut server,
        mut bob,
        b,
        team,
        other,
        ..
    } = setup();
    bob.change_members(team, Intent::RemoveMember { account: b }, 6)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(held(&bob, team), Vec::<(String, i64)>::new());
    assert!(!held(&bob, other).is_empty());
    assert_eq!(bob.search("quay").unwrap().len(), 0);
}
