//! Workspace key deliveries and the workspace key chain (key hierarchy,
//! section 5.1; wire format, section 7.1).

use super::derived::WorkspaceEpoch;
use super::{SymmetricKey, to_key};
use crate::suite::{kem, signature};
use crate::wire::label::{aead, hpke as hpke_label, signature as label};
use crate::wire::ops::{decrypt, encrypt, open, seal, signed, verify_signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, HpkeCiphertext, Id, KemPublicKey, Reader,
    SignaturePublicKey, Signed, Writer,
};

/// `WorkspaceKeyContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceKeyContext {
    pub workspace: Id,
    pub epoch: u64,
    pub recipient_account: Id,
    pub encryption_generation: u32,
}

/// `WorkspaceKeyDeliveryContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceKeyDeliveryContent {
    pub context: WorkspaceKeyContext,
    pub sender_certificate: Hash,
    pub sealed: HpkeCiphertext,
}

/// `WorkspaceKeyDelivery`.
pub type WorkspaceKeyDelivery = Signed<WorkspaceKeyDeliveryContent>;

/// Seals a workspace key to the recipient account's current account
/// encryption key and signs the delivery with the sender's device key.
pub fn deliver_workspace_key(
    context: WorkspaceKeyContext,
    workspace_key: &[u8; 32],
    recipient: &KemPublicKey,
    sender_certificate: Hash,
    sender_key: &signature::SigningKey,
) -> Result<WorkspaceKeyDelivery, Error> {
    let sealed = seal(
        &recipient.0,
        hpke_label::WORKSPACE_KEY,
        &context,
        workspace_key,
    )?;
    signed(
        sender_key,
        label::WORKSPACE_KEY,
        WorkspaceKeyDeliveryContent {
            context,
            sender_certificate,
            sealed,
        },
    )
}

/// Verifies a delivery under the sender's device signing key and opens it with
/// the recipient's account encryption key. `expected` is the context the
/// recipient expects from its account log and the workspace.
pub fn open_workspace_key(
    delivery: &WorkspaceKeyDelivery,
    expected: &WorkspaceKeyContext,
    sender_signing_key: &SignaturePublicKey,
    account_encryption_key: &kem::DecapsulationKey,
) -> Result<SymmetricKey, Error> {
    if delivery.tbs.context != *expected {
        return Err(Error::InvalidValue);
    }
    verify_signed(sender_signing_key, label::WORKSPACE_KEY, delivery)?;
    let plaintext = open(
        account_encryption_key,
        hpke_label::WORKSPACE_KEY,
        expected,
        &delivery.tbs.sealed,
    )?;
    to_key(&plaintext)
}

/// `previous_key` of `ReplaceWorkspaceKey`: *Encrypt(new workspace key,
/// `refmd.v1.key-chain`, `WorkspaceEpoch` of the new epoch, previous key)*.
pub fn chain_workspace_key(
    new_key: &[u8; 32],
    new_epoch: &WorkspaceEpoch,
    previous_key: &[u8; 32],
    sender_certificate: &Hash,
    generation: u32,
) -> Result<AeadCiphertext, Error> {
    encrypt(
        new_key,
        aead::KEY_CHAIN,
        new_epoch,
        previous_key,
        sender_certificate,
        generation,
    )
}

/// Recovers the key of the previous epoch from the key of `new_epoch`.
pub fn unchain_workspace_key(
    new_key: &[u8; 32],
    new_epoch: &WorkspaceEpoch,
    chained: &AeadCiphertext,
) -> Result<SymmetricKey, Error> {
    to_key(&decrypt(new_key, aead::KEY_CHAIN, new_epoch, chained)?)
}

impl Encode for WorkspaceKeyContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        writer.u64(self.epoch);
        self.recipient_account.encode(writer);
        writer.u32(self.encryption_generation);
    }
}

impl Decode for WorkspaceKeyContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            epoch: reader.u64()?,
            recipient_account: Id::decode(reader)?,
            encryption_generation: reader.u32()?,
        })
    }
}

impl Encode for WorkspaceKeyDeliveryContent {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sender_certificate.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for WorkspaceKeyDeliveryContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: WorkspaceKeyContext::decode(reader)?,
            sender_certificate: Hash::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}
