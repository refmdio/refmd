//! Workspace-scoped domain logic: membership, share links, guests, audit logs,
//! presence, secrets, settings, publications, and plugins.

pub(crate) mod audit;
pub mod guest;
pub(crate) mod links;
pub mod members;
pub mod plugin_host;
pub mod plugins;
pub mod presence;
pub mod publication;
pub(crate) mod secrets;
pub(crate) mod settings;
