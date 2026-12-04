//! Exposes `refmd-protocol` to the Elixir server as `Refmd.Protocol`.
//!
//! The NIF is an adapter owned by the Elixir application. It converts terms
//! and errors and contains no protocol logic of its own.

rustler::init!("Elixir.Refmd.Protocol");
