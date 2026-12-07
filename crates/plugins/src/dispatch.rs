//! Host functions: every request a plugin makes is checked against its grants
//! here before the client's services perform it (docs/plugins.md, sections 2
//! and 3).

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::PluginError;
use crate::capability::{Capability, Grants};

/// The most host calls during one request (docs/plugins.md, section 7).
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

    /// Lists the documents of the plugin's own types in the workspaces given
    /// in the request, for a plugin without `documents:read`.
    fn documents_list_own(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client does not list a plugin's own documents",
        ))
    }

    /// Creates a document of one of the plugin's own types in a workspace
    /// given in the request, for a plugin without `documents:write`.
    fn document_create_own(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client does not create a plugin's own documents",
        ))
    }

    /// Opens a document or one of the plugin's views, which the client
    /// shows once the request is answered.
    fn workspace_open(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new("not_found", "this client opens nothing"))
    }

    /// Edits a document of one of the plugin's own types given in the
    /// request, for a plugin without `documents:write`; the client refuses
    /// any other document.
    fn document_edit_own(&mut self, _document: &str, _edit: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client does not edit a plugin's own documents",
        ))
    }

    /// The local time's offset from UTC now, in minutes east of UTC. The
    /// default reads the system's time zone on native targets; the web
    /// client provides its own.
    fn time_offset(&mut self) -> Result<Value, PluginError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let offset = jiff::ZonedDateTime::now().offset().seconds() / 60;
            Ok(Value::from(offset))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(PluginError::new(
                "not_found",
                "this client has no time zone",
            ))
        }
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
    /// Whether the current request answers the user, as a command or an
    /// event of a view does, in which the plugin may open things.
    answers_user: bool,
    calls: u32,
}

impl Dispatcher {
    pub fn new(plugin: impl Into<String>, grants: Grants) -> Self {
        Self {
            plugin: plugin.into(),
            grants,
            context: BTreeSet::new(),
            answers_user: false,
            calls: 0,
        }
    }

    /// Starts a request of `method` that gives the plugin `documents`.
    pub fn begin(&mut self, method: &str, documents: impl IntoIterator<Item = String>) {
        self.context = documents.into_iter().collect();
        self.answers_user = matches!(method, "command.run" | "view.event");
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
            // Without `documents:read`, the documents of the plugin's own
            // types in a workspace given in the request.
            "documents.list" if !self.grants.allows(&Capability::ReadDocuments) => {
                services.documents_list_own(&params)
            }
            "documents.list" => {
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
            "time.offset" => services.time_offset(),
            "document.create" => {
                text("workspace")?;
                text("title")?;
                // Without `documents:write`, a document of one of the
                // plugin's own types in a workspace given in the request.
                if self.grants.allows(&Capability::WriteDocuments) {
                    services.document_create(&params)
                } else {
                    services.document_create_own(&params)
                }
            }
            "workspace.open" => {
                if !self.answers_user {
                    return Err(PluginError::denied(
                        "a plugin opens documents and views only in answer to the user",
                    ));
                }
                services.workspace_open(&params)
            }
            "document.get" => {
                let document = text("document")?;
                if !self.context.contains(&document) {
                    self.require(&Capability::ReadDocuments)?;
                }
                services.document_get(&document)
            }
            "document.edit" => {
                let document = text("document")?;
                // Without `documents:write`, only a document of the
                // plugin's own type given in the request, which the client
                // checks (section 6.11).
                let own = !self.grants.allows(&Capability::WriteDocuments);
                if own && !self.context.contains(&document) {
                    self.require(&Capability::WriteDocuments)?;
                }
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
                if own {
                    services.document_edit_own(&document, &params)
                } else {
                    services.document_edit(&document, &params)
                }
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

#[cfg(test)]
mod tests {
    use super::{Dispatcher, Services};
    use crate::PluginError;
    use crate::capability::{Capability, Grants};
    use serde_json::{Value, json};

    /// Which kind of edit reached the client.
    #[derive(Default)]
    struct Edits(Vec<(&'static str, String)>);

    impl Services for Edits {
        fn documents_list(&mut self, _: Option<&str>) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn document_get(&mut self, _: &str) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn document_create(&mut self, _: &Value) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn document_edit(&mut self, document: &str, _: &Value) -> Result<Value, PluginError> {
            self.0.push(("edit", document.to_owned()));
            Ok(Value::Null)
        }
        fn document_edit_own(&mut self, document: &str, _: &Value) -> Result<Value, PluginError> {
            self.0.push(("own", document.to_owned()));
            Ok(Value::Null)
        }
        fn data_get(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn data_set(&mut self, _: &str, _: &Value, _: &Value) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn credential_get(&mut self, _: &str, _: &str) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn credential_set(
            &mut self,
            _: &str,
            _: &str,
            _: Option<&str>,
        ) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn notify(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
    }

    fn edit(dispatcher: &mut Dispatcher, services: &mut Edits, document: &str) -> Value {
        let request = json!({
            "method": "document.edit",
            "params": { "document": document, "start": 0, "end": 0, "insert": "x" },
        });
        serde_json::from_slice(&dispatcher.handle(services, request.to_string().as_bytes()))
            .unwrap()
    }

    /// Without `documents:write`, an edit of a document given in the request
    /// goes to the client as an edit of the plugin's own document, which the
    /// client checks; of any other document, it is refused. With the grant,
    /// it is an ordinary edit.
    #[test]
    fn edits_without_the_grant_are_of_documents_given() {
        let mut services = Edits::default();
        let mut dispatcher = Dispatcher::new("org.example.journal", Grants::default());
        dispatcher.begin("view.event", ["given".to_owned()]);
        assert_eq!(
            edit(&mut dispatcher, &mut services, "given")["result"],
            Value::Null
        );
        assert_eq!(
            edit(&mut dispatcher, &mut services, "other")["error"]["code"],
            "denied"
        );
        let granted = Grants([Capability::WriteDocuments].into());
        let mut dispatcher = Dispatcher::new("org.example.journal", granted);
        dispatcher.begin("view.event", ["given".to_owned()]);
        edit(&mut dispatcher, &mut services, "given");
        edit(&mut dispatcher, &mut services, "other");
        assert_eq!(
            services.0,
            [
                ("own", "given".to_owned()),
                ("edit", "given".to_owned()),
                ("edit", "other".to_owned())
            ]
        );
    }

    /// A plugin opens documents and views only in answer to the user: in a
    /// command or an event of a view, not in a background task or a render.
    #[test]
    fn plugins_open_things_only_in_answer_to_the_user() {
        let mut dispatcher = Dispatcher::new("org.example.board", Grants::default());
        let request = json!({ "method": "workspace.open", "params": { "view": "board" } });
        let answer = |dispatcher: &mut Dispatcher| -> Value {
            serde_json::from_slice(
                &dispatcher.handle(&mut Edits::default(), request.to_string().as_bytes()),
            )
            .unwrap()
        };
        for method in ["task.run", "render", "view.open"] {
            dispatcher.begin(method, Vec::new());
            assert_eq!(
                answer(&mut dispatcher)["error"]["code"],
                "denied",
                "{method}"
            );
        }
        for method in ["command.run", "view.event"] {
            dispatcher.begin(method, Vec::new());
            // Past the dispatcher, to the client, which this one lacks.
            assert_eq!(
                answer(&mut dispatcher)["error"]["code"],
                "not_found",
                "{method}"
            );
        }
    }

    /// The local offset is a whole number of minutes within a day.
    #[test]
    fn the_local_offset_is_in_minutes() {
        let mut dispatcher = Dispatcher::new("org.example.journal", Grants::default());
        let request = json!({ "method": "time.offset" });
        let answer: Value = serde_json::from_slice(
            &dispatcher.handle(&mut Edits::default(), request.to_string().as_bytes()),
        )
        .unwrap();
        let minutes = answer["result"].as_i64().unwrap();
        assert!((-24 * 60..=24 * 60).contains(&minutes));
    }
}
