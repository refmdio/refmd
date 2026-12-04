//! Resource key records (key hierarchy, section 5.2; wire format, section 7.2).

use super::derived::{ResourceVersion, resource_key_check};
use super::{SymmetricKey, to_key};
use crate::suite::signature;
use crate::wire::label::{aead, signature as label};
use crate::wire::ops::{decrypt, encrypt, signed, verify_signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, Id, Reader, SignaturePublicKey, Signed, Signer,
    Writer,
};

/// `ResourceKeyContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceKeyContent {
    pub workspace: Id,
    pub resource: Id,
    pub version: u64,
    pub epoch: u64,
    pub signer: Signer,
    /// The resource key check of this version.
    pub key_check: Hash,
    pub wrapped: AeadCiphertext,
    pub previous: Option<AeadCiphertext>,
}

/// `ResourceKey`.
pub type ResourceKey = Signed<ResourceKeyContent>;

/// The inputs of a new resource key record.
pub struct NewResourceKey<'a> {
    pub version: ResourceVersion,
    /// The current epoch in the referenced authorization state.
    pub epoch: u64,
    pub workspace_key: &'a [u8; 32],
    pub resource_key: &'a [u8; 32],
    /// The key of the previous version, for every version after the first.
    pub previous_key: Option<&'a [u8; 32]>,
    pub signer: Signer,
    /// The sender's counter generations for the workspace key under label
    /// `refmd.v1.resource-key` and for the resource key under
    /// `refmd.v1.key-chain`.
    pub wrap_generation: u32,
    pub chain_generation: u32,
}

impl NewResourceKey<'_> {
    /// Wraps the resource key under the workspace key, chains the previous
    /// version under it, and signs the record.
    pub fn sign(&self, sender_key: &signature::SigningKey) -> Result<ResourceKey, Error> {
        if (self.version.version == 0) != self.previous_key.is_none() {
            return Err(Error::InvalidValue);
        }
        let certificate = self.signer.certificate;
        let wrapped = encrypt(
            self.workspace_key,
            aead::RESOURCE_KEY,
            &self.version,
            self.resource_key,
            &certificate,
            self.wrap_generation,
        )?;
        let previous = self
            .previous_key
            .map(|previous| {
                encrypt(
                    self.resource_key,
                    aead::KEY_CHAIN,
                    &self.version,
                    previous,
                    &certificate,
                    self.chain_generation,
                )
            })
            .transpose()?;
        let content = ResourceKeyContent {
            workspace: self.version.workspace,
            resource: self.version.resource,
            version: self.version.version,
            epoch: self.epoch,
            signer: self.signer,
            key_check: resource_key_check(&self.version, self.resource_key),
            wrapped,
            previous,
        };
        signed(sender_key, label::RESOURCE_KEY, content)
    }
}

impl ResourceKeyContent {
    /// The `ResourceVersion` of this record.
    pub fn resource_version(&self) -> ResourceVersion {
        ResourceVersion {
            workspace: self.workspace,
            resource: self.resource,
            version: self.version,
        }
    }

    /// Whether the structure is well formed: `previous` is present exactly for
    /// versions after the first, and the sender of every ciphertext is the
    /// signer (wire format, section 9).
    pub fn is_well_formed(&self) -> bool {
        let certificate = self.signer.certificate;
        (self.version == 0) == self.previous.is_none()
            && self.wrapped.sender_certificate == certificate
            && self
                .previous
                .as_ref()
                .is_none_or(|previous| previous.sender_certificate == certificate)
    }

    /// Whether `key` is the key of this version.
    pub fn matches(&self, key: &[u8; 32]) -> bool {
        resource_key_check(&self.resource_version(), key) == self.key_check
    }

    /// Unwraps the resource key with the workspace key of `epoch`.
    pub fn unwrap_key(&self, workspace_key: &[u8; 32]) -> Result<SymmetricKey, Error> {
        let key = to_key(&decrypt(
            workspace_key,
            aead::RESOURCE_KEY,
            &self.resource_version(),
            &self.wrapped,
        )?)?;
        if self.matches(&key) {
            Ok(key)
        } else {
            Err(Error::InvalidValue)
        }
    }

    /// Recovers the key of the previous version from this version's key.
    pub fn previous_key(&self, resource_key: &[u8; 32]) -> Result<Option<SymmetricKey>, Error> {
        self.previous
            .as_ref()
            .map(|previous| {
                to_key(&decrypt(
                    resource_key,
                    aead::KEY_CHAIN,
                    &self.resource_version(),
                    previous,
                )?)
            })
            .transpose()
    }
}

/// Verifies the signature of a resource key record under the signer's device
/// signing key. The caller evaluates the signer and the record's conditions
/// (authorization, section 7).
pub fn verify_resource_key(
    record: &ResourceKey,
    signing_key: &SignaturePublicKey,
) -> Result<(), Error> {
    if !record.tbs.is_well_formed() {
        return Err(Error::InvalidValue);
    }
    verify_signed(signing_key, label::RESOURCE_KEY, record)
}

impl Encode for ResourceKeyContent {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        writer.u64(self.version);
        writer.u64(self.epoch);
        self.signer.encode(writer);
        self.key_check.encode(writer);
        self.wrapped.encode(writer);
        writer.optional(self.previous.as_ref());
    }
}

impl Decode for ResourceKeyContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            version: reader.u64()?,
            epoch: reader.u64()?,
            signer: Signer::decode(reader)?,
            key_check: Hash::decode(reader)?,
            wrapped: AeadCiphertext::decode(reader)?,
            previous: reader.optional()?,
        })
    }
}
