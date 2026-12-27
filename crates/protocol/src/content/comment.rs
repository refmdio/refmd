//! Comment events (key hierarchy, section 6.4; wire format, section 8.4).

#[cfg(any(test, feature = "fuzzing", hax))]
use zeroize::Zeroizing;

use super::batch::check_sender;
use super::header::ContentHeader;
use crate::keys::{DerivedKey, derived_key};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::suite::signature;
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::encode;
use crate::wire::label::{aead, signature as label};
use crate::wire::ops::{decrypt, verify_signed};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::ops::{encrypt, signed};
use crate::wire::{
    AeadCiphertext, Decode, Encode, Error, Id, Reader, SignaturePublicKey, Signed, Timestamp,
    Writer, decode,
};

/// `CommentEventType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentEventType {
    Post,
    Edit,
    Delete,
    Resolve,
    Reopen,
}

/// `CommentEventContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentEventContent {
    pub header: ContentHeader,
    pub kind: CommentEventType,
    pub comment: Id,
    pub body: AeadCiphertext,
}

/// `CommentEvent`.
pub type CommentEvent = Signed<CommentEventContent>;

/// `CommentBody`, the plaintext of `post` and `edit` events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentBody {
    pub thread: Id,
    /// Where the text a thread comments on starts and ends, as stable
    /// positions in the collaborative document; both empty for a reply, an
    /// edit, or a thread on the whole document.
    pub start: Vec<u8>,
    pub end: Vec<u8>,
    /// When the author wrote it, by the author's clock.
    pub created: Timestamp,
    pub text: Vec<u8>,
}

/// Encrypts a comment event with the comment key and signs it. `body` is
/// required for `post` and `edit`, and absent otherwise.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn seal_comment_event(
    header: ContentHeader,
    kind: CommentEventType,
    comment: Id,
    body: Option<&CommentBody>,
    resource_key: &[u8; 32],
    generation: u32,
    sender_key: &signature::SigningKey,
) -> Result<CommentEvent, Error> {
    let plaintext = match (kind, body) {
        (CommentEventType::Post | CommentEventType::Edit, Some(body)) => {
            Zeroizing::new(encode(body))
        }
        (CommentEventType::Delete | CommentEventType::Resolve | CommentEventType::Reopen, None) => {
            Zeroizing::new(Vec::new())
        }
        _ => return Err(Error::InvalidValue),
    };
    let key = derived_key(
        resource_key,
        DerivedKey::Comment,
        &header.resource_version(),
    )?;
    let body = encrypt(
        key.as_slice(),
        aead::COMMENT_EVENT,
        &header,
        &plaintext,
        &header.signer.certificate,
        generation,
    )?;
    signed(
        sender_key,
        label::COMMENT_EVENT,
        CommentEventContent {
            header,
            kind,
            comment,
            body,
        },
    )
}

/// Verifies a comment event under its signer's key and decrypts its body.
pub fn open_comment_event(
    event: &CommentEvent,
    signing_key: &SignaturePublicKey,
    resource_key: &[u8; 32],
) -> Result<Option<CommentBody>, Error> {
    let content = &event.tbs;
    check_sender(&content.header, &content.body)?;
    verify_signed(signing_key, label::COMMENT_EVENT, event)?;
    let key = derived_key(
        resource_key,
        DerivedKey::Comment,
        &content.header.resource_version(),
    )?;
    let plaintext = decrypt(
        key.as_slice(),
        aead::COMMENT_EVENT,
        &content.header,
        &content.body,
    )?;
    match content.kind {
        CommentEventType::Post | CommentEventType::Edit => Ok(Some(decode(&plaintext)?)),
        _ if plaintext.is_empty() => Ok(None),
        _ => Err(Error::InvalidValue),
    }
}

impl Encode for CommentEventType {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::Post => 1,
            Self::Edit => 2,
            Self::Delete => 3,
            Self::Resolve => 4,
            Self::Reopen => 5,
        });
    }
}

impl Decode for CommentEventType {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::Post),
            2 => Ok(Self::Edit),
            3 => Ok(Self::Delete),
            4 => Ok(Self::Resolve),
            5 => Ok(Self::Reopen),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for CommentEventContent {
    fn encode(&self, writer: &mut Writer) {
        self.header.encode(writer);
        self.kind.encode(writer);
        self.comment.encode(writer);
        self.body.encode(writer);
    }
}

impl Decode for CommentEventContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            header: ContentHeader::decode(reader)?,
            kind: CommentEventType::decode(reader)?,
            comment: Id::decode(reader)?,
            body: AeadCiphertext::decode(reader)?,
        })
    }
}

impl Encode for CommentBody {
    fn encode(&self, writer: &mut Writer) {
        self.thread.encode(writer);
        writer.opaque(0xffff, &self.start);
        writer.opaque(0xffff, &self.end);
        writer.u64(self.created);
        writer.opaque((1 << 20) - 1, &self.text);
    }
}

impl Decode for CommentBody {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            thread: Id::decode(reader)?,
            start: reader.opaque(0, 0xffff)?.to_vec(),
            end: reader.opaque(0, 0xffff)?.to_vec(),
            created: reader.u64()?,
            text: reader.opaque(0, (1 << 20) - 1)?.to_vec(),
        })
    }
}
