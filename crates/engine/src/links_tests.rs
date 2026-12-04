//! Tests of share links.

use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::keys::ShareLinkUrl;

use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Id};

fn version(engine: &Engine, workspace: Id, resource: Id) -> u64 {
    engine
        .workspace(&workspace)
        .unwrap()
        .resource_keys(&resource)
        .unwrap()
        .versions
        .iter()
        .map(|version| version.version)
        .max()
        .unwrap()
}

fn wrapped(engine: &Engine, workspace: Id, resource: Id, link: Id) -> bool {
    let versions = engine
        .workspace(&workspace)
        .unwrap()
        .resource_keys(&resource)
        .unwrap();
    versions.is_wrapped_for(link, version(engine, workspace, resource))
}

#[test]
fn links_wrap_what_they_cover_and_revocation_replaces_keys() {
    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let shared = alice
        .create_document(workspace, "Shared", KIND_FOLDER, None, 3)
        .unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, Some(shared), 3)
        .unwrap();
    let private = alice
        .create_document(workspace, "Private", KIND_MARKDOWN, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.can_share(workspace));

    let link = alice
        .create_share_link(workspace, shared, ShareLevel::View, None, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let links = alice.share_links(workspace).unwrap();
    assert_eq!(links.len(), 1);
    assert!(links[0].has_secret);
    assert_eq!(links[0].resource, shared);
    let url = alice
        .share_link_url(workspace, link, "refmd.example")
        .unwrap()
        .unwrap();
    let parsed = ShareLinkUrl::parse(&url).unwrap();
    assert_eq!((parsed.workspace, parsed.link), (workspace, link));
    assert!(url.starts_with("https://refmd.example/s/"));
    assert!(wrapped(&alice, workspace, shared, link));
    assert!(wrapped(&alice, workspace, plan, link));
    assert!(!wrapped(&alice, workspace, private, link));

    // A document created in the shared folder is wrapped for the link.
    let notes = alice
        .create_document(workspace, "Notes", KIND_MARKDOWN, Some(shared), 5)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(wrapped(&alice, workspace, notes, link));

    // Moving a document out of the shared folder replaces its key, which the
    // link no longer receives; moving one in wraps it.
    let before = version(&alice, workspace, plan);
    alice.move_document(workspace, plan, None, 6).unwrap();
    alice
        .move_document(workspace, private, Some(shared), 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(version(&alice, workspace, plan), before + 1);
    assert!(!wrapped(&alice, workspace, plan, link));
    assert!(wrapped(&alice, workspace, private, link));
    alice
        .set_document_text(workspace, plan, "after the move", 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(workspace, plan).unwrap(),
        "after the move"
    );

    // Revoking the link replaces the keys it covered.
    let covered = version(&alice, workspace, notes);
    alice.revoke_share_link(workspace, link, 8).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.share_links(workspace).unwrap().is_empty());
    assert_eq!(version(&alice, workspace, notes), covered + 1);
    let state = alice.workspace(&workspace).unwrap().log().current().clone();
    let versions = alice
        .workspace(&workspace)
        .unwrap()
        .resource_keys(&notes)
        .unwrap()
        .clone();
    assert!(!versions.needs_new_version(&state));
    alice
        .set_document_text(workspace, notes, "still editable", 9)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(workspace, notes).unwrap(),
        "still editable"
    );
}
