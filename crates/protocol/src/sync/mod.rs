//! Synchronization (`docs/sync.md`): the objects that clients and the server
//! exchange, and the messages that carry them.

mod object;
mod view;

pub use object::*;
pub use view::*;

#[cfg(test)]
mod tests;
