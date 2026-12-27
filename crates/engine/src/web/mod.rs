//! The web client's engine (docs/storage.md, section 3): the store in the
//! origin private file system, database keys wrapped with WebCrypto, the
//! connection to the server, and the dedicated worker that runs them for the
//! user interface.

// Everything but the offline decisions runs only in the browser; those are
// tested on every target.
#[cfg(target_arch = "wasm32")]
pub(crate) mod channel;
#[cfg(target_arch = "wasm32")]
pub(crate) mod guest;
#[cfg(target_arch = "wasm32")]
mod guest_worker;
#[cfg(target_arch = "wasm32")]
mod handlers;
#[cfg(target_arch = "wasm32")]
pub(crate) mod http;
#[cfg(target_arch = "wasm32")]
pub mod keys;
#[cfg(target_arch = "wasm32")]
pub mod messages;
pub(crate) mod offline;
#[cfg(target_arch = "wasm32")]
pub mod opfs;
#[cfg(target_arch = "wasm32")]
pub(crate) mod presence;
#[cfg(target_arch = "wasm32")]
pub(crate) mod session;
#[cfg(target_arch = "wasm32")]
pub mod tabs;
#[cfg(target_arch = "wasm32")]
pub mod worker;
