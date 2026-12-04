//! Audit entries (key hierarchy, section 6.6; wire format, section 8.6).

use crate::suite::{kem, signature};
use crate::wire::label::{hpke as hpke_label, signature as label};
use crate::wire::ops::{open, seal, signed, verify_signed};
use crate::wire::{
    Decode, Encode, Error, Hash, HpkeCiphertext, Id, KemPublicKey, Reader, SignaturePublicKey,
    Signed, Timestamp, Writer, decode, encode,
};

/// `AuditOperation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditOperation {
    Create,
    Trash,
    Restore,
    Purge,
    Publish,
    Withdraw,
    RestoreVersion,
}

/// `AuditRecord`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditRecord {
    pub operation: AuditOperation,
    pub resource: Id,
    pub time: Timestamp,
}

/// `AuditContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditContext {
    pub workspace: Id,
    pub audit_generation: u32,
    pub sender_certificate: Hash,
}

/// `AuditEntryContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEntryContent {
    pub context: AuditContext,
    pub sealed: HpkeCiphertext,
}

/// `AuditEntry`.
pub type AuditEntry = Signed<AuditEntryContent>;

/// Seals an audit record to the current audit encapsulation key and signs it.
pub fn seal_audit_entry(
    context: AuditContext,
    record: &AuditRecord,
    audit_key: &KemPublicKey,
    sender_key: &signature::SigningKey,
) -> Result<AuditEntry, Error> {
    let sealed = seal(
        &audit_key.0,
        hpke_label::AUDIT_ENTRY,
        &context,
        &encode(record),
    )?;
    signed(
        sender_key,
        label::AUDIT_ENTRY,
        AuditEntryContent { context, sealed },
    )
}

/// Verifies an audit entry under its sender's key and opens it with the audit
/// key pair of its generation.
pub fn open_audit_entry(
    entry: &AuditEntry,
    signing_key: &SignaturePublicKey,
    audit_key: &kem::DecapsulationKey,
) -> Result<AuditRecord, Error> {
    verify_signed(signing_key, label::AUDIT_ENTRY, entry)?;
    decode(&open(
        audit_key,
        hpke_label::AUDIT_ENTRY,
        &entry.tbs.context,
        &entry.tbs.sealed,
    )?)
}

impl Encode for AuditOperation {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::Create => 1,
            Self::Trash => 2,
            Self::Restore => 3,
            Self::Purge => 4,
            Self::Publish => 5,
            Self::Withdraw => 6,
            Self::RestoreVersion => 7,
        });
    }
}

impl Decode for AuditOperation {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::Create),
            2 => Ok(Self::Trash),
            3 => Ok(Self::Restore),
            4 => Ok(Self::Purge),
            5 => Ok(Self::Publish),
            6 => Ok(Self::Withdraw),
            7 => Ok(Self::RestoreVersion),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for AuditRecord {
    fn encode(&self, writer: &mut Writer) {
        self.operation.encode(writer);
        self.resource.encode(writer);
        writer.u64(self.time);
    }
}

impl Decode for AuditRecord {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            operation: AuditOperation::decode(reader)?,
            resource: Id::decode(reader)?,
            time: reader.u64()?,
        })
    }
}

impl Encode for AuditContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        writer.u32(self.audit_generation);
        self.sender_certificate.encode(writer);
    }
}

impl Decode for AuditContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            audit_generation: reader.u32()?,
            sender_certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for AuditEntryContent {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for AuditEntryContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: AuditContext::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}
