//! Verification of account logs (key hierarchy, section 2; wire format,
//! section 5).

use std::collections::BTreeMap;

use core::fmt;

use super::structures::*;
use crate::wire::label::signature as label;
use crate::wire::ops::verify_signed;
use crate::wire::{self, Hash, Id, KemPublicKey, SignaturePublicKey};

/// A reason to reject an account record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogError {
    /// The record names another account.
    WrongAccount,
    /// The sequence number does not follow the latest verified record.
    WrongSequence { expected: u64, found: u64 },
    /// `previous` is not the hash of the latest verified record.
    BrokenChain,
    /// The first record is not an authority record of generation 0.
    InvalidFirstRecord,
    /// A generation does not increase by one.
    WrongGeneration { expected: u32, found: u32 },
    /// An authority record carries another identity key.
    IdentityKeyChanged,
    /// The signature is not valid for the required key and label.
    InvalidSignature,
    /// A revoked device is certified again.
    RevokedDevice(Id),
    /// A revocation names a device or certificate that is not current.
    UnknownCertificate,
    /// A full device is revoked without a new authority record after its
    /// latest certificate.
    RevocationWithoutRotation,
    /// A structure failed to decode or verify.
    Wire(wire::Error),
}

impl fmt::Display for LogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongAccount => formatter.write_str("record of another account"),
            Self::WrongSequence { expected, found } => {
                write!(formatter, "expected sequence {expected}, found {found}")
            }
            Self::BrokenChain => formatter.write_str("previous hash does not match"),
            Self::InvalidFirstRecord => {
                formatter.write_str("first record is not an authority record of generation 0")
            }
            Self::WrongGeneration { expected, found } => {
                write!(formatter, "expected generation {expected}, found {found}")
            }
            Self::IdentityKeyChanged => formatter.write_str("identity key changed"),
            Self::InvalidSignature => formatter.write_str("invalid signature"),
            Self::RevokedDevice(_) => formatter.write_str("revoked device certified again"),
            Self::UnknownCertificate => {
                formatter.write_str("revocation of a certificate that is not current")
            }
            Self::RevocationWithoutRotation => {
                formatter.write_str("full device revoked without a new authority record")
            }
            Self::Wire(error) => write!(formatter, "{error}"),
        }
    }
}

impl core::error::Error for LogError {}

impl From<wire::Error> for LogError {
    fn from(error: wire::Error) -> Self {
        Self::Wire(error)
    }
}

/// A device as currently certified in the account log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub certificate: DeviceCertificate,
    /// The device certificate hash of the latest certificate of the device.
    pub certificate_hash: Hash,
    /// The sequence number of the record that contains the latest
    /// certificate.
    pub certified_at: u64,
    /// The sequence number of the record that revoked the device.
    pub revoked_at: Option<u64>,
}

impl Device {
    /// Whether the device is revoked.
    pub fn revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

/// A certificate with the sequence number of the record that contains it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Certified {
    pub(crate) certificate: DeviceCertificate,
    pub(crate) sequence: u64,
}

/// A generation and the public key it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenerationKey {
    pub generation: u32,
    pub key: KemPublicKey,
}

/// The state of an account log after its latest verified record.
///
/// A client keeps this state, applies newer records with [`AccountLog::apply`],
/// and thereby rejects any log that does not extend what it verified before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountLog {
    pub(crate) account: Id,
    pub(crate) identity_key: SignaturePublicKey,
    pub(crate) sequence: u64,
    pub(crate) last: Hash,
    pub(crate) authority_generation: u32,
    pub(crate) certification_key: SignaturePublicKey,
    pub(crate) devices: BTreeMap<Id, Device>,
    pub(crate) certificates: BTreeMap<Hash, Certified>,
    pub(crate) encryption_key: Option<GenerationKey>,
    pub(crate) encryption_key_at: u64,
    pub(crate) recovery_key: Option<GenerationKey>,
    pub(crate) authority_at: u64,
    /// Sequence numbers of records that revoked full devices.
    pub(crate) full_revocations: Vec<u64>,
    /// Optional canonical home server name declared for federation routing.
    pub(crate) home_server: Option<String>,
}

impl AccountLog {
    /// Verifies the first record of an account log.
    pub fn first(record: &AccountRecord) -> Result<Self, LogError> {
        let content = &record.tbs;
        let AccountRecordBody::Authority(authority) = &content.body else {
            return Err(LogError::InvalidFirstRecord);
        };
        if content.sequence != 0 {
            return Err(LogError::WrongSequence {
                expected: 0,
                found: content.sequence,
            });
        }
        if !content.previous.is_zero() {
            return Err(LogError::BrokenChain);
        }
        if authority.generation != 0 {
            return Err(LogError::InvalidFirstRecord);
        }
        check_signature(&authority.identity_key, label::AUTHORITY_RECORD, record)?;
        Ok(Self {
            account: content.account,
            identity_key: authority.identity_key.clone(),
            sequence: 0,
            last: account_record_hash(record),
            authority_generation: 0,
            certification_key: authority.certification_key.clone(),
            devices: BTreeMap::new(),
            certificates: BTreeMap::new(),
            encryption_key: None,
            encryption_key_at: 0,
            recovery_key: None,
            authority_at: 0,
            full_revocations: Vec::new(),
            home_server: None,
        })
    }

    /// Verifies a whole log from its first record.
    pub fn verify<'a>(
        records: impl IntoIterator<Item = &'a AccountRecord>,
    ) -> Result<Self, LogError> {
        let mut records = records.into_iter();
        let first = records.next().ok_or(LogError::InvalidFirstRecord)?;
        let mut log = Self::first(first)?;
        for record in records {
            log.apply(record)?;
        }
        Ok(log)
    }

    /// Verifies the record that follows the latest verified one and applies
    /// it. The state is unchanged if the record is rejected.
    pub fn apply(&mut self, record: &AccountRecord) -> Result<(), LogError> {
        let mut next = self.clone();
        next.apply_unchecked(record)?;
        *self = next;
        Ok(())
    }

    fn apply_unchecked(&mut self, record: &AccountRecord) -> Result<(), LogError> {
        let content = &record.tbs;
        if content.account != self.account {
            return Err(LogError::WrongAccount);
        }
        let expected = self.sequence + 1;
        if content.sequence != expected {
            return Err(LogError::WrongSequence {
                expected,
                found: content.sequence,
            });
        }
        if content.previous != self.last {
            return Err(LogError::BrokenChain);
        }
        let hash = account_record_hash(record);
        match &content.body {
            AccountRecordBody::Authority(authority) => {
                check_generation(Some(self.authority_generation), authority.generation)?;
                if authority.identity_key != self.identity_key {
                    return Err(LogError::IdentityKeyChanged);
                }
                check_signature(&self.identity_key, label::AUTHORITY_RECORD, record)?;
                self.authority_generation = authority.generation;
                self.certification_key = authority.certification_key.clone();
                self.authority_at = content.sequence;
            }
            AccountRecordBody::DeviceCertificate(certificate) => {
                self.verify_certified(label::DEVICE_CERTIFICATE, record)?;
                if self
                    .devices
                    .get(&certificate.device)
                    .is_some_and(Device::revoked)
                {
                    return Err(LogError::RevokedDevice(certificate.device));
                }
                self.certificates.insert(
                    hash,
                    Certified {
                        certificate: certificate.clone(),
                        sequence: content.sequence,
                    },
                );
                self.devices.insert(
                    certificate.device,
                    Device {
                        certificate: certificate.clone(),
                        certificate_hash: hash,
                        certified_at: content.sequence,
                        revoked_at: None,
                    },
                );
            }
            AccountRecordBody::DeviceRevocation(revocation) => {
                self.verify_certified(label::DEVICE_REVOCATION, record)?;
                let device = self
                    .devices
                    .get_mut(&revocation.device)
                    .ok_or(LogError::UnknownCertificate)?;
                if device.revoked() || device.certificate_hash != revocation.certificate {
                    return Err(LogError::UnknownCertificate);
                }
                if matches!(device.certificate.kind, DeviceKind::Full) {
                    if self.authority_at <= device.certified_at {
                        return Err(LogError::RevocationWithoutRotation);
                    }
                    self.full_revocations.push(content.sequence);
                }
                device.revoked_at = Some(content.sequence);
            }
            AccountRecordBody::AccountEncryptionKey(key) => {
                self.verify_certified(label::ACCOUNT_ENCRYPTION_KEY, record)?;
                check_generation(
                    self.encryption_key
                        .as_ref()
                        .map(|current| current.generation),
                    key.generation,
                )?;
                self.encryption_key = Some(GenerationKey {
                    generation: key.generation,
                    key: key.key.clone(),
                });
                self.encryption_key_at = content.sequence;
            }
            AccountRecordBody::RecoveryKey(key) => {
                self.verify_certified(label::RECOVERY_KEY, record)?;
                check_generation(
                    self.recovery_key.as_ref().map(|current| current.generation),
                    key.generation,
                )?;
                self.recovery_key = Some(GenerationKey {
                    generation: key.generation,
                    key: key.key.clone(),
                });
            }
            AccountRecordBody::HomeServer(home) => {
                self.verify_certified(label::HOME_SERVER, record)?;
                if !crate::federation::is_valid_server_name(&home.server_name) {
                    return Err(LogError::Wire(wire::Error::InvalidValue));
                }
                let server = String::from_utf8(home.server_name.clone())
                    .map_err(|_| LogError::Wire(wire::Error::InvalidValue))?;
                self.home_server = Some(server);
            }
        }
        self.sequence = content.sequence;
        self.last = hash;
        Ok(())
    }

    fn verify_certified(
        &self,
        label: wire::label::SignatureLabel,
        record: &AccountRecord,
    ) -> Result<(), LogError> {
        check_signature(&self.certification_key, label, record)
    }

    /// The content of the record that follows the latest verified one.
    pub fn next_content(
        &self,
        created: crate::wire::Timestamp,
        body: AccountRecordBody,
    ) -> AccountRecordContent {
        AccountRecordContent {
            account: self.account,
            sequence: self.sequence + 1,
            previous: self.last,
            created,
            body,
        }
    }

    /// The account.
    pub fn account(&self) -> Id {
        self.account
    }

    /// The account identity key.
    pub fn identity_key(&self) -> &SignaturePublicKey {
        &self.identity_key
    }

    /// The account fingerprint.
    pub fn fingerprint(&self) -> Hash {
        account_fingerprint(&self.identity_key)
    }

    /// The sequence number of the latest verified record.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// The account record hash of the latest verified record, which the next
    /// record names as `previous`.
    pub fn last_hash(&self) -> Hash {
        self.last
    }

    /// The generation of the latest authority record.
    pub fn authority_generation(&self) -> u32 {
        self.authority_generation
    }

    /// The current device certification key.
    pub fn certification_key(&self) -> &SignaturePublicKey {
        &self.certification_key
    }

    /// The current account encryption key, once one is recorded.
    pub fn encryption_key(&self) -> Option<&GenerationKey> {
        self.encryption_key.as_ref()
    }

    /// The current recovery encapsulation key, once one is recorded.
    pub fn recovery_key(&self) -> Option<&GenerationKey> {
        self.recovery_key.as_ref()
    }

    /// Every device certified in the log, including revoked ones.
    pub fn devices(&self) -> impl Iterator<Item = &Device> {
        self.devices.values()
    }

    /// The device with the given identifier.
    pub fn device(&self, device: &Id) -> Option<&Device> {
        self.devices.get(device)
    }

    /// The certificate whose device certificate hash is `hash`, if its device
    /// is not revoked. Content signed under any certificate of a revoked device
    /// is no longer accepted.
    pub fn valid_certificate(&self, hash: &Hash) -> Option<&DeviceCertificate> {
        self.certificate_at(hash, self.sequence)
    }

    /// The certificate whose device certificate hash is `hash`, if it is the
    /// valid certificate of its device in the state after the record with
    /// sequence number `sequence`: the device's latest certificate in that
    /// state, with the device not revoked in it.
    pub fn certificate_at(&self, hash: &Hash, sequence: u64) -> Option<&DeviceCertificate> {
        if sequence > self.sequence {
            return None;
        }
        let certified = self.certificates.get(hash)?;
        if certified.sequence > sequence {
            return None;
        }
        let device = certified.certificate.device;
        let superseded = self.certificates.values().any(|other| {
            other.certificate.device == device
                && other.sequence > certified.sequence
                && other.sequence <= sequence
        });
        let revoked = self
            .devices
            .get(&device)?
            .revoked_at
            .is_some_and(|revoked| revoked <= sequence);
        (!superseded && !revoked).then_some(&certified.certificate)
    }

    /// Whether the log contains a device certificate with hash `hash`.
    pub fn contains_certificate(&self, hash: &Hash) -> bool {
        self.certificates.contains_key(hash)
    }

    /// The current account encryption key, if it is usable for deliveries: it
    /// was recorded after the account's latest revocation of a full device.
    pub fn usable_encryption_key(&self) -> Option<&GenerationKey> {
        let latest_revocation = self.full_revocations.last().copied();
        self.encryption_key
            .as_ref()
            .filter(|_| latest_revocation.is_none_or(|revoked| self.encryption_key_at > revoked))
    }

    /// Whether a device of the account was revoked by a record with a sequence
    /// number greater than `after` and at most `up_to`.
    pub fn revoked_device_between(&self, after: u64, up_to: u64) -> bool {
        self.devices.values().any(|device| {
            device
                .revoked_at
                .is_some_and(|revoked| after < revoked && revoked <= up_to)
        })
    }

    /// The canonical home server name declared in the account log, if any.
    pub fn home_server(&self) -> Option<&str> {
        self.home_server.as_deref()
    }

    /// The highest sequence number at which any device (full or restricted) of
    /// this account was revoked, or `None` if no device has ever been revoked.
    pub fn latest_revocation_sequence(&self) -> Option<u64> {
        self.devices.values().filter_map(|d| d.revoked_at).max()
    }

    /// If the device certified by `certificate_hash` has been revoked in this
    /// log, returns the sequence number of the revocation record.
    pub fn device_revoked_at(&self, certificate_hash: &Hash) -> Option<u64> {
        let certified = self.certificates.get(certificate_hash)?;
        self.devices.get(&certified.certificate.device)?.revoked_at
    }
}

fn check_signature(
    key: &SignaturePublicKey,
    label: wire::label::SignatureLabel,
    record: &AccountRecord,
) -> Result<(), LogError> {
    verify_signed(key, label, record).map_err(|_| LogError::InvalidSignature)
}

fn check_generation(current: Option<u32>, found: u32) -> Result<(), LogError> {
    let expected = match current {
        None => 0,
        Some(current) => current.checked_add(1).ok_or(LogError::WrongGeneration {
            expected: u32::MAX,
            found,
        })?,
    };
    if found == expected {
        Ok(())
    } else {
        Err(LogError::WrongGeneration { expected, found })
    }
}

impl AccountLog {
    /// Whether the log certified a device with the certificate whose hash is
    /// `hash`, and that device is not revoked in the latest state, even if a
    /// later certificate of the same device superseded this one, as removing
    /// another full device of the account certifies the remaining devices
    /// again.
    pub fn certified_device_active(&self, hash: &Hash) -> bool {
        self.certificates.get(hash).is_some_and(|certified| {
            self.devices
                .get(&certified.certificate.device)
                .is_some_and(|device| !device.revoked())
        })
    }
}
