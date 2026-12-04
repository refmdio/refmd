//! The wire format of `docs/crypto/wire-format.md`: the encoding of every
//! structure, the labels, and the cryptographic operations over encoded
//! structures.

pub mod codec;
pub mod label;
pub mod ops;
pub mod types;

pub use codec::{Decode, Encode, Reader, Writer, decode, encode};
pub use types::*;

use core::fmt;

use crate::suite;

/// A failure to decode a structure, or of an operation over structures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The input ended inside a structure.
    Truncated,
    /// Bytes remain after the end of the structure.
    TrailingBytes,
    /// A top-level structure is larger than 8 MiB.
    TooLarge,
    /// A vector length is outside its bounds or not a multiple of its element
    /// size, or a field differs from the size its suite requires.
    InvalidLength,
    /// An enumeration value is not defined.
    InvalidEnumeration(u16),
    /// An optional value has a `present` byte other than 0 or 1.
    InvalidPresence(u8),
    /// A value is outside the range the specification allows.
    InvalidValue,
    /// A cryptographic operation failed.
    Suite(suite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => formatter.write_str("truncated input"),
            Self::TrailingBytes => formatter.write_str("trailing bytes"),
            Self::TooLarge => formatter.write_str("structure larger than 8 MiB"),
            Self::InvalidLength => formatter.write_str("invalid length"),
            Self::InvalidEnumeration(value) => {
                write!(formatter, "undefined enumeration value {value}")
            }
            Self::InvalidPresence(value) => write!(formatter, "invalid presence byte {value}"),
            Self::InvalidValue => formatter.write_str("value out of range"),
            Self::Suite(error) => write!(formatter, "{error}"),
        }
    }
}

impl core::error::Error for Error {}

impl From<suite::Error> for Error {
    fn from(error: suite::Error) -> Self {
        match error {
            suite::Error::UnsupportedSuite(id) => Self::InvalidEnumeration(id),
            other => Self::Suite(other),
        }
    }
}

#[cfg(test)]
mod tests;
