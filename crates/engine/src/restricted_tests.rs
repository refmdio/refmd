//! Tests of restricted devices.

use refmd_protocol::account::ScopeEntry;
use refmd_protocol::authorization::{KeyReplacementReason, Permission, Permissions};

use crate::document::KIND_MARKDOWN;
use crate::enrollment::{DeviceAccess, Enrolling};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Changes, Engine, Error, Intent};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

#[test]
fn a_restricted_device_reads_and_edits_only_its_scope() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let notes = alice.create_workspace("Notes", 2).unwrap();
    let private = alice.create_workspace("Private", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(notes, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice.set_document_text(notes, plan, "Goals", 3).unwrap();
    let diary = alice
        .create_document(private, "Diary", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(private, diary, "Secret", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();

    // An automation client is added by comparing emoji, like any device.
    let mut bot = engine();
    bot.prepare_device(account).unwrap();
    server.sync(&mut bot).unwrap();
    let (request, emoji) = ask_to_join(&mut server, &mut alice, &mut bot);
    let scope = vec![ScopeEntry {
        workspace: notes,
        resource: None,
        permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
    }];
    assert!(matches!(
        alice.approve_enrollment(request, &emoji, DeviceAccess::Limited(Vec::new()), 101),
        Err(Error::Refused(_))
    ));
    alice
        .approve_enrollment(request, &emoji, DeviceAccess::Limited(scope), 101)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bot).unwrap();
    assert_eq!(bot.enrollment_progress(102).unwrap(), Enrolling::Enrolled);
    assert!(bot.is_restricted_device().unwrap());
    assert!(!bot.is_full_device().unwrap());
    assert_eq!(bot.scope_workspaces(), Some(vec![notes]));
    let devices = alice.devices().unwrap();
    assert!(
        devices
            .iter()
            .any(|device| !device.full && !device.this_device)
    );

    // It reads the workspace in its scope, and nothing else.
    server.sync(&mut bot).unwrap();
    let mut changes = Changes::default();
    assert!(bot.receive_scoped_keys(&mut changes).unwrap());
    assert_eq!(bot.document_text(notes, plan).unwrap(), "Goals");
    let private_key_id = *alice
        .workspace(&private)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    assert_eq!(
        bot.load_workspace_key(private, private_key_id).unwrap(),
        None
    );
    assert_ne!(
        bot.document_text(private, diary).unwrap_or_default(),
        "Secret"
    );
    let permissions = bot.permissions(notes).unwrap();
    assert!(permissions.contains(Permission::Edit));
    assert!(!permissions.contains(Permission::ManageMembers));
    assert_eq!(bot.permissions(private), None);

    // Its edits are accepted by the server and read by the full device.
    bot.set_document_text(notes, plan, "Goals: ship", 103)
        .unwrap();
    server.sync(&mut bot).unwrap();
    assert!(bot.scopes_with_outbox().unwrap().is_empty(), "accepted");
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.document_text(notes, plan).unwrap(), "Goals: ship");

    // After a key replacement, the full device delivers the new keys.
    alice
        .change_members(
            notes,
            Intent::ReplaceKeys {
                reason: KeyReplacementReason::Manual,
            },
            104,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.deliver_scoped_keys(105).unwrap());
    assert!(!alice.deliver_scoped_keys(105).unwrap(), "sent once");
    alice
        .set_document_text(notes, plan, "Goals: ship 1.0", 106)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut bot).unwrap();
    bot.receive_scoped_keys(&mut Changes::default()).unwrap();
    server.sync(&mut bot).unwrap();
    let new_notes_key_id = *alice
        .workspace(&notes)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    assert!(
        bot.load_workspace_key(notes, new_notes_key_id)
            .unwrap()
            .is_some()
    );
    assert_eq!(bot.document_text(notes, plan).unwrap(), "Goals: ship 1.0");
}

/// Lets `device` ask to join Alice's account, and Alice see its request;
/// returns the request's hash and its emoji, which both devices show.
fn ask_to_join(
    server: &mut LocalServer,
    alice: &mut Engine,
    device: &mut Engine,
) -> (refmd_protocol::wire::Hash, [u8; 7]) {
    device.request_enrollment("Automation", 100).unwrap();
    server.sync(device).unwrap();
    server.sync(alice).unwrap();
    alice.answer_enrollment_requests(100).unwrap();
    server.sync(alice).unwrap();
    server.sync(device).unwrap();
    let Enrolling::Compare { emoji } = device.enrollment_progress(100).unwrap() else {
        panic!("no answer");
    };
    server.sync(device).unwrap();
    server.sync(alice).unwrap();
    let prompt = alice
        .enrollment_prompts(100)
        .unwrap()
        .pop()
        .expect("a prompt");
    assert_eq!(prompt.emoji, emoji);
    (prompt.request, emoji)
}

/// Adds a restricted device with `scope` to Alice's account.
fn enroll_restricted(
    server: &mut LocalServer,
    alice: &mut Engine,
    account: refmd_protocol::wire::Id,
    scope: Vec<ScopeEntry>,
) -> Engine {
    let mut bot = engine();
    bot.prepare_device(account).unwrap();
    server.sync(&mut bot).unwrap();
    let (request, emoji) = ask_to_join(server, alice, &mut bot);
    alice
        .approve_enrollment(request, &emoji, DeviceAccess::Limited(scope), 101)
        .unwrap();
    server.sync(alice).unwrap();
    server.sync(&mut bot).unwrap();
    assert_eq!(bot.enrollment_progress(102).unwrap(), Enrolling::Enrolled);
    bot
}

#[test]
fn removing_a_restricted_device_replaces_the_keys_it_held() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let notes = alice.create_workspace("Notes", 2).unwrap();
    let private = alice.create_workspace("Private", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let diary = alice
        .create_document(private, "Diary", KIND_MARKDOWN, None, 3)
        .unwrap();
    let other = alice
        .create_document(private, "Other", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice
        .set_document_text(private, diary, "Day one", 3)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let permissions = Permissions::of(&[Permission::Comment]);
    let scope = vec![
        ScopeEntry {
            workspace: notes,
            resource: None,
            permissions,
        },
        ScopeEntry {
            workspace: private,
            resource: Some(diary),
            permissions,
        },
    ];
    let bot = enroll_restricted(&mut server, &mut alice, account, scope);
    let device = bot.device_keys_only().unwrap().device;
    let ws_keys = |engine: &Engine, workspace| {
        engine
            .workspace(&workspace)
            .unwrap()
            .current_state()
            .active_workspace_keys
            .clone()
    };
    let res_keys = |engine: &Engine, resource| {
        engine
            .workspace(&private)
            .unwrap()
            .active_resource_key_ids(&resource)
    };
    let (notes_keys, private_keys) = (ws_keys(&alice, notes), ws_keys(&alice, private));
    let (diary_keys, other_keys) = (res_keys(&alice, diary), res_keys(&alice, other));

    alice.revoke_device(device, None, 200).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.scopes_with_outbox().unwrap().is_empty(), "accepted");
    assert_ne!(ws_keys(&alice, notes), notes_keys);
    assert_eq!(ws_keys(&alice, private), private_keys, "not scoped whole");
    assert_ne!(res_keys(&alice, diary), diary_keys);
    assert_eq!(res_keys(&alice, other), other_keys);
    // Nothing is delivered to the removed device.
    assert!(!alice.deliver_scoped_keys(201).unwrap());
}

#[test]
fn a_restricted_device_works_only_in_its_scope() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let notes = alice.create_workspace("Notes", 2).unwrap();
    let private = alice.create_workspace("Private", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let scope = vec![ScopeEntry {
        workspace: notes,
        resource: None,
        permissions: Permissions::of(&[Permission::Comment]),
    }];
    let bot = enroll_restricted(&mut server, &mut alice, account, scope);
    assert!(bot.works_in(notes));
    assert!(!bot.works_in(private));
    assert!(alice.works_in(notes) && alice.works_in(private));
    // Without editing in its scope, its workspace is read only there, and
    // not for the full device.
    let editable = |engine: &crate::Engine, workspace| {
        engine
            .workspaces()
            .unwrap()
            .into_iter()
            .find(|summary| summary.workspace == workspace)
            .map(|summary| summary.can_edit)
    };
    assert_eq!(editable(&bot, notes), Some(false));
    assert_eq!(editable(&alice, notes), Some(true));
}

/// A full device changes a restricted device's workspaces by certifying it
/// again: the restricted device adopts the new certificate, deletes the
/// workspace it no longer works in, and receives the keys of one added.
#[test]
fn changing_a_restricted_device_s_workspaces_deletes_or_delivers() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let notes = alice.create_workspace("Notes", 2).unwrap();
    let private = alice.create_workspace("Private", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let mut documents = Vec::new();
    for (workspace, text) in [(notes, "Shopping list"), (private, "Zanzibar diary")] {
        let document = alice
            .create_document(workspace, "Doc", KIND_MARKDOWN, None, 3)
            .unwrap();
        alice
            .set_document_text(workspace, document, text, 3)
            .unwrap();
        documents.push(document);
    }
    server.sync(&mut alice).unwrap();
    let entry = |workspace| ScopeEntry {
        workspace,
        resource: None,
        permissions: Permissions::of(&[Permission::Comment]),
    };
    let mut bot = enroll_restricted(&mut server, &mut alice, account, vec![entry(notes)]);
    let device = bot.device_keys_only().unwrap().device;
    for _ in 0..2 {
        server.sync(&mut alice).unwrap();
        server.sync(&mut bot).unwrap();
    }
    assert!(!bot.works_in(private));
    assert!(bot.workspace(&private).is_none());

    // Widened: the device receives the added workspace's keys.
    alice
        .change_restricted_scope(device, vec![entry(notes), entry(private)], 200)
        .unwrap();
    // The session takes delivered keys after each batch.
    for _ in 0..3 {
        server.sync(&mut alice).unwrap();
        server.sync(&mut bot).unwrap();
        bot.receive_scoped_keys(&mut Changes::default()).unwrap();
    }
    assert!(bot.works_in(private));
    assert_eq!(
        bot.document_text(private, documents[1]).unwrap(),
        "Zanzibar diary"
    );
    let summary = alice
        .devices()
        .unwrap()
        .into_iter()
        .find(|summary| summary.device == device)
        .unwrap();
    let mut both = vec![notes, private];
    both.sort();
    assert_eq!((summary.scope, summary.edit), (both, false));

    // Narrowed: the device deletes the workspace it no longer works in.
    alice
        .change_restricted_scope(device, vec![entry(notes)], 300)
        .unwrap();
    server.sync(&mut alice).unwrap();
    let changes = server.sync(&mut bot).unwrap();
    assert!(changes.removed.contains(&private), "{changes:?}");
    assert!(bot.workspace(&private).is_none());
    assert!(bot.search("Zanzibar").unwrap().is_empty());
    assert_eq!(
        bot.document_text(notes, documents[0]).unwrap(),
        "Shopping list"
    );
    assert!(server.sync(&mut bot).unwrap().removed.is_empty());

    // Only a full device certifies, only restricted devices, never empty.
    assert!(
        bot.change_restricted_scope(device, vec![entry(notes)], 400)
            .is_err()
    );
    let own = alice.device_keys_only().unwrap().device;
    assert!(
        alice
            .change_restricted_scope(own, vec![entry(notes)], 400)
            .is_err()
    );
    assert!(
        alice
            .change_restricted_scope(device, Vec::new(), 400)
            .is_err()
    );
}

/// Deliveries must name a restricted device's valid certificate. Once the
/// device is certified again, by another full device or by the
/// certificates a full device's revocation renews, every full device
/// delivers again, so that a device which missed a delivery to its old
/// certificate still receives its keys.
#[test]
fn deliveries_follow_the_restricted_device_s_latest_certificate() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let created = alice.create_account(1).unwrap();
    let account = created.account;
    server.sync(&mut alice).unwrap();
    let notes = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let full = |server: &mut LocalServer| {
        let mut engine = engine();
        engine.prepare_device(account).unwrap();
        server.sync(&mut engine).unwrap();
        engine
            .restore_with_recovery_key(&created.recovery_key, 4)
            .unwrap();
        server.sync(&mut engine).unwrap();
        server.sync(&mut engine).unwrap();
        engine
    };
    let mut laptop = full(&mut server);
    let lost = full(&mut server);
    let lost_id = lost.device_keys_only().unwrap().device;
    server.sync(&mut alice).unwrap();
    let entry = ScopeEntry {
        workspace: notes,
        resource: None,
        permissions: Permissions::of(&[Permission::Comment]),
    };
    // Alice certifies the device and delivers its keys, which it does not
    // take yet.
    let mut bot = enroll_restricted(&mut server, &mut alice, account, vec![entry.clone()]);
    let device = bot.device_keys_only().unwrap().device;
    server.sync(&mut laptop).unwrap();

    // The laptop certifies it again: Alice's delivery names the old
    // certificate, so Alice delivers again too.
    laptop
        .change_restricted_scope(device, vec![entry.clone()], 200)
        .unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.deliver_scoped_keys(201).unwrap());
    assert!(
        !alice.deliver_scoped_keys(202).unwrap(),
        "once per certificate"
    );
    server.sync(&mut alice).unwrap();

    // The laptop removes a full device, which certifies the remaining
    // devices again; the laptop delivers everything again, the replaced
    // workspace key and the one before it.
    let initial_key_id = *laptop
        .workspace(&notes)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    laptop
        .revoke_device(lost_id, Some(&created.recovery_key), 300)
        .unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut laptop).unwrap();
    let replaced_key_id = *laptop
        .workspace(&notes)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .iter()
        .next()
        .unwrap();
    assert_ne!(replaced_key_id, initial_key_id);
    assert!(laptop.deliver_scoped_keys(301).unwrap());
    server.sync(&mut laptop).unwrap();
    for _ in 0..2 {
        server.sync(&mut bot).unwrap();
        bot.receive_scoped_keys(&mut Changes::default()).unwrap();
    }
    assert!(
        bot.load_workspace_key(notes, initial_key_id)
            .unwrap()
            .is_some()
    );
    assert!(
        bot.load_workspace_key(notes, replaced_key_id)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_restricted_device_added_after_key_replacements_reads_earlier_documents() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let created = alice.create_account(1).unwrap();
    let account = created.account;
    server.sync(&mut alice).unwrap();
    let notes = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();
    let plan = alice
        .create_document(notes, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    alice.set_document_text(notes, plan, "Goals", 3).unwrap();
    server.sync(&mut alice).unwrap();
    // A manual replacement, then the removal of another full device.
    alice
        .change_members(
            notes,
            Intent::ReplaceKeys {
                reason: KeyReplacementReason::Manual,
            },
            4,
        )
        .unwrap();
    server.sync(&mut alice).unwrap();
    let mut lost = engine();
    lost.prepare_device(account).unwrap();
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
    assert!(
        alice
            .workspace(&notes)
            .unwrap()
            .current_state()
            .workspace_keys
            .len()
            >= 3
    );

    // A device given the whole workspace, and one given only the document.
    for resource in [None, Some(plan)] {
        let scope = vec![ScopeEntry {
            workspace: notes,
            resource,
            permissions: Permissions::of(&[Permission::Comment]),
        }];
        let mut bot = enroll_restricted(&mut server, &mut alice, account, scope);
        alice.deliver_scoped_keys(103).unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bot).unwrap();
        bot.receive_scoped_keys(&mut Changes::default()).unwrap();
        server.sync(&mut bot).unwrap();
        assert_eq!(
            bot.document_text(notes, plan).unwrap(),
            "Goals",
            "{resource:?}"
        );
    }
}
