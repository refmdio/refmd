//! The plugin host (`docs/plugins.md`): manifests, capabilities, the dispatch
//! of host functions, sanitizing of rendered SVG, the preparation of modules
//! for the browser, and, on native targets, the Wasmtime runtime.
//!
//! Capabilities are checked here, once, independently of the WebAssembly
//! engine that runs a plugin.

pub mod browser;
pub mod capability;
pub mod dispatch;
#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzz;
pub mod manifest;
#[cfg(all(not(target_arch = "wasm32"), feature = "native-runtime"))]
pub mod native;
pub mod pack;
pub mod sanitize;
pub mod stream;
pub mod wasi;
#[cfg(all(target_arch = "wasm32", feature = "plugin-worker"))]
pub mod worker;

/// JSON Schema for RefMD plugin manifests (`manifest.json`).
pub const MANIFEST_SCHEMA: &str =
    include_str!("../../../priv/static/schemas/plugin-manifest-v1.json");

/// A failure reported to a plugin or to the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginError {
    /// `denied`, `invalid`, `not_found`, `limit`, or `failed`.
    pub code: &'static str,
    pub message: String,
}

impl PluginError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn denied(message: impl Into<String>) -> Self {
        Self::new("denied", message)
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid", message)
    }

    pub fn limit(message: impl Into<String>) -> Self {
        Self::new("limit", message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }
}

impl core::fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PluginError {}
