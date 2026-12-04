//! The user interface shared by the desktop and web clients: what it shows
//! and the backend it asks, which the desktop answers from its engine and the
//! web client from its engine worker.

pub mod backend;
pub mod model;
pub mod text;

pub use backend::{Backend, Features, Reply};
pub use model::{BackendEvent, DocumentItem, ItemId, SearchItem, Status, WorkspaceItem};
