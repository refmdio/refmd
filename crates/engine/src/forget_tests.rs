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

/// A device that was offline while its account was removed is refused the
/// channel when it connects and told of the removal: it verifies the
/// entries from its cursor and deletes the workspace.
#[test]
fn a_device_offline_when_removed_deletes_the_workspace_when_it_connects() {
    let Setup {
        mut server,
        mut alice,
        mut bob,
        b,
        team,
        other,
        ..
    } = setup();
    let cursor = bob.cursor(crate::Scope::Workspace(team)).unwrap();
    // While Bob's device is offline: a new member, whose account Bob's
    // device does not know, and Bob's removal.
    let mut carol = engine();
    let c = carol.create_account(1).unwrap().account;
    server.sync(&mut carol).unwrap();
    for record in carol.account_records(c).unwrap() {
        alice.add_account_record(c, &record).unwrap();
    }
    let editor = alice
        .roles(team)
        .unwrap()
        .into_iter()
        .find(|(_, role, _)| role == "Editor")
        .unwrap()
        .0;
    let log = alice.account_log(&c).unwrap().clone();
    alice.add_member(team, &log, editor, 7).unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .change_members(team, Intent::RemoveMember { account: b }, 8)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();

    // What the server tells Bob's device: entries only, ending with the
    // removal, and the records of Carol's account, which it lacks.
    let (entries, accounts) = server.removal(team, b, cursor).unwrap();
    assert!(entries.objects.len() >= 2);
    assert!(entries.objects.iter().all(|stored| stored.position > cursor
        && matches!(
            stored.object.parse(),
            Ok(refmd_protocol::sync::AnyObject::AuthorizationEntryV2(_))
        )));
    assert!(accounts.iter().any(|(account, _)| *account == c));
    // Nothing for a device that was not a member at its cursor, or for
    // another account.
    assert!(server.removal(team, b, 0).is_none());
    assert!(server.removal(team, b, 1).is_none());
    assert!(server.removal(team, c, cursor).is_none());

    let changes = server.sync(&mut bob).unwrap();
    assert!(changes.removed.contains(&team), "{changes:?}");
    assert_eq!(held(&bob, team), Vec::<(String, i64)>::new());
    assert!(!held(&bob, other).is_empty());
}

/// Entries that do not remove the account, or that do not verify, change
/// nothing, whatever the server claims.
#[test]
fn a_removal_the_log_does_not_show_changes_nothing() {
    let Setup {
        mut server,
        mut alice,
        mut bob,
        b,
        team,
        ..
    } = setup();
    let cursor = bob.cursor(crate::Scope::Workspace(team)).unwrap();
    alice
        .change_members(team, Intent::RemoveMember { account: b }, 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let (mut entries, accounts) = server.removal(team, b, cursor).unwrap();

    // The removing entry, tampered with.
    let mut forged = entries.clone();
    let last = forged.objects.last_mut().unwrap();
    let mut bytes = refmd_protocol::wire::encode(&last.object);
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    if let Ok(object) = refmd_protocol::wire::decode(&bytes) {
        last.object = object;
    }
    let changes = bob.take_in_removal(team, &forged, &accounts, 9).unwrap();
    assert!(changes.removed.is_empty());
    assert!(bob.workspace(&team).is_some());

    // Entries before the removal only.
    entries.objects.pop();
    let changes = bob.take_in_removal(team, &entries, &accounts, 9).unwrap();
    assert!(changes.removed.is_empty());
    assert!(bob.workspace(&team).is_some());
    assert_eq!(bob.search("quay").unwrap().len(), 1);
}

/// The refusal as the server sends it, JSON with base64 batches, is parsed
/// and taken in; another refusal changes nothing.
#[test]
fn the_server_s_removal_refusal_is_taken_in() {
    use base64ct::{Base64, Base64UrlUnpadded, Encoding as _};
    use refmd_protocol::sync::{AnyObject, ObjectBatch, StoredObject};

    let Setup {
        mut server,
        mut alice,
        mut bob,
        b,
        team,
        ..
    } = setup();
    let cursor = bob.cursor(crate::Scope::Workspace(team)).unwrap();
    alice
        .change_members(team, Intent::RemoveMember { account: b }, 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let (entries, accounts) = server.removal(team, b, cursor).unwrap();
    let refusal = serde_json::json!({
        "reason": "removed",
        "entries": Base64::encode_string(&refmd_protocol::wire::encode(&entries)),
        "accounts": accounts.iter().map(|(account, records)| serde_json::json!({
            "account": Base64UrlUnpadded::encode_string(&account.0),
            "records": Base64::encode_string(&refmd_protocol::wire::encode(&ObjectBatch {
                objects: records.iter().enumerate().map(|(index, record)| StoredObject {
                    position: index as u64 + 1,
                    stored: 0,
                    object: AnyObject::AccountRecord(record.clone()).to_object(),
                }).collect(),
                caught_up: true,
            })),
        })).collect::<Vec<_>>(),
    });
    let forbidden = serde_json::json!({ "reason": "forbidden" });
    assert!(bob.take_in_refusal(team, &forbidden, 7).unwrap().is_empty());
    assert!(bob.workspace(&team).is_some());
    let changes = bob.take_in_refusal(team, &refusal, 7).unwrap();
    assert!(changes.removed.contains(&team));
    assert_eq!(held(&bob, team), Vec::<(String, i64)>::new());
}

/// Writes the submissions that the server's test of removal refusals
/// replays, when `REFMD_REMOVAL_SCENARIO` names the output file:
///
/// ```text
/// REFMD_REMOVAL_SCENARIO=$PWD/test/fixtures/removal_scenario.json \
///   cargo test -p refmd-engine --lib -- --ignored write_removal_scenario
/// ```
///
/// Alice creates a workspace and adds Bob, whose device is caught up then;
/// she writes a document, adds Dave, and removes Bob. Carol never joins.
#[test]
#[ignore = "writes a fixture"]
fn write_removal_scenario() {
    use base64ct::{Base64, Encoding as _};

    let Ok(path) = std::env::var("REFMD_REMOVAL_SCENARIO") else {
        return;
    };
    let mut steps: Vec<serde_json::Value> = Vec::new();
    // Syncs an engine with the server, recording each submission the server
    // admitted, in order, with its label.
    let mut sync = |server: &mut LocalServer, engine: &mut Engine, label: &str| {
        let mut queued = Vec::new();
        for scope in engine.scopes_with_outbox().unwrap() {
            for item in crate::outbox::pending(engine.store().connection(), scope).unwrap() {
                queued.push((scope, item));
            }
        }
        server.sync(engine).unwrap();
        let left: Vec<i64> = engine
            .scopes_with_outbox()
            .unwrap()
            .into_iter()
            .flat_map(|scope| crate::outbox::pending(engine.store().connection(), scope).unwrap())
            .map(|item| item.id)
            .collect();
        for (scope, item) in queued {
            if left.contains(&item.id) {
                continue;
            }
            let (kind, id) = match scope {
                crate::Scope::Account(id) => ("account", id),
                crate::Scope::Workspace(id) => ("workspace", id),
            };
            let types: Vec<u16> = item
                .submission
                .objects
                .iter()
                .map(|object| object.object_type.value())
                .collect();
            steps.push(serde_json::json!({
                "scope": kind,
                "id": Base64::encode_string(&id.0),
                "label": label,
                "types": types,
                "submission": Base64::encode_string(&refmd_protocol::wire::encode(&item.submission)),
            }));
        }
    };
    let mut server = LocalServer::default();
    let mut person = |server: &mut LocalServer, label: &str| {
        let mut engine = engine();
        let account = engine.create_account(1).unwrap().account;
        sync(server, &mut engine, label);
        (engine, account)
    };
    let (mut alice, a) = person(&mut server, "owner");
    let (mut bob, b) = person(&mut server, "member");
    let (_carol, c) = person(&mut server, "stranger");
    let (dave, d) = person(&mut server, "later");
    let _ = &mut bob;
    for (other, account) in [(&bob, b), (&dave, d)] {
        for record in other.account_records(account).unwrap() {
            alice.add_account_record(account, &record).unwrap();
        }
    }
    let workspace = alice.create_workspace("Team", 2).unwrap();
    sync(&mut server, &mut alice, "created");
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, role, _)| role == "Editor")
        .unwrap()
        .0;
    let log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &log, editor, 3).unwrap();
    sync(&mut server, &mut alice, "member_added");
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice.set_document_text(workspace, plan, "Plan", 4).unwrap();
    sync(&mut server, &mut alice, "content");
    let log = alice.account_log(&d).unwrap().clone();
    alice.add_member(workspace, &log, editor, 5).unwrap();
    sync(&mut server, &mut alice, "later_added");
    alice
        .change_members(workspace, Intent::RemoveMember { account: b }, 6)
        .unwrap();
    sync(&mut server, &mut alice, "removed");
    sync(&mut server, &mut alice, "after_removal");

    let scenario = serde_json::json!({
        "owner": Base64::encode_string(&a.0),
        "member": Base64::encode_string(&b.0),
        "stranger": Base64::encode_string(&c.0),
        "later": Base64::encode_string(&d.0),
        "workspace": Base64::encode_string(&workspace.0),
        "steps": steps,
    });
    std::fs::write(
        path,
        serde_json::to_string_pretty(&scenario).unwrap() + "\n",
    )
    .unwrap();
}

#[test]
fn owner_deletes_workspace_and_every_member_forgets_it() {
    let Setup {
        mut server,
        mut alice,
        mut bob,
        team,
        other,
        plan,
        ..
    } = setup();
    assert!(alice.is_owner(team));
    assert!(alice.can_delete_workspace(team));
    assert!(alice.is_last_owner(team));
    assert!(!bob.is_owner(team));
    assert!(!bob.can_delete_workspace(team));

    // A non-owner cannot delete the workspace.
    assert!(bob.delete_workspace(team, 6).is_err());

    // The owner deletes the workspace.
    alice.delete_workspace(team, 6).unwrap();
    let alice_changes = server.sync(&mut alice).unwrap();
    assert!(alice_changes.removed.contains(&team));
    assert!(alice.workspace(&team).is_none());
    assert_eq!(held(&alice, team), Vec::<(String, i64)>::new());

    // Other members forget the workspace and see a WorkspaceDeleted notice.
    let bob_changes = server.sync(&mut bob).unwrap();
    assert!(bob_changes.removed.contains(&team));
    assert!(bob.workspace(&team).is_none());
    assert_eq!(held(&bob, team), Vec::<(String, i64)>::new());
    assert!(bob.document_text(team, plan).unwrap_or_default().is_empty());
    assert!(!held(&bob, other).is_empty());

    let deleted_notices: Vec<_> = bob
        .notifications()
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == NotificationKind::WorkspaceDeleted)
        .collect();
    assert_eq!(deleted_notices.len(), 1);
    assert_eq!(deleted_notices[0].excerpt, "Team");
}

#[test]
fn owner_can_promote_transfer_ownership_and_leave() {
    let Setup {
        mut server,
        mut alice,
        mut bob,
        b,
        team,
        ..
    } = setup();
    let a = alice.account().unwrap().unwrap();
    let admin = alice
        .roles(team)
        .unwrap()
        .into_iter()
        .find(|(_, role, _)| role == "Admin")
        .unwrap()
        .0;

    // Sole owner cannot leave.
    assert!(alice.is_last_owner(team));
    assert!(
        alice
            .change_members(team, Intent::RemoveMember { account: a }, 6)
            .is_err()
    );

    // Atomic transfer: bob becomes Owner, alice becomes Admin.
    alice.transfer_ownership(team, b, admin, 6).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    assert!(!alice.is_owner(team));
    assert!(bob.is_owner(team));
    assert!(bob.is_last_owner(team));
    assert_eq!(bob.owner_count(team), 1);

    // Bob can promote alice back to co-owner.
    bob.promote_to_owner(team, a, 7).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.owner_count(team), 2);
    assert!(!alice.is_last_owner(team));
    assert!(!bob.is_last_owner(team));

    // Now alice can leave the workspace because bob remains an owner.
    alice
        .change_members(team, Intent::RemoveMember { account: a }, 8)
        .unwrap();
    let alice_changes = server.sync(&mut alice).unwrap();
    assert!(alice_changes.removed.contains(&team));
    assert!(alice.workspace(&team).is_none());

    server.sync(&mut bob).unwrap();
    assert!(bob.is_last_owner(team));
}

#[test]
fn acknowledged_workspace_deletion_and_forbidden_refusal_clean_up_deleted_workspace() {
    use crate::Scope;
    use refmd_protocol::sync::{ObjectBatch, StoredObject};

    let Setup {
        mut server,
        mut alice,
        mut bob,
        team,
        other,
        ..
    } = setup();

    // 1) Acknowledging a workspace deletion forgets it immediately even if the
    //    channel closes before the echoed caught-up batch arrives.
    alice.delete_workspace(team, 6).unwrap();
    let queued = crate::outbox::pending(alice.store().connection(), Scope::Workspace(team))
        .unwrap()
        .remove(0);
    server.flush(&mut alice, Scope::Workspace(team)).unwrap();
    assert!(alice.workspace(&team).is_none());
    assert!(!alice.known_workspaces().unwrap().contains(&team));
    assert!(
        !alice
            .workspaces()
            .unwrap()
            .iter()
            .any(|w| w.workspace == team)
    );

    // 2) If another device receives the DeleteWorkspace entry without a
    //    caught_up batch, `workspaces()` already hides it and a subsequent
    //    `forbidden` join refusal cleans up the local data while leaving
    //    active workspaces untouched.
    let next_pos = bob.cursor(Scope::Workspace(team)).unwrap() + 1;
    let partial = ObjectBatch {
        objects: queued
            .submission
            .objects
            .into_iter()
            .enumerate()
            .map(|(i, object)| StoredObject {
                position: next_pos + i as u64,
                stored: 6,
                object,
            })
            .collect(),
        caught_up: false,
    };
    bob.ingest(Scope::Workspace(team), &partial).unwrap();
    assert!(
        !bob.workspaces()
            .unwrap()
            .iter()
            .any(|w| w.workspace == team)
    );
    let forbidden = serde_json::json!({"reason": "forbidden"});
    let active_noop = bob.take_in_refusal(other, &forbidden, 10).unwrap();
    assert!(active_noop.is_empty());
    assert!(bob.workspace(&other).is_some());

    let cleaned = bob.take_in_refusal(team, &forbidden, 10).unwrap();
    assert!(cleaned.removed.contains(&team));
    assert!(bob.workspace(&team).is_none());
    assert!(!bob.known_workspaces().unwrap().contains(&team));
}
