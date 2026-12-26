//! Tests of comments.

use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

#[test]
fn members_comment_reply_resolve_and_delete() {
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
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let editor = alice
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &log, editor, 3).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "Goals: ship the client", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // A thread on "ship" follows the text through later edits.
    let thread = alice
        .post_comment(workspace, plan, None, Some(7..11), "Which release?", 4)
        .unwrap();
    let pending = alice.comments(workspace, plan).unwrap();
    assert!(pending[0].comments[0].pending && pending[0].comments[0].mine);
    server.sync(&mut alice).unwrap();
    alice
        .set_document_text(workspace, plan, "Q3 goals: ship the client", 5)
        .unwrap();
    server.sync(&mut alice).unwrap();

    server.sync(&mut bob).unwrap();
    let threads = bob.comments(workspace, plan).unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].range, Some(10..14));
    assert_eq!(threads[0].comments[0].text, "Which release?");
    assert_eq!(threads[0].comments[0].created, 4);
    assert!(!threads[0].comments[0].mine);
    let reply = bob
        .post_comment(workspace, plan, Some(thread), None, "1.0", 6)
        .unwrap();
    // Nobody but the author edits a comment.
    assert!(matches!(
        bob.edit_comment(workspace, plan, thread, "Changed", 6),
        Err(Error::Refused(_))
    ));
    bob.edit_comment(workspace, plan, reply, "1.0, in March", 7)
        .unwrap();
    server.sync(&mut bob).unwrap();

    server.sync(&mut alice).unwrap();
    alice
        .resolve_thread(workspace, plan, thread, true, 8)
        .unwrap();
    alice.delete_comment(workspace, plan, thread, 8).unwrap();
    server.sync(&mut alice).unwrap();
    let threads = alice.comments(workspace, plan).unwrap();
    assert!(threads[0].resolved);
    assert!(threads[0].comments[0].deleted);
    assert_eq!(threads[0].comments[1].text, "1.0, in March");
    assert_eq!(threads[0].comments[1].edited, Some(7));
    assert_eq!(threads[0].comments[1].author, Some(b));
}

/// A thread's range keeps text typed at its edges outside, shrinks as its
/// text is deleted, and is empty once all of it is; a thread on the whole
/// document has none, and an empty range has nothing to comment on.
#[test]
fn ranges_follow_their_text() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "hello world!", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let range = |alice: &Engine| alice.comments(workspace, plan).unwrap()[0].range.clone();
    alice
        .post_comment(workspace, plan, None, Some(6..11), "Which?", 4)
        .unwrap();
    assert_eq!(range(&alice), Some(6..11));
    // Typed at either edge, outside.
    alice
        .set_document_text(workspace, plan, "hello Xworld!", 5)
        .unwrap();
    alice
        .set_document_text(workspace, plan, "hello XworldY!", 5)
        .unwrap();
    assert_eq!(range(&alice), Some(7..12));
    // Its last character deleted, it ends before it.
    alice
        .set_document_text(workspace, plan, "hello XworlY!", 6)
        .unwrap();
    assert_eq!(range(&alice), Some(7..11));
    // All of it deleted, it is empty.
    alice
        .set_document_text(workspace, plan, "hello XY!", 6)
        .unwrap();
    assert_eq!(range(&alice).map(|range| range.is_empty()), Some(true));

    alice
        .post_comment(workspace, plan, None, None, "Overall fine", 7)
        .unwrap();
    assert_eq!(alice.comments(workspace, plan).unwrap()[1].range, None);
    assert!(matches!(
        alice.post_comment(workspace, plan, None, Some(3..3), "Here", 8),
        Err(Error::Refused(_))
    ));
}
