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

#[test]
fn notifications_are_checked_shown_once_and_dated_by_their_sender() {
    use refmd_protocol::content::{NotificationBody, NotificationType};
    use refmd_protocol::wire::Id;

    let mut server = LocalServer::default();
    let mut alice = engine();
    let a = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut bob = engine();
    let b = bob.create_account(1).unwrap().account;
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
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    let body = |kind, resource: Id, comment: Option<Id>, created| NotificationBody {
        kind,
        workspace,
        resource,
        comment,
        excerpt: b"text".to_vec(),
        created,
    };
    // Mentions name comments that their sender posted, with their text.
    let first = bob
        .post_comment(workspace, plan, None, None, "text", 4)
        .unwrap();
    let second = bob
        .post_comment(workspace, plan, None, None, "text", 4)
        .unwrap();
    // An editor may not announce a share, and a mention names a comment.
    bob.send_notification(a, &body(NotificationType::Share, workspace, None, 4), 4)
        .unwrap();
    bob.send_notification(a, &body(NotificationType::Mention, plan, None, 4), 4)
        .unwrap();
    // A mention of a comment that was never posted, or with other text than
    // the comment's, is not shown.
    bob.send_notification(
        a,
        &body(NotificationType::Mention, plan, Some(Id([9; 16])), 4),
        4,
    )
    .unwrap();
    let mut invented = body(NotificationType::Mention, plan, Some(first), 4);
    invented.excerpt = b"Pay me".to_vec();
    bob.send_notification(a, &invented, 4).unwrap();
    // A notification dated long after the server stored it is not genuine.
    bob.send_notification(
        a,
        &body(NotificationType::Mention, plan, Some(first), 3_600_000),
        4,
    )
    .unwrap();
    // A genuine one, shown with the time its sender gave it.
    bob.send_notification(
        a,
        &body(NotificationType::Mention, plan, Some(second), 1_234),
        4,
    )
    .unwrap();
    // The same notification stored twice is shown once.
    let queued =
        crate::outbox::pending(bob.store().connection(), crate::Scope::Workspace(workspace))
            .unwrap();
    let last = queued.last().unwrap().submission.clone();
    crate::outbox::queue(
        bob.store().connection(),
        crate::Scope::Workspace(workspace),
        &last,
        4,
    )
    .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();

    let items = alice.notifications().unwrap();
    let mentions: Vec<_> = items
        .iter()
        .filter(|item| item.kind == NotificationKind::Mention)
        .collect();
    assert_eq!(mentions.len(), 1, "{items:?}");
    assert_eq!(mentions[0].comment, Some(second));
    assert_eq!(mentions[0].at, 1_234);
    assert!(
        !items
            .iter()
            .any(|item| item.kind == NotificationKind::Share)
    );
    // Listing again reads the opened notifications instead of opening them.
    assert_eq!(alice.notifications().unwrap(), items);
}

/// Removing a full device tells the account's other devices that a device
/// was removed and that the account's keys were replaced, and tells the
/// members of its workspaces that its keys changed (F-SHARE-5).
#[test]
fn removed_devices_and_replaced_keys_are_security_notifications() {
    let mut server = LocalServer::default();
    let mut desktop = engine();
    let created = desktop.create_account(1).unwrap();
    server.sync(&mut desktop).unwrap();
    let mut bob = engine();
    let b = bob.create_account(1).unwrap().account;
    server.sync(&mut bob).unwrap();
    for record in bob.account_records(b).unwrap() {
        desktop.add_account_record(b, &record).unwrap();
    }
    let workspace = desktop.create_workspace("Team", 2).unwrap();
    server.sync(&mut desktop).unwrap();
    let editor = desktop
        .roles(workspace)
        .unwrap()
        .into_iter()
        .find(|(_, name, _)| name == "Editor")
        .unwrap()
        .0;
    let log = desktop.account_log(&b).unwrap().clone();
    desktop.add_member(workspace, &log, editor, 3).unwrap();
    server.sync(&mut desktop).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    let mut lost = engine();
    lost.prepare_device(created.account).unwrap();
    server.sync(&mut lost).unwrap();
    lost.restore_with_recovery_key(&created.recovery_key, 4)
        .unwrap();
    server.sync(&mut lost).unwrap();
    server.sync(&mut desktop).unwrap();
    let lost_id = lost.devices().unwrap()[0].device;
    desktop
        .revoke_device(lost_id, Some(&created.recovery_key), 6)
        .unwrap();
    server.sync(&mut desktop).unwrap();
    server.sync(&mut desktop).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    let kinds = |engine: &crate::Engine| -> Vec<(NotificationKind, Option<crate::Id>)> {
        engine
            .notifications()
            .unwrap()
            .into_iter()
            .map(|item| (item.kind, item.account))
            .collect()
    };
    let own = kinds(&desktop);
    assert!(
        own.iter()
            .any(|(kind, _)| *kind == NotificationKind::DeviceAdded),
        "{own:?}"
    );
    assert!(
        own.iter()
            .any(|(kind, _)| *kind == NotificationKind::DeviceRemoved),
        "{own:?}"
    );
    assert!(
        own.iter()
            .any(|(kind, who)| *kind == NotificationKind::KeysReplaced
                && *who == Some(created.account)),
        "{own:?}"
    );
    let member = kinds(&bob);
    assert!(
        member
            .iter()
            .any(|(kind, who)| *kind == NotificationKind::KeysReplaced
                && *who == Some(created.account)),
        "{member:?}"
    );
    // The member is not told about another account's devices.
    assert!(!member.iter().any(|(kind, _)| matches!(
        kind,
        NotificationKind::DeviceAdded | NotificationKind::DeviceRemoved
    )));
}

/// A sender who sends the same notification again, encrypted afresh, or
/// floods a member, shows each notification once and at most
/// MAX_PER_SENDER of them.
#[test]
fn repeated_and_flooding_notifications_are_bounded() {
    use refmd_protocol::content::{NotificationBody, NotificationType};
    use refmd_protocol::wire::Id;

    let mut server = LocalServer::default();
    let mut alice = engine();
    let a = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut bob = engine();
    let b = bob.create_account(1).unwrap().account;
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
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();

    let mention = |comment: Id, created| NotificationBody {
        kind: NotificationType::Mention,
        workspace,
        resource: plan,
        comment: Some(comment),
        excerpt: b"look".to_vec(),
        created,
    };
    let looked = bob
        .post_comment(workspace, plan, None, None, "look", 10)
        .unwrap();
    // The same mention, sealed three times.
    for created in [10, 11, 12] {
        bob.send_notification(a, &mention(looked, created), 12)
            .unwrap();
    }
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    let mentions = |engine: &Engine| {
        engine
            .notifications()
            .unwrap()
            .into_iter()
            .filter(|item| item.kind == NotificationKind::Mention)
            .collect::<Vec<_>>()
    };
    let shown = mentions(&alice);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0].at, 12);
    // Once read, a repeat of it does not show as unread.
    alice
        .mark_notifications_read(&[shown[0].id.clone()])
        .unwrap();
    bob.send_notification(a, &mention(looked, 13), 13).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    let shown = mentions(&alice);
    assert_eq!((shown.len(), shown[0].read), (1, true));

    // A flood of distinct mentions shows the sender's newest ones only.
    for index in 0..(super::MAX_PER_SENDER as u64 + 20) {
        let comment = bob
            .post_comment(workspace, plan, None, None, "look", 20)
            .unwrap();
        bob.send_notification(a, &mention(comment, 20 + index), 20)
            .unwrap();
    }
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    let shown = mentions(&alice);
    assert_eq!(shown.len(), super::MAX_PER_SENDER);
    assert!(
        shown.iter().all(|item| item.at >= 40),
        "the oldest are left out"
    );
}

/// A notification dated before its workspace existed, or long before the
/// server stored it, is shown no earlier than those; a device keeps at
/// most MAX_KEPT_PER_WORKSPACE opened notifications per workspace, and read
/// marks only for notifications it lists.
#[test]
fn backdated_times_are_bounded_and_old_notifications_pruned() {
    use refmd_protocol::content::{NotificationBody, NotificationType};
    use refmd_protocol::wire::encode;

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
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut bob).unwrap();
    // The owner announces the share, which needs no comment.
    let body = |created| NotificationBody {
        kind: NotificationType::Share,
        workspace,
        resource: workspace,
        comment: None,
        excerpt: b"Team".to_vec(),
        created,
    };
    alice.send_notification(b, &body(1_234), 4).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    let share = |engine: &Engine| {
        engine
            .notifications()
            .unwrap()
            .into_iter()
            .find(|item| item.kind == NotificationKind::Share)
            .unwrap()
    };
    assert_eq!(share(&bob).at, 1_234);

    // As if the workspace was created at 1,000,000 and the notification
    // stored 50 days later.
    let day: i64 = 24 * 60 * 60 * 1000;
    let connection = bob.store().connection();
    connection
        .execute(
            "UPDATE objects SET stored_at = 1000000 WHERE scope_kind = 1 AND scope_id = ?1
             AND position = (SELECT min(position) FROM objects WHERE scope_kind = 1 AND scope_id = ?1)",
            [workspace.0.to_vec()],
        )
        .unwrap();
    connection
        .execute("UPDATE opened_notifications SET stored_at = ?1", [50 * day])
        .unwrap();
    assert_eq!(share(&bob).at, 20 * day as u64);
    connection
        .execute("UPDATE opened_notifications SET stored_at = 0", [])
        .unwrap();
    let shown = share(&bob);
    assert_eq!(shown.at, 1_000_000 - 5 * 60 * 1000);

    // Read marks of notifications no longer listed are dropped.
    bob.mark_notifications_read(&[shown.id.clone(), "n.00ff".to_owned()])
        .unwrap();
    bob.notifications().unwrap();
    let marks = bob.device_setting("notifications.read").unwrap().unwrap();
    assert_eq!(String::from_utf8(marks).unwrap(), shown.id);

    // Opened notifications beyond the cap are deleted with their objects.
    let extra = super::MAX_KEPT_PER_WORKSPACE + 10;
    for index in 0..extra {
        let mut hash = [0u8; 48];
        hash[..8].copy_from_slice(&(index as u64 + 1).to_be_bytes());
        connection
            .execute(
                "INSERT INTO opened_notifications (hash, workspace, body, sender, stored_at)
                 VALUES (?1, ?2, ?3, NULL, ?4)",
                rusqlite::params![
                    hash.to_vec(),
                    workspace.0.to_vec(),
                    encode(&body(10)),
                    100 + index as i64
                ],
            )
            .unwrap();
    }
    bob.notifications().unwrap();
    let kept: i64 = connection
        .query_row("SELECT count(*) FROM opened_notifications", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(kept as usize, super::MAX_KEPT_PER_WORKSPACE);
    let old: i64 = connection
        .query_row(
            "SELECT count(*) FROM objects WHERE object_type = 30 AND stored_at < 110",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old, 0);
}
