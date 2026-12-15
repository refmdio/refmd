//! Account log structures (wire format, section 5).

use crate::authorization::Permissions;
use crate::wire::label::hash as hash_label;
use crate::wire::ops::hash;
use crate::wire::{
    Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey, Signed, Timestamp,
    Writer,
};

/// The version of `AccountRecordContent`.
pub const ACCOUNT_RECORD_VERSION: u16 = 1;

/// `AccountRecordContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRecordContent {
    pub account: Id,
    pub sequence: u64,
    pub previous: Hash,
    pub created: Timestamp,
    pub body: AccountRecordBody,
}

/// The typed body of an account record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountRecordBody {
    Authority(AuthorityRecord),
    DeviceCertificate(DeviceCertificate),
    DeviceRevocation(DeviceRevocation),
    AccountEncryptionKey(KeyRecord),
    RecoveryKey(KeyRecord),
    HomeServer(HomeServerRecord),
}

/// `AccountRecord`.
pub type AccountRecord = Signed<AccountRecordContent>;

/// `AuthorityRecord`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorityRecord {
    pub generation: u32,
    pub identity_key: SignaturePublicKey,
    pub certification_key: SignaturePublicKey,
}

/// `ScopeEntry`: permissions of a restricted device in a workspace, or in a
/// resource of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeEntry {
    pub workspace: Id,
    pub resource: Option<Id>,
    pub permissions: Permissions,
}

/// `DeviceKind` with the scope of a restricted device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Full,
    Restricted(Vec<ScopeEntry>),
}

/// `DeviceCertificate`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceCertificate {
    pub device: Id,
    pub signing_key: SignaturePublicKey,
    pub encryption_key: KemPublicKey,
    pub kind: DeviceKind,
    /// How the device described itself when it asked to join the account;
    /// empty if it did not. Nothing verifies it.
    pub name: Vec<u8>,
}

/// The longest device name a certificate carries, in bytes.
pub const DEVICE_NAME: usize = 255;

/// `DeviceRevocation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceRevocation {
    pub device: Id,
    pub certificate: Hash,
}

/// `KeyRecord`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRecord {
    pub generation: u32,
    pub key: KemPublicKey,
}

/// `HomeServerRecord`: declares the canonical server name hosting this account
/// for federated discovery and routing (signed by the account's
/// `certification_key` under `refmd.v1.home-server`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeServerRecord {
    pub server_name: Vec<u8>,
}

/// The account record hash, *Hash(`refmd.v1.account-record-hash`,
/// `AccountRecord`)*. It is also the device certificate hash of a device
/// certificate record.
pub fn account_record_hash(record: &AccountRecord) -> Hash {
    hash(hash_label::ACCOUNT_RECORD_HASH, record)
}

/// The account fingerprint, *Hash(`refmd.v1.account-fingerprint`, identity
/// key)*.
pub fn account_fingerprint(identity_key: &SignaturePublicKey) -> Hash {
    hash(hash_label::ACCOUNT_FINGERPRINT, identity_key)
}

const U16_MAX: u64 = 0xffff;

impl Encode for AccountRecordContent {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(ACCOUNT_RECORD_VERSION);
        self.account.encode(writer);
        writer.u64(self.sequence);
        self.previous.encode(writer);
        writer.u64(self.created);
        match &self.body {
            AccountRecordBody::Authority(body) => {
                writer.u16(1);
                body.encode(writer);
            }
            AccountRecordBody::DeviceCertificate(body) => {
                writer.u16(2);
                body.encode(writer);
            }
            AccountRecordBody::DeviceRevocation(body) => {
                writer.u16(3);
                body.encode(writer);
            }
            AccountRecordBody::AccountEncryptionKey(body) => {
                writer.u16(4);
                body.encode(writer);
            }
            AccountRecordBody::RecoveryKey(body) => {
                writer.u16(5);
                body.encode(writer);
            }
            AccountRecordBody::HomeServer(body) => {
                writer.u16(6);
                body.encode(writer);
            }
        }
    }
}

impl Decode for AccountRecordContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let version = reader.u16()?;
        if version != ACCOUNT_RECORD_VERSION {
            return Err(Error::InvalidValue);
        }
        let account = Id::decode(reader)?;
        let sequence = reader.u64()?;
        let previous = Hash::decode(reader)?;
        let created = reader.u64()?;
        let body = match reader.u16()? {
            1 => AccountRecordBody::Authority(AuthorityRecord::decode(reader)?),
            2 => AccountRecordBody::DeviceCertificate(DeviceCertificate::decode(reader)?),
            3 => AccountRecordBody::DeviceRevocation(DeviceRevocation::decode(reader)?),
            4 => AccountRecordBody::AccountEncryptionKey(KeyRecord::decode(reader)?),
            5 => AccountRecordBody::RecoveryKey(KeyRecord::decode(reader)?),
            6 => AccountRecordBody::HomeServer(HomeServerRecord::decode(reader)?),
            other => return Err(Error::InvalidEnumeration(other)),
        };
        Ok(Self {
            account,
            sequence,
            previous,
            created,
            body,
        })
    }
}

impl Encode for AuthorityRecord {
    fn encode(&self, writer: &mut Writer) {
        writer.u32(self.generation);
        self.identity_key.encode(writer);
        self.certification_key.encode(writer);
    }
}

impl Decode for AuthorityRecord {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            generation: reader.u32()?,
            identity_key: SignaturePublicKey::decode(reader)?,
            certification_key: SignaturePublicKey::decode(reader)?,
        })
    }
}

impl Encode for ScopeEntry {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        writer.optional(self.resource.as_ref());
        self.permissions.encode(writer);
    }
}

impl Decode for ScopeEntry {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: reader.optional()?,
            permissions: Permissions::decode(reader)?,
        })
    }
}

impl Encode for DeviceCertificate {
    fn encode(&self, writer: &mut Writer) {
        self.device.encode(writer);
        self.signing_key.encode(writer);
        self.encryption_key.encode(writer);
        match &self.kind {
            DeviceKind::Full => writer.u16(1),
            DeviceKind::Restricted(scope) => {
                writer.u16(2);
                writer.vector(U16_MAX, scope);
            }
        }
        writer.opaque(DEVICE_NAME as u64, &self.name);
    }
}

impl Decode for DeviceCertificate {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let device = Id::decode(reader)?;
        let signing_key = SignaturePublicKey::decode(reader)?;
        let encryption_key = KemPublicKey::decode(reader)?;
        let kind = match reader.u16()? {
            1 => DeviceKind::Full,
            2 => DeviceKind::Restricted(reader.vector(0, U16_MAX)?),
            other => return Err(Error::InvalidEnumeration(other)),
        };
        let name = reader.opaque(0, DEVICE_NAME as u64)?.to_vec();
        Ok(Self {
            device,
            signing_key,
            encryption_key,
            kind,
            name,
        })
    }
}

impl Encode for DeviceRevocation {
    fn encode(&self, writer: &mut Writer) {
        self.device.encode(writer);
        self.certificate.encode(writer);
    }
}

impl Decode for DeviceRevocation {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            device: Id::decode(reader)?,
            certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for KeyRecord {
    fn encode(&self, writer: &mut Writer) {
        writer.u32(self.generation);
        self.key.encode(writer);
    }
}

impl Decode for KeyRecord {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            generation: reader.u32()?,
            key: KemPublicKey::decode(reader)?,
        })
    }
}

impl Encode for HomeServerRecord {
    fn encode(&self, writer: &mut Writer) {
        writer.opaque(255, &self.server_name);
    }
}

impl Decode for HomeServerRecord {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let server_name = reader.opaque(1, 255)?.to_vec();
        if !crate::federation::is_valid_server_name(&server_name) {
            return Err(Error::InvalidValue);
        }
        Ok(Self { server_name })
    }
}
