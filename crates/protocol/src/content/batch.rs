//! Update batches and snapshots (wire format, section 8.2).

use zeroize::Zeroizing;

use super::header::ContentHeader;
use crate::keys::{DerivedKey, derived_key};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::suite::signature;
use crate::wire::label::{aead, signature as label};
use crate::wire::ops::{decrypt, verify_signed};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::ops::{encrypt, signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, Reader, SignaturePublicKey, Signed, Writer,
};

/// `UpdateBatchContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateBatchContent {
    pub header: ContentHeader,
    pub ciphertext: AeadCiphertext,
}

/// `UpdateBatch`.
pub type UpdateBatch = Signed<UpdateBatchContent>;

/// `Coverage`: the last sequence number of a sender that a snapshot covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Coverage {
    pub sender_certificate: Hash,
    pub last_sequence: u64,
}

/// `SnapshotContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotContent {
    pub header: ContentHeader,
    /// Sorted by `sender_certificate`, without repetition.
    pub covers: Vec<Coverage>,
    pub ciphertext: AeadCiphertext,
}

/// `Snapshot`.
pub type Snapshot = Signed<SnapshotContent>;

/// Encrypts a collaborative update with the content key and signs the batch.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn seal_update_batch(
    header: ContentHeader,
    resource_key: &[u8; 32],
    update: &[u8],
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<UpdateBatch, Error> {
    let key = derived_key(
        resource_key,
        DerivedKey::Content,
        &header.resource_version(),
    )?;
    let ciphertext = encrypt(
        key.as_slice(),
        aead::UPDATE_BATCH,
        &header,
        update,
        &header.signer.certificate,
        generation,
    )?;
    signed(
        sender_key,
        label::UPDATE_BATCH,
        UpdateBatchContent { header, ciphertext },
    )
}

/// Verifies a batch under its signer's key and decrypts the update.
pub fn open_update_batch(
    batch: &UpdateBatch,
    signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let content = &batch.tbs;
    check_sender(&content.header, &content.ciphertext)?;
    verify_signed(signing_key, label::UPDATE_BATCH, batch)?;
    let key = derived_key(
        resource_key,
        DerivedKey::Content,
        &content.header.resource_version(),
    )?;
    decrypt(
        key.as_slice(),
        aead::UPDATE_BATCH,
        &content.header,
        &content.ciphertext,
    )
}

/// Encrypts the document state with the content key and signs the snapshot.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn seal_snapshot(
    header: ContentHeader,
    mut covers: Vec<Coverage>,
    resource_key: &[u8; 32],
    state: &[u8],
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<Snapshot, Error> {
    covers.sort();
    if covers
        .windows(2)
        .any(|pair| pair[0].sender_certificate == pair[1].sender_certificate)
    {
        return Err(Error::InvalidValue);
    }
    let key = derived_key(
        resource_key,
        DerivedKey::Content,
        &header.resource_version(),
    )?;
    let ciphertext = encrypt(
        key.as_slice(),
        aead::SNAPSHOT,
        &header,
        state,
        &header.signer.certificate,
        generation,
    )?;
    signed(
        sender_key,
        label::SNAPSHOT,
        SnapshotContent {
            header,
            covers,
            ciphertext,
        },
    )
}

/// Verifies a snapshot under its signer's key and decrypts the state.
pub fn open_snapshot(
    snapshot: &Snapshot,
    signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let content = &snapshot.tbs;
    check_sender(&content.header, &content.ciphertext)?;
    verify_signed(signing_key, label::SNAPSHOT, snapshot)?;
    let key = derived_key(
        resource_key,
        DerivedKey::Content,
        &content.header.resource_version(),
    )?;
    decrypt(
        key.as_slice(),
        aead::SNAPSHOT,
        &content.header,
        &content.ciphertext,
    )
}

/// The sender of every ciphertext inside a signed structure is its signer
/// (wire format, section 9).
pub(super) fn check_sender(
    header: &ContentHeader,
    ciphertext: &AeadCiphertext,
) -> Result<(), Error> {
    if ciphertext.sender_certificate == header.signer.certificate {
        Ok(())
    } else {
        Err(Error::InvalidValue)
    }
}

impl Encode for UpdateBatchContent {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        self.ciphertext.encode(writer);
    }
}

impl Decode for UpdateBatchContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ContentHeader::decode(reader)?,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for Coverage {
    fn encode(&self, writer: &mut Writer) {
        self.sender_certificate.encode(writer);
        writer.u64(self.last_sequence);
    }
}

impl Decode for Coverage {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            sender_certificate: Hash::decode(reader)?,
            last_sequence: reader.u64()?,
        })
    }
}

impl Encode for SnapshotContent {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        writer.vector(0xffff_ffff, &self.covers);
        self.ciphertext.encode(writer);
    }
}

impl Decode for SnapshotContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let header = ContentHeader::decode(reader)?;
        let covers: Vec<Coverage> = reader.vector(0, 0xffff_ffff)?;
        // Canonical decoding: sorted by sender certificate, without repetition.
        if covers
            .windows(2)
            .any(|pair| pair[0].sender_certificate >= pair[1].sender_certificate)
        {
            return Err(Error::InvalidValue);
        }
        Ok(Self {
            header,
            covers,
            ciphertext: AeadCiphertext::decode(reader)?,
        })
    }
}
