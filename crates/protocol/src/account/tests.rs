//! Tests of account logs, enrollment, secrets, recovery, and safety numbers.

use zeroize::Zeroizing;

use super::*;
use crate::authorization::{Permission, Permissions};
use crate::suite::{KemSuite, SignatureSuite, kem, signature};
use crate::wire::label::{SignatureLabel, signature as label};
use crate::wire::ops::signed;
use crate::wire::{Error, Hash, Id, KemPublicKey, SignaturePublicKey, decode, encode};

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;

fn signing_key() -> signature::SigningKey {
    signature::SigningKey::generate(SignatureSuite::MlDsa87).unwrap()
}

fn public(key: &signature::SigningKey) -> SignaturePublicKey {
    SignaturePublicKey(key.verifying_key())
}

fn kem_key() -> kem::DecapsulationKey {
    kem::DecapsulationKey::generate(KEM).unwrap()
}

/// Builds account logs record by record.
struct Builder {
    account: Id,
    identity: signature::SigningKey,
    certification: signature::SigningKey,
    records: Vec<AccountRecord>,
    authority_generation: u32,
}

impl Builder {
    fn new() -> Self {
        let identity = signing_key();
        let certification = signing_key();
        let account = Id::random().unwrap();
        let mut builder = Self {
            account,
            identity,
            certification,
            records: Vec::new(),
            authority_generation: 0,
        };
        let body = builder.authority_body(0);
        let record = builder.sign_with(&builder.identity, label::AUTHORITY_RECORD, body);
        builder.records.push(record);
        builder
    }

    fn authority_body(&self, generation: u32) -> AccountRecordBody {
        AccountRecordBody::Authority(AuthorityRecord {
            generation,
            identity_key: public(&self.identity),
            certification_key: public(&self.certification),
        })
    }

    fn content(&self, body: AccountRecordBody) -> AccountRecordContent {
        let (sequence, previous) = match self.records.last() {
            None => (0, Hash::ZERO),
            Some(last) => (last.tbs.sequence + 1, account_record_hash(last)),
        };
        AccountRecordContent {
            account: self.account,
            sequence,
            previous,
            created: 1_700_000_000_000,
            body,
        }
    }

    fn sign_with(
        &self,
        key: &signature::SigningKey,
        label: SignatureLabel,
        body: AccountRecordBody,
    ) -> AccountRecord {
        signed(key, label, self.content(body)).unwrap()
    }

    fn certified(&self, label: SignatureLabel, body: AccountRecordBody) -> AccountRecord {
        self.sign_with(&self.certification, label, body)
    }

    fn push(&mut self, record: AccountRecord) -> Hash {
        let hash = account_record_hash(&record);
        self.records.push(record);
        hash
    }

    fn certificate(
        &self,
        device: Id,
        kind: DeviceKind,
    ) -> (DeviceCertificate, signature::SigningKey) {
        let key = signing_key();
        let certificate = DeviceCertificate {
            device,
            signing_key: public(&key),
            encryption_key: KemPublicKey(kem_key().encapsulation_key()),
            kind,
            name: Vec::new(),
        };
        (certificate, key)
    }

    fn add_device(&mut self, kind: DeviceKind) -> (Id, Hash) {
        let device = Id::random().unwrap();
        let (certificate, _) = self.certificate(device, kind);
        let record = self.certified(
            label::DEVICE_CERTIFICATE,
            AccountRecordBody::DeviceCertificate(certificate),
        );
        (device, self.push(record))
    }

    /// Certifies a device with its signing key `key`; returns the
    /// certificate's hash.
    fn device(&mut self, key: &signature::SigningKey, kind: DeviceKind) -> Hash {
        let certificate = DeviceCertificate {
            device: Id::random().unwrap(),
            signing_key: public(key),
            encryption_key: KemPublicKey(kem_key().encapsulation_key()),
            kind,
            name: Vec::new(),
        };
        let record = self.certified(
            label::DEVICE_CERTIFICATE,
            AccountRecordBody::DeviceCertificate(certificate),
        );
        self.push(record)
    }

    fn rotate(&mut self) {
        self.certification = signing_key();
        self.authority_generation += 1;
        let body = self.authority_body(self.authority_generation);
        let record = self.sign_with(&self.identity, label::AUTHORITY_RECORD, body);
        self.push(record);
    }

    fn key_record(&mut self, recovery: bool, generation: u32, key: &kem::DecapsulationKey) {
        let body = KeyRecord {
            generation,
            key: KemPublicKey(key.encapsulation_key()),
        };
        let record = if recovery {
            self.certified(label::RECOVERY_KEY, AccountRecordBody::RecoveryKey(body))
        } else {
            self.certified(
                label::ACCOUNT_ENCRYPTION_KEY,
                AccountRecordBody::AccountEncryptionKey(body),
            )
        };
        self.push(record);
    }

    fn log(&self) -> Result<AccountLog, LogError> {
        AccountLog::verify(&self.records)
    }
}

#[test]
fn a_complete_log_verifies_and_reports_its_state() {
    let mut builder = Builder::new();
    let (full, full_hash) = builder.add_device(DeviceKind::Full);
    let scope = vec![ScopeEntry {
        workspace: Id::random().unwrap(),
        resource: None,
        permissions: Permissions::of(&[Permission::Edit, Permission::Comment]),
    }];
    let (restricted, restricted_hash) = builder.add_device(DeviceKind::Restricted(scope.clone()));
    let encryption = kem_key();
    builder.key_record(false, 0, &encryption);
    builder.key_record(true, 0, &kem_key());

    let log = builder.log().unwrap();
    assert_eq!(log.account(), builder.account);
    assert_eq!(log.sequence(), 4);
    assert_eq!(
        log.fingerprint(),
        account_fingerprint(&public(&builder.identity))
    );
    assert_eq!(
        log.encryption_key().unwrap().key.0,
        encryption.encapsulation_key()
    );
    assert_eq!(log.device(&full).unwrap().certificate_hash, full_hash);
    assert_eq!(
        log.valid_certificate(&restricted_hash).unwrap().kind,
        DeviceKind::Restricted(scope)
    );
    assert_eq!(log.valid_certificate(&full_hash).unwrap().device, full);
    assert!(!log.device(&restricted).unwrap().revoked());
}

#[test]
fn records_round_trip_through_their_encoding() {
    let mut builder = Builder::new();
    builder.add_device(DeviceKind::Restricted(vec![ScopeEntry {
        workspace: Id::random().unwrap(),
        resource: Some(Id::random().unwrap()),
        permissions: Permissions::ALL,
    }]));
    for record in &builder.records {
        assert_eq!(&decode::<AccountRecord>(&encode(record)).unwrap(), record);
    }
    let mut bytes = encode(&builder.records[0]);
    bytes[1] = 2;
    assert_eq!(decode::<AccountRecord>(&bytes), Err(Error::InvalidValue));
}

#[test]
fn permission_bits_beyond_the_defined_ones_are_rejected() {
    assert_eq!(Permissions::from_bits(0x1000), Err(Error::InvalidValue));
    assert!(Permissions::from_bits(0x0fff).is_ok());
    let names: Vec<&str> = Permissions::of(&[Permission::Share, Permission::Edit])
        .iter()
        .map(Permission::name)
        .collect();
    assert_eq!(names, ["edit", "share"]);
}

#[test]
fn the_first_record_must_be_an_authority_record_of_generation_zero() {
    let builder = Builder::new();
    let mut wrong = builder.records[0].clone();
    wrong.tbs.sequence = 1;
    assert!(AccountLog::first(&wrong).is_err());

    let (certificate, _) = builder.certificate(Id::random().unwrap(), DeviceKind::Full);
    let mut empty = Builder {
        records: Vec::new(),
        ..Builder::new()
    };
    let first = empty.certified(
        label::DEVICE_CERTIFICATE,
        AccountRecordBody::DeviceCertificate(certificate),
    );
    assert_eq!(AccountLog::first(&first), Err(LogError::InvalidFirstRecord));

    empty.authority_generation = 1;
    let body = empty.authority_body(1);
    let record = empty.sign_with(&empty.identity, label::AUTHORITY_RECORD, body);
    assert_eq!(
        AccountLog::first(&record),
        Err(LogError::InvalidFirstRecord)
    );
}

#[test]
fn records_must_chain_to_the_latest_verified_record() {
    let mut builder = Builder::new();
    let mut log = builder.log().unwrap();
    let (certificate, _) = builder.certificate(Id::random().unwrap(), DeviceKind::Full);
    let body = AccountRecordBody::DeviceCertificate(certificate);
    let record = builder.certified(label::DEVICE_CERTIFICATE, body.clone());

    let mut skipped = builder.content(body.clone());
    skipped.sequence = 2;
    let skipped = signed(&builder.certification, label::DEVICE_CERTIFICATE, skipped).unwrap();
    assert_eq!(
        log.apply(&skipped),
        Err(LogError::WrongSequence {
            expected: 1,
            found: 2
        })
    );

    let mut broken = builder.content(body.clone());
    broken.previous = Hash([1; 48]);
    let broken = signed(&builder.certification, label::DEVICE_CERTIFICATE, broken).unwrap();
    assert_eq!(log.apply(&broken), Err(LogError::BrokenChain));

    let mut other = builder.content(body);
    other.account = Id::random().unwrap();
    let other = signed(&builder.certification, label::DEVICE_CERTIFICATE, other).unwrap();
    assert_eq!(log.apply(&other), Err(LogError::WrongAccount));

    let before = log.clone();
    assert!(log.apply(&broken).is_err());
    assert_eq!(log, before, "a rejected record leaves the state unchanged");
    builder.push(record.clone());
    log.apply(&record).unwrap();
}

#[test]
fn records_must_be_signed_by_the_required_key_with_the_required_label() {
    let builder = Builder::new();
    let mut log = builder.log().unwrap();
    let (certificate, device_key) = builder.certificate(Id::random().unwrap(), DeviceKind::Full);
    let body = AccountRecordBody::DeviceCertificate(certificate);
    for (key, label) in [
        (&builder.identity, label::DEVICE_CERTIFICATE),
        (&device_key, label::DEVICE_CERTIFICATE),
        (&builder.certification, label::DEVICE_REVOCATION),
    ] {
        assert_eq!(
            log.apply(&builder.sign_with(key, label, body.clone())),
            Err(LogError::InvalidSignature)
        );
    }
    log.apply(&builder.certified(label::DEVICE_CERTIFICATE, body))
        .unwrap();
}

#[test]
fn authority_records_rotate_the_certification_key_and_keep_the_identity() {
    let mut builder = Builder::new();
    let old = builder.certification.clone_seed();
    builder.rotate();
    let mut log = builder.log().unwrap();
    assert_eq!(log.authority_generation(), 1);

    let (certificate, _) = builder.certificate(Id::random().unwrap(), DeviceKind::Full);
    let body = AccountRecordBody::DeviceCertificate(certificate);
    assert_eq!(
        log.apply(&builder.sign_with(&old, label::DEVICE_CERTIFICATE, body.clone())),
        Err(LogError::InvalidSignature)
    );
    let record = builder.certified(label::DEVICE_CERTIFICATE, body);
    log.apply(&record).unwrap();
    builder.push(record);

    let impostor = signing_key();
    let body = AccountRecordBody::Authority(AuthorityRecord {
        generation: 2,
        identity_key: public(&impostor),
        certification_key: public(&signing_key()),
    });
    assert_eq!(
        log.apply(&builder.sign_with(&impostor, label::AUTHORITY_RECORD, body)),
        Err(LogError::IdentityKeyChanged)
    );

    let skipped = AccountRecordBody::Authority(AuthorityRecord {
        generation: 3,
        identity_key: public(&builder.identity),
        certification_key: public(&signing_key()),
    });
    let record = builder.sign_with(&builder.identity, label::AUTHORITY_RECORD, skipped);
    assert_eq!(
        log.apply(&record),
        Err(LogError::WrongGeneration {
            expected: 2,
            found: 3
        })
    );
}

trait CloneSeed {
    fn clone_seed(&self) -> signature::SigningKey;
}

impl CloneSeed for signature::SigningKey {
    fn clone_seed(&self) -> signature::SigningKey {
        signature::SigningKey::from_seed(self.suite(), self.seed().as_slice()).unwrap()
    }
}

#[test]
fn generations_increase_by_one() {
    let mut builder = Builder::new();
    builder.key_record(false, 0, &kem_key());
    let mut log = builder.log().unwrap();
    let body = AccountRecordBody::AccountEncryptionKey(KeyRecord {
        generation: 2,
        key: KemPublicKey(kem_key().encapsulation_key()),
    });
    let record = builder.certified(label::ACCOUNT_ENCRYPTION_KEY, body);
    assert_eq!(
        log.apply(&record),
        Err(LogError::WrongGeneration {
            expected: 1,
            found: 2
        })
    );
    let body = AccountRecordBody::RecoveryKey(KeyRecord {
        generation: 1,
        key: KemPublicKey(kem_key().encapsulation_key()),
    });
    let record = builder.certified(label::RECOVERY_KEY, body);
    assert_eq!(
        log.apply(&record),
        Err(LogError::WrongGeneration {
            expected: 0,
            found: 1
        })
    );
}

#[test]
fn revocation_names_the_current_certificate_and_is_final() {
    let mut builder = Builder::new();
    let (device, first_hash) = builder.add_device(DeviceKind::Full);
    let first_sequence = builder.records.len() as u64 - 1;
    let (certificate, _) = builder.certificate(device, DeviceKind::Full);
    let record = builder.certified(
        label::DEVICE_CERTIFICATE,
        AccountRecordBody::DeviceCertificate(certificate.clone()),
    );
    let second_hash = builder.push(record);
    let mut log = builder.log().unwrap();
    assert!(
        log.valid_certificate(&first_hash).is_none(),
        "a newer certificate supersedes the earlier one"
    );
    assert!(
        log.certificate_at(&first_hash, first_sequence).is_some(),
        "it was valid before"
    );
    assert!(log.valid_certificate(&second_hash).is_some());
    // The device of both certificates is active, so what it signed under the
    // earlier one is kept.
    assert!(log.certified_device_active(&first_hash));
    assert!(log.certified_device_active(&second_hash));

    let revocation = AccountRecordBody::DeviceRevocation(DeviceRevocation {
        device,
        certificate: second_hash,
    });
    let unrotated = builder.certified(label::DEVICE_REVOCATION, revocation.clone());
    assert_eq!(
        log.apply(&unrotated),
        Err(LogError::RevocationWithoutRotation)
    );

    builder.rotate();
    let rotation = builder.records.last().unwrap().clone();
    log.apply(&rotation).unwrap();
    let stale = builder.certified(
        label::DEVICE_REVOCATION,
        AccountRecordBody::DeviceRevocation(DeviceRevocation {
            device,
            certificate: first_hash,
        }),
    );
    assert_eq!(log.apply(&stale), Err(LogError::UnknownCertificate));
    let revocation = builder.certified(label::DEVICE_REVOCATION, revocation);
    builder.push(revocation.clone());
    log.apply(&revocation).unwrap();
    assert!(log.valid_certificate(&second_hash).is_none());
    // Once the device is revoked, neither certificate keeps it active.
    assert!(!log.certified_device_active(&first_hash));
    assert!(!log.certified_device_active(&second_hash));
    assert!(
        log.certificate_at(&second_hash, log.sequence() - 1)
            .is_some(),
        "valid before the revocation"
    );
    assert!(log.revoked_device_between(log.sequence() - 1, log.sequence()));

    let again = builder.certified(
        label::DEVICE_CERTIFICATE,
        AccountRecordBody::DeviceCertificate(certificate),
    );
    assert_eq!(log.apply(&again), Err(LogError::RevokedDevice(device)));
}

#[test]
fn restricted_devices_are_revoked_without_rotation_and_keys_need_renewal() {
    let mut builder = Builder::new();
    let (restricted, restricted_hash) = builder.add_device(DeviceKind::Restricted(Vec::new()));
    let (full, full_hash) = builder.add_device(DeviceKind::Full);
    builder.key_record(false, 0, &kem_key());
    let revocation = builder.certified(
        label::DEVICE_REVOCATION,
        AccountRecordBody::DeviceRevocation(DeviceRevocation {
            device: restricted,
            certificate: restricted_hash,
        }),
    );
    builder.push(revocation);
    let log = builder.log().unwrap();
    assert!(
        log.usable_encryption_key().is_some(),
        "revoking a restricted device keeps the key usable"
    );

    builder.rotate();
    let revocation = builder.certified(
        label::DEVICE_REVOCATION,
        AccountRecordBody::DeviceRevocation(DeviceRevocation {
            device: full,
            certificate: full_hash,
        }),
    );
    builder.push(revocation);
    let log = builder.log().unwrap();
    assert!(
        log.usable_encryption_key().is_none(),
        "a key recorded before a full revocation is not usable"
    );
    builder.key_record(false, 1, &kem_key());
    assert!(builder.log().unwrap().usable_encryption_key().is_some());
}

#[test]
fn enrollment_binds_the_request_and_both_nonces() {
    let mut builder = Builder::new();
    let encryption = kem_key();
    builder.key_record(false, 0, &encryption);
    let first_key = signing_key();
    let first = builder.device(&first_key, DeviceKind::Full);
    let second_key = signing_key();
    let second = builder.device(&second_key, DeviceKind::Full);
    let restricted_key = signing_key();
    let restricted = builder.device(&restricted_key, DeviceKind::Restricted(Vec::new()));
    let log = builder.log().unwrap();
    let account = log.account();
    let seed = [7u8; 64];
    let new_key = signing_key();
    let device = Id::random().unwrap();
    let nonce = EnrollmentNonce::new(account, device).unwrap();
    let request = EnrollmentRequest {
        account,
        device,
        signing_key: public(&new_key),
        encryption_key: KemPublicKey(kem_key().encapsulation_key()),
        nonce_commitment: nonce.commitment(),
        created: 1_000,
        description: b"Firefox on Linux".to_vec(),
    };
    assert!(request.opens(&nonce.nonce));
    assert!(!request.opens(&[0; 32]));
    assert!(request.fresh_at(1_000 + ENROLLMENT_CLOCK_SKEW));
    assert!(!request.fresh_at(1_000 + ENROLLMENT_CLOCK_SKEW + 1));

    // Every full device derives the same nonce for the request; another
    // request, generation, or seed gives another.
    let existing = existing_enrollment_nonce(&seed, account, 0, request.hash()).unwrap();
    assert_eq!(
        existing_enrollment_nonce(&seed, account, 0, request.hash()).unwrap(),
        existing
    );
    assert_ne!(
        existing_enrollment_nonce(&seed, account, 1, request.hash()).unwrap(),
        existing
    );
    assert_ne!(
        existing_enrollment_nonce(&[8; 64], account, 0, request.hash()).unwrap(),
        existing
    );
    let response = |certificate: Hash, key: &signature::SigningKey, generation: u32| {
        EnrollmentResponseContent {
            account,
            request: request.hash(),
            encryption_generation: generation,
            nonce: existing,
            existing_certificate: certificate,
        }
        .sign(key)
        .unwrap()
    };
    // Either full device may answer; a restricted device, a signature by
    // another key, a stale generation, or another request is refused.
    assert!(verify_enrollment_response(&log, &request, &response(first, &first_key, 0)).is_ok());
    assert!(verify_enrollment_response(&log, &request, &response(second, &second_key, 0)).is_ok());
    let refused = [
        response(restricted, &restricted_key, 0),
        response(first, &second_key, 0),
        response(first, &first_key, 1),
    ];
    for answer in &refused {
        assert!(verify_enrollment_response(&log, &request, answer).is_err());
    }
    let mut other_request = request.clone();
    other_request.created += 1;
    assert!(
        verify_enrollment_response(&log, &other_request, &response(first, &first_key, 0)).is_err()
    );

    // The new device reveals its nonce for the account's, signed with its key.
    let reveal = EnrollmentRevealContent {
        account,
        request: request.hash(),
        existing_nonce: existing,
        nonce: nonce.nonce,
    }
    .sign(&new_key)
    .unwrap();
    assert!(verify_enrollment_reveal(&request, &existing, &reveal).is_ok());
    assert!(verify_enrollment_reveal(&request, &[0; 32], &reveal).is_err());
    let by_other = reveal.tbs.sign(&first_key).unwrap();
    assert!(verify_enrollment_reveal(&request, &existing, &by_other).is_err());
    let mut wrong_nonce = reveal.tbs;
    wrong_nonce.nonce[0] ^= 1;
    let wrong_nonce = wrong_nonce.sign(&new_key).unwrap();
    assert!(verify_enrollment_reveal(&request, &existing, &wrong_nonce).is_err());

    // All devices derive the same seven emoji from the transcript, and any
    // change to it changes them.
    let transcript = EnrollmentTranscript {
        request: request.clone(),
        existing_nonce: existing,
        nonce: nonce.nonce,
    };
    let emoji = transcript.emoji();
    assert!(emoji.iter().all(|index| *index < 64));
    assert_eq!(transcript.emoji_names().len(), ENROLLMENT_EMOJI_COUNT);
    let mut changed = transcript.clone();
    changed.existing_nonce[0] ^= 1;
    assert_ne!(changed.emoji(), emoji);
    let mut described = transcript.clone();
    described.request.description = b"Chrome".to_vec();
    assert_ne!(described.emoji(), emoji);

    // A decline from a full device verifies; from the new device not.
    let decline = EnrollmentDeclineContent {
        account,
        request: request.hash(),
        existing_certificate: first,
    };
    assert!(verify_enrollment_decline(&log, &decline.sign(&first_key).unwrap()).is_ok());
    assert!(verify_enrollment_decline(&log, &decline.sign(&new_key).unwrap()).is_err());

    // The emoji identifiers are distinct.
    let names: std::collections::BTreeSet<&str> =
        ENROLLMENT_EMOJI.iter().map(|(name, _)| *name).collect();
    assert_eq!(names.len(), 64);
}

#[test]
fn account_secrets_are_accepted_only_if_they_match_the_log() {
    let mut builder = Builder::new();
    let encryption = kem_key();
    builder.key_record(false, 0, &encryption);
    let log = builder.log().unwrap();
    let secrets = AccountSecrets {
        authority_generation: 0,
        certification_seed: Zeroizing::new(
            builder.certification.seed().as_slice().try_into().unwrap(),
        ),
        encryption_generation: 0,
        encryption_seed: Zeroizing::new(*encryption.seed()),
    };
    let device = Id::random().unwrap();
    let recipient = kem_key();
    let sealed = secrets
        .seal(builder.account, device, &recipient.encapsulation_key())
        .unwrap();
    let opened = AccountSecrets::open(device, &recipient, &sealed, &log).unwrap();
    assert_eq!(opened.certification_seed, secrets.certification_seed);
    assert_eq!(opened.encryption_seed, secrets.encryption_seed);
    assert!(AccountSecrets::open(Id::random().unwrap(), &recipient, &sealed, &log).is_err());

    // Secrets of someone else's choosing, sealed with the right context.
    let forged = AccountSecrets {
        encryption_seed: Zeroizing::new(*kem_key().seed()),
        ..secrets.clone()
    };
    let sealed = forged
        .seal(builder.account, device, &recipient.encapsulation_key())
        .unwrap();
    assert_eq!(
        AccountSecrets::open(device, &recipient, &sealed, &log).err(),
        Some(Error::InvalidValue)
    );
    let forged = AccountSecrets {
        certification_seed: Zeroizing::new(*signing_key().seed()),
        ..secrets
    };
    let sealed = forged
        .seal(builder.account, device, &recipient.encapsulation_key())
        .unwrap();
    assert_eq!(
        AccountSecrets::open(device, &recipient, &sealed, &log).err(),
        Some(Error::InvalidValue)
    );
}

#[test]
fn recovery_keys_round_trip_through_their_text() {
    let key = RecoveryKey::generate().unwrap();
    let text = key.to_text();
    assert_eq!(text.len(), 56 + 13);
    assert_eq!(text.split('-').count(), 14);
    let parsed = RecoveryKey::from_text(&text).unwrap();
    assert_eq!(parsed.to_text(), text);
    let relaxed = text
        .to_lowercase()
        .replace('-', " ")
        .replace('1', "l")
        .replace('0', "o");
    assert_eq!(RecoveryKey::from_text(&relaxed).unwrap().to_text(), text);

    assert_eq!(
        RecoveryKey::from_text(&text[..text.len() - 1]).err(),
        Some(Error::InvalidLength)
    );
    let mut typo: Vec<char> = text.chars().collect();
    typo[0] = if typo[0] == 'A' { 'B' } else { 'A' };
    assert_eq!(
        RecoveryKey::from_text(&typo.iter().collect::<String>()).err(),
        Some(Error::InvalidValue)
    );
    assert_eq!(
        RecoveryKey::from_text(&"U".repeat(56)).err(),
        Some(Error::InvalidValue)
    );
}

#[test]
fn recovery_key_text_rejects_nonzero_padding() {
    // Character 52 holds the last key bit and four padding bits.
    let key = RecoveryKey::generate().unwrap();
    let text: Vec<char> = key
        .to_text()
        .chars()
        .filter(|character| *character != '-')
        .collect();
    let index = 51;
    let value = super::recovery_test_support::value(text[index]);
    let mut changed = text.clone();
    changed[index] = super::recovery_test_support::character(value | 0b0111);
    if changed != text {
        assert_eq!(
            RecoveryKey::from_text(&changed.iter().collect::<String>()).err(),
            Some(Error::InvalidValue)
        );
    }
}

#[test]
fn recovery_backups_are_accepted_only_if_they_match_the_log() {
    let mut builder = Builder::new();
    let secrets = AccountSecrets {
        authority_generation: 0,
        certification_seed: Zeroizing::new(
            builder.certification.seed().as_slice().try_into().unwrap(),
        ),
        encryption_generation: 0,
        encryption_seed: Zeroizing::new(*kem_key().seed()),
    };
    let recovery = RecoveryKey::generate().unwrap();
    let recovery_pair = recovery.key_pair(builder.account).unwrap();
    builder.key_record(false, 0, &secrets.encryption_key().unwrap());
    builder.key_record(true, 0, &recovery_pair);
    let log = builder.log().unwrap();

    let content = RecoveryBackupContent {
        identity_seed: Zeroizing::new(builder.identity.seed().as_slice().try_into().unwrap()),
        secrets: secrets.clone(),
    };
    let context = RecoveryBackupContext {
        account: builder.account,
        recovery_generation: 0,
        backup_sequence: 1,
    };
    let backup = content
        .seal(context, &recovery_pair.encapsulation_key())
        .unwrap();
    let decoded: RecoveryBackup = decode(&encode(&backup)).unwrap();
    let opened = recovery.key_pair(builder.account).unwrap();
    assert!(decoded.open(&opened, &log).is_ok());

    let forged = RecoveryBackupContent {
        identity_seed: Zeroizing::new(*signing_key().seed()),
        secrets,
    };
    let forged = forged
        .seal(context, &recovery_pair.encapsulation_key())
        .unwrap();
    assert_eq!(forged.open(&opened, &log).err(), Some(Error::InvalidValue));

    let other_account = RecoveryKey::generate()
        .unwrap()
        .key_pair(builder.account)
        .unwrap();
    assert!(backup.open(&other_account, &log).is_err());
}

#[test]
fn safety_numbers_do_not_depend_on_the_order() {
    let (a, b) = (signing_key(), signing_key());
    let (first, second) = ((Id([1; 16]), public(&a)), (Id([2; 16]), public(&b)));
    let number = safety_number((first.0, &first.1), (second.0, &second.1));
    assert_eq!(
        number,
        safety_number((second.0, &second.1), (first.0, &first.1))
    );
    assert_eq!(number.len(), 60);
    assert!(number.chars().all(|character| character.is_ascii_digit()));
    assert_eq!(grouped_safety_number(&number).split(' ').count(), 12);
    assert_ne!(
        number,
        safety_number((first.0, &first.1), (Id([3; 16]), &second.1))
    );
}

#[test]
fn device_certificates_carry_a_bounded_name() {
    let certificate = DeviceCertificate {
        device: Id([1; 16]),
        signing_key: public(&signing_key()),
        encryption_key: KemPublicKey(kem_key().encapsulation_key()),
        kind: DeviceKind::Full,
        name: "Firefox on Linux".as_bytes().to_vec(),
    };
    assert_eq!(
        decode::<DeviceCertificate>(&encode(&certificate)).unwrap(),
        certificate
    );
    // The name has a one-byte length, so it cannot exceed 255 bytes.
    assert_eq!(DEVICE_NAME, 255);
}
