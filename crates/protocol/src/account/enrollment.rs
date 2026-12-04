//! Device enrollment by an existing full device (key hierarchy, section 2.5;
//! wire format, section 5.1).

use base64ct::{Base64UrlUnpadded, Encoding};

use crate::suite;
use crate::wire::label::hash as hash_label;
use crate::wire::ops::hash;
use crate::wire::{
    Decode, Encode, Error, Hash, Id, KemPublicKey, Reader, SignaturePublicKey, Writer, decode,
    encode,
};

/// `EnrollmentRequest`, published by the new device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentRequest {
    pub account: Id,
    pub device: Id,
    pub signing_key: SignaturePublicKey,
    pub encryption_key: KemPublicKey,
    pub nonce: [u8; 32],
}

/// `EnrollmentCode`, shown by the new device as a QR code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentCode {
    pub account: Id,
    pub device: Id,
    pub request: Hash,
}

/// `EnrollmentReveal`, whose commitment the existing device publishes before it
/// receives the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentReveal {
    pub nonce: [u8; 32],
    pub existing_certificate: Hash,
}

/// `EnrollmentTranscript`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentTranscript {
    pub request: EnrollmentRequest,
    pub reveal: EnrollmentReveal,
}

impl EnrollmentRequest {
    /// The request of a new device, with a fresh nonce.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body(
            "new nonce: bitstring; refmd_protocol__account__enrollment__EnrollmentRequest__EnrollmentRequest(account, device, signing_key, encryption_key, nonce)"
        )
    )]
    pub fn new(
        account: Id,
        device: Id,
        signing_key: SignaturePublicKey,
        encryption_key: KemPublicKey,
    ) -> Result<Self, Error> {
        let mut nonce = [0; 32];
        getrandom::fill(&mut nonce).map_err(|_| suite::Error::Randomness)?;
        Ok(Self {
            account,
            device,
            signing_key,
            encryption_key,
            nonce,
        })
    }

    /// *Hash(`refmd.v1.enrollment-request`, `EnrollmentRequest`)*.
    pub fn hash(&self) -> Hash {
        hash(hash_label::ENROLLMENT_REQUEST, self)
    }

    /// The code that the new device shows for this request.
    pub fn code(&self) -> EnrollmentCode {
        EnrollmentCode {
            account: self.account,
            device: self.device,
            request: self.hash(),
        }
    }
}

impl EnrollmentCode {
    /// Whether `request` is the request this code was made from.
    pub fn matches(&self, request: &EnrollmentRequest) -> bool {
        *self == request.code()
    }

    /// The QR code payload: base64url without padding.
    pub fn to_text(&self) -> String {
        Base64UrlUnpadded::encode_string(&encode(self))
    }

    /// Parses a QR code payload.
    pub fn from_text(text: &str) -> Result<Self, Error> {
        let bytes = Base64UrlUnpadded::decode_vec(text).map_err(|_| Error::InvalidValue)?;
        decode(&bytes)
    }
}

impl EnrollmentReveal {
    /// The reveal of an existing device, with a fresh nonce.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body(
            "new nonce: bitstring; refmd_protocol__account__enrollment__EnrollmentReveal__EnrollmentReveal(nonce, existing_certificate)"
        )
    )]
    pub fn new(existing_certificate: Hash) -> Result<Self, Error> {
        let mut nonce = [0; 32];
        getrandom::fill(&mut nonce).map_err(|_| suite::Error::Randomness)?;
        Ok(Self {
            nonce,
            existing_certificate,
        })
    }

    /// The commitment, *Hash(`refmd.v1.enrollment-commitment`,
    /// `EnrollmentReveal`)*.
    pub fn commitment(&self) -> Hash {
        hash(hash_label::ENROLLMENT_COMMITMENT, self)
    }
}

impl EnrollmentTranscript {
    /// The twelve-digit code that both devices display: the first 8 bytes of
    /// *Hash(`refmd.v1.enrollment-code`, `EnrollmentTranscript`)* as a
    /// big-endian integer, modulo 10<sup>12</sup>, with leading zeros.
    // The model of the twelve-digit code is a collision-free function of the transcript.
    #[cfg_attr(hax, hax_lib::proverif::replace_body("refmd__short_code(self)"))]
    pub fn code(&self) -> String {
        let hash = hash(hash_label::ENROLLMENT_CODE, self);
        let value =
            u64::from_be_bytes(hash.0[..8].try_into().expect("eight bytes")) % 1_000_000_000_000;
        format!("{value:012}")
    }

    /// The twelve-digit code in three groups of four digits.
    pub fn grouped_code(&self) -> String {
        let code = self.code();
        format!("{} {} {}", &code[..4], &code[4..8], &code[8..])
    }
}

impl Encode for EnrollmentRequest {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.device.encode(writer);
        self.signing_key.encode(writer);
        self.encryption_key.encode(writer);
        writer.fixed(&self.nonce);
    }
}

impl Decode for EnrollmentRequest {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            device: Id::decode(reader)?,
            signing_key: SignaturePublicKey::decode(reader)?,
            encryption_key: KemPublicKey::decode(reader)?,
            nonce: reader.fixed()?,
        })
    }
}

impl Encode for EnrollmentCode {
    fn encode(&self, writer: &mut Writer) {
        self.account.encode(writer);
        self.device.encode(writer);
        self.request.encode(writer);
    }
}

impl Decode for EnrollmentCode {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            account: Id::decode(reader)?,
            device: Id::decode(reader)?,
            request: Hash::decode(reader)?,
        })
    }
}

impl Encode for EnrollmentReveal {
    fn encode(&self, writer: &mut Writer) {
        writer.fixed(&self.nonce);
        self.existing_certificate.encode(writer);
    }
}

impl Decode for EnrollmentReveal {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            nonce: reader.fixed()?,
            existing_certificate: Hash::decode(reader)?,
        })
    }
}

impl Encode for EnrollmentTranscript {
    fn encode(&self, writer: &mut Writer) {
        self.request.encode(writer);
        self.reveal.encode(writer);
    }
}

impl Decode for EnrollmentTranscript {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            request: EnrollmentRequest::decode(reader)?,
            reveal: EnrollmentReveal::decode(reader)?,
        })
    }
}
