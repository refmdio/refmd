//! A guest reads and edits through its link channel, with a member's engine
//! and the server held in memory.

use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::keys::{GuestCertificate, ShareLinkUrl};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::{Id, decode};

use super::{GuestEngine, LinkSecret};
use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error, Scope, outbox};

fn store() -> Store {
    Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()
}

/// Opens a link as a guest and registers it, as `POST /api/guests` does.
fn join(server: &mut LocalServer, member: &Engine, workspace: Id, link: Id) -> GuestEngine {
    let url = member
        .share_link_url(workspace, link, "refmd.example")
        .unwrap()
        .unwrap();
    let parsed = ShareLinkUrl::parse(&url).unwrap();
    let secret = LinkSecret::new(parsed.workspace, parsed.link, *parsed.secret);
    let state = member.workspace(&workspace).unwrap().current_state();
    let shared = &state.links[&link];
    let guest = GuestEngine::create(store(), &secret, shared.level, shared.expires).unwrap();
    let certificate: GuestCertificate = decode(&guest.certificate_bytes()).unwrap();
    assert!(server.submit(
        Scope::Workspace(workspace),
        &Submission {
            objects: vec![AnyObject::GuestCertificate(certificate).to_object()],
        },
    ));
    guest
}

/// Delivers what the guest's link channel holds after its cursor, with the
/// account logs of the workspace's principals.
fn catch_up(server: &LocalServer, guest: &mut GuestEngine) {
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

/// Sends the guest's queued changes.
fn flush(server: &mut LocalServer, guest: &GuestEngine) {
    let scope = Scope::Workspace(guest.workspace());
    for item in outbox::pending(guest.store().connection(), scope).unwrap() {
        assert!(server.submit(scope, &item.submission), "the server refused");
        outbox::remove(guest.store().connection(), item.id).unwrap();
    }
}

#[test]
fn a_guest_reads_and_edits_what_its_link_shares() {
    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let folder = alice
        .create_document(workspace, "Shared", KIND_FOLDER, None, 3)
        .unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, Some(folder), 4)
        .unwrap();
    let private = alice
        .create_document(workspace, "Private", KIND_MARKDOWN, None, 5)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Hello", 6)
        .unwrap();
    alice
        .set_document_text(workspace, private, "Secret", 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let link = alice
        .create_share_link(workspace, folder, ShareLevel::Edit, None, 8)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let mut guest = join(&mut server, &alice, workspace, link);
    catch_up(&server, &mut guest);
    assert_eq!(guest.shared_resource(), Some(folder));
    assert_eq!(guest.level(), ShareLevel::Edit);
    let titles: Vec<String> = guest
        .documents()
        .unwrap()
        .into_iter()
        .map(|document| document.title)
        .collect();
    assert_eq!(titles, vec!["Plan".to_owned(), "Shared".to_owned()]);
    assert_eq!(guest.document_text(plan).unwrap(), "Hello");
    assert!(
        guest.document_text(private).unwrap().is_empty(),
        "resources the link does not cover stay unreadable"
    );

    // The guest's edits and display name reach the member.
    assert!(guest.set_document_text(plan, "Hello from Ada", 9).unwrap());
    guest.set_display_name("Ada", 10).unwrap();
    flush(&mut server, &guest);
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.document_text(workspace, plan).unwrap(),
        "Hello from Ada"
    );
    catch_up(&server, &mut guest);
    assert_eq!(
        guest
            .guest_names()
            .unwrap()
            .get(&guest.certificate_hash())
            .map(String::as_str),
        Some("Ada")
    );

    // Members and guests see each other's selections.
    let mut generations = crate::presence::Generations::default();
    let sealed = alice
        .seal_presence(workspace, plan, 0, 5, 1, &mut generations)
        .unwrap();
    let peer = guest.open_presence(plan, &sealed).unwrap();
    assert_eq!((peer.anchor, peer.head), (0, 5));
    assert_eq!(
        peer.sender,
        crate::presence::Sender::Member {
            account: alice.account().unwrap().unwrap(),
            email: None
        }
    );
    // A member that published a name is named by it in its presence, which
    // the guest shows as a member's name.
    alice.set_display_name("Alice Liddell", 11).unwrap();
    let sealed = alice
        .seal_presence(workspace, plan, 0, 5, 12, &mut generations)
        .unwrap();
    assert_eq!(
        guest.open_presence(plan, &sealed).unwrap().sender,
        crate::presence::Sender::StatedMember {
            account: alice.account().unwrap().unwrap(),
            name: "Alice Liddell".into()
        }
    );
    let mut guest_generations = crate::presence::Generations::default();
    let sealed = guest
        .seal_presence(plan, 6, 6, 2, &mut guest_generations)
        .unwrap();
    let seen = alice.open_presence(workspace, plan, &sealed).unwrap();
    assert_eq!(
        (seen.anchor, seen.sender),
        (
            6,
            crate::presence::Sender::Guest {
                name: Some("Ada".into())
            }
        )
    );
    assert!(guest.open_presence(plan, &sealed).is_err(), "own presence");

    // A document a member adds to the shared folder is wrapped for the link.
    let notes = alice
        .create_document(workspace, "Notes", KIND_MARKDOWN, Some(folder), 11)
        .unwrap();
    alice
        .set_document_text(workspace, notes, "More", 12)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice.wrap_uncovered(workspace, 13).unwrap();
    server.sync(&mut alice).unwrap();
    catch_up(&server, &mut guest);
    assert_eq!(guest.document_text(notes).unwrap(), "More");

    // A view link reads but does not edit.
    let viewing = alice
        .create_share_link(workspace, plan, ShareLevel::View, None, 14)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let mut viewer = join(&mut server, &alice, workspace, viewing);
    catch_up(&server, &mut viewer);
    assert_eq!(viewer.document_text(plan).unwrap(), "Hello from Ada");
    assert!(matches!(
        viewer.set_document_text(plan, "Changed", 15),
        Err(Error::Refused(_))
    ));

    // A revoked link ends editing; its state reopens from the store.
    alice.revoke_share_link(workspace, link, 16).unwrap();
    server.sync(&mut alice).unwrap();
    catch_up(&server, &mut guest);
    assert!(guest.revoked());
    assert!(guest.set_document_text(plan, "Late", 17).is_err());
}

#[test]
fn a_guest_reopens_from_its_store_and_parses_link_urls() {
    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Hello", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let link = alice
        .create_share_link(workspace, plan, ShareLevel::Comment, None, 5)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let url = alice
        .share_link_url(workspace, link, "refmd.example")
        .unwrap()
        .unwrap();
    let parsed = LinkSecret::from_url(&url).unwrap();
    assert_eq!((parsed.workspace, parsed.link), (workspace, link));
    assert!(LinkSecret::from_url("https://refmd.example/p/other").is_none());
    let local = alice
        .share_link_url(workspace, link, "http://localhost:4000")
        .unwrap()
        .unwrap();
    assert_eq!(LinkSecret::from_url(&local).unwrap().link, link);

    let key = DatabaseKey::generate().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("guest.db");
    let mut guest = GuestEngine::create(
        Store::open(&path, &key).unwrap(),
        &parsed,
        ShareLevel::Comment,
        None,
    )
    .unwrap();
    let certificate: GuestCertificate = decode(&guest.certificate_bytes()).unwrap();
    assert!(server.submit(
        Scope::Workspace(workspace),
        &Submission {
            objects: vec![AnyObject::GuestCertificate(certificate).to_object()],
        },
    ));
    guest.set_token("token-1").unwrap();
    catch_up(&server, &mut guest);
    assert_eq!(guest.document_text(plan).unwrap(), "Hello");
    let hash = guest.certificate_hash();
    drop(guest);

    let reopened = GuestEngine::open(Store::open(&path, &key).unwrap()).unwrap();
    assert_eq!(reopened.certificate_hash(), hash);
    assert_eq!(
        reopened.token().unwrap().as_deref().map(String::as_str),
        Some("token-1")
    );
    assert_eq!(reopened.shared_resource(), Some(plan));
    assert_eq!(reopened.document_text(plan).unwrap(), "Hello");
    assert!(reopened.cursor().unwrap() > 0);
}

#[test]
fn a_guest_trusts_only_a_log_its_link_secret_anchors() {
    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Hello", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let link = alice
        .create_share_link(workspace, plan, ShareLevel::View, None, 5)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Someone who knows the link's identifiers but not its secret receives
    // everything the link channel holds, yet nothing opens: no link keys
    // open under a wrapping key derived from another secret.
    let wrong = LinkSecret::new(workspace, link, [7; 32]);
    let mut stranger = GuestEngine::create(store(), &wrong, ShareLevel::View, None).unwrap();
    catch_up(&server, &mut stranger);
    assert!(stranger.view().is_some());
    assert!(!stranger.anchored());
    assert!(stranger.documents().unwrap().is_empty());
    assert!(stranger.shared_resource().is_none());
    assert!(stranger.document_text(plan).unwrap().is_empty());

    // A log of another workspace is never taken for the link's.
    let other = LinkSecret::new(Id([9; 16]), link, [7; 32]);
    let mut misled = GuestEngine::create(store(), &other, ShareLevel::View, None).unwrap();
    misled
        .ingest(&server.guest_batch(workspace, link, misled.certificate_hash(), 0))
        .unwrap();
    assert!(misled.view().is_none());

    // The guest with the secret is anchored once its link keys open.
    let mut guest = join(&mut server, &alice, workspace, link);
    catch_up(&server, &mut guest);
    assert!(guest.anchored());
    assert_eq!(guest.document_text(plan).unwrap(), "Hello");
}

#[test]
fn guests_comment_at_the_comment_level() {
    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Hello world", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let commenting = alice
        .create_share_link(workspace, plan, ShareLevel::Comment, None, 5)
        .unwrap();
    // Each link is an authorization entry that follows the last one.
    server.sync(&mut alice).unwrap();
    let viewing = alice
        .create_share_link(workspace, plan, ShareLevel::View, None, 6)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let mut guest = join(&mut server, &alice, workspace, commenting);
    catch_up(&server, &mut guest);
    guest.set_display_name("Ada", 7).unwrap();
    assert!(guest.can_comment());
    let thread = guest
        .post_comment(plan, None, Some(6..11), "Which world?", 8)
        .unwrap();
    // Not yet sent, the comment shows as pending.
    let threads = guest.comments(plan).unwrap();
    assert!(threads[0].comments[0].pending && threads[0].comments[0].mine);
    flush(&mut server, &guest);
    server.sync(&mut alice).unwrap();

    // The member reads it, and replies.
    let threads = alice.comments(workspace, plan).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].comments[0].text, "Which world?");
    assert_eq!(threads[0].comments[0].author, None);
    assert_eq!(threads[0].range, Some(6..11));
    alice
        .post_comment(workspace, plan, Some(thread), None, "This one", 9)
        .unwrap();
    server.sync(&mut alice).unwrap();
    catch_up(&server, &mut guest);
    let threads = guest.comments(plan).unwrap();
    assert_eq!(threads[0].comments.len(), 2);
    assert!(threads[0].comments[1].member);
    assert_eq!(threads[0].comments[1].text, "This one");
    assert_eq!(threads[0].comments[0].guest_name.as_deref(), Some("Ada"));

    // The guest edits its own comment, not the member's, and resolves the
    // thread; then deletes its comment.
    guest
        .edit_comment(plan, thread, "Which world, this one?", 11)
        .unwrap();
    let reply = guest.comments(plan).unwrap()[0].comments[1].comment;
    assert!(guest.edit_comment(plan, reply, "Changed", 11).is_err());
    assert!(guest.delete_comment(plan, reply, 11).is_err());
    guest.resolve_thread(plan, thread, true, 12).unwrap();
    let threads = guest.comments(plan).unwrap();
    assert_eq!(threads[0].comments[0].text, "Which world, this one?");
    assert_eq!(threads[0].comments[0].edited, Some(11));
    assert!(threads[0].resolved);
    guest.delete_comment(plan, thread, 13).unwrap();
    flush(&mut server, &guest);
    server.sync(&mut alice).unwrap();
    let threads = alice.comments(workspace, plan).unwrap();
    assert!(threads[0].resolved && threads[0].comments[0].deleted);

    // A view link reads comments but does not comment.
    let mut viewer = join(&mut server, &alice, workspace, viewing);
    catch_up(&server, &mut viewer);
    assert_eq!(viewer.comments(plan).unwrap()[0].comments.len(), 2);
    assert!(!viewer.can_comment());
    assert!(
        viewer
            .post_comment(plan, None, Some(0..1), "Hi", 10)
            .is_err()
    );
}

#[test]
fn a_guest_reads_what_was_written_before_a_device_was_removed() {
    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    let created = alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let folder = alice
        .create_document(workspace, "Shared", KIND_FOLDER, None, 3)
        .unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, Some(folder), 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Hello", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let before = alice
        .create_share_link(workspace, folder, ShareLevel::View, None, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Removing another full device of Alice's certifies her remaining
    // devices again and replaces the workspace's keys.
    let mut lost = Engine::open(store()).unwrap();
    lost.prepare_device(created.account).unwrap();
    server.sync(&mut lost).unwrap();
    lost.restore_with_recovery_key(&created.recovery_key, 5)
        .unwrap();
    server.sync(&mut lost).unwrap();
    server.sync(&mut alice).unwrap();
    let lost_device = lost.devices().unwrap()[0].device;
    alice
        .revoke_device(lost_device, Some(&created.recovery_key), 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut alice).unwrap();
    let after = alice
        .create_share_link(workspace, folder, ShareLevel::View, None, 7)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Guests of links made before and after read what was written before.
    for link in [before, after] {
        let mut guest = join(&mut server, &alice, workspace, link);
        catch_up(&server, &mut guest);
        assert_eq!(guest.document_text(plan).unwrap(), "Hello", "{link:?}");
    }
}

#[test]
fn link_is_not_treated_as_revoked_mid_catch_up() {
    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let doc = alice
        .create_document(workspace, "Note", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, doc, "Shared body", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let link = alice
        .create_share_link(workspace, doc, ShareLevel::View, None, 5)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let mut guest = join(&mut server, &alice, workspace, link);
    let full = server.guest_batch(guest.workspace(), guest.link(), guest.certificate_hash(), 0);
    // Simulate a multi-page catch-up where page 1 ends before the
    // CreateShareLink authorization entry and LinkKeys arrive.
    let split = full
        .objects
        .iter()
        .position(|stored| stored.object.object_type.value() == 37)
        .expect("LinkKeysV2 object")
        .saturating_sub(1);
    assert!(split > 0, "first page must contain earlier entries");

    let page1 = refmd_protocol::sync::ObjectBatch {
        objects: full.objects[..split].to_vec(),
        caught_up: false,
    };
    let page2 = refmd_protocol::sync::ObjectBatch {
        objects: full.objects[split..].to_vec(),
        caught_up: true,
    };

    guest.ingest(&page1).unwrap();
    for account in guest.missing_accounts().unwrap() {
        for record in server.account_records(account) {
            guest.add_account_record(&record).unwrap();
        }
    }
    guest.retry_pending().unwrap();
    assert!(
        guest.view().is_some(),
        "page 1 established the workspace view"
    );
    assert!(
        !guest.revoked(),
        "link must not look revoked before its CreateShareLink entry arrives"
    );

    guest.ingest(&page2).unwrap();
    guest.retry_pending().unwrap();
    assert!(!guest.revoked());
    assert!(guest.anchored());
    assert_eq!(guest.document_text(doc).unwrap(), "Shared body");
}

#[test]
fn guests_read_and_edit_level_guests_attach_files() {
    let mut server = LocalServer::default();
    let mut chunks_store = std::collections::BTreeMap::<(Id, u32), Vec<u8>>::new();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    let (member_att, member_path) = alice
        .add_named_attachment(workspace, plan, "diagram.png", b"\x89PNG member", 4)
        .unwrap();
    assert_eq!(member_path, "./attachments/diagram.png");
    for chunk in alice.pending_chunks().unwrap() {
        chunks_store.insert((chunk.attachment, chunk.index), chunk.bytes);
        alice
            .chunk_uploaded(workspace, chunk.attachment, chunk.index, 4)
            .unwrap();
    }
    alice
        .set_document_text(
            workspace,
            plan,
            &format!("![diagram.png]({member_path})\n"),
            5,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Share with Edit permission.
    let edit_link = alice
        .create_share_link(workspace, plan, ShareLevel::Edit, None, 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let mut editor = join(&mut server, &alice, workspace, edit_link);
    catch_up(&server, &mut editor);

    // Guest reads the member's attachment map and downloads+decrypts its chunk.
    let map = editor.document_attachments(plan).unwrap();
    assert_eq!(map.get("attachments/diagram.png"), Some(&member_att));
    let missing = editor.missing_chunks(member_att).unwrap();
    assert_eq!(missing, vec![0]);
    for index in missing {
        let bytes = chunks_store.get(&(member_att, index)).unwrap();
        editor
            .store_downloaded_chunk(member_att, index, bytes, 7)
            .unwrap();
    }
    assert_eq!(
        editor
            .attachment_data(member_att)
            .unwrap()
            .unwrap()
            .as_slice(),
        b"\x89PNG member"
    );

    // Edit-level guest attaches a file, uploads its chunk, submits its manifest,
    // and the member downloads and decrypts it.
    let (guest_att, guest_path) = editor
        .add_named_attachment(plan, "note.txt", b"from guest", 8)
        .unwrap();
    assert_eq!(guest_path, "./attachments/note.txt");
    for chunk in editor.pending_chunks().unwrap() {
        chunks_store.insert((chunk.attachment, chunk.index), chunk.bytes);
        editor
            .chunk_uploaded(chunk.attachment, chunk.index, 9)
            .unwrap();
    }
    flush(&mut server, &editor);
    server.sync(&mut alice).unwrap();

    let alice_map = alice.document_attachments(workspace, plan).unwrap();
    assert_eq!(alice_map.get("attachments/note.txt"), Some(&guest_att));
    for index in alice.missing_chunks(workspace, guest_att).unwrap() {
        let bytes = chunks_store.get(&(guest_att, index)).unwrap();
        alice
            .store_downloaded_chunk(workspace, guest_att, index, bytes, 10)
            .unwrap();
    }
    assert_eq!(
        alice
            .attachment_data(workspace, guest_att)
            .unwrap()
            .unwrap()
            .as_slice(),
        b"from guest"
    );

    // View-level guest can read attachments but cannot attach new files.
    let view_link = alice
        .create_share_link(workspace, plan, ShareLevel::View, None, 11)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let mut viewer = join(&mut server, &alice, workspace, view_link);
    catch_up(&server, &mut viewer);
    assert!(
        viewer
            .add_named_attachment(plan, "blocked.txt", b"nope", 12)
            .is_err()
    );
}

#[test]
fn guest_search_uses_fts_titles_and_tags() {
    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let folder = alice
        .create_document(workspace, "Shared", KIND_FOLDER, None, 3)
        .unwrap();
    let roadmap = alice
        .create_document(workspace, "Q4 Plan", KIND_MARKDOWN, Some(folder), 4)
        .unwrap();
    let private = alice
        .create_document(workspace, "Private", KIND_MARKDOWN, None, 5)
        .unwrap();
    alice
        .set_document_text(
            workspace,
            roadmap,
            "Shipping encrypted milestones next week.",
            6,
        )
        .unwrap();
    alice
        .set_document_tags(workspace, roadmap, &["launch".into()], 6)
        .unwrap();
    alice
        .set_document_text(
            workspace,
            private,
            "Secret encrypted notes outside shared folder.",
            7,
        )
        .unwrap();
    alice
        .set_document_tags(workspace, private, &["launch".into()], 7)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let link = alice
        .create_share_link(workspace, folder, ShareLevel::Edit, None, 8)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let mut guest = join(&mut server, &alice, workspace, link);
    catch_up(&server, &mut guest);

    // Body trigram search (>= 3 chars) finds only the shared document.
    let body_hits = guest.search("milestones").unwrap();
    assert_eq!(body_hits.len(), 1);
    assert_eq!(body_hits[0].resource, roadmap);

    // Short query (< 3 chars) matches document titles.
    let short_hits = guest.search("Q4").unwrap();
    assert_eq!(short_hits.len(), 1);
    assert_eq!(short_hits[0].resource, roadmap);

    // Tag query (#tag) uses the shared tag index and excludes private docs.
    let tag_hits = guest.search("#launch").unwrap();
    assert_eq!(tag_hits.len(), 1);
    assert_eq!(tag_hits[0].resource, roadmap);

    // Empty / whitespace query returns nothing.
    assert!(guest.search("   ").unwrap().is_empty());
}

#[test]
fn guest_ingests_v2_snapshots_and_rejects_tampered_or_wrong_workspace_objects() {
    use refmd_protocol::sync::{ObjectBatch, StoredObject};

    let mut server = LocalServer::default();
    let mut alice = Engine::open(store()).unwrap();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("SnapTeam", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Snapshot body v1", 4)
        .unwrap();
    server.sync(&mut alice).unwrap();
    // Trigger a SnapshotV2 by exceeding the update threshold.
    for i in 0..105u64 {
        alice
            .set_document_text(workspace, plan, &format!("Snapshot body v1 ({i})"), 10 + i)
            .unwrap();
    }
    server.sync(&mut alice).unwrap();
    alice
        .write_due_snapshots(std::collections::BTreeSet::from([(workspace, plan)]), 200)
        .unwrap();
    server.sync(&mut alice).unwrap();

    let link = alice
        .create_share_link(workspace, plan, ShareLevel::Edit, None, 201)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Guest catches up and receives the SnapshotV2 during initial replay.
    let mut guest = join(&mut server, &alice, workspace, link);
    catch_up(&server, &mut guest);
    assert_eq!(guest.document_text(plan).unwrap(), "Snapshot body v1 (104)");

    // Live SnapshotV2 after guest already holds the resource key.
    for i in 0..105u64 {
        alice
            .set_document_text(workspace, plan, &format!("Snapshot body v2 ({i})"), 300 + i)
            .unwrap();
    }
    server.sync(&mut alice).unwrap();
    alice
        .write_due_snapshots(std::collections::BTreeSet::from([(workspace, plan)]), 500)
        .unwrap();
    server.sync(&mut alice).unwrap();
    catch_up(&server, &mut guest);
    assert_eq!(guest.document_text(plan).unwrap(), "Snapshot body v2 (104)");

    // Tampered UpdateBatchV2 ciphertext is rejected without corrupting text.
    let full = server.guest_batch(workspace, link, guest.certificate_hash(), 0);
    if let Some(mut upd) = full
        .objects
        .iter()
        .find(|s| matches!(s.object.parse(), Ok(AnyObject::UpdateBatchV2(_))))
        .cloned()
        && let Ok(AnyObject::UpdateBatchV2(mut batch)) = upd.object.parse()
    {
        if let Some(first) = batch.tbs.ciphertext.ciphertext.first_mut() {
            *first ^= 0xFF;
        }
        upd.position = 9999;
        upd.object = AnyObject::UpdateBatchV2(batch).to_object();
        guest
            .ingest(&ObjectBatch {
                objects: vec![upd],
                caught_up: true,
            })
            .unwrap();
    }
    assert_eq!(guest.document_text(plan).unwrap(), "Snapshot body v2 (104)");

    // Wrong workspace authorization entry is rejected before view creation.
    let wrong_secret = LinkSecret::new(Id([0xEE; 16]), link, [1u8; 32]);
    let mut wrong_guest =
        GuestEngine::create(store(), &wrong_secret, ShareLevel::View, None).unwrap();
    let first_auth = full.objects[0].clone();
    wrong_guest
        .ingest(&ObjectBatch {
            objects: vec![StoredObject {
                position: 1,
                stored: 1,
                object: first_auth.object,
            }],
            caught_up: true,
        })
        .unwrap();
    assert!(wrong_guest.view().is_none());
}
