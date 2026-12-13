//! Acceptance of signed structures (authorization, section 7).
//!
//! Whether a structure is accepted depends only on the structure, the
//! structures it relies on, and the verified logs, never on arrival order or
//! time. Every function here is a pure function of its inputs, so a client
//! re-evaluates the structures of a resource whenever its verified logs grow.

mod content;
mod invitation;
mod keys;
mod request;
mod signer;

pub use content::*;
pub use invitation::*;
pub use keys::*;
pub use request::*;
pub use signer::*;

use core::fmt;

use crate::authorization::StateError;

/// A reason not to accept a signed structure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceptError {
    /// A referenced log state or certificate is not verified yet. The client
    /// evaluates the structure again once it has obtained it.
    Pending,
    /// A referenced state conflicts with the verified log (threat model, C4).
    Conflict,
    /// The signer's certificate is not valid in the referenced state.
    InvalidSigner,
    /// The signer refers to an account log state earlier than its account's
    /// entries do.
    StaleAccountState,
    InvalidSignature,
    /// The signer lacks a permission or role the structure requires.
    Forbidden,
    /// The key version or generation is not the current one in the
    /// referenced state.
    WrongKeyVersion,
    /// The structure belongs to another workspace or resource, or is
    /// malformed.
    Invalid,
    /// The workspace is deleted in the referenced state.
    Deleted,
    /// A content change whose author no longer holds the permission and that
    /// the base snapshot does not cover.
    Discarded,
    /// A request's creation time is too far from the evaluator's clock.
    Expired,
}

impl AcceptError {
    /// Stable snake_case identifier for wire/FFI error reporting.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Conflict => "conflict",
            Self::InvalidSigner => "invalid_signer",
            Self::StaleAccountState => "stale_account_state",
            Self::InvalidSignature => "invalid_signature",
            Self::Forbidden => "forbidden",
            Self::WrongKeyVersion => "wrong_key_version",
            Self::Invalid => "invalid",
            Self::Deleted => "deleted",
            Self::Discarded => "discarded",
            Self::Expired => "expired",
        }
    }
}

impl fmt::Display for AcceptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl core::error::Error for AcceptError {}

impl From<StateError> for AcceptError {
    fn from(error: StateError) -> Self {
        match error {
            StateError::Unknown => Self::Pending,
            StateError::Conflict(..) => Self::Conflict,
        }
    }
}

#[cfg(test)]
mod tests;
