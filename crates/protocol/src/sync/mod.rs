//! Synchronization (`docs/sync.md`): the objects that clients and the server
//! exchange, and the messages that carry them.

mod object;

pub use object::*;

#[cfg(test)]
mod tests;
