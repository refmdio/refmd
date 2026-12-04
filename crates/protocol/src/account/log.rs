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
struct Certified {
    certificate: DeviceCertificate,
    sequence: u64,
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
    account: Id,
    identity_key: SignaturePublicKey,
    sequence: u64,
    last: Hash,
    authority_generation: u32,
    certification_key: SignaturePublicKey,
    devices: BTreeMap<Id, Device>,
    certificates: BTreeMap<Hash, Certified>,
    encryption_key: Option<GenerationKey>,
    recovery_key: Option<GenerationKey>,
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
            recovery_key: None,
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

    /// The certificate whose device certificate hash is `hash`, if it was
    /// certified and its device was not revoked in the state after the record
    /// with sequence number `sequence`.
    pub fn certificate_at(&self, hash: &Hash, sequence: u64) -> Option<&DeviceCertificate> {
        let certified = self.certificates.get(hash)?;
        let device = self.devices.get(&certified.certificate.device)?;
        let revoked = device.revoked_at.is_some_and(|revoked| revoked <= sequence);
        (certified.sequence <= sequence && sequence <= self.sequence && !revoked)
            .then_some(&certified.certificate)
    }

    /// Whether any device of the account was revoked at or before the record
    /// with sequence number `sequence`.
    pub fn revoked_any_device_by(&self, sequence: u64) -> bool {
        self.devices
            .values()
            .any(|device| device.revoked_at.is_some_and(|revoked| revoked <= sequence))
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
