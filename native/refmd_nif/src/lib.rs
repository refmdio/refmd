//! Exposes `refmd-protocol` to the Elixir server as `Refmd.Protocol`.
//!
//! The NIF is an adapter owned by the Elixir application. It converts terms
//! and errors and contains no protocol logic of its own. Functions that verify
//! signatures or wait for a view run on dirty CPU schedulers; functions on
//! normal schedulers read only snapshots that views publish after each change,
//! so they never wait for a long evaluation. A panic is returned to Elixir as
//! an exception and never terminates the virtual machine.

mod account;
#[cfg(feature = "test-bench")]
mod bench;
mod codec;
mod federation;
mod workspace;

rustler::init!("Elixir.Refmd.Protocol");
