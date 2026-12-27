//! Key distribution (key hierarchy, sections 5 and 7; wire format, sections 4
//! and 7): derived keys, workspace key deliveries and chains, resource keys,
//! share links and guests, and deliveries to restricted devices and audit key
//! holders.

mod derived;
mod link;
mod merkle;
mod resource;
mod scoped;
mod workspace;

pub use derived::*;
pub use link::*;
pub use merkle::*;
pub use resource::*;
pub use scoped::*;
pub use workspace::*;

use zeroize::Zeroizing;

/// A 32-byte symmetric key.
pub type SymmetricKey = Zeroizing<[u8; 32]>;

/// Returns a fresh random symmetric key.
pub fn random_key() -> Result<SymmetricKey, crate::wire::Error> {
    let mut key = Zeroizing::new([0; 32]);
    crate::suite::random::fill(key.as_mut())?;
    Ok(key)
}

/// The first of two errors, for loops that record an error and continue.
#[cfg(any(test, feature = "fuzzing", hax))]
fn first_error(
    first: Option<crate::wire::Error>,
    next: crate::wire::Error,
) -> Option<crate::wire::Error> {
    match first {
        None => Some(next),
        Some(first) => Some(first),
    }
}

/// Converts decrypted bytes to a symmetric key.
pub(crate) fn to_key(bytes: &[u8]) -> Result<SymmetricKey, crate::wire::Error> {
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|_| crate::wire::Error::InvalidLength)?;
    Ok(Zeroizing::new(key))
}

#[cfg(test)]
mod tests;
