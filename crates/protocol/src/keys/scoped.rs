//! Deliveries to restricted devices and audit key holders (wire format,
//! section 7.4).

use zeroize::Zeroizing;

use crate::suite::{KemSuite, kem, signature};
use crate::wire::label::{hpke as hpke_label, signature as label};
use crate::wire::ops::{open, seal, signed, verify_signed};
use crate::wire::{
    Decode, Encode, Error, Hash, HpkeCiphertext, Id, KemPublicKey, Reader, SignaturePublicKey,
    Signed, Signer, Writer, decode, encode,
};

/// `KeyItemType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyItemType {
    WorkspaceKey,
    ResourceKey,
}

/// `KeyItem`.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyItem {
    pub kind: KeyItemType,
    pub id: Id,
    pub version: u64,
    pub key: Zeroizing<[u8; 32]>,
}

impl core::fmt::Debug for KeyItem {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("KeyItem")
            .field("kind", &self.kind)
            .field("id", &self.id)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// `ScopedKeys`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedKeys {
    pub items: Vec<KeyItem>,
}

/// `ScopedKeysContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopedKeysContext {
    pub account: Id,
    pub device: Id,
    pub device_certificate: Hash,
}

/// `ScopedKeysDeliveryContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedKeysDeliveryContent {
    pub context: ScopedKeysContext,
    pub sender_certificate: Hash,
    pub sender_account_sequence: u64,
    pub sealed: HpkeCiphertext,
}

/// `ScopedKeysDelivery`, signed by a full device of the same account.
pub type ScopedKeysDelivery = Signed<ScopedKeysDeliveryContent>;

/// `AuditKeyContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditKeyContext {
    pub workspace: Id,
    pub audit_generation: u32,
    pub recipient_account: Id,
    pub encryption_generation: u32,
}

/// `AuditKeyDeliveryContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditKeyDeliveryContent {
    pub context: AuditKeyContext,
    pub signer: Signer,
    pub sealed: HpkeCiphertext,
}

/// `AuditKeyDelivery`, signed by a member holding `view_audit`.
pub type AuditKeyDelivery = Signed<AuditKeyDeliveryContent>;

/// Seals keys to a restricted device and signs the delivery.
pub fn deliver_scoped_keys(
    context: ScopedKeysContext,
    keys: &ScopedKeys,
    device_encryption_key: &KemPublicKey,
    sender_certificate: Hash,
    sender_account_sequence: u64,
    sender_key: &signature::SigningKey,
) -> Result<ScopedKeysDelivery, Error> {
    let plaintext = Zeroizing::new(encode(keys));
    let sealed = seal(
        &device_encryption_key.0,
        hpke_label::SCOPED_KEYS,
        &context,
        &plaintext,
    )?;
    let content = ScopedKeysDeliveryContent {
        context,
        sender_certificate,
        sender_account_sequence,
        sealed,
    };
    signed(sender_key, label::SCOPED_KEYS, content)
}

/// Verifies and opens a delivery to this restricted device.
pub fn open_scoped_keys(
    delivery: &ScopedKeysDelivery,
    expected: &ScopedKeysContext,
    sender_signing_key: &SignaturePublicKey,
    device_encryption_key: &kem::DecapsulationKey,
) -> Result<ScopedKeys, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::SCOPED_KEYS, delivery)?;
    let plaintext = open(
        device_encryption_key,
        hpke_label::SCOPED_KEYS,
        expected,
        &delivery.tbs.sealed,
    )?;
    decode(&plaintext)
}

/// Seals the seed of an audit key pair to a member's account encryption key
/// and signs the delivery.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn deliver_audit_key(
    context: AuditKeyContext,
    audit_seed: &[u8; kem::SEED_LEN],
    account_encryption_key: &KemPublicKey,
    signer: Signer,
    sender_key: &signature::SigningKey,
) -> Result<AuditKeyDelivery, Error> {
    let sealed = seal(
        &account_encryption_key.0,
        hpke_label::AUDIT_KEY,
        &context,
        audit_seed,
    )?;
    signed(
        sender_key,
        label::AUDIT_KEY,
        AuditKeyDeliveryContent {
            context,
            signer,
            sealed,
        },
    )
}

/// Verifies and opens an audit key delivery, and returns the audit key pair if
/// it generates `recorded`, the key recorded for its generation.
pub fn open_audit_key(
    delivery: &AuditKeyDelivery,
    expected: &AuditKeyContext,
    recorded: &KemPublicKey,
    sender_signing_key: &SignaturePublicKey,
    account_encryption_key: &kem::DecapsulationKey,
) -> Result<kem::DecapsulationKey, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::AUDIT_KEY, delivery)?;
    let seed = open(
        account_encryption_key,
        hpke_label::AUDIT_KEY,
        expected,
        &delivery.tbs.sealed,
    )?;
    let key = kem::DecapsulationKey::from_seed(KemSuite::MlKem1024HkdfSha384Aes256Gcm, &seed)?;
    if key.encapsulation_key() == recorded.0 {
        Ok(key)
    } else {
        Err(Error::InvalidValue)
    }
}

impl Encode for KeyItemType {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::WorkspaceKey => 1,
            Self::ResourceKey => 2,
        });
    }
}

impl Decode for KeyItemType {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::WorkspaceKey),
            2 => Ok(Self::ResourceKey),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for KeyItem {
    fn encode(&self, writer: &mut Writer) {
        self.kind.encode(writer);
        self.id.encode(writer);
        writer.u64(self.version);
        writer.fixed(self.key.as_slice());
    }
}

impl Decode for KeyItem {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            kind: KeyItemType::decode(reader)?,
            id: Id::decode(reader)?,
            version: reader.u64()?,
            key: Zeroizing::new(reader.fixed()?),
        })
    }
}

impl Encode for ScopedKeys {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(0xffff_ffff, &self.items);
    }
}

impl Decode for ScopedKeys {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            items: reader.vector(0, 0xffff_ffff)?,
        })
    }
}

impl Encode for ScopedKeysContext {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.device.encode(writer);
        self.device_certificate.encode(writer);
    }
}

impl Decode for ScopedKeysContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            device: Id::decode(reader)?,
            device_certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for ScopedKeysDeliveryContent {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sender_certificate.encode(writer);
        writer.u64(self.sender_account_sequence);
        self.sealed.encode(writer);
    }
}

impl Decode for ScopedKeysDeliveryContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: ScopedKeysContext::decode(reader)?,
            sender_certificate: Hash::decode(reader)?,
            sender_account_sequence: reader.u64()?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}

impl Encode for AuditKeyContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        writer.u32(self.audit_generation);
        self.recipient_account.encode(writer);
        writer.u32(self.encryption_generation);
    }
}

impl Decode for AuditKeyContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            audit_generation: reader.u32()?,
            recipient_account: Id::decode(reader)?,
            encryption_generation: reader.u32()?,
        })
    }
}

impl Encode for AuditKeyDeliveryContent {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.signer.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for AuditKeyDeliveryContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: AuditKeyContext::decode(reader)?,
            signer: Signer::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}
