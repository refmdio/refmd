//! Tests of notifications.

use super::{NotificationKind, mentioned_addresses};
use crate::Engine;
use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

#[test]
fn finds_mentioned_addresses() {
    assert_eq!(
        mentioned_addresses("Ask @Bob@Example.com, and @carol@example.com. @nobody"),
        vec!["bob@example.com", "carol@example.com"]
    );
}

#[test]
fn members_are_told_of_shares_mentions_replies_and_new_devices() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();
    let mut bob = engine();
    let created = bob.create_account(1).unwrap();
    let b = created.account;
    server.sync(&mut bob).unwrap();
    for record in bob.account_records(b).unwrap() {
        alice.add_account_record(b, &record).unwrap();
    }
    alice.remember_member_email(b, "bob@example.com").unwrap();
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
    // The share goes out once the addition is stored.
    assert!(alice.send_share_notifications(workspace, 4).unwrap());
    assert!(!alice.send_share_notifications(workspace, 4).unwrap());
    let thread = alice
        .post_comment(
            workspace,
            plan,
            None,
            Some(0),
            "@bob@example.com can you check?",
            5,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();

    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();
    let items = bob.notifications().unwrap();
    let kinds: Vec<&NotificationKind> = items.iter().map(|item| &item.kind).collect();
    assert!(kinds.contains(&&NotificationKind::Share), "{kinds:?}");
    let mention = items
        .iter()
        .find(|item| item.kind == NotificationKind::Mention)
        .unwrap();
    assert_eq!(mention.resource, Some(plan));
    assert_eq!(mention.comment, Some(thread));
    assert!(mention.excerpt.contains("can you check"));
    assert!(!mention.read);

    // A reply tells the others in the thread.
    bob.post_comment(workspace, plan, Some(thread), None, "Looks good", 6)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    let replies: Vec<_> = alice
        .notifications()
        .unwrap()
        .into_iter()
        .filter(|item| item.kind == NotificationKind::Reply)
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].account, Some(b));

    // Read state is kept on the device.
    bob.mark_notifications_read(std::slice::from_ref(&mention.id))
        .unwrap();
    assert!(
        bob.notifications()
            .unwrap()
            .iter()
            .find(|item| item.id == mention.id)
            .unwrap()
            .read
    );

    // A device added to the account afterwards is a security event.
    let mut laptop = engine();
    laptop.prepare_device(b).unwrap();
    server.sync(&mut laptop).unwrap();
    laptop
        .restore_with_recovery_key(&created.recovery_key, 1_000)
        .unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut bob).unwrap();
    assert!(
        bob.notifications()
            .unwrap()
            .iter()
            .any(|item| item.kind == NotificationKind::DeviceAdded && item.account == Some(b))
    );
}
