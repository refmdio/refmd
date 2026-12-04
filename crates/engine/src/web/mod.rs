//! The web client's engine (docs/storage.md, section 3): the store in the
//! origin private file system, database keys wrapped with WebCrypto, the
//! connection to the server, and the dedicated worker that runs them for the
//! user interface.

pub mod channel;
pub mod guest;
mod guest_worker;
mod handlers;
pub mod http;
pub mod keys;
pub mod messages;
pub mod opfs;
pub mod presence;
pub mod session;
pub mod tabs;
pub mod worker;
