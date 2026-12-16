//! Tests of removing devices.

use crate::document::KIND_MARKDOWN;
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

#[test]
fn removing_a_full_device_replaces_the_account_and_workspace_keys() {
    let mut server = LocalServer::default();
    let mut desktop = engine();
    let created = desktop.create_account(1).unwrap();
    server.sync(&mut desktop).unwrap();
    let workspace = desktop.create_workspace("Notes", 2).unwrap();
    server.sync(&mut desktop).unwrap();
    let document = desktop
        .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
        .unwrap();
    desktop
        .set_document_text(workspace, document, "before", 3)
        .unwrap();
    server.sync(&mut desktop).unwrap();

    let device = |server: &mut LocalServer| {
        let mut engine = engine();
        engine.prepare_device(created.account).unwrap();
        server.sync(&mut engine).unwrap();
        engine
            .restore_with_recovery_key(&created.recovery_key, 4)
            .unwrap();
        server.sync(&mut engine).unwrap();
        server.sync(&mut engine).unwrap();
        engine
    };
    let mut laptop = device(&mut server);
    let mut lost = device(&mut server);
    let lost_id = lost.devices().unwrap()[0].device;
    assert_eq!(lost.document_text(workspace, document).unwrap(), "before");
    server.sync(&mut desktop).unwrap();
    assert_eq!(desktop.devices().unwrap().len(), 3);

    // A full device cannot be removed without the recovery key.
    assert!(matches!(
        desktop.revoke_device(lost_id, None, 5),
        Err(Error::Refused(_))
    ));
    let before_keys = desktop
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .clone();
    assert_eq!(before_keys.len(), 1);
    desktop
        .revoke_device(lost_id, Some(&created.recovery_key), 5)
        .unwrap();
    server.sync(&mut desktop).unwrap();
    server.sync(&mut desktop).unwrap();
    assert!(
        desktop.scopes_with_outbox().unwrap().is_empty(),
        "all stored"
    );
    let removed = desktop
        .devices()
        .unwrap()
        .into_iter()
        .find(|device| device.device == lost_id)
        .unwrap();
    assert!(removed.revoked);
    let after_keys = desktop
        .workspace(&workspace)
        .unwrap()
        .current_state()
        .active_workspace_keys
        .clone();
    assert_eq!(after_keys.len(), 1);
    assert_ne!(after_keys, before_keys);
    let new_key_id = *after_keys.iter().next().unwrap();

    // Edits after the removal use keys the removed device never receives.
    desktop
        .set_document_text(workspace, document, "after", 6)
        .unwrap();
    server.sync(&mut desktop).unwrap();
    server.sync(&mut laptop).unwrap();
    assert!(laptop.receive_rotated_secrets().unwrap());
    assert!(
        laptop
            .load_workspace_key(workspace, new_key_id)
            .unwrap()
            .is_some()
    );
    server.sync(&mut laptop).unwrap();
    assert_eq!(laptop.document_text(workspace, document).unwrap(), "after");
    laptop.create_workspace("Laptop", 7).unwrap();
    server.sync(&mut laptop).unwrap();
    assert!(laptop.scopes_with_outbox().unwrap().is_empty());

    server.sync(&mut lost).unwrap();
    assert!(!lost.receive_rotated_secrets().unwrap());
    assert_eq!(
        lost.load_workspace_key(workspace, new_key_id).unwrap(),
        None
    );
    assert_eq!(lost.document_text(workspace, document).unwrap(), "before");
}
