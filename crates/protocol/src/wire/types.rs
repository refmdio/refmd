//! Common types (wire format, section 2).

use super::Error;
use super::codec::{Decode, Encode, Reader, Writer};
use crate::suite::{self, ContentSuite, KemSuite, SignatureSuite, content, kem, signature};

/// A random 16-byte identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(pub [u8; 16]);

impl Id {
    /// The identifier reserved for the owner role.
    pub const OWNER_ROLE: Self = Self([0; 16]);

    /// A fresh random identifier.
    pub fn random() -> Result<Self, Error> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| suite::Error::Randomness)?;
        Ok(Self(bytes))
    }
}

/// A SHA-384 output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hash(pub [u8; 48]);

impl Hash {
    /// The zero hash, which appears only where the specification allows it.
    pub const ZERO: Self = Self([0; 48]);

    /// Whether this is the zero hash.
    pub fn is_zero(&self) -> bool {
        self.0 == [0; 48]
    }
}

/// Milliseconds since 1970-01-01T00:00:00Z.
pub type Timestamp = u64;

macro_rules! fixed {
    ($($type:ident),+) => {
        $(
            impl Encode for $type {
                fn encode(&self, writer: &mut Writer) {
                    writer.fixed(&self.0);
                }
            }

            impl Decode for $type {
                fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
                    Ok(Self(reader.fixed()?))
                }
            }
        )+
    };
}

fixed!(Id, Hash);

const U16_MAX: u64 = 0xffff;
const U32_MAX: u64 = 0xffff_ffff;

/// A signature public key with its suite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignaturePublicKey(pub signature::VerifyingKey);

impl Encode for SignaturePublicKey {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.0.suite().id());
        writer.opaque(U16_MAX, self.0.as_bytes());
    }
}

impl Decode for SignaturePublicKey {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let suite = SignatureSuite::from_id(reader.u16()?)?;
        let key = reader.opaque(1, U16_MAX)?;
        Ok(Self(
            signature::VerifyingKey::from_bytes(suite, key).map_err(size_error)?,
        ))
    }
}

/// A key encapsulation public key with its suite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KemPublicKey(pub kem::EncapsulationKey);

impl Encode for KemPublicKey {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.0.suite().id());
        writer.opaque(U16_MAX, self.0.as_bytes());
    }
}

impl Decode for KemPublicKey {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let suite = KemSuite::from_id(reader.u16()?)?;
        let key = reader.opaque(1, U16_MAX)?;
        Ok(Self(
            kem::EncapsulationKey::from_bytes(suite, key).map_err(size_error)?,
        ))
    }
}

/// A signature with its suite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub suite: SignatureSuite,
    pub value: Vec<u8>,
}

impl Encode for Signature {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.suite.id());
        writer.opaque(U16_MAX, &self.value);
    }
}

impl Decode for Signature {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let suite = SignatureSuite::from_id(reader.u16()?)?;
        let value = reader.opaque(1, U16_MAX)?;
        let required = match suite {
            SignatureSuite::MlDsa87 => signature::SIGNATURE_LEN,
        };
        if value.len() != required {
            return Err(Error::InvalidLength);
        }
        Ok(Self {
            suite,
            value: value.to_vec(),
        })
    }
}

/// An HPKE ciphertext with its suite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HpkeCiphertext {
    pub suite: KemSuite,
    pub enc: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

impl Encode for HpkeCiphertext {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.suite.id());
        writer.opaque(U16_MAX, &self.enc);
        writer.opaque(U32_MAX, &self.ciphertext);
    }
}

impl Decode for HpkeCiphertext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let suite = KemSuite::from_id(reader.u16()?)?;
        let enc = reader.opaque(1, U16_MAX)?;
        let required = match suite {
            KemSuite::MlKem1024HkdfSha384Aes256Gcm => kem::ENC_LEN,
        };
        if enc.len() != required {
            return Err(Error::InvalidLength);
        }
        let ciphertext = reader.opaque(16, U32_MAX)?;
        Ok(Self {
            suite,
            enc: enc.to_vec(),
            ciphertext: ciphertext.to_vec(),
        })
    }
}

/// An AEAD ciphertext under a sender key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AeadCiphertext {
    pub suite: ContentSuite,
    pub sender_certificate: Hash,
    pub generation: u32,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

impl Encode for AeadCiphertext {
    fn encode(&self, writer: &mut Writer) {
        writer.u16(self.suite.id());
        self.sender_certificate.encode(writer);
        writer.u32(self.generation);
        writer.opaque(255, &self.nonce);
        writer.opaque(U32_MAX, &self.ciphertext);
    }
}

impl Decode for AeadCiphertext {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let suite = ContentSuite::from_id(reader.u16()?)?;
        let sender_certificate = Hash::decode(reader)?;
        let generation = reader.u32()?;
        let nonce = reader.opaque(1, 255)?;
        let required = match suite {
            ContentSuite::Aes256Gcm => content::NONCE_LEN,
        };
        if nonce.len() != required {
            return Err(Error::InvalidLength);
        }
        let ciphertext = reader.opaque(16, U32_MAX)?;
        Ok(Self {
            suite,
            sender_certificate,
            generation,
            nonce: nonce.to_vec(),
            ciphertext: ciphertext.to_vec(),
        })
    }
}

/// A reference to the authorization state at an entry of the authorization
/// log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthorizationRef {
    pub sequence: u64,
    pub entry: Hash,
}

impl Encode for AuthorizationRef {
    fn encode(&self, writer: &mut Writer) {
        writer.u64(self.sequence);
        self.entry.encode(writer);
    }
}

impl Decode for AuthorizationRef {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            sequence: reader.u64()?,
            entry: Hash::decode(reader)?,
        })
    }
}

/// `Signer`: who signed a structure and which states the signer had verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signer {
    /// The signer's device or guest certificate hash.
    pub certificate: Hash,
    /// The latest record of the signer's account log verified by the signer;
    /// 0 for guests.
    pub account_sequence: u64,
    /// The latest authorization state verified by the signer.
    pub authorization: AuthorizationRef,
}

impl Encode for Signer {
    fn encode(&self, writer: &mut Writer) {
        self.certificate.encode(writer);
        writer.u64(self.account_sequence);
        self.authorization.encode(writer);
    }
}

impl Decode for Signer {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            certificate: Hash::decode(reader)?,
            account_sequence: reader.u64()?,
            authorization: AuthorizationRef::decode(reader)?,
        })
    }
}

/// `Signed T`: a structure followed by a signature over its encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signed<T> {
    pub tbs: T,
    pub signature: Signature,
}

impl<T: Encode> Encode for Signed<T> {
    // Encodings are not part of the protocol models, which hash and sign
    // structures.
    #[cfg_attr(
        hax,
        hax_lib::proverif::replace_body("rust_primitives__hax__Tuple0__Tuple0")
    )]
    fn encode(&self, writer: &mut Writer) {
        self.tbs.encode(writer);
        self.signature.encode(writer);
    }
}

impl<T: Decode> Decode for Signed<T> {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            tbs: T::decode(reader)?,
            signature: Signature::decode(reader)?,
        })
    }
}

/// Key and signature sizes that differ from their suite's are length errors;
/// other key failures keep their cause.
fn size_error(error: suite::Error) -> Error {
    match error {
        suite::Error::InvalidLength => Error::InvalidLength,
        other => Error::from(other),
    }
}
