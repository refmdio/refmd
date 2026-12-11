//! Device enrollment by an existing full device (key hierarchy, section 2.5;
//! wire format, section 5.1).
//!
//! The new device requests to be added, committing to a nonce. Every full
//! device of the account derives the same nonce for the request from the
//! account encryption seed, and any of them answers with it, signed. The new
//! device then reveals its own nonce, signed with the key of its request.
//! Every full device and the new device show the same seven emoji derived
//! from the transcript, which the user compares; the first full device whose
//! user approves certifies the new device. Neither side chooses its nonce
//! after seeing the other's, and only holders of the account secrets know
//! the account's nonce before it is sent.

use super::log::AccountLog;
use super::structures::{DeviceCertificate, DeviceKind};
use crate::suite::{self, signature};
use crate::wire::label::{
    SignatureLabel, derivation as derivation_label, hash as hash_label, signature as label,
};
use crate::wire::ops::{derive_key, hash, signed, verify_signed};
use crate::wire::{
    Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey, Signed, Timestamp,
    Writer,
};

/// How long a request may be answered after the server stored it.
pub const ENROLLMENT_REQUEST_LIFETIME: u64 = 10 * 60 * 1000;

/// How far a request's `created` may be from the server's clock.
pub const ENROLLMENT_CLOCK_SKEW: u64 = 5 * 60 * 1000;

/// The longest device description a request carries, in bytes.
pub const ENROLLMENT_DESCRIPTION: usize = 255;

/// The number of emoji shown to compare.
pub const ENROLLMENT_EMOJI_COUNT: usize = 7;

/// The emoji compared during enrollment, in the order of their 6-bit values,
/// as identifiers that clients translate (the list of Matrix's short
/// authentication strings), with the Unicode code points of each.
pub const ENROLLMENT_EMOJI: [(&str, &str); 64] = [
    ("dog", "1f436"),
    ("cat", "1f431"),
    ("lion", "1f981"),
    ("horse", "1f40e"),
    ("unicorn", "1f984"),
    ("pig", "1f437"),
    ("elephant", "1f418"),
    ("rabbit", "1f430"),
    ("panda", "1f43c"),
    ("rooster", "1f413"),
    ("penguin", "1f427"),
    ("turtle", "1f422"),
    ("fish", "1f41f"),
    ("octopus", "1f419"),
    ("butterfly", "1f98b"),
    ("flower", "1f337"),
    ("tree", "1f333"),
    ("cactus", "1f335"),
    ("mushroom", "1f344"),
    ("globe", "1f30f"),
    ("moon", "1f319"),
    ("cloud", "2601"),
    ("fire", "1f525"),
    ("banana", "1f34c"),
    ("apple", "1f34e"),
    ("strawberry", "1f353"),
    ("corn", "1f33d"),
    ("pizza", "1f355"),
    ("cake", "1f382"),
    ("heart", "2764"),
    ("smiley", "1f600"),
    ("robot", "1f916"),
    ("hat", "1f3a9"),
    ("glasses", "1f453"),
    ("spanner", "1f527"),
    ("santa", "1f385"),
    ("thumbs_up", "1f44d"),
    ("umbrella", "2602"),
    ("hourglass", "231b"),
    ("clock", "23f0"),
    ("gift", "1f381"),
    ("light_bulb", "1f4a1"),
    ("book", "1f4d5"),
    ("pencil", "270f"),
    ("paperclip", "1f4ce"),
    ("scissors", "2702"),
    ("lock", "1f512"),
    ("key", "1f511"),
    ("hammer", "1f528"),
    ("telephone", "260e"),
    ("flag", "1f3c1"),
    ("train", "1f682"),
    ("bicycle", "1f6b2"),
    ("aeroplane", "2708"),
    ("rocket", "1f680"),
    ("trophy", "1f3c6"),
    ("ball", "26bd"),
    ("guitar", "1f3b8"),
    ("trumpet", "1f3ba"),
    ("bell", "1f514"),
    ("anchor", "2693"),
    ("headphones", "1f3a7"),
    ("folder", "1f4c1"),
    ("pin", "1f4cc"),
];

/// `EnrollmentRequest`, sent by the new device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentRequest {
    pub account: Id,
    pub device: Id,
    pub signing_key: SignaturePublicKey,
    pub encryption_key: KemPublicKey,
    /// *Hash(`refmd.v1.enrollment-commitment`, `EnrollmentNonce`)*.
    pub nonce_commitment: Hash,
    /// When the new device created the request.
    pub created: Timestamp,
    /// The device's name or platform as the new device states it.
    pub description: Vec<u8>,
}

/// `EnrollmentNonce`, the new device's nonce, which it reveals after an
/// existing device has answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentNonce {
    pub nonce: [u8; 32],
    pub account: Id,
    pub device: Id,
}

/// `EnrollmentNonceContext`, from which full devices derive the account's
/// nonce for a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentNonceContext {
    pub account: Id,
    pub encryption_generation: u32,
    /// The hash of the request.
    pub request: Hash,
}

/// `EnrollmentResponseContent`, the answer of a full device of the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentResponseContent {
    pub account: Id,
    /// The hash of the request answered.
    pub request: Hash,
    /// The generation of the account encryption seed the nonce is derived
    /// from.
    pub encryption_generation: u32,
    /// The account's nonce for the request.
    pub nonce: [u8; 32],
    pub existing_certificate: Hash,
}

/// `EnrollmentResponse`, signed by the existing device.
pub type EnrollmentResponse = Signed<EnrollmentResponseContent>;

/// `EnrollmentRevealContent`, the new device's nonce, revealed after it
/// received the account's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentRevealContent {
    pub account: Id,
    pub request: Hash,
    /// The account's nonce, from a response.
    pub existing_nonce: [u8; 32],
    /// The new device's nonce.
    pub nonce: [u8; 32],
}

/// `EnrollmentReveal`, signed by the new device with the key of its request.
pub type EnrollmentReveal = Signed<EnrollmentRevealContent>;

/// `EnrollmentDeclineContent`: an existing device declined a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentDeclineContent {
    pub account: Id,
    pub request: Hash,
    pub existing_certificate: Hash,
}

/// `EnrollmentDecline`, signed by the existing device.
pub type EnrollmentDecline = Signed<EnrollmentDeclineContent>;

/// `EnrollmentTranscript`, from which the devices derive the emoji.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentTranscript {
    pub request: EnrollmentRequest,
    /// The account's nonce.
    pub existing_nonce: [u8; 32],
    /// The new device's nonce.
    pub nonce: [u8; 32],
}

fn random_nonce() -> Result<[u8; 32], Error> {
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|_| suite::Error::Randomness)?;
    Ok(nonce)
}

impl EnrollmentNonce {
    /// A fresh nonce of the new device `device` of `account`.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body(
            "new nonce: bitstring; refmd_protocol__account__enrollment__EnrollmentNonce__EnrollmentNonce(nonce, account, device)"
        )
    )]
    pub fn new(account: Id, device: Id) -> Result<Self, Error> {
        Ok(Self {
            nonce: random_nonce()?,
            account,
            device,
        })
    }

    /// The commitment, *Hash(`refmd.v1.enrollment-commitment`,
    /// `EnrollmentNonce`)*.
    pub fn commitment(&self) -> Hash {
        hash(hash_label::ENROLLMENT_COMMITMENT, self)
    }
}

impl EnrollmentRequest {
    /// *Hash(`refmd.v1.enrollment-request`, `EnrollmentRequest`)*.
    pub fn hash(&self) -> Hash {
        hash(hash_label::ENROLLMENT_REQUEST, self)
    }

    /// Whether `nonce` opens this request's commitment.
    pub fn opens(&self, nonce: &[u8; 32]) -> bool {
        EnrollmentNonce {
            nonce: *nonce,
            account: self.account,
            device: self.device,
        }
        .commitment()
            == self.nonce_commitment
    }

    /// Whether the server may still store the request at `now`: its creation
    /// time is within [`ENROLLMENT_CLOCK_SKEW`] of `now`, and its
    /// description is not too long.
    pub fn fresh_at(&self, now: Timestamp) -> bool {
        now.abs_diff(self.created) <= ENROLLMENT_CLOCK_SKEW
            && self.description.len() <= ENROLLMENT_DESCRIPTION
    }
}

/// The account's nonce for the request with hash `request`: *Derive(
/// account encryption seed, `refmd.v1.enrollment-nonce`,
/// `EnrollmentNonceContext`, 32)*. Every full device holds the seed, so every
/// one derives the same nonce; no one without it can predict the nonce.
pub fn existing_enrollment_nonce(
    encryption_seed: &[u8],
    account: Id,
    encryption_generation: u32,
    request: Hash,
) -> Result<[u8; 32], Error> {
    let nonce = derive_key(
        encryption_seed,
        derivation_label::ENROLLMENT_NONCE,
        &EnrollmentNonceContext {
            account,
            encryption_generation,
            request,
        },
    )?;
    Ok(*nonce)
}

impl EnrollmentResponseContent {
    /// Signs the answer with the existing device's signing key.
    pub fn sign(self, device_key: &signature::SigningKey) -> Result<EnrollmentResponse, Error> {
        signed(device_key, label::ENROLLMENT_RESPONSE, self)
    }
}

impl EnrollmentRevealContent {
    /// Signs the reveal with the new device's signing key.
    pub fn sign(self, device_key: &signature::SigningKey) -> Result<EnrollmentReveal, Error> {
        signed(device_key, label::ENROLLMENT_REVEAL, self)
    }
}

impl EnrollmentDeclineContent {
    /// Signs the decline with the existing device's signing key.
    pub fn sign(self, device_key: &signature::SigningKey) -> Result<EnrollmentDecline, Error> {
        signed(device_key, label::ENROLLMENT_DECLINE, self)
    }
}

impl EnrollmentTranscript {
    /// The short authentication string: the first 42 bits of
    /// *Hash(`refmd.v1.enrollment-code`, `EnrollmentTranscript`)*, as seven
    /// 6-bit indices into [`ENROLLMENT_EMOJI`].
    // The model of the short authentication string is a collision-free
    // function of the transcript.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__short_code(self)"))]
    pub fn emoji(&self) -> [u8; ENROLLMENT_EMOJI_COUNT] {
        let digest = hash(hash_label::ENROLLMENT_CODE, self);
        let mut value = 0u64;
        for byte in &digest.0[..6] {
            value = (value << 8) | u64::from(*byte);
        }
        let mut emoji = [0; ENROLLMENT_EMOJI_COUNT];
        for (index, slot) in emoji.iter_mut().enumerate() {
            *slot = ((value >> (42 - 6 * index)) & 0x3f) as u8;
        }
        emoji
    }

    /// The identifiers of the emoji, in order.
    #[cfg(test)]
    pub fn emoji_names(&self) -> [&'static str; ENROLLMENT_EMOJI_COUNT] {
        self.emoji()
            .map(|index| ENROLLMENT_EMOJI[usize::from(index)].0)
    }
}

/// Verifies a structure signed by an existing device: its certificate is the
/// valid certificate of a full device in `log`, and the signature verifies
/// under its signing key. Returns the certificate.
pub fn verify_existing_device<'a, T: Encode>(
    log: &'a AccountLog,
    certificate: &Hash,
    signature_label: SignatureLabel,
    signed: &Signed<T>,
) -> Result<&'a DeviceCertificate, Error> {
    let device = log
        .valid_certificate(certificate)
        .filter(|device| device.kind == DeviceKind::Full)
        .ok_or(Error::InvalidValue)?;
    verify_signed(&device.signing_key, signature_label, signed)?;
    Ok(device)
}

/// Verifies a response: it answers `request`, its nonce is derived from the
/// current account encryption seed of `log`, and it is signed by a full
/// device of the account whose certificate is valid in `log`.
pub fn verify_enrollment_response<'a>(
    log: &'a AccountLog,
    request: &EnrollmentRequest,
    response: &EnrollmentResponse,
) -> Result<&'a DeviceCertificate, Error> {
    let content = &response.tbs;
    let current = log.encryption_key().map(|key| key.generation);
    if content.account != request.account
        || content.request != request.hash()
        || current != Some(content.encryption_generation)
    {
        return Err(Error::InvalidValue);
    }
    verify_existing_device(
        log,
        &content.existing_certificate,
        label::ENROLLMENT_RESPONSE,
        response,
    )
}

/// Verifies a decline: it is signed by a full device of the account whose
/// certificate is valid in `log`.
pub fn verify_enrollment_decline<'a>(
    log: &'a AccountLog,
    decline: &EnrollmentDecline,
) -> Result<&'a DeviceCertificate, Error> {
    verify_existing_device(
        log,
        &decline.tbs.existing_certificate,
        label::ENROLLMENT_DECLINE,
        decline,
    )
}

/// Verifies a reveal: it is signed with the signing key of `request`, names
/// `request` and the account's nonce `existing_nonce`, and its nonce opens
/// the request's commitment.
pub fn verify_enrollment_reveal(
    request: &EnrollmentRequest,
    existing_nonce: &[u8; 32],
    reveal: &EnrollmentReveal,
) -> Result<(), Error> {
    let content = &reveal.tbs;
    if content.account != request.account
        || content.request != request.hash()
        || content.existing_nonce != *existing_nonce
        || !request.opens(&content.nonce)
    {
        return Err(Error::InvalidValue);
    }
    verify_signed(&request.signing_key, label::ENROLLMENT_REVEAL, reveal)
}

impl Encode for EnrollmentRequest {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.device.encode(writer);
        self.signing_key.encode(writer);
        self.encryption_key.encode(writer);
        self.nonce_commitment.encode(writer);
        writer.u64(self.created);
        writer.opaque(ENROLLMENT_DESCRIPTION as u64, &self.description);
    }
}

impl Decode for EnrollmentRequest {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            device: Id::decode(reader)?,
            signing_key: SignaturePublicKey::decode(reader)?,
            encryption_key: KemPublicKey::decode(reader)?,
            nonce_commitment: Hash::decode(reader)?,
            created: reader.u64()?,
            description: reader.opaque(0, ENROLLMENT_DESCRIPTION as u64)?.to_vec(),
        })
    }
}

impl Encode for EnrollmentNonce {
    fn encode(&self, writer: &mut Writer) {
        writer.fixed(&self.nonce);
        self.account.encode(writer);
        self.device.encode(writer);
    }
}

impl Decode for EnrollmentNonce {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            nonce: reader.fixed()?,
            account: Id::decode(reader)?,
            device: Id::decode(reader)?,
        })
    }
}

impl Encode for EnrollmentNonceContext {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        writer.u32(self.encryption_generation);
        self.request.encode(writer);
    }
}

impl Decode for EnrollmentNonceContext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            encryption_generation: reader.u32()?,
            request: Hash::decode(reader)?,
        })
    }
}

impl Encode for EnrollmentResponseContent {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.request.encode(writer);
        writer.u32(self.encryption_generation);
        writer.fixed(&self.nonce);
        self.existing_certificate.encode(writer);
    }
}

impl Decode for EnrollmentResponseContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            request: Hash::decode(reader)?,
            encryption_generation: reader.u32()?,
            nonce: reader.fixed()?,
            existing_certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for EnrollmentRevealContent {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.request.encode(writer);
        writer.fixed(&self.existing_nonce);
        writer.fixed(&self.nonce);
    }
}

impl Decode for EnrollmentRevealContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            request: Hash::decode(reader)?,
            existing_nonce: reader.fixed()?,
            nonce: reader.fixed()?,
        })
    }
}

impl Encode for EnrollmentDeclineContent {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.request.encode(writer);
        self.existing_certificate.encode(writer);
    }
}

impl Decode for EnrollmentDeclineContent {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            request: Hash::decode(reader)?,
            existing_certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for EnrollmentTranscript {
    fn encode(&self, writer: &mut Writer) {
        self.request.encode(writer);
        writer.fixed(&self.existing_nonce);
        writer.fixed(&self.nonce);
    }
}

impl Decode for EnrollmentTranscript {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            request: EnrollmentRequest::decode(reader)?,
            existing_nonce: reader.fixed()?,
            nonce: reader.fixed()?,
        })
    }
}
