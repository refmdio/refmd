//! Attachments (wire format, section 8.3).

use zeroize::Zeroizing;

use super::batch::check_sender;
use super::header::ContentHeader;
use crate::keys::{DerivedKey, derived_key};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::suite::signature;
use crate::wire::label::{aead, hash as hash_label, signature as label};
use crate::wire::ops::{decrypt, hash, verify_signed};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::ops::{encrypt, signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Hash, Id, Reader, SignaturePublicKey, Signed, Writer,
};

/// The largest chunk of an attachment.
pub const CHUNK_SIZE: usize = 1024 * 1024;

/// `AttachmentManifestContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentManifestContent {
    pub header: ContentHeader,
    pub attachment: Id,
    pub chunk_count: u32,
    pub chunks: Hash,
}

/// `AttachmentManifest`.
pub type AttachmentManifest = Signed<AttachmentManifestContent>;

/// `ChunkContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkContext {
    pub workspace: Id,
    pub resource: Id,
    pub attachment: Id,
    pub key_version: u64,
    pub index: u32,
    pub last: bool,
}

/// `AttachmentChunks`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentChunks {
    pub chunks: Vec<AeadCiphertext>,
}

/// An encrypted attachment: its signed manifest and its chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedAttachment {
    pub manifest: AttachmentManifest,
    pub chunks: AttachmentChunks,
}

fn chunk_context(header: &ContentHeader, attachment: Id, index: u32, count: u32) -> ChunkContext {
    ChunkContext {
        workspace: header.workspace,
        resource: header.resource,
        attachment,
        key_version: header.key_version,
        index,
        last: index + 1 == count,
    }
}

/// Splits an attachment into chunks of at most 1 MiB, encrypts each with the
/// attachment key, and signs the manifest. `generation` is the sender's
/// generation for the attachment key and label; one encryption is counted per
/// chunk.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn seal_attachment(
    header: ContentHeader,
    attachment: Id,
    data: &[u8],
    resource_key: &[u8; 32],
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<SealedAttachment, Error> {
    let key = derived_key(
        resource_key,
        DerivedKey::Attachment,
        &header.resource_version(),
    )?;
    let pieces: Vec<&[u8]> = if data.is_empty() {
        vec![&[]]
    } else {
        data.chunks(CHUNK_SIZE).collect()
    };
    let count = u32::try_from(pieces.len()).map_err(|_| Error::InvalidLength)?;
    let mut chunks = Vec::with_capacity(pieces.len());
    for (index, piece) in pieces.iter().enumerate() {
        let context = chunk_context(&header, attachment, index as u32, count);
        chunks.push(encrypt(
            key.as_slice(),
            aead::ATTACHMENT_CHUNK,
            &context,
            piece,
            &header.signer.certificate,
            generation,
        )?);
    }
    let chunks = AttachmentChunks { chunks };
    let content = AttachmentManifestContent {
        header,
        attachment,
        chunk_count: count,
        chunks: hash(hash_label::ATTACHMENT_CHUNKS, &chunks),
    };
    Ok(SealedAttachment {
        manifest: signed(sender_key, label::ATTACHMENT, content)?,
        chunks,
    })
}

impl AttachmentManifestContent {
    /// Whether `chunks` has the manifest's non-zero chunk count and hash.
    pub fn matches_chunks(&self, chunks: &AttachmentChunks) -> bool {
        self.chunk_count > 0
            && chunks.chunks.len() == self.chunk_count as usize
            && hash(hash_label::ATTACHMENT_CHUNKS, chunks) == self.chunks
    }
}

/// Verifies the manifest and the chunks, and decrypts the attachment.
pub fn open_attachment(
    sealed: &SealedAttachment,
    signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let content = &sealed.manifest.tbs;
    verify_signed(signing_key, label::ATTACHMENT, &sealed.manifest)?;
    if !content.matches_chunks(&sealed.chunks) {
        return Err(Error::InvalidValue);
    }
    let key = derived_key(
        resource_key,
        DerivedKey::Attachment,
        &content.header.resource_version(),
    )?;
    let mut data = Zeroizing::new(Vec::new());
    for (index, chunk) in sealed.chunks.chunks.iter().enumerate() {
        check_sender(&content.header, chunk)?;
        let context = chunk_context(
            &content.header,
            content.attachment,
            index as u32,
            content.chunk_count,
        );
        let plaintext = decrypt(key.as_slice(), aead::ATTACHMENT_CHUNK, &context, chunk)?;
        if plaintext.len() > CHUNK_SIZE {
            return Err(Error::InvalidLength);
        }
        data.extend_from_slice(&plaintext);
    }
    Ok(data)
}

impl Encode for AttachmentManifestContent {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        self.attachment.encode(writer);
        writer.u32(self.chunk_count);
        self.chunks.encode(writer);
    }
}

impl Decode for AttachmentManifestContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ContentHeader::decode(reader)?,
            attachment: Id::decode(reader)?,
            chunk_count: reader.u32()?,
            chunks: Hash::decode(reader)?,
        })
    }
}

impl Encode for ChunkContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.resource.encode(writer);
        self.attachment.encode(writer);
        writer.u64(self.key_version);
        writer.u32(self.index);
        writer.u8(u8::from(self.last));
    }
}

impl Encode for AttachmentChunks {
    fn encode(&self, writer: &mut Writer) {
        writer.vector(0xffff_ffff, &self.chunks);
    }
}

impl Decode for AttachmentChunks {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            chunks: reader.vector(0, 0xffff_ffff)?,
        })
    }
}
