//! Host functions: every request a plugin makes is checked against its grants
//! here before the client's services perform it (docs/plugins.md, sections 2
//! and 3).

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::PluginError;
use crate::capability::{Capability, Grants};

/// The most host calls during one request (docs/plugins.md, section 7).
pub const MAX_CALLS_PER_REQUEST: u32 = 10_000;

/// The most notifications a plugin may show during one request.
pub const MAX_NOTIFICATIONS_PER_REQUEST: u32 = 5;

/// The most updates a single `view.update` call may carry.
pub const MAX_VIEW_UPDATES_PER_CALL: usize = 256;

/// Maximum serialized payload size for view, render, editor, tree, and
/// general RPC messages across the WASM boundary (8 MiB).
pub const MAX_VIEW_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum serialized payload size for bulk binary/base64 RPC messages such as
/// attachments, exports, imports, and network fetch (96 MiB).
pub const MAX_BULK_MESSAGE_BYTES: usize = 96 * 1024 * 1024;

/// Maximum cumulative bytes read across all `refmd::call` invocations during a
/// single plugin request (128 MiB), preventing CPU/RAM amplification loops.
pub const MAX_HOST_CALL_BYTES_PER_REQUEST: usize = 128 * 1024 * 1024;

/// Maximum UTF-8 byte length of a comment body created by `comments.create` (16 KiB).
pub const MAX_COMMENT_TEXT_BYTES: usize = 16 * 1024;

/// Maximum serialized JSON byte size of a `view.presence` state payload (4 KiB).
pub const MAX_VIEW_PRESENCE_BYTES: usize = 4 * 1024;

/// Maximum serialized response bytes the host will read from `refmd_handle`
/// for `method`.
pub fn max_response_bytes(method: &str) -> usize {
    match method {
        "process.export" | "process.import" => MAX_BULK_MESSAGE_BYTES,
        _ => MAX_VIEW_MESSAGE_BYTES,
    }
}

/// Maximum serialized request bytes a plugin may pass to `refmd::call` for
/// `method`.
pub fn max_host_call_bytes(method: &str) -> usize {
    match method {
        "attachment.create" | "network.fetch" | "network.stream" | "document.edit"
        | "document.create" | "data.set" | "data.patch" => MAX_BULK_MESSAGE_BYTES,
        _ => MAX_VIEW_MESSAGE_BYTES,
    }
}

/// Cheap pre-read check for oversized (`> MAX_VIEW_MESSAGE_BYTES`) host calls:
/// inspects only a tiny prefix/suffix slice of the JSON payload for a bulk
/// `"method"` before copying or JSON-parsing up to 96 MiB from WASM memory.
pub fn host_call_slice_allows_bulk(slice: &[u8]) -> bool {
    let text = String::from_utf8_lossy(slice);
    let mut rest: &str = &text;
    while let Some(pos) = rest.find("\"method\"") {
        rest = &rest[pos + "\"method\"".len()..];
        let trimmed = rest.trim_start();
        let Some(after_colon) = trimmed.strip_prefix(':') else {
            continue;
        };
        let after_colon = after_colon.trim_start();
        let Some(after_quote) = after_colon.strip_prefix('"') else {
            continue;
        };
        let Some(end_quote) = after_quote.find('"') else {
            continue;
        };
        let method = &after_quote[..end_quote];
        if max_host_call_bytes(method) == MAX_BULK_MESSAGE_BYTES {
            return true;
        }
    }
    false
}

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

    /// Starts a host-managed streaming HTTP request (`network.stream`),
    /// returning `{"stream": "<id>"}` without blocking the plugin instance.
    fn stream_start(&mut self, _request: &Value) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "streaming network requests are not supported by this host",
        ))
    }

    /// Cancels an active `network.stream` by identifier (`network.cancel`).
    fn stream_cancel(&mut self, _stream: &str) -> Result<Value, PluginError> {
        Err(PluginError::new(
            "not_found",
            "streaming network requests are not supported by this host",
        ))
    }

    /// Updates the remaining wall-clock budget for the current plugin request
    /// so blocking host I/O (such as desktop `network.fetch`) clamps its socket
    /// timeout to the request's remaining deadline.
    fn set_wall_deadline(&mut self, _remaining: std::time::Duration) {}

    fn notify(&mut self, plugin: &str, message: &Value) -> Result<Value, PluginError>;

    /// The local time's offset from UTC now, in minutes east of UTC. The
    /// default reads the system's time zone on native targets; the web
    /// client provides its own.
    fn time_offset(&mut self) -> Result<Value, PluginError> {
        #[cfg(all(not(target_arch = "wasm32"), feature = "native-runtime"))]
        {
            let offset = jiff::ZonedDateTime::now().offset().seconds() / 60;
            Ok(Value::from(offset))
        }
        #[cfg(not(all(not(target_arch = "wasm32"), feature = "native-runtime")))]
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
    notifications: u32,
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
            notifications: 0,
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
        self.notifications = 0;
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
        let request_bytes_len = request.len();
        let request: Value = serde_json::from_slice(request)
            .map_err(|error| PluginError::invalid(error.to_string()))?;
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid("no method"))?;
        if request_bytes_len > max_host_call_bytes(method) {
            return Err(PluginError::limit(format!(
                "host call {method} exceeds size limit"
            )));
        }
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
            "links.outgoing" | "links.backlinks" | "history.list" | "comments.list" => {
                self.require(&Capability::ReadDocuments)?;
                text("document")?;
                services.engine(method, &params)
            }
            "history.get" => {
                self.require(&Capability::ReadDocuments)?;
                text("document")?;
                text("version")?;
                services.engine(method, &params)
            }
            "comments.create" => {
                self.require(&Capability::WriteComments)?;
                text("document")?;
                let comment_text = text("text")?;
                if comment_text.trim().is_empty() {
                    return Err(PluginError::invalid("comment text must not be empty"));
                }
                if comment_text.len() > MAX_COMMENT_TEXT_BYTES {
                    return Err(PluginError::limit("comment text exceeds 16 KiB"));
                }
                let has_thread = match params.get("thread") {
                    None | Some(Value::Null) => false,
                    Some(Value::String(s)) if !s.trim().is_empty() => true,
                    _ => {
                        return Err(PluginError::invalid(
                            "thread must be a non-empty string when provided",
                        ));
                    }
                };
                match params.get("range") {
                    None | Some(Value::Null) => {}
                    Some(Value::Object(obj)) => {
                        if has_thread {
                            return Err(PluginError::invalid(
                                "replies to an existing thread cannot specify a text range",
                            ));
                        }
                        let (Some(start), Some(end)) = (
                            obj.get("start").and_then(Value::as_u64),
                            obj.get("end").and_then(Value::as_u64),
                        ) else {
                            return Err(PluginError::invalid(
                                "range requires non-negative integer \"start\" and \"end\" byte offsets",
                            ));
                        };
                        if start >= end {
                            return Err(PluginError::invalid(
                                "range \"start\" must be strictly less than \"end\"",
                            ));
                        }
                    }
                    _ => {
                        return Err(PluginError::invalid(
                            "range must be an object {\"start\", \"end\"} or null",
                        ));
                    }
                }
                services.engine(method, &params)
            }
            "comments.resolve" => {
                self.require(&Capability::WriteComments)?;
                text("document")?;
                text("thread")?;
                if params.get("resolved").and_then(Value::as_bool).is_none() {
                    return Err(PluginError::invalid("resolved boolean is required"));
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
            "attachment.delete" => {
                text("attachment")?;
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
            "data.patch" => {
                if !params.get("place").is_some_and(Value::is_object) {
                    return Err(PluginError::invalid(
                        "data.patch requires a \"place\" object",
                    ));
                }
                let Some(ops) = params.get("ops").and_then(Value::as_array) else {
                    return Err(PluginError::invalid("data.patch requires an \"ops\" array"));
                };
                if ops.len() > 1_000 {
                    return Err(PluginError::limit(
                        "data.patch accepts at most 1000 operations per call",
                    ));
                }
                services.engine(method, &params)
            }
            "network.fetch" => {
                let url = text("url")?;
                let capability = Capability::network_for(&url).ok_or_else(|| {
                    PluginError::invalid("not an HTTPS or explicit-port loopback HTTP URL")
                })?;
                self.require(&capability)?;
                services.fetch(&params)
            }
            "network.stream" => {
                let url = text("url")?;
                let capability = Capability::network_for(&url).ok_or_else(|| {
                    PluginError::invalid("not an HTTPS or explicit-port loopback HTTP URL")
                })?;
                self.require(&capability)?;
                crate::stream::RequestedStreamFormat::parse(params.get("format"))
                    .map_err(PluginError::invalid)?;
                if let Some(inst) = params.get("instance")
                    && !inst.is_null()
                    && inst.as_str().is_none_or(str::is_empty)
                {
                    return Err(PluginError::invalid(
                        "instance must be a non-empty string when provided",
                    ));
                }
                services.stream_start(&params)
            }
            "network.cancel" => {
                let stream = text("stream")?;
                services.stream_cancel(&stream)
            }
            "credentials.get" | "credentials.set" => {
                self.require(&Capability::Credentials)?;
                text("name")?;
                services.engine(method, &params)
            }
            "notify" => {
                self.require(&Capability::Notifications)?;
                if self.notifications >= MAX_NOTIFICATIONS_PER_REQUEST {
                    return Err(PluginError::limit("too many notifications in one request"));
                }
                self.notifications += 1;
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
                let Some(updates) = params.get("updates").and_then(Value::as_array) else {
                    return Err(PluginError::invalid("updates is an array"));
                };
                if updates.len() > MAX_VIEW_UPDATES_PER_CALL {
                    return Err(PluginError::limit("too many view updates in one call"));
                }
                services.client(method, &params, reads)
            }
            "view.timer" => {
                text("instance")?;
                let id = text("id")?;
                if id.is_empty() || id.len() > 64 || id.chars().any(char::is_control) {
                    return Err(PluginError::invalid(
                        "timer id must be 1..=64 non-control characters",
                    ));
                }
                match params.get("delay_ms") {
                    Some(Value::Null) => {}
                    Some(val) if val.as_u64().is_some() => {
                        let ms = val.as_u64().unwrap();
                        let repeat = params
                            .get("repeat")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let min_ms = if repeat { 50 } else { 16 };
                        if !(min_ms..=3_600_000).contains(&ms) {
                            return Err(PluginError::invalid(format!(
                                "delay_ms must be between {min_ms} and 3600000"
                            )));
                        }
                    }
                    _ => {
                        return Err(PluginError::invalid("delay_ms must be an integer or null"));
                    }
                }
                services.client(method, &params, reads)
            }
            "view.presence" => {
                text("instance")?;
                let Some(state) = params.get("state") else {
                    return Err(PluginError::invalid(
                        "state is required (JSON value or null)",
                    ));
                };
                if !state.is_null() {
                    let encoded_len = serde_json::to_vec(state).map_or(usize::MAX, |b| b.len());
                    if encoded_len > MAX_VIEW_PRESENCE_BYTES {
                        return Err(PluginError::limit("view.presence state exceeds 4096 bytes"));
                    }
                }
                services.client(method, &params, reads)
            }
            "workspace.tabs" | "commands.list" | "settings.get" | "settings.set"
            | "progress.set" => services.client(method, &params, reads),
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

    #[test]
    fn notify_is_rate_limited_per_request_and_reset_on_begin() {
        let mut grants = Grants::default();
        grants.0.insert(Capability::Notifications);
        let mut dispatcher = Dispatcher::new("org.example.spam", grants);
        let mut services = Calls::default();
        dispatcher.begin("command.run", &Value::Null, Vec::new());
        for i in 0..super::MAX_NOTIFICATIONS_PER_REQUEST {
            let answer = call(
                &mut dispatcher,
                &mut services,
                "notify",
                json!({ "message": format!("msg {i}") }),
            );
            assert_eq!(answer["result"], Value::Null, "call {i}");
        }
        let blocked = call(
            &mut dispatcher,
            &mut services,
            "notify",
            json!({ "message": "too many" }),
        );
        assert_eq!(blocked["error"]["code"], "limit");
        // A fresh request resets the per-request notification budget.
        dispatcher.begin("command.run", &Value::Null, Vec::new());
        let ok_again = call(
            &mut dispatcher,
            &mut services,
            "notify",
            json!({ "message": "fresh" }),
        );
        assert_eq!(ok_again["result"], Value::Null);
    }

    #[test]
    fn view_update_rejects_excessive_batch_size_and_size_limits_distinguish_bulk() {
        let mut dispatcher = Dispatcher::new("org.example.board", Grants::default());
        let mut services = Calls::default();
        dispatcher.begin("view.event", &Value::Null, Vec::new());
        let huge: Vec<Value> = (0..=super::MAX_VIEW_UPDATES_PER_CALL)
            .map(|i| json!({ "action": "remove", "target": format!("n{i}") }))
            .collect();
        let answer = call(
            &mut dispatcher,
            &mut services,
            "view.update",
            json!({ "instance": "1", "updates": huge }),
        );
        assert_eq!(answer["error"]["code"], "limit");
        assert_eq!(
            super::max_response_bytes("view.event"),
            super::MAX_VIEW_MESSAGE_BYTES
        );
        assert_eq!(
            super::max_response_bytes("process.export"),
            super::MAX_BULK_MESSAGE_BYTES
        );
        assert_eq!(
            super::max_host_call_bytes("view.update"),
            super::MAX_VIEW_MESSAGE_BYTES
        );
        assert_eq!(
            super::max_host_call_bytes("attachment.create"),
            super::MAX_BULK_MESSAGE_BYTES
        );
        assert!(!super::host_call_slice_allows_bulk(
            br#"{"method":"time.now","params":{}}"#
        ));
        assert!(super::host_call_slice_allows_bulk(
            br#"{"method":"attachment.create","params":{"content":"..."}}"#
        ));
    }

    #[test]
    fn network_fetch_enforces_exact_loopback_port_grants_and_rejects_remote_http() {
        let grants = Grants(
            [
                Capability::Network("http://127.0.0.1:11434".into()),
                Capability::Network("http://[::1]:11434".into()),
            ]
            .into(),
        );
        let mut dispatcher = Dispatcher::new("org.example.ollama", grants);
        let mut services = Calls::default();
        dispatcher.begin("command.run", &Value::Null, Vec::new());

        // Exact granted loopback host + port succeeds.
        let ok = call(
            &mut dispatcher,
            &mut services,
            "network.fetch",
            json!({ "url": "http://127.0.0.1:11434/api/tags" }),
        );
        assert!(ok.get("result").is_some(), "{ok}");
        let ok_v6 = call(
            &mut dispatcher,
            &mut services,
            "network.fetch",
            json!({ "url": "http://[::1]:11434/api/tags" }),
        );
        assert!(ok_v6.get("result").is_some(), "{ok_v6}");

        // Different port or ungranted loopback hostname (`localhost`) is denied.
        let wrong_port = call(
            &mut dispatcher,
            &mut services,
            "network.fetch",
            json!({ "url": "http://127.0.0.1:11435/api/tags" }),
        );
        assert_eq!(wrong_port["error"]["code"], "denied");
        let ungranted_alias = call(
            &mut dispatcher,
            &mut services,
            "network.fetch",
            json!({ "url": "http://localhost:11434/api/tags" }),
        );
        assert_eq!(ungranted_alias["error"]["code"], "denied");

        // Implicit port on loopback HTTP or remote plain HTTP is invalid.
        for bad_url in [
            "http://127.0.0.1/api/tags",
            "http://localhost/api/tags",
            "http://example.com:11434/api/tags",
        ] {
            let err = call(
                &mut dispatcher,
                &mut services,
                "network.fetch",
                json!({ "url": bad_url }),
            );
            assert_eq!(err["error"]["code"], "invalid", "{bad_url}");
        }
    }

    #[test]
    fn network_stream_cancel_and_view_timer_enforce_grants_and_parameter_bounds() {
        let grants = Grants([Capability::Network("http://127.0.0.1:11434".into())].into());
        let mut dispatcher = Dispatcher::new("org.example.stream", grants);
        let mut services = Calls::default();
        dispatcher.begin("view.event", &Value::Null, Vec::new());

        // Ungranted stream origin is denied before reaching services.
        let denied = call(
            &mut dispatcher,
            &mut services,
            "network.stream",
            json!({ "url": "https://api.openai.com/v1/chat/completions", "format": "sse" }),
        );
        assert_eq!(denied["error"]["code"], "denied");

        // Invalid stream format or empty instance is rejected as invalid.
        let bad_fmt = call(
            &mut dispatcher,
            &mut services,
            "network.stream",
            json!({ "url": "http://127.0.0.1:11434/api/chat", "format": "xml" }),
        );
        assert_eq!(bad_fmt["error"]["code"], "invalid");
        let bad_inst = call(
            &mut dispatcher,
            &mut services,
            "network.stream",
            json!({ "url": "http://127.0.0.1:11434/api/chat", "instance": "" }),
        );
        assert_eq!(bad_inst["error"]["code"], "invalid");
        assert_eq!(
            super::max_host_call_bytes("network.stream"),
            super::MAX_BULK_MESSAGE_BYTES
        );

        // `network.cancel` requires a stream string.
        let missing_stream = call(&mut dispatcher, &mut services, "network.cancel", json!({}));
        assert_eq!(missing_stream["error"]["code"], "invalid");

        // `view.timer` boundary analysis: one-shot [16, 3_600_000], repeat [50, 3_600_000], null cancel.
        assert_eq!(
            call(
                &mut dispatcher,
                &mut services,
                "view.timer",
                json!({ "instance": "1", "id": "t1", "delay_ms": 15 })
            )["error"]["code"],
            "invalid"
        );
        assert!(
            call(
                &mut dispatcher,
                &mut services,
                "view.timer",
                json!({ "instance": "1", "id": "t1", "delay_ms": 16 })
            )
            .get("result")
            .is_some()
        );
        assert_eq!(
            call(
                &mut dispatcher,
                &mut services,
                "view.timer",
                json!({ "instance": "1", "id": "t2", "delay_ms": 49, "repeat": true })
            )["error"]["code"],
            "invalid"
        );
        assert!(
            call(
                &mut dispatcher,
                &mut services,
                "view.timer",
                json!({ "instance": "1", "id": "t2", "delay_ms": 50, "repeat": true })
            )
            .get("result")
            .is_some()
        );
        assert_eq!(
            call(
                &mut dispatcher,
                &mut services,
                "view.timer",
                json!({ "instance": "1", "id": "t2", "delay_ms": 3_600_001 })
            )["error"]["code"],
            "invalid"
        );
        assert!(
            call(
                &mut dispatcher,
                &mut services,
                "view.timer",
                json!({ "instance": "1", "id": "t2", "delay_ms": null })
            )
            .get("result")
            .is_some()
        );

        // Collab/index methods enforce `documents:read` vs `comments:write`,
        // comment size/range limits, and 4 KiB `view.presence` state ceiling.
        for read_method in [
            "links.outgoing",
            "links.backlinks",
            "history.list",
            "comments.list",
        ] {
            assert_eq!(
                call(
                    &mut dispatcher,
                    &mut services,
                    read_method,
                    json!({ "document": "ws.doc" })
                )["error"]["code"],
                "denied",
                "{read_method} must require documents:read"
            );
        }
        assert_eq!(
            call(
                &mut dispatcher,
                &mut services,
                "comments.create",
                json!({ "document": "ws.doc", "text": "LGTM" })
            )["error"]["code"],
            "denied"
        );
        let mut collab_grants = Grants::default();
        collab_grants.0.insert(Capability::ReadDocuments);
        collab_grants.0.insert(Capability::WriteComments);
        let mut collab_disp = Dispatcher::new("com.example.collab", collab_grants);
        collab_disp.begin("view.event", &json!({}), Vec::new());

        assert_eq!(
            call(
                &mut collab_disp,
                &mut services,
                "comments.create",
                json!({ "document": "ws.doc", "text": "   " })
            )["error"]["code"],
            "invalid"
        );
        assert_eq!(
            call(
                &mut collab_disp,
                &mut services,
                "comments.create",
                json!({ "document": "ws.doc", "text": "x".repeat(super::MAX_COMMENT_TEXT_BYTES + 1) })
            )["error"]["code"],
            "limit"
        );
        assert_eq!(
            call(
                &mut collab_disp,
                &mut services,
                "comments.create",
                json!({ "document": "ws.doc", "text": "ok", "range": { "start": 5, "end": 5 } })
            )["error"]["code"],
            "invalid"
        );
        assert_eq!(
            call(
                &mut collab_disp,
                &mut services,
                "view.presence",
                json!({ "instance": "1", "state": { "pad": "x".repeat(4096) } })
            )["error"]["code"],
            "limit"
        );
        assert!(
            call(
                &mut collab_disp,
                &mut services,
                "view.presence",
                json!({ "instance": "1", "state": { "cursor": [120, 80] } })
            )
            .get("result")
            .is_some()
        );
    }
}
