//! The RefMD protocol core: cryptographic suites, the wire format, and the
//! evaluation of account logs, authorization logs, keys, and content changes,
//! as specified in `docs/`.
//!
//! This crate performs no input or output other than drawing random numbers
//! from the operating system. Clients use it through `refmd-engine`, and the
//! server uses it through the `refmd_nif` NIF.

pub mod acceptance;
pub mod account;
pub mod authorization;
#[cfg(all(feature = "checkpoint", not(hax)))]
pub mod checkpoint;
pub mod content;
pub mod federation;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzz;
pub mod keys;
pub mod policy;
pub mod suite;
pub mod sync;
pub mod wire;

#[cfg(test)]
mod testing;
