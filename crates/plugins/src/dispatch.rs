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
    /// Performs a host function that uses the engine, which checks again
    /// what the plugin may use (`refmd_engine::plugin_host`): documents,
    /// folders, their metadata, search, attachments, plugin data, secrets,
    /// and opening documents and views.
    fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError>;

    /// Performs a host function of the client's interface: `view.update`,
    /// `workspace.tabs`, `commands.list`, `commands.run`, `settings.get`, and
    /// `settings.set`. `reads` is whether `documents:read` is granted, which
    /// decides the tabs the plugin sees.
    fn client(
        &mut self,
        _method: &str,
        _params: &Value,
        _reads: bool,
    ) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client has no interface for plugins",
        ))
    }

    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError>;

    fn ssh_exec(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client does not support Git SSH transport",
        ))
    }

    fn ssh_keygen(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "this client does not support SSH key generation",
        ))
    }

    fn notify(&mut self, plugin: &str, message: &Value) -> Result<Value, PluginError>;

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

/// Whether a request answers the user, in which a plugin opens documents and
/// views and runs the client's commands (docs/plugins.md, section 2.4).
pub fn answers_user(method: &str, params: &Value) -> bool {
    match method {
        "command.run" | "choice.chosen" | "view.event" | "decoration.activate" => true,
        "event" => matches!(
            params["event"].as_str(),
            Some("workspace.opened" | "folder.opened")
        ),
        _ => false,
    }
}

/// The checks of one plugin instance.
pub struct Dispatcher {
    plugin: String,
    grants: Grants,
    /// Documents given to the plugin in the current request, which it may
    /// read without `documents:read`.
    context: BTreeSet<String>,
    /// Whether the current request answers the user, in which the plugin may
    /// open things and run the client's commands.
    answers_user: bool,
    calls: u32,
    /// Optional embedded script source from the plugin's own `refmd-script`
    /// custom section.
    script: Option<String>,
}

impl Dispatcher {
    pub fn new(plugin: impl Into<String>, grants: Grants) -> Self {
        Self {
            plugin: plugin.into(),
            grants,
            context: BTreeSet::new(),
            answers_user: false,
            calls: 0,
            script: None,
        }
    }

    /// Attaches the plugin's own embedded `refmd-script` source so script-engine
    /// runtimes (e.g. TypeScript / JavaScript) can read it via `runtime.script`.
    pub fn with_script(mut self, script: Option<String>) -> Self {
        self.script = script;
        self
    }

    /// Starts a request of `method` with `params` that gives the plugin
    /// `documents`.
    pub fn begin(
        &mut self,
        method: &str,
        params: &Value,
        documents: impl IntoIterator<Item = String>,
    ) {
        self.context = documents.into_iter().collect();
        self.answers_user = answers_user(method, params);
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
        let reads = self.grants.allows(&Capability::ReadDocuments);
        let writes = self.grants.allows(&Capability::WriteDocuments);
        match method {
            "runtime.script" => Ok(json!({ "source": self.script })),
            "time.now" => services.time_now(),
            "time.offset" => services.time_offset(),
            // Without `documents:read`, the engine lists and queries the
            // documents of the plugin's own types in the workspace given.
            "documents.list" | "documents.query" => services.engine(method, &params),
            "folders.list" | "search" => {
                self.require(&Capability::ReadDocuments)?;
                if method == "search" {
                    text("query")?;
                }
                services.engine(method, &params)
            }
            // Given, read with `documents:read`, or of the plugin's own
            // types in the workspace given, which the engine checks.
            "document.get" | "attachments.list" => {
                text("document")?;
                services.engine(method, &params)
            }
            "attachment.get" => {
                text("attachment")?;
                services.engine(method, &params)
            }
            "document.create" => {
                text("workspace")?;
                text("title")?;
                services.engine(method, &params)
            }
            "document.edit" => {
                text("document")?;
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
                // Without `documents:write`, a document of the plugin's own
                // types or its preview's, given, which the engine checks.
                if !writes {
                    self.given_or_own()?;
                }
                services.engine(method, &params)
            }
            "document.rename" => {
                text("document")?;
                text("title")?;
                services.engine(method, &params)
            }
            "attachment.create" => {
                text("document")?;
                text("name")?;
                text("content")?;
                services.engine(method, &params)
            }
            // Its own documents in the workspace given, without the grant,
            // which the engine checks.
            "document.delete" => {
                text("document")?;
                services.engine(method, &params)
            }
            "document.move" => {
                self.require(&Capability::WriteDocuments)?;
                text("document")?;
                services.engine(method, &params)
            }
            "folder.create" | "folder.rename" | "folder.move" | "folder.delete" => {
                self.require(&Capability::WriteDocuments)?;
                if method == "folder.create" {
                    text("workspace")?;
                    text("title")?;
                } else {
                    text("folder")?;
                }
                services.engine(method, &params)
            }
            "workspace.open" => {
                if !self.answers_user {
                    return Err(PluginError::denied(
                        "a plugin opens documents and views only in answer to the user",
                    ));
                }
                services.engine(method, &params)
            }
            "data.get" | "data.set" => services.engine(method, &params),
            "network.fetch" => {
                let url = text("url")?;
                if !url.starts_with("https://") {
                    return Err(PluginError::invalid("not an HTTPS URL"));
                }
                let capability = Capability::network_for(&url)
                    .ok_or_else(|| PluginError::invalid("not an HTTPS URL"))?;
                self.require(&capability)?;
                services.fetch(&params)
            }
            "network.ssh_exec" => {
                let host = text("host")?;
                let port = params
                    .get("port")
                    .and_then(Value::as_u64)
                    .map(|p| u16::try_from(p).ok())
                    .unwrap_or(Some(22))
                    .ok_or_else(|| PluginError::invalid("invalid SSH port"))?;
                let service = text("service")?;
                if !matches!(service.as_str(), "git-upload-pack" | "git-receive-pack") {
                    return Err(PluginError::denied(
                        "only git-upload-pack and git-receive-pack are allowed over SSH",
                    ));
                }
                let capability = Capability::ssh_for(&host, port)
                    .ok_or_else(|| PluginError::invalid("invalid SSH host"))?;
                self.require(&capability)?;
                services.ssh_exec(&params)
            }
            "ssh.keygen" => {
                self.require(&Capability::Credentials)?;
                services.ssh_keygen(&params)
            }
            "credentials.get" | "credentials.set" => {
                self.require(&Capability::Credentials)?;
                text("name")?;
                services.engine(method, &params)
            }
            "notify" => {
                self.require(&Capability::Notifications)?;
                services.notify(&plugin, &params)
            }
            "commands.run" => {
                if !self.answers_user {
                    return Err(PluginError::denied(
                        "a plugin runs the client's commands only in answer to the user",
                    ));
                }
                text("command")?;
                services.client(method, &params, reads)
            }
            "view.update" => {
                text("instance")?;
                if !params.get("updates").is_some_and(Value::is_array) {
                    return Err(PluginError::invalid("updates is an array"));
                }
                services.client(method, &params, reads)
            }
            "workspace.tabs" | "commands.list" | "settings.get" | "settings.set" => {
                services.client(method, &params, reads)
            }
            other => Err(PluginError::new(
                "not_found",
                format!("unknown method {other}"),
            )),
        }
    }

    /// For a plugin without `documents:write`: the request gives it a
    /// document or a workspace, in which the engine lets it change its own
    /// documents or its preview's.
    fn given_or_own(&self) -> Result<(), PluginError> {
        if self.context.is_empty() {
            return Err(PluginError::denied("documents:write is not granted"));
        }
        Ok(())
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

    /// The calls that reached the client.
    #[derive(Default)]
    struct Calls(Vec<(String, Value)>);

    impl Services for Calls {
        fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError> {
            self.0.push((method.to_owned(), params.clone()));
            Ok(Value::Null)
        }
        fn client(&mut self, method: &str, params: &Value, _: bool) -> Result<Value, PluginError> {
            self.0.push((method.to_owned(), params.clone()));
            Ok(Value::Null)
        }
        fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
        fn notify(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
            Ok(Value::Null)
        }
    }

    fn call(
        dispatcher: &mut Dispatcher,
        services: &mut Calls,
        method: &str,
        params: Value,
    ) -> Value {
        let request = json!({ "method": method, "params": params });
        serde_json::from_slice(&dispatcher.handle(services, request.to_string().as_bytes()))
            .unwrap()
    }

    /// Without `documents:write`, an edit needs a request that gives the
    /// plugin something, in which the engine checks the document is its
    /// own or its preview's; folders and moves need the grant.
    #[test]
    fn changes_without_the_grant_need_something_given() {
        let mut services = Calls::default();
        let mut dispatcher = Dispatcher::new("org.example.journal", Grants::default());
        let edit = json!({ "document": "d", "start": 0, "end": 0, "insert": "x" });
        dispatcher.begin("task.run", &Value::Null, Vec::new());
        assert_eq!(
            call(
                &mut dispatcher,
                &mut services,
                "document.edit",
                edit.clone()
            )["error"]["code"],
            "denied"
        );
        dispatcher.begin("view.event", &Value::Null, ["d".to_owned()]);
        assert_eq!(
            call(
                &mut dispatcher,
                &mut services,
                "document.edit",
                edit.clone()
            )["result"],
            Value::Null
        );
        for (method, params) in [
            ("document.move", json!({ "document": "d", "parent": null })),
            ("folder.create", json!({ "workspace": "w", "title": "t" })),
            ("folder.delete", json!({ "folder": "f" })),
            ("folders.list", json!({})),
            ("search", json!({ "query": "q" })),
        ] {
            assert_eq!(
                call(&mut dispatcher, &mut services, method, params)["error"]["code"],
                "denied",
                "{method}"
            );
        }
        assert_eq!(services.0.len(), 1);
        let granted = Grants([Capability::WriteDocuments, Capability::ReadDocuments].into());
        let mut dispatcher = Dispatcher::new("org.example.journal", granted);
        dispatcher.begin("task.run", &Value::Null, Vec::new());
        call(&mut dispatcher, &mut services, "document.edit", edit);
        call(
            &mut dispatcher,
            &mut services,
            "search",
            json!({ "query": "q" }),
        );
        assert_eq!(services.0.len(), 3);
    }

    /// A plugin opens documents and views, and runs the client's commands,
    /// only in answer to the user: in a command, a choice, an event of a
    /// view, a decoration activated, or when the user opens a workspace or
    /// a folder; not in a background task, a render, or another event.
    #[test]
    fn plugins_open_things_only_in_answer_to_the_user() {
        let mut dispatcher = Dispatcher::new("org.example.board", Grants::default());
        let mut services = Calls::default();
        for (method, params) in [
            ("task.run", Value::Null),
            ("render", Value::Null),
            ("view.open", Value::Null),
            ("event", json!({ "event": "document.saved" })),
        ] {
            dispatcher.begin(method, &params, Vec::new());
            for (call_method, call_params) in [
                ("workspace.open", json!({ "view": "board" })),
                ("commands.run", json!({ "command": "new_tab" })),
            ] {
                assert_eq!(
                    call(&mut dispatcher, &mut services, call_method, call_params)["error"]["code"],
                    "denied",
                    "{method} {call_method}"
                );
            }
        }
        for (method, params) in [
            ("command.run", Value::Null),
            ("choice.chosen", Value::Null),
            ("view.event", Value::Null),
            ("decoration.activate", Value::Null),
            ("event", json!({ "event": "workspace.opened" })),
            ("event", json!({ "event": "folder.opened" })),
        ] {
            dispatcher.begin(method, &params, Vec::new());
            assert_eq!(
                call(
                    &mut dispatcher,
                    &mut services,
                    "workspace.open",
                    json!({ "view": "board" })
                )["result"],
                Value::Null,
                "{method}"
            );
        }
    }

    /// View updates are an array, sent to the client's interface.
    #[test]
    fn view_updates_go_to_the_interface() {
        let mut dispatcher = Dispatcher::new("org.example.board", Grants::default());
        let mut services = Calls::default();
        dispatcher.begin("task.run", &Value::Null, Vec::new());
        assert_eq!(
            call(
                &mut dispatcher,
                &mut services,
                "view.update",
                json!({ "instance": "1", "updates": {} })
            )["error"]["code"],
            "invalid"
        );
        call(
            &mut dispatcher,
            &mut services,
            "view.update",
            json!({ "instance": "1", "updates": [] }),
        );
        call(&mut dispatcher, &mut services, "workspace.tabs", json!({}));
        let methods: Vec<&str> = services
            .0
            .iter()
            .map(|(method, _)| method.as_str())
            .collect();
        assert_eq!(methods, ["view.update", "workspace.tabs"]);
    }

    /// The local offset is a whole number of minutes within a day.
    #[test]
    fn the_local_offset_is_in_minutes() {
        let mut dispatcher = Dispatcher::new("org.example.journal", Grants::default());
        let answer = call(
            &mut dispatcher,
            &mut Calls::default(),
            "time.offset",
            Value::Null,
        );
        let minutes = answer["result"].as_i64().unwrap();
        assert!((-24 * 60..=24 * 60).contains(&minutes));
    }
}
