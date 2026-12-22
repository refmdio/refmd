//! Tests of moving documents and the trash.

use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error};

#[test]
fn moves_trashes_restores_and_purges_documents() {
    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let projects = alice
        .create_document(workspace, "Projects", KIND_FOLDER, None, 3)
        .unwrap();
    let archive = alice
        .create_document(workspace, "Archive", KIND_FOLDER, Some(projects), 3)
        .unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Quarterly goals", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    alice
        .move_document(workspace, plan, Some(archive), 4)
        .unwrap();
    let parent = |engine: &Engine, resource| {
        engine
            .documents(workspace)
            .unwrap()
            .into_iter()
            .find(|document| document.resource == resource)
            .and_then(|document| document.parent)
    };
    assert_eq!(parent(&alice, plan), Some(archive));
    // A folder cannot move beneath itself, and documents hold nothing.
    assert!(matches!(
        alice.move_document(workspace, projects, Some(archive), 4),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        alice.move_document(workspace, archive, Some(plan), 4),
        Err(Error::Refused(_))
    ));

    // Trashing a folder hides what is beneath it, in lists and search.
    alice.trash_document(workspace, projects, 5).unwrap();
    let listed: Vec<_> = alice
        .documents(workspace)
        .unwrap()
        .into_iter()
        .map(|document| document.resource)
        .collect();
    assert!(listed.is_empty(), "{listed:?}");
    assert!(alice.search("goals").unwrap().is_empty());
    assert_eq!(
        alice.trashed_documents(workspace).unwrap()[0].resource,
        projects
    );
    let requests = alice.pending_requests().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].event, "trash");
    alice.remove_request(requests[0].id).unwrap();

    alice.restore_document(workspace, projects, 6).unwrap();
    assert_eq!(alice.documents(workspace).unwrap().len(), 3);
    assert_eq!(alice.search("goals").unwrap()[0].resource, plan);
    assert!(matches!(
        alice.purge_document(workspace, plan),
        Err(Error::Refused(_))
    ));
    alice.trash_document(workspace, plan, 7).unwrap();
    alice.purge_document(workspace, plan).unwrap();
    let events: Vec<String> = alice
        .pending_requests()
        .unwrap()
        .into_iter()
        .map(|request| request.event)
        .collect();
    assert_eq!(events, ["restore", "trash", "purge"]);
    // Each request is signed by this device when it is sent.
    let request = &alice.pending_requests().unwrap()[2];
    let signed = alice
        .sign_server_request(workspace, plan, request.operation().unwrap(), None, 9)
        .unwrap();
    assert_eq!(
        signed.tbs.operation,
        refmd_protocol::sync::ServerOperation::Purge
    );
    assert_eq!((signed.tbs.resource, signed.tbs.created), (plan, 9));

    // Moves survive synchronization, and a purged resource is forgotten.
    server.sync(&mut alice).unwrap();
    alice.forget_document(workspace, plan).unwrap();
    assert!(alice.trashed_documents(workspace).unwrap().is_empty());
    assert_eq!(parent(&alice, archive), Some(projects));
}

fn engine_with_workspace() -> (
    LocalServer,
    Engine,
    refmd_protocol::wire::Id,
    refmd_protocol::wire::Id,
) {
    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    (server, alice, workspace, account)
}

/// The server accepts every queued request.
fn accept_requests(engine: &mut Engine) -> Vec<(String, refmd_protocol::wire::Id)> {
    let mut sent = Vec::new();
    for request in engine.pending_requests().unwrap() {
        engine.remove_request(request.id).unwrap();
        sent.push((request.event, request.resource));
    }
    sent
}

#[test]
fn trash_pushes_from_before_a_restore_raise_no_warning() {
    let (mut server, mut alice, workspace, account) = engine_with_workspace();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Trashed and restored within seconds; the server handled both.
    alice.trash_document(workspace, plan, 4).unwrap();
    accept_requests(&mut alice);
    alice.restore_document(workspace, plan, 5).unwrap();
    accept_requests(&mut alice);
    server.sync(&mut alice).unwrap();
    // The push the server queued after the trash arrives late.
    assert!(
        alice
            .reconcile_trash(workspace, &[(plan, account)])
            .unwrap()
            .is_empty()
    );
    assert!(alice.pending_requests().unwrap().is_empty());
    // The push after the restore no longer lists it.
    assert!(alice.reconcile_trash(workspace, &[]).unwrap().is_empty());
    // A mark that appears afterwards without a signed change is undone.
    assert_eq!(
        alice
            .reconcile_trash(workspace, &[(plan, account)])
            .unwrap(),
        vec![(plan, account)]
    );

    // A server that keeps listing a restored resource is caught after the
    // pushes that may be stale.
    let other = alice
        .create_document(workspace, "Other", KIND_MARKDOWN, None, 6)
        .unwrap();
    alice.trash_document(workspace, other, 7).unwrap();
    accept_requests(&mut alice);
    alice.restore_document(workspace, other, 8).unwrap();
    accept_requests(&mut alice);
    let mut warned = false;
    for _ in 0..4 {
        warned |= !alice
            .reconcile_trash(workspace, &[(other, account)])
            .unwrap()
            .is_empty();
        accept_requests(&mut alice);
    }
    assert!(warned);
}

#[test]
fn purging_a_folder_purges_what_is_beneath_it() {
    let (mut server, mut alice, workspace, _) = engine_with_workspace();
    let folder = alice
        .create_document(workspace, "Old", KIND_FOLDER, None, 3)
        .unwrap();
    let inner = alice
        .create_document(workspace, "Inner", KIND_FOLDER, Some(folder), 3)
        .unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let note = alice
        .create_document(workspace, "Note", KIND_MARKDOWN, Some(inner), 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice.trash_document(workspace, folder, 4).unwrap();
    // A document moved into the folder after it went to the trash.
    alice
        .move_document(workspace, plan, Some(folder), 5)
        .unwrap();
    accept_requests(&mut alice);
    server.sync(&mut alice).unwrap();

    alice.purge_document(workspace, folder).unwrap();
    let sent = accept_requests(&mut alice);
    // Each resource beneath is marked as in the trash, then purged, before
    // the folder.
    for resource in [inner, plan, note] {
        let trash = sent
            .iter()
            .position(|request| *request == ("trash".into(), resource));
        let purge = sent
            .iter()
            .position(|request| *request == ("purge".into(), resource));
        assert!(trash.unwrap() < purge.unwrap());
    }
    assert_eq!(sent.last(), Some(&("purge".to_owned(), folder)));
    server.sync(&mut alice).unwrap();

    alice.forget_document(workspace, folder).unwrap();
    assert!(alice.all_documents(workspace).unwrap().is_empty());
}

/// A workspace this device created stays listed from its creation through
/// the server's answer to the next catch-up (sync, section 6).
#[test]
fn a_new_workspace_stays_listed_while_it_is_sent() {
    use crate::Scope;
    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    let listed = |engine: &Engine| engine.workspaces().unwrap().len();
    assert_eq!(listed(&alice), 1);
    // A catch-up before the submission is sent, as when the channel joins.
    server
        .catch_up(&mut alice, Scope::Workspace(workspace))
        .unwrap();
    assert_eq!(listed(&alice), 1);
    // The server's answer, before any catch-up delivers the stored entry.
    server
        .flush(&mut alice, Scope::Workspace(workspace))
        .unwrap();
    assert_eq!(listed(&alice), 1);
    assert!(alice.known_workspaces().unwrap().contains(&workspace));
    server
        .catch_up(&mut alice, Scope::Workspace(workspace))
        .unwrap();
    assert_eq!(listed(&alice), 1);
    assert_eq!(alice.workspace_name(workspace).as_deref(), Some("Notes"));
}

#[test]
fn empty_trash_batches_nested_and_flat_items_in_order() {
    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let folder = alice
        .create_document(workspace, "Archive", "folder", None, 3)
        .unwrap();
    let child = alice
        .create_document(workspace, "Child", "document", Some(folder), 3)
        .unwrap();
    let loose = alice
        .create_document(workspace, "Loose", "document", None, 3)
        .unwrap();
    let kept = alice
        .create_document(workspace, "Kept", "document", None, 3)
        .unwrap();

    alice.trash_document(workspace, folder, 4).unwrap();
    alice.trash_document(workspace, loose, 4).unwrap();
    accept_requests(&mut alice);
    server.sync(&mut alice).unwrap();

    let count = alice.empty_trash(workspace).unwrap();
    assert_eq!(count, 3);
    let sent = accept_requests(&mut alice);
    let child_trash = sent
        .iter()
        .position(|r| *r == ("trash".into(), child))
        .unwrap();
    let child_purge = sent
        .iter()
        .position(|r| *r == ("purge".into(), child))
        .unwrap();
    let folder_purge = sent
        .iter()
        .position(|r| *r == ("purge".into(), folder))
        .unwrap();
    assert!(child_trash < child_purge);
    assert!(child_purge < folder_purge);
    assert!(sent.contains(&("purge".into(), loose)));
    assert!(!sent.iter().any(|(_, id)| *id == kept));

    alice
        .forget_documents_batch(workspace, &[child, folder, loose])
        .unwrap();
    let remaining: Vec<_> = alice
        .all_documents(workspace)
        .unwrap()
        .into_iter()
        .map(|d| d.resource)
        .collect();
    assert_eq!(remaining, vec![kept]);
}
