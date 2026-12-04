//! Presence (key hierarchy, section 6.5; wire format, section 8.5).

use zeroize::Zeroizing;

use crate::keys::{DerivedKey, ResourceVersion, derived_key};
use crate::wire::label::aead;
use crate::wire::ops::{decrypt, encrypt};
use crate::wire::{AeadCiphertext, Decode, Encode, Error, Hash, Id, Reader, Writer};

/// `PresenceContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceContext {
    pub workspace: Id,
    pub resource: Id,
    pub key_version: u64,
}

/// `PresenceMessage`. Presence messages are not signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceMessage {
    pub context: PresenceContext,
    pub ciphertext: AeadCiphertext,
}

impl PresenceContext {
    fn resource_version(&self) -> ResourceVersion {
        ResourceVersion {
            workspace: self.workspace,
            resource: self.resource,
            version: self.key_version,
        }
    }
}

/// Encrypts a presence state with the presence key.
pub fn seal_presence(
    context: PresenceContext,
    resource_key: &[u8; 32],
    state: &[u8],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<PresenceMessage, Error> {
    let key = derived_key(
        resource_key,
        DerivedKey::Presence,
        &context.resource_version(),
    )?;
    let ciphertext = encrypt(
        key.as_slice(),
        aead::PRESENCE,
        &context,
        state,
        sender_certificate,
        generation,
    )?;
    Ok(PresenceMessage {
        context,
        ciphertext,
    })
}

/// Decrypts a presence message. Its claimed sender is not authenticated
/// (threat model, N14).
pub fn open_presence(
    message: &PresenceMessage,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let key = derived_key(
        resource_key,
        DerivedKey::Presence,
        &message.context.resource_version(),
    )?;
    decrypt(
        key.as_slice(),
        aead::PRESENCE,
        &message.context,
        &message.ciphertext,
    )
}

impl Encode for PresenceContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        writer.u64(self.key_version);
    }
}

impl Decode for PresenceContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            key_version: reader.u64()?,
        })
    }
}

impl Encode for PresenceMessage {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for PresenceMessage {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: PresenceContext::decode(reader)?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}
