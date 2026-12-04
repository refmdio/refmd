//! Adding a device to an account: by an existing full device with a code
//! comparison (key hierarchy, section 2.5; sync, section 11.2), or with the
//! recovery key (key hierarchy, section 2.7).
//!
//! The existing device publishes a commitment to a nonce; the new device
//! publishes its request only after it has seen a commitment; the existing
//! device then reveals the nonce. Both devices show the twelve-digit code of
//! the transcript, and after the user confirms on the existing device that
//! the codes match, it certifies the new device and sends it the account
//! secrets. Desktop devices have no camera, so the QR variant is not offered.

use refmd_protocol::account::{
    AccountLog, AccountRecordBody, AccountSecrets, AccountSecretsContext, DeviceCertificate,
    DeviceKind, EnrollmentRequest, EnrollmentReveal, EnrollmentTranscript, RecoveryBackup,
    RecoveryKey,
};
use refmd_protocol::suite::{KemSuite, SignatureSuite, kem, signature};
use refmd_protocol::sync::{
    AccountSecretsTransfer, AnyObject, EnrollmentCommitment, EnrollmentRevealMessage, Object,
    Submission,
};
use refmd_protocol::wire::label::signature as label;
use refmd_protocol::wire::ops::signed;
use refmd_protocol::wire::{Id, KemPublicKey, SignaturePublicKey, Timestamp, decode, encode};
use rusqlite::params;
use zeroize::Zeroizing;

use crate::secrets::{self, name};
use crate::{Engine, Error, Scope, outbox};

/// How long a commitment invites requests: enrollment messages are deleted
/// after 30 days, but a commitment older than this belongs to an abandoned
/// attempt.
pub const ENROLLMENT_WINDOW: u64 = 15 * 60 * 1000;

/// The names of enrollment secrets.
pub(crate) mod secret {
    /// On the new device: the session it answered and its encoded request.
    pub const REQUEST: &str = "enrollment.request";
    /// On the existing device: the session and its encoded reveal.
    pub const SESSION: &str = "enrollment.session";
    /// On the existing device: the new device the reveal was sent to.
    pub const TARGET: &str = "enrollment.target";
}

const KEM: KemSuite = KemSuite::MlKem1024HkdfSha384Aes256Gcm;
const SIGNATURE: SignatureSuite = SignatureSuite::MlDsa87;

/// The progress of this device's enrollment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Enrolling {
    /// Waiting for another device of the account to start adding a device.
    WaitingForOtherDevice,
    /// The request is sent; waiting for the other device's reveal.
    WaitingForCode,
    /// Both devices show this code; waiting for the other device's approval.
    Compare { code: String },
    /// This device is a full device of the account.
    Enrolled,
}

/// The progress of adding another device from this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddingDevice {
    /// No device is being added.
    Idle,
    /// The commitment is published; waiting for the new device's request.
    Waiting,
    /// Both devices show this code; the user confirms that they match.
    Confirm { device: Id, code: String },
}

/// A device of the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSummary {
    pub device: Id,
    pub full: bool,
    pub revoked: bool,
    pub this_device: bool,
}

/// An account-scope object stored on this device.
pub(crate) struct StoredAccountObject {
    pub(crate) position: u64,
    pub(crate) stored: Timestamp,
    pub(crate) object: AnyObject,
}

impl Engine {
    /// Whether this device holds the account secrets of a full device.
    pub fn is_full_device(&self) -> Result<bool, Error> {
        let connection = self.store().connection();
        Ok(
            secrets::get(connection, name::CERTIFICATION_SEED)?.is_some()
                && secrets::get(connection, name::DEVICE_CERTIFICATE)?.is_some(),
        )
    }

    /// Prepares this device to join `account`: creates its device keys,
    /// which another device certifies or the recovery key does.
    pub fn prepare_device(&mut self, account: Id) -> Result<(), Error> {
        if let Some(existing) = self.account()? {
            return if existing == account {
                Ok(())
            } else {
                Err(Error::AccountExists)
            };
        }
        let device = Id::random()?;
        let signing = signature::SigningKey::generate(SIGNATURE)?;
        let encryption = kem::DecapsulationKey::generate(KEM)?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, name::DEVICE_ID, &device.0)?;
                secrets::put(
                    transaction,
                    name::DEVICE_SIGNING_SEED,
                    signing.seed().as_slice(),
                )?;
                secrets::put(transaction, name::DEVICE_ENCRYPTION_SEED, encryption.seed())?;
                secrets::put(transaction, name::ACCOUNT_ID, &account.0)?;
                Ok(())
            })
    }

    /// The devices of the account, as its log records them.
    pub fn devices(&self) -> Result<Vec<DeviceSummary>, Error> {
        let Some(account) = self.account()? else {
            return Ok(Vec::new());
        };
        let Some(log) = self.account_log(&account) else {
            return Ok(Vec::new());
        };
        let this =
            secrets::get_fixed::<16>(self.store().connection(), name::DEVICE_ID)?.map(|id| Id(*id));
        let mut devices: Vec<DeviceSummary> = log
            .devices()
            .map(|device| DeviceSummary {
                device: device.certificate.device,
                full: device.certificate.kind == DeviceKind::Full,
                revoked: device.revoked_at.is_some(),
                this_device: Some(device.certificate.device) == this,
            })
            .collect();
        devices.sort_by(|a, b| {
            b.this_device
                .cmp(&a.this_device)
                .then(a.revoked.cmp(&b.revoked))
                .then(a.device.cmp(&b.device))
        });
        Ok(devices)
    }

    /// Advances this device's enrollment with what the account channel
    /// delivered: answers a fresh commitment with the request, shows the code
    /// once the reveal arrives, and becomes a full device once the account
    /// secrets arrive. `now` is the current time.
    pub fn enrollment_progress(&mut self, now: Timestamp) -> Result<Enrolling, Error> {
        if self.is_full_device()? || self.complete_restricted_enrollment()? {
            return Ok(Enrolling::Enrolled);
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let keys = self.device_keys_only()?;
        let objects = self.account_objects(account)?;

        // The secrets, once the other device approved.
        if let Some(log) = self.account_log(&account).cloned() {
            for stored in &objects {
                if let AnyObject::AccountSecrets(transfer) = &stored.object
                    && transfer.context.device == keys.device
                    && let Ok(secrets) =
                        AccountSecrets::open(keys.device, &keys.encryption, &transfer.sealed, &log)
                {
                    self.complete_enrollment(&log, keys.device, &secrets)?;
                    return Ok(Enrolling::Enrolled);
                }
            }
        }

        let sent = secrets::get(self.store().connection(), secret::REQUEST)?;
        if let Some(sent) = sent {
            let session = Id(sent[..16]
                .try_into()
                .map_err(|_| Error::Internal("request"))?);
            let request: EnrollmentRequest = decode(&sent[16..])?;
            let commitment = objects.iter().find_map(|stored| match &stored.object {
                AnyObject::EnrollmentCommitment(commitment) if commitment.session == session => {
                    Some(commitment.commitment)
                }
                _ => None,
            });
            for stored in &objects {
                if let AnyObject::EnrollmentReveal(message) = &stored.object
                    && message.session == session
                    && message.device == keys.device
                    && Some(message.reveal.commitment()) == commitment
                {
                    let code = EnrollmentTranscript {
                        request: request.clone(),
                        reveal: message.reveal,
                    }
                    .grouped_code();
                    return Ok(Enrolling::Compare { code });
                }
            }
            return Ok(Enrolling::WaitingForCode);
        }

        // Answer the latest fresh commitment that no device has answered.
        let commitment = objects
            .iter()
            .rev()
            .filter(|stored| stored.stored + ENROLLMENT_WINDOW >= now)
            .find_map(|stored| match &stored.object {
                AnyObject::EnrollmentCommitment(commitment)
                    if !objects.iter().any(|other| {
                        matches!(&other.object, AnyObject::EnrollmentReveal(reveal)
                            if reveal.session == commitment.session)
                    }) =>
                {
                    Some(commitment.session)
                }
                _ => None,
            });
        let Some(session) = commitment else {
            return Ok(Enrolling::WaitingForOtherDevice);
        };
        let request = EnrollmentRequest::new(
            account,
            keys.device,
            SignaturePublicKey(keys.signing.verifying_key()),
            KemPublicKey(keys.encryption.encapsulation_key()),
        )?;
        let mut stored = session.0.to_vec();
        stored.extend_from_slice(&encode(&request));
        let submission = Submission {
            objects: vec![AnyObject::EnrollmentRequest(request).to_object()],
        };
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, secret::REQUEST, &stored)?;
                outbox::queue(transaction, Scope::Account(account), &submission, now)?;
                Ok(())
            })?;
        Ok(Enrolling::WaitingForCode)
    }

    /// Starts adding a device from this full device: publishes a commitment
    /// for a new session.
    pub fn start_adding_device(&mut self, created: Timestamp) -> Result<(), Error> {
        let (_, certificate, account, _) = self.identity()?;
        let session = Id::random()?;
        let reveal = EnrollmentReveal::new(certificate)?;
        let mut stored = session.0.to_vec();
        stored.extend_from_slice(&encode(&reveal));
        let submission = Submission {
            objects: vec![
                AnyObject::EnrollmentCommitment(EnrollmentCommitment {
                    account,
                    session,
                    commitment: reveal.commitment(),
                })
                .to_object(),
            ],
        };
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, secret::SESSION, &stored)?;
                transaction.execute("DELETE FROM secrets WHERE name = ?1", [secret::TARGET])?;
                outbox::queue(transaction, Scope::Account(account), &submission, created)?;
                Ok(())
            })
    }

    /// Stops adding a device.
    pub fn cancel_adding_device(&mut self) -> Result<(), Error> {
        let connection = self.store().connection();
        connection.execute(
            "DELETE FROM secrets WHERE name IN (?1, ?2)",
            [secret::SESSION, secret::TARGET],
        )?;
        Ok(())
    }

    /// Advances adding a device: once the new device's request arrives,
    /// reveals the nonce and returns the code to compare.
    pub fn adding_device_progress(&mut self, created: Timestamp) -> Result<AddingDevice, Error> {
        let Some((session, reveal)) = self.adding_session()? else {
            return Ok(AddingDevice::Idle);
        };
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let objects = self.account_objects(account)?;
        let Some(committed) = objects.iter().find_map(|stored| match &stored.object {
            AnyObject::EnrollmentCommitment(commitment) if commitment.session == session => {
                Some(stored.position)
            }
            _ => None,
        }) else {
            return Ok(AddingDevice::Waiting);
        };
        let target =
            secrets::get_fixed::<16>(self.store().connection(), secret::TARGET)?.map(|id| Id(*id));
        // The first request after the commitment from a device the log does
        // not know.
        let Some(request) = objects.iter().find_map(|stored| match &stored.object {
            AnyObject::EnrollmentRequest(request)
                if stored.position > committed
                    && log.device(&request.device).is_none()
                    && target.is_none_or(|target| target == request.device) =>
            {
                Some(request.clone())
            }
            _ => None,
        }) else {
            return Ok(AddingDevice::Waiting);
        };
        if target.is_none() {
            let submission = Submission {
                objects: vec![
                    AnyObject::EnrollmentReveal(EnrollmentRevealMessage {
                        account,
                        session,
                        device: request.device,
                        reveal,
                    })
                    .to_object(),
                ],
            };
            self.store_mut()
                .transaction(|transaction| -> Result<(), Error> {
                    secrets::put(transaction, secret::TARGET, &request.device.0)?;
                    outbox::queue(transaction, Scope::Account(account), &submission, created)?;
                    Ok(())
                })?;
        }
        let code = EnrollmentTranscript {
            request: request.clone(),
            reveal,
        }
        .grouped_code();
        Ok(AddingDevice::Confirm {
            device: request.device,
            code,
        })
    }

    /// Certifies the device being added, after the user confirmed that both
    /// devices show the same code, and sends it the account secrets.
    pub fn approve_device(&mut self, created: Timestamp) -> Result<(), Error> {
        let AddingDevice::Confirm { device, .. } = self.adding_device_progress(created)? else {
            return Err(Error::Refused("no device to approve"));
        };
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let request = self
            .account_objects(account)?
            .into_iter()
            .find_map(|stored| match stored.object {
                AnyObject::EnrollmentRequest(request) if request.device == device => Some(request),
                _ => None,
            })
            .ok_or(Error::Internal("request"))?;
        let mut log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let secrets = self.account_secrets()?;
        let certification = secrets.certification_key()?;
        let record = signed(
            &certification,
            label::DEVICE_CERTIFICATE,
            log.next_content(
                created,
                AccountRecordBody::DeviceCertificate(DeviceCertificate {
                    device,
                    signing_key: request.signing_key.clone(),
                    encryption_key: request.encryption_key.clone(),
                    kind: DeviceKind::Full,
                }),
            ),
        )?;
        log.apply(&record)
            .map_err(|_| Error::Internal("device certificate"))?;
        let encryption = log.encryption_key().ok_or(Error::NoAccount)?;
        let transfer = AccountSecretsTransfer {
            context: AccountSecretsContext {
                account,
                device,
                authority_generation: log.authority_generation(),
                encryption_generation: encryption.generation,
            },
            sealed: secrets.seal(account, device, &request.encryption_key.0)?,
        };
        let submission = Submission {
            objects: vec![
                AnyObject::AccountRecord(record).to_object(),
                AnyObject::AccountSecrets(transfer).to_object(),
            ],
        };
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                outbox::queue(transaction, Scope::Account(account), &submission, created)?;
                transaction.execute(
                    "DELETE FROM secrets WHERE name IN (?1, ?2)",
                    [secret::SESSION, secret::TARGET],
                )?;
                Ok(())
            })
    }

    /// Makes this device a full device with the recovery key: opens the
    /// latest recovery backup, checks it against the account log, and
    /// certifies this device with the device certification key. The account
    /// identity key is erased afterwards.
    pub fn restore_with_recovery_key(
        &mut self,
        recovery_key: &str,
        created: Timestamp,
    ) -> Result<(), Error> {
        if self.is_full_device()? {
            return Ok(());
        }
        let account = self.account()?.ok_or(Error::NoAccount)?;
        let mut log = self.account_log(&account).ok_or(Error::NoAccount)?.clone();
        let backup = self
            .account_objects(account)?
            .into_iter()
            .filter_map(|stored| match stored.object {
                AnyObject::RecoveryBackup(backup) => Some(backup),
                _ => None,
            })
            .max_by_key(|backup: &RecoveryBackup| backup.context.backup_sequence)
            .ok_or(Error::Refused("no recovery backup"))?;
        let key =
            RecoveryKey::from_text(recovery_key).map_err(|_| Error::Refused("recovery key"))?;
        let pair = key.key_pair(account)?;
        let content = backup
            .open(&pair, &log)
            .map_err(|_| Error::Refused("recovery key"))?;
        drop(content.identity_key());
        let keys = self.device_keys_only()?;
        let certification = content.secrets.certification_key()?;
        let record = signed(
            &certification,
            label::DEVICE_CERTIFICATE,
            log.next_content(
                created,
                AccountRecordBody::DeviceCertificate(DeviceCertificate {
                    device: keys.device,
                    signing_key: SignaturePublicKey(keys.signing.verifying_key()),
                    encryption_key: KemPublicKey(keys.encryption.encapsulation_key()),
                    kind: DeviceKind::Full,
                }),
            ),
        )?;
        log.apply(&record)
            .map_err(|_| Error::Internal("device certificate"))?;
        let submission = Submission {
            objects: vec![AnyObject::AccountRecord(record.clone()).to_object()],
        };
        self.add_account_record(account, &record)?;
        outbox::queue(
            self.store().connection(),
            Scope::Account(account),
            &submission,
            created,
        )?;
        self.complete_enrollment(&log, keys.device, &content.secrets)
    }

    fn complete_enrollment(
        &mut self,
        log: &AccountLog,
        device: Id,
        secrets: &AccountSecrets,
    ) -> Result<(), Error> {
        let certificate = log
            .device(&device)
            .filter(|entry| entry.revoked_at.is_none())
            .map(|entry| entry.certificate_hash)
            .ok_or(Error::Internal("device not certified"))?;
        self.store_mut()
            .transaction(|transaction| -> Result<(), Error> {
                secrets::put(transaction, name::DEVICE_CERTIFICATE, &certificate.0)?;
                secrets::put(
                    transaction,
                    name::AUTHORITY_GENERATION,
                    &secrets.authority_generation.to_be_bytes(),
                )?;
                secrets::put(
                    transaction,
                    name::CERTIFICATION_SEED,
                    secrets.certification_seed.as_slice(),
                )?;
                secrets::put(
                    transaction,
                    name::ENCRYPTION_GENERATION,
                    &secrets.encryption_generation.to_be_bytes(),
                )?;
                secrets::put(
                    transaction,
                    name::ENCRYPTION_SEED,
                    secrets.encryption_seed.as_slice(),
                )?;
                transaction.execute("DELETE FROM secrets WHERE name = ?1", [secret::REQUEST])?;
                Ok(())
            })?;
        // Keys delivered to the account before this device could open them.
        let mut changes = crate::Changes::default();
        for workspace in self.workspace_ids() {
            self.reread_deliveries(workspace, &mut changes)?;
        }
        Ok(())
    }

    /// The account secrets of this full device.
    pub(crate) fn account_secrets(&self) -> Result<AccountSecrets, Error> {
        let connection = self.store().connection();
        let (Some(authority), Some(certification), Some(generation), Some(encryption)) = (
            secrets::get_u32(connection, name::AUTHORITY_GENERATION)?,
            secrets::get_fixed::<32>(connection, name::CERTIFICATION_SEED)?,
            secrets::get_u32(connection, name::ENCRYPTION_GENERATION)?,
            secrets::get_fixed::<64>(connection, name::ENCRYPTION_SEED)?,
        ) else {
            return Err(Error::Refused("not a full device"));
        };
        Ok(AccountSecrets {
            authority_generation: authority,
            certification_seed: Zeroizing::new(*certification),
            encryption_generation: generation,
            encryption_seed: Zeroizing::new(*encryption),
        })
    }

    /// The keys of this device, whether or not it is certified yet.
    pub(crate) fn device_keys_only(&self) -> Result<crate::account::DeviceKeys, Error> {
        crate::account::device_keys(self.store())?.ok_or(Error::NoAccount)
    }

    fn adding_session(&self) -> Result<Option<(Id, EnrollmentReveal)>, Error> {
        let Some(stored) = secrets::get(self.store().connection(), secret::SESSION)? else {
            return Ok(None);
        };
        let session = Id(stored[..16]
            .try_into()
            .map_err(|_| Error::Internal("session"))?);
        Ok(Some((session, decode(&stored[16..])?)))
    }

    /// The account-scope objects stored on this device, in order.
    pub(crate) fn account_objects(&self, account: Id) -> Result<Vec<StoredAccountObject>, Error> {
        let mut statement = self.store().connection().prepare(
            "SELECT position, stored_at, object FROM objects
             WHERE scope_kind = 0 AND scope_id = ?1 AND object_type BETWEEN 2 AND 7
             ORDER BY position",
        )?;
        let rows = statement.query_map(params![account.0.to_vec()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Vec<u8>>(2)?,
            ))
        })?;
        let mut objects = Vec::new();
        for row in rows {
            let (position, stored, bytes) = row?;
            if let Ok(object) = decode::<Object>(&bytes).and_then(|object| object.parse()) {
                objects.push(StoredAccountObject {
                    position: position as u64,
                    stored: stored as u64,
                    object,
                });
            }
        }
        Ok(objects)
    }
}

#[cfg(test)]
#[path = "enrollment_tests.rs"]
mod tests;
