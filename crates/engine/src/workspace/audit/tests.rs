//! Tests of the audit log: its key, its entries, and who reads them.

use refmd_protocol::content::AuditOperation;
use refmd_protocol::sync::AnyObject;

use super::{AuditAction, AuditActor, AuditItem};
use crate::document::KIND_MARKDOWN;
use crate::members::Intent;
use crate::testing::{LocalServer, person, role};
use crate::{Engine, Id, Scope, outbox};

/// Lets each engine maintain the audit key and syncs it, twice, so that
/// keys recorded by one reach the others.
fn settle(server: &mut LocalServer, engines: &mut [&mut Engine], workspace: Id, now: u64) {
    for _ in 0..2 {
        for engine in engines.iter_mut() {
            server.sync(engine).unwrap();
            engine.maintain_audit(workspace, now).unwrap();
            server.sync(engine).unwrap();
        }
    }
}

fn reported(items: &[AuditItem]) -> Vec<(AuditOperation, Option<String>)> {
    items
        .iter()
        .filter_map(|item| match item.action {
            AuditAction::Resource(operation) => Some((operation, item.title.clone())),
            _ => None,
        })
        .collect()
}

/// The audit key deliveries the server stored for a recipient and key ID.
fn deliveries(
    server: &LocalServer,
    alice: &mut Engine,
    workspace: Id,
) -> Vec<(Id, refmd_protocol::wire::Hash)> {
    // A fresh engine of the owner sees every stored object through ingest;
    // deliveries are read from what the owner's engine stored.
    server.catch_up(alice, Scope::Workspace(workspace)).unwrap();
    let mut statement = alice
        .store()
        .connection()
        .prepare("SELECT object FROM objects WHERE scope_id = ?1 AND object_type = 34")
        .unwrap();
    statement
        .query_map([workspace.0.to_vec()], |row| row.get::<_, Vec<u8>>(0))
        .unwrap()
        .map(|bytes| {
            let object: refmd_protocol::sync::Object =
                refmd_protocol::wire::decode(&bytes.unwrap()).unwrap();
            match object.parse().unwrap() {
                AnyObject::AuditKeyDeliveryV2(delivery) => (
                    delivery.tbs.context.recipient_account,
                    delivery.tbs.context.audit_key_id,
                ),
                _ => unreachable!(),
            }
        })
        .collect()
}

#[test]
fn holders_of_view_audit_read_what_members_did() {
    let mut server = LocalServer::default();
    let (mut alice, a) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    let (mut carol, c) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();

    // The owner records the workspace's first audit key.
    assert!(alice.can_view_audit(workspace));
    assert!(alice.maintain_audit(workspace, 3).unwrap());
    assert!(
        !alice.maintain_audit(workspace, 3).unwrap(),
        "recorded once while queued"
    );
    server.sync(&mut alice).unwrap();
    let state = alice.workspace(&workspace).unwrap().current_state();
    assert_eq!(state.active_audit_keys.len(), 1);

    // Creating a document writes an entry about it.
    let plan = alice
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 4)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Bob becomes an admin, which holds view_audit, and Carol an editor.
    for (log, name, address) in [
        (server.account_records(b), "Admin", "bob@example.com"),
        (server.account_records(c), "Editor", "carol@example.com"),
    ] {
        let account = log[0].tbs.account;
        for record in &log {
            alice.add_account_record(account, record).unwrap();
        }
        let role = role(&alice, workspace, name);
        alice
            .add_member_by_address(workspace, account, address, role, 5)
            .unwrap();
        server.sync(&mut alice).unwrap();
    }
    settle(
        &mut server,
        &mut [&mut alice, &mut bob, &mut carol],
        workspace,
        6,
    );

    // Carol, who cannot read the log, still writes entries about what she
    // does.
    assert!(!carol.can_view_audit(workspace));
    assert!(carol.audit_log(workspace).is_err());
    carol.trash_document(workspace, plan, 7).unwrap();
    server.sync(&mut carol).unwrap();
    // An entry about an operation she may not perform is shown as such.
    carol
        .record_audit(workspace, AuditOperation::Purge, plan, 8)
        .unwrap();
    server.sync(&mut carol).unwrap();

    for reader in [&mut alice, &mut bob] {
        server.sync(reader).unwrap();
        reader.maintain_audit(workspace, 9).unwrap();
        let log = reader.audit_log(workspace).unwrap();
        assert_eq!(log.unreadable, 0);
        assert_eq!(
            reported(&log.items),
            vec![
                (AuditOperation::Purge, Some("Plan".into())),
                (AuditOperation::Trash, Some("Plan".into())),
                (AuditOperation::Create, Some("Plan".into())),
            ]
        );
        let purge = &log.items[0];
        assert_eq!(purge.actor, AuditActor::Account(c));
        assert!(!purge.verified && !purge.permitted);
        assert!(log.items[1].permitted);
        // Changes the server verified are listed with them.
        assert!(log.items.iter().any(|item| item.verified
            && item.actor == AuditActor::Account(a)
            && matches!(item.action, AuditAction::AddedMember { account, .. } if account == b)));
        assert!(
            log.items
                .iter()
                .any(|item| matches!(item.action, AuditAction::RecordedAuditKey { generation: 0 }))
        );
        assert_eq!(
            log.items.last().map(|item| item.action),
            Some(AuditAction::CreatedWorkspace)
        );
    }

    // The clients' rows name the role and the members by their addresses.
    let rows = alice.audit_rows(workspace).unwrap();
    let added = rows
        .rows
        .iter()
        .find(|row| {
            row.action == refmd_model::AuditKind::AddedMember
                && row.subject_name.as_deref() == Some("bob@example.com")
        })
        .unwrap();
    assert_eq!(added.role_name.as_deref(), Some("Admin"));
    assert_eq!(
        added.subject.as_deref(),
        Some(refmd_model::encode_id(&b.0).as_str())
    );
    assert!(!carol.audit_rows(workspace).unwrap().permitted);
}

#[test]
fn losing_view_audit_replaces_the_key_for_the_remaining_holders_only() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    alice.maintain_audit(workspace, 3).unwrap();
    server.sync(&mut alice).unwrap();
    let log = server.account_records(b);
    for record in &log {
        alice.add_account_record(b, record).unwrap();
    }
    let admin = role(&alice, workspace, "Admin");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, admin, 4).unwrap();
    server.sync(&mut alice).unwrap();
    settle(&mut server, &mut [&mut alice, &mut bob], workspace, 5);
    assert!(!bob.audit_log(workspace).unwrap().items.is_empty());
    let first_key = *alice
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .active_audit_keys
        .iter()
        .next()
        .unwrap();
    assert!(
        deliveries(&server, &mut alice, workspace).contains(&(b, first_key)),
        "bob received the first key"
    );

    // Bob becomes an editor: the key is replaced, and only Alice gets the
    // new one.
    let editor = role(&alice, workspace, "Editor");
    alice
        .change_members(
            workspace,
            Intent::ChangeMemberRole {
                account: b,
                role: editor,
            },
            6,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(
        alice
            .workspace(&workspace)
            .unwrap()
            .current_state()
            .audit_pending
    );
    // Nothing is written while the key is pending.
    assert!(
        !alice
            .record_audit(workspace, AuditOperation::Create, workspace, 6)
            .unwrap()
    );
    settle(&mut server, &mut [&mut alice, &mut bob], workspace, 7);
    let state = alice.workspace(&workspace).unwrap().current_state();
    assert_eq!(state.active_audit_keys.len(), 1);
    let second_key = *state.active_audit_keys.iter().next().unwrap();
    assert_ne!(second_key, first_key);
    assert!(!state.audit_pending);
    let delivered = deliveries(&server, &mut alice, workspace);
    assert!(!delivered.contains(&(b, second_key)), "{delivered:?}");
    assert!(!bob.can_view_audit(workspace));

    // Bob's new entries are written under the new key, which he cannot
    // open; Alice reads them.
    bob.create_document(workspace, "Note", KIND_MARKDOWN, None, 8)
        .unwrap();
    server.sync(&mut bob).unwrap();
    server.sync(&mut alice).unwrap();
    let log = alice.audit_log(workspace).unwrap();
    assert_eq!(
        reported(&log.items).first(),
        Some(&(AuditOperation::Create, Some("Note".into())))
    );
}

#[test]
fn a_key_whose_place_another_holder_took_is_dropped() {
    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let (mut bob, b) = person(&mut server);
    let workspace = alice.create_workspace("Team", 2).unwrap();
    server.sync(&mut alice).unwrap();
    for record in &server.account_records(b) {
        alice.add_account_record(b, record).unwrap();
    }
    let admin = role(&alice, workspace, "Admin");
    let bob_log = alice.account_log(&b).unwrap().clone();
    alice.add_member(workspace, &bob_log, admin, 3).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();

    // Both holders record a first key at once; Alice's arrives first.
    assert!(alice.maintain_audit(workspace, 4).unwrap());
    assert!(bob.maintain_audit(workspace, 4).unwrap());
    server.sync(&mut alice).unwrap();
    // Before Bob flushes his queued key, he catches up and sees Alice's key:
    // rebuild_stale drops his redundant queued key.
    server
        .catch_up(&mut bob, Scope::Workspace(workspace))
        .unwrap();
    assert_eq!(
        bob.rebuild_stale(workspace, 5).unwrap(),
        vec![crate::members::Rebuilt::NoLongerNeeded]
    );
    assert!(
        outbox::pending(bob.store().connection(), Scope::Workspace(workspace))
            .unwrap()
            .is_empty()
    );
    settle(&mut server, &mut [&mut alice, &mut bob], workspace, 5);
    alice
        .create_document(workspace, "Note", KIND_MARKDOWN, None, 6)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bob).unwrap();
    let log = bob.audit_log(workspace).unwrap();
    assert_eq!(log.unreadable, 0);
    assert_eq!(reported(&log.items).len(), 1);
}

#[test]
fn audit_log_and_rows_cover_roles_links_settings_devices_and_unreadable_entries() {
    use refmd_protocol::authorization::{Permission, Permissions, ShareLevel};

    let mut server = LocalServer::default();
    let (mut alice, _) = person(&mut server);
    let workspace = alice.create_workspace("AuditAll", 2).unwrap();
    server.sync(&mut alice).unwrap();
    alice.maintain_audit(workspace, 3).unwrap();
    server.sync(&mut alice).unwrap();

    let doc = alice
        .create_document(workspace, "Doc", KIND_MARKDOWN, None, 4)
        .unwrap();
    alice
        .rename_document(workspace, doc, "Doc Renamed", 5)
        .unwrap();
    let folder = alice
        .create_document(workspace, "Folder", crate::document::KIND_FOLDER, None, 6)
        .unwrap();
    alice
        .move_document(workspace, doc, Some(folder), 7)
        .unwrap();
    alice.trash_document(workspace, doc, 8).unwrap();
    alice.restore_document(workspace, doc, 9).unwrap();
    alice
        .record_audit(workspace, AuditOperation::Publish, doc, 10)
        .unwrap();
    alice
        .record_audit(workspace, AuditOperation::Withdraw, doc, 11)
        .unwrap();
    alice
        .record_audit(workspace, AuditOperation::RestoreVersion, doc, 12)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // Custom role define -> change -> delete.
    let custom = alice
        .define_role(
            workspace,
            "Auditor",
            Permissions::of(&[Permission::ViewAudit]),
            13,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .change_role(
            workspace,
            custom,
            "Senior Auditor",
            Permissions::of(&[Permission::ViewAudit, Permission::Comment]),
            14,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice.delete_role(workspace, custom, 15).unwrap();
    server.sync(&mut alice).unwrap();

    // Share link create -> change -> revoke.
    let link = alice
        .create_share_link(workspace, doc, ShareLevel::View, None, 16)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .change_share_link(workspace, link, Some(999_999), Some(5), 17)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice.revoke_share_link(workspace, link, 18).unwrap();
    server.sync(&mut alice).unwrap();

    // Workspace settings + manual key replacement.
    let mut settings = alice.workspace_settings(workspace).unwrap();
    settings.name = "AuditAll V2".to_owned();
    alice
        .change_workspace_settings(workspace, &settings, 19)
        .unwrap();
    server.sync(&mut alice).unwrap();
    alice
        .change_members(
            workspace,
            Intent::ReplaceKeys {
                reason: refmd_protocol::authorization::KeyReplacementReason::Manual,
            },
            20,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();

    let rows = alice.audit_rows(workspace).unwrap();
    assert!(rows.permitted);
    assert_eq!(rows.unreadable, 0);
    let kinds: Vec<_> = rows.rows.iter().map(|r| r.action).collect();
    for expected in [
        refmd_model::AuditKind::CreatedWorkspace,
        refmd_model::AuditKind::RecordedAuditKey,
        refmd_model::AuditKind::Created,
        refmd_model::AuditKind::Renamed,
        refmd_model::AuditKind::Moved,
        refmd_model::AuditKind::Trashed,
        refmd_model::AuditKind::Restored,
        refmd_model::AuditKind::Published,
        refmd_model::AuditKind::Withdrew,
        refmd_model::AuditKind::RestoredVersion,
        refmd_model::AuditKind::DefinedRole,
        refmd_model::AuditKind::ChangedRole,
        refmd_model::AuditKind::DeletedRole,
        refmd_model::AuditKind::CreatedShareLink,
        refmd_model::AuditKind::ChangedShareLink,
        refmd_model::AuditKind::RevokedShareLink,
        refmd_model::AuditKind::ChangedSettings,
        refmd_model::AuditKind::ReplacedKeys,
    ] {
        assert!(kinds.contains(&expected), "missing audit kind {expected:?}");
    }
}
