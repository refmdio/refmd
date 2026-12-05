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

    assert!(matches!(
        alice.approve_device("0000 0000 0000", 101),
        Err(Error::Refused(_))
    ));
    alice.approve_device(&code, 101).unwrap();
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

/// A request for `device` with keys that an attacker holds.
fn forged_request(
    account: refmd_protocol::wire::Id,
    device: refmd_protocol::wire::Id,
) -> Submission {
    use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
    use refmd_protocol::wire::{KemPublicKey, SignaturePublicKey};
    let signing = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let encryption =
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let request = EnrollmentRequest::new(
        account,
        device,
        SignaturePublicKey(signing.verifying_key()),
        KemPublicKey(encryption.encapsulation_key()),
    )
    .unwrap();
    Submission {
        objects: vec![AnyObject::EnrollmentRequest(request).to_object()],
    }
}

use refmd_protocol::account::{EnrollmentRequest, EnrollmentReveal};
use refmd_protocol::sync::{AnyObject, EnrollmentCommitment, EnrollmentRevealMessage, Submission};

use crate::Scope;

#[test]
fn approval_certifies_exactly_the_request_whose_code_was_compared() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut laptop = engine();
    laptop.prepare_device(account).unwrap();
    let device = laptop.device_keys_only().unwrap().device;
    // A request for the new device's identifier with other keys, stored
    // before the session starts.
    assert!(server.submit(Scope::Account(account), &forged_request(account, device)));

    alice.start_adding_device(100).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    laptop.enrollment_progress(100).unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut alice).unwrap();
    let AddingDevice::Confirm { code, .. } = alice.adding_device_progress(100).unwrap() else {
        panic!("no request");
    };
    alice.approve_device(&code, 101).unwrap();
    server.sync(&mut alice).unwrap();
    let certified = alice
        .account_log(&account)
        .unwrap()
        .device(&device)
        .unwrap()
        .certificate
        .clone();
    let keys = laptop.device_keys_only().unwrap();
    assert_eq!(certified.signing_key.0, keys.signing.verifying_key());
    assert_eq!(
        certified.encryption_key.0,
        keys.encryption.encapsulation_key()
    );
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(102).unwrap(),
        Enrolling::Enrolled
    );
}

#[test]
fn a_second_request_for_the_session_stops_the_approval() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut laptop = engine();
    laptop.prepare_device(account).unwrap();
    alice.start_adding_device(100).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    laptop.enrollment_progress(100).unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut alice).unwrap();
    let AddingDevice::Confirm { code, .. } = alice.adding_device_progress(100).unwrap() else {
        panic!("no request");
    };
    // Another device answers the same session after the reveal.
    let other = refmd_protocol::wire::Id([9; 16]);
    assert!(server.submit(Scope::Account(account), &forged_request(account, other)));
    server.sync(&mut alice).unwrap();
    assert!(matches!(
        alice.approve_device(&code, 101),
        Err(Error::Refused(_))
    ));
    assert_eq!(alice.devices().unwrap().len(), 1);
}

#[test]
fn a_reveal_must_come_from_a_full_device_of_the_account() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut laptop = engine();
    laptop.prepare_device(account).unwrap();
    let device = laptop.device_keys_only().unwrap().device;

    // The server makes up a session whose reveal names no certificate of the
    // account; the new device shows no code for it.
    let session = refmd_protocol::wire::Id([7; 16]);
    let reveal = EnrollmentReveal::new(refmd_protocol::wire::Hash([5; 48])).unwrap();
    let commitment = Submission {
        objects: vec![
            AnyObject::EnrollmentCommitment(EnrollmentCommitment {
                account,
                session,
                commitment: reveal.commitment(),
            })
            .to_object(),
        ],
    };
    assert!(server.submit(Scope::Account(account), &commitment));
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(100).unwrap(),
        Enrolling::WaitingForCode
    );
    server.sync(&mut laptop).unwrap();
    let message = Submission {
        objects: vec![
            AnyObject::EnrollmentReveal(EnrollmentRevealMessage {
                account,
                session,
                device,
                reveal,
            })
            .to_object(),
        ],
    };
    assert!(server.submit(Scope::Account(account), &message));
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(101).unwrap(),
        Enrolling::WaitingForCode
    );
}

#[test]
fn a_new_device_refuses_a_certificate_of_other_keys() {
    use refmd_protocol::account::{
        AccountRecordBody, AccountSecretsContext, DeviceCertificate, DeviceKind,
    };
    use refmd_protocol::sync::AccountSecretsTransfer;
    use refmd_protocol::wire::label::signature as label;
    use refmd_protocol::wire::ops::signed;

    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut laptop = engine();
    laptop.prepare_device(account).unwrap();
    alice.start_adding_device(100).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    laptop.enrollment_progress(100).unwrap();
    server.sync(&mut laptop).unwrap();
    server.sync(&mut alice).unwrap();
    alice.adding_device_progress(100).unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    assert!(matches!(
        laptop.enrollment_progress(100).unwrap(),
        Enrolling::Compare { .. }
    ));

    // A certificate for the new device's identifier with other keys, and the
    // account secrets sealed to the new device's real key.
    let keys = laptop.device_keys_only().unwrap();
    let other = refmd_protocol::suite::signature::SigningKey::generate(
        refmd_protocol::suite::SignatureSuite::MlDsa87,
    )
    .unwrap();
    let mut log = alice.account_log(&account).unwrap().clone();
    let secrets = alice.account_secrets().unwrap();
    let record = signed(
        &secrets.certification_key().unwrap(),
        label::DEVICE_CERTIFICATE,
        log.next_content(
            101,
            AccountRecordBody::DeviceCertificate(DeviceCertificate {
                device: keys.device,
                signing_key: refmd_protocol::wire::SignaturePublicKey(other.verifying_key()),
                encryption_key: refmd_protocol::wire::KemPublicKey(
                    keys.encryption.encapsulation_key(),
                ),
                kind: DeviceKind::Full,
            }),
        ),
    )
    .unwrap();
    log.apply(&record).unwrap();
    let encryption = log.encryption_key().unwrap();
    let transfer = AccountSecretsTransfer {
        context: AccountSecretsContext {
            account,
            device: keys.device,
            authority_generation: log.authority_generation(),
            encryption_generation: encryption.generation,
        },
        sealed: secrets
            .seal(account, keys.device, &keys.encryption.encapsulation_key())
            .unwrap(),
    };
    let submission = Submission {
        objects: vec![
            AnyObject::AccountRecord(record).to_object(),
            AnyObject::AccountSecrets(transfer).to_object(),
        ],
    };
    assert!(server.submit(Scope::Account(account), &submission));
    server.sync(&mut laptop).unwrap();
    assert!(matches!(
        laptop.enrollment_progress(102),
        Err(Error::Refused(_))
    ));
    assert!(!laptop.is_full_device().unwrap());
}
