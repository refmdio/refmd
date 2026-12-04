//! Host functions: every request a plugin makes is checked against its grants
//! here before the client's services perform it (docs/plugins.md, sections 2
//! and 3).

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::PluginError;
use crate::capability::{Capability, Grants};

/// The most host calls during one request (docs/plugins.md, section 6).
pub const MAX_CALLS_PER_REQUEST: u32 = 10_000;

/// What the client does for plugins, after the dispatcher has checked the
/// grants.
pub trait Services {
    fn document_get(&mut self, document: &str) -> Result<Value, PluginError>;
    fn document_edit(&mut self, document: &str, edit: &Value) -> Result<Value, PluginError>;
    fn data_get(&mut self, plugin: &str, place: &Value) -> Result<Value, PluginError>;
    fn data_set(
        &mut self,
        plugin: &str,
        place: &Value,
        value: &Value,
    ) -> Result<Value, PluginError>;
    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError>;
    fn credential_get(&mut self, plugin: &str, name: &str) -> Result<Value, PluginError>;
    fn credential_set(
        &mut self,
        plugin: &str,
        name: &str,
        value: &str,
    ) -> Result<Value, PluginError>;
    fn notify(&mut self, plugin: &str, message: &Value) -> Result<Value, PluginError>;
}

/// The checks of one plugin instance.
pub struct Dispatcher {
    plugin: String,
    grants: Grants,
    /// Documents given to the plugin in the current request, which it may
    /// read without `documents:read`.
    context: BTreeSet<String>,
    calls: u32,
}

impl Dispatcher {
    pub fn new(plugin: impl Into<String>, grants: Grants) -> Self {
        Self {
            plugin: plugin.into(),
            grants,
            context: BTreeSet::new(),
            calls: 0,
        }
    }

    /// Starts a request that gives the plugin `documents`.
    pub fn begin(&mut self, documents: impl IntoIterator<Item = String>) {
        self.context = documents.into_iter().collect();
        self.calls = 0;
    }

    /// Handles an encoded request from the plugin and returns the encoded
    /// response.
    pub fn handle(&mut self, services: &mut dyn Services, request: &[u8]) -> Vec<u8> {
        let response = match self.dispatch(services, request) {
            Ok(result) => json!({ "result": result }),
            Err(error) => json!({ "error": { "code": error.code, "message": error.message } }),
        };
        serde_json::to_vec(&response).expect("JSON")
    }

    fn dispatch(
        &mut self,
        services: &mut dyn Services,
        request: &[u8],
    ) -> Result<Value, PluginError> {
        self.calls += 1;
        if self.calls > MAX_CALLS_PER_REQUEST {
            return Err(PluginError::limit("too many host calls"));
        }
        let request: Value = serde_json::from_slice(request)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid("no method"))?;
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let text = |name: &str| -> Result<String, PluginError> {
            params
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| PluginError::invalid(format!("no {name}")))
        };
        let plugin = self.plugin.clone();
        match method {
            "document.get" => {
                let document = text("document")?;
                if !self.context.contains(&document) {
                    self.require(&Capability::ReadDocuments)?;
                }
                services.document_get(&document)
            }
            "document.edit" => {
                self.require(&Capability::WriteDocuments)?;
                services.document_edit(
                    &text("document")?,
                    params.get("edit").unwrap_or(&Value::Null),
                )
            }
            "data.get" => services.data_get(&plugin, params.get("place").unwrap_or(&Value::Null)),
            "data.set" => services.data_set(
                &plugin,
                params.get("place").unwrap_or(&Value::Null),
                params.get("value").unwrap_or(&Value::Null),
            ),
            "network.fetch" => {
                let url = text("url")?;
                let capability = Capability::network_for(&url)
                    .ok_or_else(|| PluginError::invalid("not an HTTPS URL"))?;
                self.require(&capability)?;
                services.fetch(&params)
            }
            "credentials.get" => {
                self.require(&Capability::Credentials)?;
                services.credential_get(&plugin, &text("name")?)
            }
            "credentials.set" => {
                self.require(&Capability::Credentials)?;
                services.credential_set(&plugin, &text("name")?, &text("value")?)
            }
            "notify" => {
                self.require(&Capability::Notifications)?;
                services.notify(&plugin, &params)
            }
            other => Err(PluginError::new(
                "not_found",
                format!("unknown method {other}"),
            )),
        }
    }

    fn require(&self, capability: &Capability) -> Result<(), PluginError> {
        if self.grants.allows(capability) {
            Ok(())
        } else {
            Err(PluginError::denied(format!(
                "{} is not granted",
                String::from(capability.clone())
            )))
        }
    }
}
