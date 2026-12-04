//! Randomness from the operating system.

use hpke::rand_core::{TryCryptoRng, TryRng};

use super::Error;

/// Fills `buffer` from the operating system's random number generator.
pub(crate) fn fill(buffer: &mut [u8]) -> Result<(), Error> {
    getrandom::fill(buffer).map_err(|_| Error::Randomness)
}

/// Returns `N` random bytes.
pub(crate) fn bytes<const N: usize>() -> Result<[u8; N], Error> {
    let mut buffer = [0; N];
    fill(&mut buffer)?;
    Ok(buffer)
}

/// A generator that hands out bytes drawn in advance.
///
/// Libraries that take an infallible generator receive this one, so that a
/// failure of the operating system's generator is reported as an error before
/// the call instead of a panic during it. A call that asks for more bytes than
/// were drawn receives zeros and marks the generator as exhausted, and its
/// result must then be discarded.
pub(crate) struct Prefilled<const N: usize> {
    bytes: zeroize::Zeroizing<[u8; N]>,
    position: usize,
    exhausted: bool,
}

impl<const N: usize> Prefilled<N> {
    /// Draws `N` bytes from the operating system.
    pub(crate) fn draw() -> Result<Self, Error> {
        Ok(Self::from_bytes(bytes()?))
    }

    /// Uses the given bytes, as known-answer tests do.
    pub(crate) fn from_bytes(bytes: [u8; N]) -> Self {
        Self {
            bytes: zeroize::Zeroizing::new(bytes),
            position: 0,
            exhausted: false,
        }
    }

    /// Whether every byte was consumed and none was missing.
    pub(crate) fn finished(&self) -> bool {
        !self.exhausted && self.position == N
    }
}

impl<const N: usize> TryRng for Prefilled<N> {
    type Error = core::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut buffer = [0; 4];
        self.try_fill_bytes(&mut buffer)?;
        Ok(u32::from_le_bytes(buffer))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut buffer = [0; 8];
        self.try_fill_bytes(&mut buffer)?;
        Ok(u64::from_le_bytes(buffer))
    }

    fn try_fill_bytes(&mut self, destination: &mut [u8]) -> Result<(), Self::Error> {
        let available = N - self.position;
        if destination.len() > available {
            self.exhausted = true;
            destination.fill(0);
            return Ok(());
        }
        destination.copy_from_slice(&self.bytes[self.position..self.position + destination.len()]);
        self.position += destination.len();
        Ok(())
    }
}

impl<const N: usize> TryCryptoRng for Prefilled<N> {}
