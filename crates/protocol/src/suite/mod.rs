//! The cryptographic suites of `docs/crypto/algorithms.md`.
//!
//! Every other part of the core reaches cryptographic libraries only through
//! this module, so that a library can be replaced without changing protocol
//! data. Each suite is identified by the `u16` that protocol structures carry.

pub mod content;
pub mod hash;
pub mod kem;
pub(crate) mod random;
pub mod signature;

use core::fmt;

/// A failure of a cryptographic operation.
///
/// Failures that could reveal secret information, such as which part of a
/// ciphertext was wrong, are reported only as [`Error::Decryption`] or
/// [`Error::InvalidSignature`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The suite identifier is not implemented.
    UnsupportedSuite(u16),
    /// An input does not have the length its suite requires.
    InvalidLength,
    /// A public key is not a valid encoding.
    InvalidKey,
    /// A signature context string is empty or longer than 255 bytes.
    InvalidContext,
    /// A ciphertext does not decrypt under the given key and inputs.
    Decryption,
    /// A signature does not verify.
    InvalidSignature,
    /// Signing found no valid signature, which happens with negligible
    /// probability.
    SigningFailed,
    /// The operating system's random number generator failed.
    Randomness,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSuite(id) => write!(formatter, "unsupported suite 0x{id:04x}"),
            Self::InvalidLength => formatter.write_str("invalid length"),
            Self::InvalidKey => formatter.write_str("invalid public key"),
            Self::InvalidContext => formatter.write_str("invalid signature context"),
            Self::Decryption => formatter.write_str("decryption failed"),
            Self::InvalidSignature => formatter.write_str("invalid signature"),
            Self::SigningFailed => formatter.write_str("signing failed"),
            Self::Randomness => formatter.write_str("random number generator failed"),
        }
    }
}

impl core::error::Error for Error {}

macro_rules! suite_ids {
    ($(#[$doc:meta])* $name:ident { $($(#[$variant_doc:meta])* $variant:ident = $id:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum $name {
            $($(#[$variant_doc])* $variant),+
        }

        impl $name {
            /// The identifier that protocol structures carry.
            pub const fn id(self) -> u16 {
                match self {
                    $(Self::$variant => $id),+
                }
            }

            /// The suite with the given identifier.
            pub const fn from_id(id: u16) -> Result<Self, Error> {
                match id {
                    $($id => Ok(Self::$variant),)+
                    other => Err(Error::UnsupportedSuite(other)),
                }
            }
        }
    };
}

suite_ids! {
    /// Key encapsulation suites (algorithms, section 2.1).
    KemSuite {
        /// HPKE base mode with ML-KEM-1024, HKDF-SHA384, and AES-256-GCM, as
        /// defined in draft-ietf-hpke-pq-05.
        MlKem1024HkdfSha384Aes256Gcm = 0x0001,
    }
}

suite_ids! {
    /// Signature suites (algorithms, section 2.2).
    SignatureSuite {
        /// ML-DSA-87, pure mode, hedged signing, with a context string.
        MlDsa87 = 0x0001,
    }
}

suite_ids! {
    /// Content encryption suites (algorithms, section 2.3).
    ContentSuite {
        /// AES-256-GCM with a random 96-bit nonce and a 128-bit tag.
        Aes256Gcm = 0x0001,
    }
}

#[cfg(test)]
mod tests;
