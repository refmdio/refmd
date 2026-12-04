//! The RefMD protocol core: cryptographic suites, the wire format, and the
//! evaluation of account logs, authorization logs, keys, and content changes,
//! as specified in `docs/`.
//!
//! This crate performs no input or output. Clients use it through
//! `refmd-engine`, and the server uses it through the `refmd_nif` NIF.
