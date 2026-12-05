//! The user interface shared by the desktop and web clients: what it shows
//! and the backend it asks, which the desktop answers from its engine and the
//! web client from its engine worker.

pub mod audit;
pub mod backend;
pub mod blocks;
pub mod commands;
pub mod doclinks;
pub mod editor;
pub mod forks;
pub mod layout;
pub mod links;
pub mod manage;
pub mod model;
pub mod panels;
pub mod plugins;
pub mod preview;
pub mod presence;
pub mod rendered;
pub mod shortcuts;
pub mod tabs;
pub mod tags;
pub mod text;
pub mod transfer;
pub mod workbench;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod editing_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

pub use backend::{Backend, Features, Reply, settle, settle_in};
pub use model::{
    BackendEvent, DocumentItem, ItemId, PresenceUpdate, SearchItem, Status, WorkspaceItem,
};
