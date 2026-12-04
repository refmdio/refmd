//! Authorization (`docs/security/authorization.md`): permissions, roles, and the
//! evaluation of workspace authorization logs.

mod entry;
mod log;
mod permission;
mod state;

pub use entry::*;
pub use log::*;
pub use permission::{Permission, Permissions};
pub use state::*;

#[cfg(test)]
mod tests;
