//! Tests of adding devices.

use super::{AddingDevice, Enrolling};
use crate::store::{DatabaseKey, Store};
use crate::testing::LocalServer;
use crate::{Engine, Error};

fn engine() -> Engine {
    Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap()).unwrap()
}

#[test]
fn an_existing_device_adds_a_device_after_comparing_codes() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let mut laptop = engine();
    laptop.prepare_device(account).unwrap();
    assert!(!laptop.is_full_device().unwrap());
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(100).unwrap(),
        Enrolling::WaitingForOtherDevice
    );

    alice.start_adding_device(100).unwrap();
    assert_eq!(
        alice.adding_device_progress(100).unwrap(),
        AddingDevice::Waiting
    );
    server.sync(&mut alice).unwrap();
    assert_eq!(
        alice.adding_device_progress(100).unwrap(),
        AddingDevice::Waiting
    );

    // The new device answers the commitment only now.
    let changes = server.sync(&mut laptop).unwrap();
    assert!(changes.account_messages);
    assert_eq!(
        laptop.enrollment_progress(100).unwrap(),
        Enrolling::WaitingForCode
    );
    server.sync(&mut laptop).unwrap();

    server.sync(&mut alice).unwrap();
    let AddingDevice::Confirm { code, .. } = alice.adding_device_progress(100).unwrap() else {
        panic!("no request");
    };
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(100).unwrap(),
        Enrolling::Compare { code: code.clone() }
    );
    assert_eq!(code.len(), 14);

    alice.approve_device(101).unwrap();
    assert_eq!(
        alice.adding_device_progress(101).unwrap(),
        AddingDevice::Idle
    );
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.devices().unwrap().len(), 2);
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(102).unwrap(),
        Enrolling::Enrolled
    );
    assert!(laptop.is_full_device().unwrap());

    // The new device reads the account's workspaces.
    server.sync(&mut laptop).unwrap();
    assert_eq!(laptop.workspace_name(workspace).as_deref(), Some("Notes"));
    let devices = laptop.devices().unwrap();
    assert!(devices[0].this_device && devices[0].full);
}

#[test]
fn a_device_restores_the_account_with_the_recovery_key() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let created = alice.create_account(1).unwrap();
    server.sync(&mut alice).unwrap();

    let mut phone = engine();
    phone.prepare_device(created.account).unwrap();
    server.sync(&mut phone).unwrap();
    assert!(matches!(
        phone.restore_with_recovery_key(
            "0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000",
            5
        ),
        Err(Error::Refused(_))
    ));
    phone
        .restore_with_recovery_key(&created.recovery_key, 5)
        .unwrap();
    assert!(phone.is_full_device().unwrap());
    server.sync(&mut phone).unwrap();
    assert!(
        phone.scopes_with_outbox().unwrap().is_empty(),
        "certificate stored"
    );
    server.sync(&mut alice).unwrap();
    assert_eq!(alice.devices().unwrap().len(), 2);
    // The restored device creates workspaces like any full device.
    phone.create_workspace("Phone", 6).unwrap();
    server.sync(&mut phone).unwrap();
    assert_eq!(phone.workspaces().unwrap().len(), 1);
}
