//! The account of this device: creating it, and its secrets
//! (key hierarchy, section 2; sync, section 11.1).

use refmd_protocol::account::{
    AccountLog, AccountRecord, AccountRecordBody, AccountRecordContent, AccountSecrets,
    AuthorityRecord, DeviceCertificate, DeviceKind, KeyRecord, RecoveryBackupContent,
    RecoveryBackupContext, RecoveryKey, account_record_hash,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{AnyObject, Submission};
use refmd_protocol::wire::label::{SignatureLabel, signature as label};
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Hash, Id, KemPublicKey, SignaturePublicKey, Timestamp};
use zeroize::Zeroizing;

use crate::Error;
use crate::secrets::{self, name};
use crate::store::Store;

/// The keys of this device.
pub struct DeviceKeys {
    pub device: Id,
    pub signing: signature::SigningKey,
    pub encryption: kem::DecapsulationKey,
}

/// An account created on this device.
pub struct CreatedAccount {
    pub account: Id,
    pub device: Id,
    /// The recovery key text, shown to the user once and never stored.
    pub recovery_key: Zeroizing<String>,
    /// The account log, recovery backup, and nothing else, to submit on the
    /// account channel.
    pub submission: Submission,
}

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;
const SIGNATURE: SignatureSuite = SignatureSuite::MlDsa87;

/// Creates a new account with this device as its first full device, stores
/// the device keys and account secrets, and queues the account's first
/// records and recovery backup in the outbox.
pub fn create_account(store: &mut Store, created: Timestamp) -> Result<CreatedAccount, Error> {
    create_account_named(store, "", created)
}

/// Creates an account like [`create_account`], naming this device
/// `description` in its certificate, as an enrollment request would.
pub fn create_account_named(
    store: &mut Store,
    description: &str,
    created: Timestamp,
) -> Result<CreatedAccount, Error> {
    let recovery = RecoveryKey::generate()?;
    create_account_with_recovery(store, description, recovery, created)
}

/// Creates an account using a caller-generated `recovery` key so the user can
/// copy or download it before committing the account.
pub fn create_account_with_recovery(
    store: &mut Store,
    description: &str,
    recovery: RecoveryKey,
    created: Timestamp,
) -> Result<CreatedAccount, Error> {
    if secrets::get(store.connection(), name::ACCOUNT_ID)?.is_some() {
        return Err(Error::AccountExists);
    }
    let account = Id::random()?;
    let identity = signature::SigningKey::generate(SIGNATURE)?;
    let certification = signature::SigningKey::generate(SIGNATURE)?;
    let encryption = kem::DecapsulationKey::generate(KEM)?;
    let recovery_pair = recovery.key_pair(account)?;
    let device = DeviceKeys {
        device: Id::random()?,
        signing: signature::SigningKey::generate(SIGNATURE)?,
        encryption: kem::DecapsulationKey::generate(KEM)?,
    };

    let first = AccountRecordContent {
        account,
        sequence: 0,
        previous: Hash::ZERO,
        created,
        body: AccountRecordBody::Authority(AuthorityRecord {
            generation: 0,
            identity_key: SignaturePublicKey(identity.verifying_key()),
            certification_key: SignaturePublicKey(certification.verifying_key()),
        }),
    };
    let first = signed(&identity, label::AUTHORITY_RECORD, first)?;
    let mut log = AccountLog::first(&first).map_err(|_| Error::Internal("first account record"))?;
    let mut records: Vec<AccountRecord> = vec![first];
    let append = |label: SignatureLabel,
                  body: AccountRecordBody,
                  log: &mut AccountLog|
     -> Result<AccountRecord, Error> {
        let record = signed(&certification, label, log.next_content(created, body))?;
        log.apply(&record)
            .map_err(|_| Error::Internal("account record"))?;
        Ok(record)
    };
    let certificate = append(
        label::DEVICE_CERTIFICATE,
        AccountRecordBody::DeviceCertificate(DeviceCertificate {
            device: device.device,
            signing_key: SignaturePublicKey(device.signing.verifying_key()),
            encryption_key: KemPublicKey(device.encryption.encapsulation_key()),
            kind: DeviceKind::Full,
            name: crate::enrollment::description_bytes(description),
        }),
        &mut log,
    )?;
    let certificate_hash = account_record_hash(&certificate);
    records.push(certificate);
    records.push(append(
        label::ACCOUNT_ENCRYPTION_KEY,
        AccountRecordBody::AccountEncryptionKey(KeyRecord {
            generation: 0,
            key: KemPublicKey(encryption.encapsulation_key()),
        }),
        &mut log,
    )?);
    records.push(append(
        label::RECOVERY_KEY,
        AccountRecordBody::RecoveryKey(KeyRecord {
            generation: 0,
            key: KemPublicKey(recovery_pair.encapsulation_key()),
        }),
        &mut log,
    )?);

    let secrets = AccountSecrets {
        authority_generation: 0,
        certification_seed: Zeroizing::new(seed32(&certification)),
        encryption_generation: 0,
        encryption_seed: Zeroizing::new(*encryption.seed()),
    };
    let backup = RecoveryBackupContent {
        identity_seed: Zeroizing::new(seed32(&identity)),
        secrets,
    }
    .seal(
        RecoveryBackupContext {
            account,
            recovery_generation: 0,
            backup_sequence: 1,
        },
        &recovery_pair.encapsulation_key(),
    )?;
    drop(identity);

    let mut objects: Vec<_> = records
        .iter()
        .cloned()
        .map(|record| AnyObject::AccountRecord(record).to_object())
        .collect();
    objects.push(AnyObject::RecoveryBackup(backup).to_object());
    let submission = Submission { objects };

    store.transaction(|transaction| -> Result<(), Error> {
        secrets::put(transaction, name::DEVICE_ID, &device.device.0)?;
        secrets::put(
            transaction,
            name::DEVICE_SIGNING_SEED,
            device.signing.seed().as_slice(),
        )?;
        secrets::put(
            transaction,
            name::DEVICE_ENCRYPTION_SEED,
            device.encryption.seed(),
        )?;
        secrets::put(transaction, name::DEVICE_CERTIFICATE, &certificate_hash.0)?;
        secrets::put(transaction, name::ACCOUNT_ID, &account.0)?;
        secrets::put(transaction, name::AUTHORITY_GENERATION, &0u32.to_be_bytes())?;
        secrets::put(
            transaction,
            name::CERTIFICATION_SEED,
            certification.seed().as_slice(),
        )?;
        secrets::put(
            transaction,
            name::ENCRYPTION_GENERATION,
            &0u32.to_be_bytes(),
        )?;
        secrets::put(transaction, name::ENCRYPTION_SEED, encryption.seed())?;
        crate::outbox::queue(
            transaction,
            crate::Scope::Account(account),
            &submission,
            created,
        )?;
        Ok(())
    })?;
    Ok(CreatedAccount {
        account,
        device: device.device,
        recovery_key: recovery.to_text(),
        submission,
    })
}

fn seed32(key: &signature::SigningKey) -> [u8; 32] {
    key.seed().as_slice().try_into().expect("32-byte seed")
}

/// The keys of this device, once an account exists on it.
pub fn device_keys(store: &Store) -> Result<Option<DeviceKeys>, Error> {
    let connection = store.connection();
    let (Some(device), Some(signing), Some(encryption)) = (
        secrets::get_fixed::<16>(connection, name::DEVICE_ID)?,
        secrets::get(connection, name::DEVICE_SIGNING_SEED)?,
        secrets::get(connection, name::DEVICE_ENCRYPTION_SEED)?,
    ) else {
        return Ok(None);
    };
    Ok(Some(DeviceKeys {
        device: Id(*device),
        signing: signature::SigningKey::from_seed(SIGNATURE, &signing)?,
        encryption: kem::DecapsulationKey::from_seed(KEM, &encryption)?,
    }))
}

/// The account of this device.
pub fn account_id(store: &Store) -> Result<Option<Id>, Error> {
    Ok(secrets::get_fixed::<16>(store.connection(), name::ACCOUNT_ID)?.map(|id| Id(*id)))
}
