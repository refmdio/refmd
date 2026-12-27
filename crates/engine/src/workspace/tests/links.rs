//! Tests of share links.

use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::keys::ShareLinkUrl;

use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Id};

fn active_key_ids(
    engine: &Engine,
    workspace: Id,
    resource: Id,
) -> std::collections::BTreeSet<refmd_protocol::wire::Hash> {
    engine
        .workspace(&workspace)
        .unwrap()
        .active_resource_key_ids(&resource)
}

fn wrapped(engine: &Engine, workspace: Id, resource: Id, link: Id) -> bool {
    let view = engine.workspace(&workspace).unwrap();
    let dag = view.resource_keys_v2(&resource).unwrap();
    let active = view.active_resource_key_ids(&resource);
    !active.is_empty() && active.iter().all(|id| dag.is_wrapped_for_link(id, &link))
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
    // The scheme follows the server's: development servers use plain HTTP.
    let local = alice
        .share_link_url(workspace, link, "http://localhost:4000")
        .unwrap()
        .unwrap();
    assert!(
        local.starts_with("http://localhost:4000/s/"),
        "{}",
        local.as_str()
    );
    assert!(local.ends_with(&url["https://refmd.example".len()..]));
    let secure = alice
        .share_link_url(workspace, link, "https://refmd.example/")
        .unwrap()
        .unwrap();
    assert_eq!(secure.as_str(), url.as_str());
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
    // link no longer receives; moving one in wraps it. Even an un-synced edit
    // queued under the pre-move key before `move_document` is admitted cleanly
    // ahead of the key rotation and replicated to collaborators along with the
    // updated parent metadata.
    let (mut bob, bob_id) = crate::testing::person(&mut server);
    crate::testing::learn(&mut alice, &bob);
    let editor = crate::testing::role(&alice, workspace, "Editor");
    let bob_log = alice.account_log(&bob_id).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 5).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    let before = active_key_ids(&alice, workspace, plan);
    alice
        .set_document_text(workspace, plan, "offline before move", 6)
        .unwrap();
    alice.move_document(workspace, plan, None, 6).unwrap();
    alice
        .move_document(workspace, private, Some(shared), 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    assert_eq!(
        bob.document_text(workspace, plan).unwrap(),
        "offline before move"
    );
    let bob_docs = bob.documents(workspace).unwrap();
    assert_eq!(
        bob_docs
            .iter()
            .find(|d| d.resource == plan)
            .and_then(|d| d.parent),
        None
    );
    assert_eq!(
        bob_docs
            .iter()
            .find(|d| d.resource == private)
            .and_then(|d| d.parent),
        Some(shared)
    );
    assert_ne!(active_key_ids(&alice, workspace, plan), before);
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
    let covered = active_key_ids(&alice, workspace, notes);
    alice.revoke_share_link(workspace, link, 8).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.share_links(workspace).unwrap().is_empty());
    assert_ne!(active_key_ids(&alice, workspace, notes), covered);
    let view = alice.workspace(&workspace).unwrap();
    let active = view.active_resource_key_ids(&notes);
    let dag = view.resource_keys_v2(&notes).unwrap();
    assert!(!active.is_empty());
    assert!(active.iter().all(|id| !dag.is_wrapped_for_link(id, &link)));
    alice
        .set_document_text(workspace, notes, "still editable", 9)
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(workspace, notes).unwrap(),
        "still editable"
    );
}

#[test]
fn the_creator_wraps_documents_that_others_add_to_a_shared_folder() {
    let mut server = LocalServer::default();
    let engine =
        || Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let mut bob = engine();
    let b = bob.create_account(1).unwrap().account;
    server.sync(&mut bob).unwrap();
    for record in bob.account_records(b).unwrap() {
        alice.add_account_record(b, &record).unwrap();
    }
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, editor, 3).unwrap();
    let shared = alice
        .create_document(workspace, "Shared", KIND_FOLDER, None, 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let link = alice
        .create_share_link(workspace, shared, ShareLevel::Edit, None, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();

    server.sync(&mut bob).unwrap();
    let added = bob
        .create_document(workspace, "From Bob", KIND_MARKDOWN, Some(shared), 5)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(!wrapped(&alice, workspace, added, link));
    assert!(alice.wrap_uncovered(workspace, 6).unwrap());
    server.sync(&mut alice).unwrap();
    assert!(wrapped(&alice, workspace, added, link));
    assert!(!alice.wrap_uncovered(workspace, 7).unwrap(), "nothing left");
}

/// A link can limit its guests, and a guest invitation is a link for one
/// named guest, whose name members read and the server does not.
#[test]
fn links_limit_their_guests_and_invitations_name_their_guest() {
    use crate::LinkOptions;

    let mut server = LocalServer::default();
    let open =
        || Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    let (mut alice, mut bob) = (open(), open());
    alice.create_account(1).unwrap();
    let b = bob.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    for record in bob.account_records(b).unwrap() {
        alice.add_account_record(b, &record).unwrap();
    }
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &log, editor, 3).unwrap();
    server.sync(&mut alice).unwrap();

    let limited = alice
        .create_share_link_with(
            workspace,
            plan,
            ShareLevel::View,
            LinkOptions {
                expires: Some(9_000),
                guest_limit: Some(3),
                invitee_name: None,
            },
            4,
        )
        .unwrap();
    // The session sends each change as it is made.
    server.sync(&mut alice).unwrap();
    let invitation = alice
        .create_share_link_with(
            workspace,
            plan,
            ShareLevel::Comment,
            LinkOptions {
                invitee_name: Some("  Carol (reviewer) ".into()),
                ..LinkOptions::default()
            },
            4,
        )
        .unwrap();
    // A link admits at least one guest, and a name has a bounded length.
    for options in [
        LinkOptions {
            guest_limit: Some(0),
            ..LinkOptions::default()
        },
        LinkOptions {
            invitee_name: Some("x".repeat(257)),
            ..LinkOptions::default()
        },
    ] {
        assert!(
            alice
                .create_share_link_with(workspace, plan, ShareLevel::View, options, 4)
                .is_err()
        );
    }
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    // Every member sees the limits, and reads the invited guest's name.
    for engine in [&alice, &bob] {
        let links = engine.share_links(workspace).unwrap();
        let find = |link| links.iter().find(|summary| summary.link == link).unwrap();
        let limited = find(limited);
        assert_eq!(
            (limited.guest_limit, limited.expires),
            (Some(3), Some(9_000))
        );
        assert_eq!(limited.invitee_name, None);
        let invitation = find(invitation);
        assert_eq!(invitation.guest_limit, Some(1));
        assert_eq!(invitation.invitee_name.as_deref(), Some("Carol (reviewer)"));
        assert_eq!(invitation.level, ShareLevel::Comment);
    }
    // The name is encrypted in what the server stores.
    let state = alice.workspace(&workspace).unwrap().current_state();
    let stored = state.links.get(&invitation).unwrap();
    let refmd_protocol::federation::ResolvedMetadata::V2(name) =
        stored.invitee_name.as_ref().unwrap()
    else {
        panic!("expected v2 encrypted invitee name");
    };
    assert!(
        !name
            .ciphertext
            .ciphertext
            .windows(5)
            .any(|window| window == b"Carol")
    );
}

#[test]
fn change_share_link_updates_expiry_and_guest_limit() {
    let mut server = LocalServer::default();
    let mut alice =
        Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let link = alice
        .create_share_link_with(
            workspace,
            doc,
            ShareLevel::View,
            crate::LinkOptions {
                expires: Some(5_000),
                guest_limit: Some(2),
                invitee_name: None,
            },
            4,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Zero guest limit is refused.
    assert!(
        alice
            .change_share_link(workspace, link, Some(10_000), Some(0), 5)
            .is_err()
    );

    // Updating expiry and guest limit succeeds without revoking the link.
    alice
        .change_share_link(workspace, link, Some(20_000), Some(5), 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let links = alice.share_links(workspace).unwrap();
    let summary = links.iter().find(|item| item.link == link).unwrap();
    assert_eq!(summary.expires, Some(20_000));
    assert_eq!(summary.guest_limit, Some(5));

    // Clearing both expiry and guest limit also works.
    alice
        .change_share_link(workspace, link, None, None, 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let links = alice.share_links(workspace).unwrap();
    let summary = links.iter().find(|item| item.link == link).unwrap();
    assert_eq!(summary.expires, None);
    assert_eq!(summary.guest_limit, None);
}
