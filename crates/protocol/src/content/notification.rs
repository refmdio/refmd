//! Notifications (key hierarchy, section 6.7; wire format, section 8.7).

use crate::suite::kem;
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::suite::signature;
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::KemPublicKey;
use crate::wire::label::{hpke as hpke_label, signature as label};
use crate::wire::ops::{open, verify_signed};
#[cfg(any(test, feature = "fuzzing", hax))]
use crate::wire::ops::{seal, signed};
use crate::wire::{
    Decode, Encode, Error, HpkeCiphertext, Id, Reader, SignaturePublicKey, Signed, Signer, Writer,
    decode, encode,
};

/// `NotificationType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationType {
    Mention,
    Reply,
    Share,
}

/// `NotificationBody`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationBody {
    pub kind: NotificationType,
    pub workspace: Id,
    pub resource: Id,
    pub comment: Option<Id>,
    pub excerpt: Vec<u8>,
    /// When the sender created the notification, in milliseconds since the
    /// Unix epoch. It is inside the signed ciphertext, so that the server
    /// cannot present an old notification as new.
    pub created: crate::wire::Timestamp,
}

/// `NotificationContext`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationContext {
    pub workspace: Id,
    pub recipient_account: Id,
    pub encryption_generation: u32,
    pub signer: Signer,
}

/// `NotificationContent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationContent {
    pub context: NotificationContext,
    pub sealed: HpkeCiphertext,
}

/// `Notification`.
pub type Notification = Signed<NotificationContent>;

/// Seals a notification to the recipient's account encryption key and signs
/// it.
#[cfg(any(test, feature = "fuzzing", hax))]
pub fn seal_notification(
    context: NotificationContext,
    body: &NotificationBody,
    recipient: &KemPublicKey,
    sender_key: &signature::SigningKey,
) -> Result<Notification, Error> {
    if body.excerpt.len() > 1024 {
        return Err(Error::InvalidLength);
    }
    let sealed = seal(
        &recipient.0,
        hpke_label::NOTIFICATION,
        &context,
        &encode(body),
    )?;
    signed(
        sender_key,
        label::NOTIFICATION,
        NotificationContent { context, sealed },
    )
}

/// The longest excerpt a notification carries.
pub const NOTIFICATION_EXCERPT: usize = 1024;

/// The excerpt of a comment's text that a mention or reply carries: the text
/// cut to at most 1024 bytes at a character boundary (key hierarchy, section
/// 6.7). Text that is not UTF-8 is cut at 1024 bytes.
pub fn notification_excerpt(text: &[u8]) -> Vec<u8> {
    let mut end = text.len().min(NOTIFICATION_EXCERPT);
    if let Ok(text) = core::str::from_utf8(text) {
        while !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    text[..end].to_vec()
}

/// The SHA-384 hash of a notification's signed content, by which a client
/// recognizes a notification delivered more than once.
pub fn notification_hash(notification: &Notification) -> crate::wire::Hash {
    crate::wire::Hash(crate::suite::hash::sha384(&[&encode(&notification.tbs)]))
}

/// Verifies a notification under its sender's key and opens it with the
/// recipient's account encryption key.
pub fn open_notification(
    notification: &Notification,
    signing_key: &SignaturePublicKey,
    account_key: &kem::DecapsulationKey,
) -> Result<NotificationBody, Error> {
    verify_signed(signing_key, label::NOTIFICATION, notification)?;
    decode(&open(
        account_key,
        hpke_label::NOTIFICATION,
        &notification.tbs.context,
        &notification.tbs.sealed,
    )?)
}

impl Encode for NotificationType {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(match self {
            Self::Mention => 1,
            Self::Reply => 2,
            Self::Share => 3,
        });
    }
}

impl Decode for NotificationType {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        match reader.u16()? {
            1 => Ok(Self::Mention),
            2 => Ok(Self::Reply),
            3 => Ok(Self::Share),
            other => Err(Error::InvalidEnumeration(other)),
        }
    }
}

impl Encode for NotificationBody {
    fn encode(&self, writer: &mut Writer) {
        self.kind.encode(writer);
        self.workspace.encode(writer);
        self.resource.encode(writer);
        writer.optional(self.comment.as_ref());
        writer.opaque(1024, &self.excerpt);
        writer.u64(self.created);
    }
}

impl Decode for NotificationBody {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            kind: NotificationType::decode(reader)?,
            workspace: Id::decode(reader)?,
            resource: Id::decode(reader)?,
            comment: reader.optional()?,
            excerpt: reader.opaque(0, 1024)?.to_vec(),
            created: reader.u64()?,
        })
    }
}

impl Encode for NotificationContext {
    fn encode(&self, writer: &mut Writer) {
        self.workspace.encode(writer);
        self.recipient_account.encode(writer);
        writer.u32(self.encryption_generation);
        self.signer.encode(writer);
    }
}

impl Decode for NotificationContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            workspace: Id::decode(reader)?,
            recipient_account: Id::decode(reader)?,
            encryption_generation: reader.u32()?,
            signer: Signer::decode(reader)?,
        })
    }
}

impl Encode for NotificationContent {
    fn encode(&self, writer: &mut Writer) {
        self.context.encode(writer);
        self.sealed.encode(writer);
    }
}

impl Decode for NotificationContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            context: NotificationContext::decode(reader)?,
            sealed: HpkeCiphertext::decode(reader)?,
        })
    }
}
