//! Tests of adding devices.

use refmd_protocol::account::{
    ENROLLMENT_REQUEST_LIFETIME, EnrollmentNonce, EnrollmentRequest, EnrollmentResponseContent,
    EnrollmentRevealContent,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::{Hash, Id, KemPublicKey, SignaturePublicKey};

use super::{DeviceAccess, Enrolling, EnrollmentPrompt};
use crate::testing::{LocalServer, engine};
use crate::{Engine, Error, Scope};

/// A new device of `account` that has asked to join it.
fn requesting(server: &mut LocalServer, account: Id, description: &str) -> Engine {
    let mut device = engine();
    device.prepare_device(account).unwrap();
    server.sync(&mut device).unwrap();
    device.request_enrollment(description, 100).unwrap();
    server.sync(&mut device).unwrap();
    device
}

/// Lets the full devices answer, the new device reveal, and the full devices
/// see the reveal; returns the emoji the new device shows.
fn exchange(server: &mut LocalServer, full: &mut [&mut Engine], new: &mut Engine) -> [u8; 7] {
    for device in full.iter_mut() {
        server.sync(device).unwrap();
        device.answer_enrollment_requests(100).unwrap();
        server.sync(device).unwrap();
    }
    server.sync(new).unwrap();
    let Enrolling::Compare { emoji } = new.enrollment_progress(100).unwrap() else {
        panic!("the new device shows the emoji");
    };
    server.sync(new).unwrap();
    for device in full.iter_mut() {
        server.sync(device).unwrap();
    }
    emoji
}

fn only_prompt(device: &Engine) -> EnrollmentPrompt {
    let prompts = device.enrollment_prompts(100).unwrap();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    prompts.into_iter().next().unwrap()
}

#[test]
fn devices_describe_themselves_by_browser_and_system() {
    let firefox = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
    assert_eq!(super::browser_description(firefox), "Firefox on Linux");
    let chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/140.0 Safari/537.36";
    assert_eq!(super::browser_description(chrome), "Chrome on Windows");
    let safari = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 \
                  (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
    assert_eq!(super::browser_description(safari), "Safari on iOS");
    assert_eq!(super::browser_description(""), "A browser");
    assert!(super::native_description("RefMD").starts_with("RefMD on "));
}

#[test]
fn a_device_that_asks_to_join_is_added_after_the_emoji_match() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let workspace = alice.create_workspace("Notes", 2).unwrap();
    server.sync(&mut alice).unwrap();

    let mut laptop = engine();
    laptop.prepare_device(account).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(100).unwrap(),
        Enrolling::NotRequested
    );
    laptop.request_enrollment("Firefox on Linux", 100).unwrap();
    assert_eq!(laptop.enrollment_progress(100).unwrap(), Enrolling::Waiting);
    server.sync(&mut laptop).unwrap();
    // Nothing is shown before the new device reveals its nonce.
    server.sync(&mut alice).unwrap();
    assert!(alice.enrollment_prompts(100).unwrap().is_empty());

    let emoji = exchange(&mut server, &mut [&mut alice], &mut laptop);
    let prompt = only_prompt(&alice);
    assert_eq!(prompt.emoji, emoji, "both devices show the same emoji");
    assert_eq!(prompt.description, "Firefox on Linux");
    assert_eq!(prompt.device, laptop.device_keys_only().unwrap().device);

    // Approval names the emoji the user saw.
    let mut other = emoji;
    other[0] = (other[0] + 1) % 64;
    assert!(matches!(
        alice.approve_enrollment(prompt.request, &other, DeviceAccess::Full, 101),
        Err(Error::Refused(_))
    ));
    alice
        .approve_enrollment(prompt.request, &emoji, DeviceAccess::Full, 101)
        .unwrap();
    assert!(alice.enrollment_prompts(101).unwrap().is_empty());
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(102).unwrap(),
        Enrolling::Enrolled
    );
    assert!(laptop.is_full_device().unwrap());
    server.sync(&mut laptop).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(laptop.workspace_name(workspace).as_deref(), Some("Notes"));
    let devices = laptop.devices().unwrap();
    assert!(
        devices
            .iter()
            .any(|device| device.this_device && device.full)
    );
    // The device is named as it described itself, on both devices.
    server.sync(&mut alice).unwrap();
    let named = |engine: &Engine| {
        engine
            .devices()
            .unwrap()
            .into_iter()
            .find(|device| device.device == prompt.device)
            .and_then(|device| device.name)
    };
    assert_eq!(named(&alice).as_deref(), Some("Firefox on Linux"));
    assert_eq!(named(&laptop).as_deref(), Some("Firefox on Linux"));
    // The certificate carries the name, so it stays after the request is
    // deleted.
    let log = alice.account_log(&account).unwrap();
    let certificate = &log.device(&prompt.device).unwrap().certificate;
    assert_eq!(certificate.name, b"Firefox on Linux");
}

#[test]
fn every_full_device_shows_the_request_and_the_first_approval_wins() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut laptop = requesting(&mut server, account, "Laptop");
    let emoji = exchange(&mut server, &mut [&mut alice], &mut laptop);
    let prompt = only_prompt(&alice);
    alice
        .approve_enrollment(prompt.request, &emoji, DeviceAccess::Full, 101)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(102).unwrap(),
        Enrolling::Enrolled
    );
    server.sync(&mut laptop).unwrap();

    // A third device: both full devices answer with the same nonce, and
    // both show the emoji the new device shows.
    let mut phone = requesting(&mut server, account, "Phone");
    let emoji = exchange(&mut server, &mut [&mut alice, &mut laptop], &mut phone);
    let on_alice = only_prompt(&alice);
    let on_laptop = only_prompt(&laptop);
    assert_eq!(on_alice.emoji, emoji);
    assert_eq!(on_laptop, on_alice);

    // Alice approves first; the laptop's approval is refused once it has the
    // certificate, and its prompt closes.
    alice
        .approve_enrollment(on_alice.request, &emoji, DeviceAccess::Full, 103)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    assert!(laptop.enrollment_prompts(103).unwrap().is_empty());
    assert!(matches!(
        laptop.approve_enrollment(on_laptop.request, &emoji, DeviceAccess::Full, 103),
        Err(Error::Refused(_))
    ));
    server.sync(&mut phone).unwrap();
    assert_eq!(phone.enrollment_progress(104).unwrap(), Enrolling::Enrolled);
    let certificates = alice
        .account_log(&account)
        .unwrap()
        .devices()
        .filter(|device| device.certificate.device == on_alice.device)
        .count();
    assert_eq!(certificates, 1);
}

#[test]
fn a_denied_request_closes_everywhere_and_an_old_one_expires() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();

    let mut laptop = requesting(&mut server, account, "Laptop");
    exchange(&mut server, &mut [&mut alice], &mut laptop);
    let prompt = only_prompt(&alice);
    alice.deny_enrollment(prompt.request, 101).unwrap();
    server.sync(&mut alice).unwrap();
    assert!(alice.enrollment_prompts(101).unwrap().is_empty());
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(101).unwrap(),
        Enrolling::Declined
    );

    // A request that no one approves expires on both sides, ten minutes after
    // the server stored it.
    let mut phone = requesting(&mut server, account, "Phone");
    exchange(&mut server, &mut [&mut alice], &mut phone);
    let later = ENROLLMENT_REQUEST_LIFETIME + 1;
    assert!(alice.enrollment_prompts(later).unwrap().is_empty());
    assert!(!alice.answer_enrollment_requests(later).unwrap());
    let mut tablet = requesting(&mut server, account, "Tablet");
    assert_eq!(
        tablet.enrollment_progress(later).unwrap(),
        Enrolling::Expired
    );
    // Asking again starts a new request.
    tablet.request_enrollment("Tablet", later).unwrap();
    assert_eq!(
        tablet.enrollment_progress(later).unwrap(),
        Enrolling::Waiting
    );
}

/// Keys and a request for `device` that an attacker makes, with its nonce.
fn attacker_request(
    account: Id,
    device: Id,
) -> (signature::SigningKey, EnrollmentRequest, [u8; 32]) {
    let signing = signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap();
    let encryption =
        kem::DecapsulationKey::generate(KemSuite::MlKem1024HkdfSha384Aes256Gcm).unwrap();
    let nonce = EnrollmentNonce::new(account, device).unwrap();
    let request = EnrollmentRequest {
        account,
        device,
        signing_key: SignaturePublicKey(signing.verifying_key()),
        encryption_key: KemPublicKey(encryption.encapsulation_key()),
        nonce_commitment: nonce.commitment(),
        created: 100,
        description: b"Laptop".to_vec(),
    };
    (signing, request, nonce.nonce)
}

fn submit(server: &mut LocalServer, account: Id, object: AnyObject) {
    assert!(server.submit(
        Scope::Account(account),
        &Submission {
            objects: vec![object.to_object()],
        }
    ));
}

#[test]
fn forged_or_replayed_answers_are_ignored() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let certificate = alice.identity().unwrap().1;
    let mut laptop = requesting(&mut server, account, "Laptop");
    let (_, request) = laptop.sent_request().unwrap().unwrap();

    // An answer that names Alice's device but is signed by another key is
    // refused by the server; one signed by Alice for an encryption key the
    // log does not have is ignored by the new device.
    let (attacker, _, _) = attacker_request(account, Id::random().unwrap());
    let answer = |generation| EnrollmentResponseContent {
        account,
        request: request.hash(),
        encryption_generation: generation,
        nonce: [9; 32],
        existing_certificate: certificate,
    };
    assert!(!server.submit(
        Scope::Account(account),
        &Submission {
            objects: vec![
                AnyObject::EnrollmentResponse(answer(0).sign(&attacker).unwrap()).to_object()
            ],
        }
    ));
    let alice_key = alice.device_keys_only().unwrap().signing;
    submit(
        &mut server,
        account,
        AnyObject::EnrollmentResponse(answer(7).sign(&alice_key).unwrap()),
    );
    server.sync(&mut laptop).unwrap();
    assert_eq!(laptop.enrollment_progress(100).unwrap(), Enrolling::Waiting);

    // Alice's answer to an earlier request of the laptop is not an answer to
    // its new one, and the earlier request no longer shows.
    exchange(&mut server, &mut [&mut alice], &mut laptop);
    assert_eq!(alice.enrollment_prompts(100).unwrap().len(), 1);
    laptop.request_enrollment("Laptop", 100).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(laptop.enrollment_progress(100).unwrap(), Enrolling::Waiting);
    server.sync(&mut alice).unwrap();
    assert!(alice.enrollment_prompts(100).unwrap().is_empty());
}

#[test]
fn a_request_the_server_adds_shows_other_emoji_and_cannot_be_approved_by_mistake() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let mut laptop = requesting(&mut server, account, "Laptop");
    let device = laptop.device_keys_only().unwrap().device;

    // The server, holding the user's sign-in, adds a request of its own for
    // the same device identifier, and reveals for it after Alice answers.
    let (attacker, forged, nonce) = attacker_request(account, device);
    submit(
        &mut server,
        account,
        AnyObject::EnrollmentRequest(forged.clone()),
    );
    let emoji = exchange(&mut server, &mut [&mut alice], &mut laptop);
    let existing = server
        .account_objects(account)
        .into_iter()
        .find_map(|object| match object.parse() {
            Ok(AnyObject::EnrollmentResponse(response))
                if response.tbs.request == forged.hash() =>
            {
                Some(response.tbs.nonce)
            }
            _ => None,
        })
        .expect("Alice answers every request");
    let reveal = EnrollmentRevealContent {
        account,
        request: forged.hash(),
        existing_nonce: existing,
        nonce,
    };
    submit(
        &mut server,
        account,
        AnyObject::EnrollmentReveal(reveal.sign(&attacker).unwrap()),
    );
    server.sync(&mut alice).unwrap();

    // Both requests show, with different emoji; only the genuine one matches
    // what the laptop shows.
    let prompts = alice.enrollment_prompts(100).unwrap();
    assert_eq!(prompts.len(), 2);
    let genuine = prompts.iter().find(|prompt| prompt.emoji == emoji).unwrap();
    let other = prompts.iter().find(|prompt| prompt.emoji != emoji).unwrap();
    assert_eq!(other.request, forged.hash());
    // Approving the attacker's request with the laptop's emoji is refused.
    assert!(matches!(
        alice.approve_enrollment(other.request, &emoji, DeviceAccess::Full, 101),
        Err(Error::Refused(_))
    ));
    alice
        .approve_enrollment(genuine.request, &emoji, DeviceAccess::Full, 101)
        .unwrap();
    // The device has a certificate now, so the other request closes.
    assert!(alice.enrollment_prompts(101).unwrap().is_empty());
    server.sync(&mut alice).unwrap();
    server.sync(&mut laptop).unwrap();
    assert_eq!(
        laptop.enrollment_progress(102).unwrap(),
        Enrolling::Enrolled
    );
}

#[test]
fn a_reveal_signed_by_another_key_is_not_shown() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();
    let laptop = requesting(&mut server, account, "Laptop");
    let (_, request) = laptop.sent_request().unwrap().unwrap();
    server.sync(&mut alice).unwrap();
    alice.answer_enrollment_requests(100).unwrap();
    server.sync(&mut alice).unwrap();
    let existing = server
        .account_objects(account)
        .into_iter()
        .find_map(|object| match object.parse() {
            Ok(AnyObject::EnrollmentResponse(response)) => Some(response.tbs.nonce),
            _ => None,
        })
        .unwrap();
    // A reveal for the laptop's request with a nonce that does not open its
    // commitment, signed by the attacker.
    let (attacker, _, _) = attacker_request(account, Id::random().unwrap());
    let reveal = EnrollmentRevealContent {
        account,
        request: request.hash(),
        existing_nonce: existing,
        nonce: [1; 32],
    };
    submit(
        &mut server,
        account,
        AnyObject::EnrollmentReveal(reveal.sign(&attacker).unwrap()),
    );
    server.sync(&mut alice).unwrap();
    assert!(alice.enrollment_prompts(100).unwrap().is_empty());
    let _ = Hash::ZERO;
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
    // The key may be typed in lower case and with spaces instead of dashes.
    let typed = created.recovery_key.to_lowercase().replace('-', " ");
    phone.restore_with_recovery_key(&typed, 5).unwrap();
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
    let mut laptop = requesting(&mut server, account, "Laptop");
    exchange(&mut server, &mut [&mut alice], &mut laptop);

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
                name: Vec::new(),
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

/// A device that asks again replaces its own request; a new device that
/// asks after another gave up adds a request that comes after the one left
/// open. The prompts list them in the order they were stored, so that the
/// newest, the one a person asks with now, is last; approving it adds the
/// device that waits (sync, section 11.2).
#[test]
fn asking_again_replaces_a_request_and_a_newer_one_comes_last() {
    let mut server = LocalServer::default();
    let mut alice = engine();
    let account = alice.create_account(1).unwrap().account;
    server.sync(&mut alice).unwrap();

    // The same device asks again: one prompt, for its newer request.
    let mut laptop = requesting(&mut server, account, "Laptop");
    exchange(&mut server, &mut [&mut alice], &mut laptop);
    let first = only_prompt(&alice);
    laptop.request_enrollment("Laptop", 100).unwrap();
    server.sync(&mut laptop).unwrap();
    let again = exchange(&mut server, &mut [&mut alice], &mut laptop);
    let replaced = only_prompt(&alice);
    assert_ne!(replaced.request, first.request);
    assert_eq!(replaced.emoji, again);

    // The laptop gives up, its data deleted; a new device asks. The first
    // request stays open, and the new one comes last.
    drop(laptop);
    let mut phone = requesting(&mut server, account, "Phone");
    let emoji = exchange(&mut server, &mut [&mut alice], &mut phone);
    let prompts = alice.enrollment_prompts(100).unwrap();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert_eq!(prompts[0].request, replaced.request);
    let newest = prompts.last().unwrap();
    assert_eq!(newest.description, "Phone");
    assert_eq!(newest.emoji, emoji);
    alice
        .approve_enrollment(newest.request, &emoji, DeviceAccess::Full, 101)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut phone).unwrap();
    assert_eq!(phone.enrollment_progress(102).unwrap(), Enrolling::Enrolled);
}

#[test]
fn first_enrollment_request_does_not_expire_when_batch_clock_is_zero_or_stale() {
    let mut server = LocalServer::default();
    let t0 = 1_000_000;
    server.set_clock(t0);

    let mut alice = engine();
    let account = alice.create_account(t0).unwrap().account;
    server.sync(&mut alice).unwrap();

    // Case 1: 11 minutes later (`batch_clock == 0` on a fresh enrolling device
    // that flushes its first request before catch-up finishes, as `enroll()` does).
    let t1 = t0 + ENROLLMENT_REQUEST_LIFETIME + 60_000;
    server.set_clock(t1);

    let mut browser = engine();
    browser.prepare_device(account).unwrap();
    browser.request_enrollment("Firefox on Linux", t1).unwrap();
    server.flush(&mut browser, Scope::Account(account)).unwrap();
    // Before catch-up arrives, account log is not yet loaded so progress waits.
    assert_eq!(browser.enrollment_progress(t1).unwrap(), Enrolling::Waiting);
    // Catch-up delivers the account log and the authoritative server timestamp `t1`
    // for the already-acknowledged request position.
    server
        .catch_up(&mut browser, Scope::Account(account))
        .unwrap();
    assert_eq!(
        browser.enrollment_progress(t1).unwrap(),
        Enrolling::Waiting,
        "first enrollment request must not immediately expire after catch-up"
    );

    // Full device answers and approves on the very first attempt.
    server.sync(&mut alice).unwrap();
    assert!(alice.answer_enrollment_requests(t1 + 1_000).unwrap());
    server.sync(&mut alice).unwrap();
    server.sync(&mut browser).unwrap();
    let Enrolling::Compare { emoji } = browser.enrollment_progress(t1 + 1_000).unwrap() else {
        panic!("expected Compare on first enrollment attempt");
    };
    server.sync(&mut browser).unwrap();
    server.sync(&mut alice).unwrap();
    let prompt = alice
        .enrollment_prompts(t1 + 2_000)
        .unwrap()
        .into_iter()
        .next()
        .expect("prompt on full device");
    assert_eq!(prompt.emoji, emoji);
    alice
        .approve_enrollment(prompt.request, &emoji, DeviceAccess::Full, t1 + 2_000)
        .unwrap();
    server.sync(&mut alice).unwrap();
    server.sync(&mut browser).unwrap();
    assert_eq!(
        browser.enrollment_progress(t1 + 3_000).unwrap(),
        Enrolling::Enrolled
    );

    // Case 2: Account stays idle for >10 minutes (`batch_clock` on a caught-up
    // new device is `t1 + 2_000`, which is > ENROLLMENT_REQUEST_LIFETIME older
    // than `t2`).
    let t2 = t1 + ENROLLMENT_REQUEST_LIFETIME + 120_000;
    server.set_clock(t2);

    let mut desktop = engine();
    desktop.prepare_device(account).unwrap();
    server.sync(&mut desktop).unwrap();
    desktop.request_enrollment("RefMD on Linux", t2).unwrap();
    // Immediately after `flush` (`acknowledge`) and before the live broadcast
    // returns from the server, progress must already stay `Waiting`.
    server.flush(&mut desktop, Scope::Account(account)).unwrap();
    assert_eq!(
        desktop.enrollment_progress(t2).unwrap(),
        Enrolling::Waiting,
        "first request on caught-up idle account must not expire right after acknowledge"
    );
    // And after receiving the server broadcast (`take_in`), it remains `Waiting`
    // until `t2 + ENROLLMENT_REQUEST_LIFETIME`, then expires at `+ 1`.
    server
        .catch_up(&mut desktop, Scope::Account(account))
        .unwrap();
    assert_eq!(
        desktop
            .enrollment_progress(t2 + ENROLLMENT_REQUEST_LIFETIME)
            .unwrap(),
        Enrolling::Waiting
    );
    assert_eq!(
        desktop
            .enrollment_progress(t2 + ENROLLMENT_REQUEST_LIFETIME + 1)
            .unwrap(),
        Enrolling::Expired
    );
}
