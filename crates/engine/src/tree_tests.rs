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
