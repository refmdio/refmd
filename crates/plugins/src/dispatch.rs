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
    fn documents_list(&mut self, workspace: Option<&str>) -> Result<Value, PluginError>;
    fn document_get(&mut self, document: &str) -> Result<Value, PluginError>;
    fn document_create(&mut self, request: &Value) -> Result<Value, PluginError>;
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
    /// Stores a secret, or deletes it when `value` is `None`.
    fn credential_set(
        &mut self,
        plugin: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<Value, PluginError>;
    fn notify(&mut self, plugin: &str, message: &Value) -> Result<Value, PluginError>;

    /// The folders of a workspace, or of every workspace the plugin may read.
    /// Clients that do not provide folders keep this default.
    fn folders_list(&mut self, _workspace: Option<&str>) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client does not list folders",
        ))
    }

    /// Creates a folder and returns `{"folder"}`.
    fn folder_create(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client does not create folders",
        ))
    }

    /// The current time in milliseconds since the Unix epoch. The default
    /// reads the system clock on native targets; the web client, which has no
    /// such clock in Rust, provides its own.
    fn time_now(&mut self) -> Result<Value, PluginError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| PluginError::failed("the clock is before 1970"))?;
            Ok(Value::from(now.as_millis() as u64))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(PluginError::new("not_found", "this client has no clock"))
        }
    }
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

    /// Whether the current request has made more host calls than it may,
    /// after which a client ends the instance rather than let it go on.
    pub fn exhausted(&self) -> bool {
        self.calls > MAX_CALLS_PER_REQUEST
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
            "documents.list" => {
                self.require(&Capability::ReadDocuments)?;
                services.documents_list(params.get("workspace").and_then(Value::as_str))
            }
            "folders.list" => {
                self.require(&Capability::ReadDocuments)?;
                services.folders_list(params.get("workspace").and_then(Value::as_str))
            }
            "folder.create" => {
                self.require(&Capability::WriteDocuments)?;
                text("workspace")?;
                text("title")?;
                services.folder_create(&params)
            }
            "time.now" => services.time_now(),
            "document.create" => {
                self.require(&Capability::WriteDocuments)?;
                text("workspace")?;
                text("title")?;
                services.document_create(&params)
            }
            "document.get" => {
                let document = text("document")?;
                if !self.context.contains(&document) {
                    self.require(&Capability::ReadDocuments)?;
                }
                services.document_get(&document)
            }
            "document.edit" => {
                self.require(&Capability::WriteDocuments)?;
                let whole = params.get("text").is_some_and(Value::is_string);
                let range = ["start", "end"]
                    .iter()
                    .all(|key| params.get(*key).is_some_and(Value::is_u64))
                    && params.get("insert").is_some_and(Value::is_string);
                if !(whole || range) {
                    return Err(PluginError::invalid(
                        "an edit needs text, or start, end, and insert",
                    ));
                }
                services.document_edit(&text("document")?, &params)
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
                let value = params.get("value").and_then(Value::as_str);
                services.credential_set(&plugin, &text("name")?, value)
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
