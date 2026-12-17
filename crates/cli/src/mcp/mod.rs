//! `refmd mcp`: a Model Context Protocol server over standard input and
//! output (docs/mcp.md).
//!
//! It serves revision 2026-07-28 statelessly, with the protocol version in
//! each request's `_meta`, and earlier revisions after an `initialize`
//! handshake. Messages are JSON-RPC 2.0, one per line.

pub mod access;
pub mod http;
pub mod items;
mod oauth;
pub mod share;
pub mod tools;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use self::access::Access;
use self::tools::{Output, Runner};
use crate::error::{CliError, ErrorKind};
use crate::remote::Remote;

/// The protocol revision served statelessly.
pub const MODERN: &str = "2026-07-28";
/// Revisions served after an `initialize` handshake, most recent first.
pub const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";

pub(crate) const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_PARAMS: i64 = -32602;
pub(crate) const INTERNAL_ERROR: i64 = -32603;
const UNSUPPORTED_VERSION: i64 = -32022;

/// How long clients may consider lists of tools and the discovery result
/// fresh; they change only with the server's options.
const STATIC_TTL: u64 = 3_600_000;

/// A protocol error.
struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// How a request is served.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Era {
    /// With the protocol version in the request's `_meta`.
    Modern,
    /// After an `initialize` handshake.
    Legacy,
}

/// How long a request for the user's confirmation stays valid.
const CONFIRMATION_TTL: Duration = Duration::from_secs(600);
/// The most confirmations awaited at once.
const PENDING_CONFIRMATIONS: usize = 64;

/// A tool call waiting for the user's confirmation, by the request state
/// handed to the client.
struct Pending {
    tool: String,
    arguments: Map<String, Value>,
    expires: Instant,
}

/// The client's side of the connection, for asking the user while a
/// request is handled.
trait Client {
    /// Sends a request to the client and returns its result, or `None` if
    /// the client answered with an error or closed the connection.
    fn request(&mut self, method: &str, params: Value) -> Option<Value>;

    /// Sends a JSON-RPC notification to the client.
    fn notify(&mut self, method: &str, params: Value);
}

/// Newline-delimited JSON-RPC over a pair of streams.
pub(crate) struct Connection<R, W> {
    lines: std::io::Lines<R>,
    /// Messages that arrived while the server waited for a response.
    queued: VecDeque<String>,
    output: W,
    next: u64,
}

impl<R: BufRead, W: Write> Connection<R, W> {
    pub(crate) fn new(input: R, output: W) -> Self {
        Self {
            lines: input.lines(),
            queued: VecDeque::new(),
            output,
            next: 0,
        }
    }

    pub(crate) fn next_line(&mut self) -> std::io::Result<Option<String>> {
        if let Some(line) = self.queued.pop_front() {
            return Ok(Some(line));
        }
        self.lines.next().transpose()
    }

    pub(crate) fn send(&mut self, message: &Value) -> std::io::Result<()> {
        let mut text = message.to_string();
        text.push('\n');
        self.output.write_all(text.as_bytes())?;
        self.output.flush()
    }
}

impl<R: BufRead, W: Write> Client for Connection<R, W> {
    fn request(&mut self, method: &str, params: Value) -> Option<Value> {
        self.next += 1;
        let id = json!(format!("refmd-{}", self.next));
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .ok()?;
        loop {
            let line = self.lines.next()?.ok()?;
            match serde_json::from_str::<Value>(&line) {
                Ok(message)
                    if message.get("method").is_none() && message.get("id") == Some(&id) =>
                {
                    return message.get("result").cloned();
                }
                _ => self.queued.push_back(line),
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        let _ = self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }
}

/// A no-op client used by HTTP requests where interactive server-to-client
/// JSON-RPC elicitation callbacks are not available; destructive tools fall
/// back to the MCP confirmation flow (`input_required` / `confirm: true`).
struct HttpClient;

impl Client for HttpClient {
    fn request(&mut self, _method: &str, _params: Value) -> Option<Value> {
        None
    }

    fn notify(&mut self, _method: &str, _params: Value) {}
}

/// Per-session state swapped onto [`Server`] when serving multiple Streamable
/// HTTP sessions concurrently.
#[derive(Default)]
pub(crate) struct SessionState {
    legacy: Option<&'static str>,
    legacy_elicitation: bool,
    pending: BTreeMap<String, Pending>,
    subscriptions: BTreeSet<String>,
}

/// The outcome of asking for the user's confirmation.
enum Confirmation {
    Given,
    /// The result that asks the client to obtain it.
    Ask(Value),
    /// Not given, with the message for the model.
    Refused(String),
}

/// The MCP server.
pub struct Server<'a> {
    remote: &'a mut dyn Remote,
    access: Access,
    /// The revision agreed by an `initialize` handshake.
    legacy: Option<&'static str>,
    /// Whether the client of an `initialize` handshake can ask the user.
    legacy_elicitation: bool,
    pending: BTreeMap<String, Pending>,
    /// The document currently advertised over live presence.
    active_presence: Option<(refmd_engine::Id, refmd_engine::Id)>,
    /// Whether an explicit presence display name was configured by `--name`.
    custom_name: bool,
    /// Resource URIs the client has subscribed to via `resources/subscribe`.
    subscriptions: BTreeSet<String>,
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        if let Some((workspace, resource)) = self.active_presence.take()
            && let Some(presence) = self.remote.presence()
        {
            presence.close(workspace, resource);
        }
    }
}

impl<'a> Server<'a> {
    #[cfg(test)]
    pub fn new(remote: &'a mut dyn Remote, access: Access) -> Self {
        Self::new_with_name(remote, access, None)
    }

    pub fn new_with_name(remote: &'a mut dyn Remote, access: Access, name: Option<String>) -> Self {
        let custom_name = name
            .as_deref()
            .map(str::trim)
            .is_some_and(|n| !n.is_empty());
        if let Some(presence) = remote.presence() {
            let initial = name
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty())
                .or_else(|| Some("AI Agent".to_owned()));
            presence.set_display_name(initial);
        }
        Self {
            remote,
            access,
            legacy: None,
            legacy_elicitation: false,
            pending: BTreeMap::new(),
            active_presence: None,
            custom_name,
            subscriptions: BTreeSet::new(),
        }
    }

    fn show_presence(
        &mut self,
        workspace: refmd_engine::Id,
        resource: refmd_engine::Id,
        anchor: usize,
        head: usize,
    ) {
        let Some(presence) = self.remote.presence() else {
            return;
        };
        if let Some((prev_ws, prev_res)) = self.active_presence
            && (prev_ws, prev_res) != (workspace, resource)
        {
            presence.close(prev_ws, prev_res);
        }
        presence.open(workspace, resource);
        presence.update(workspace, resource, anchor, head);
        self.active_presence = Some((workspace, resource));
    }

    /// Serves messages from `input` until it ends, writing replies to
    /// `output`.
    pub fn serve(&mut self, input: impl BufRead, output: impl Write) -> std::io::Result<()> {
        let mut connection = Connection::new(input, output);
        while let Some(line) = connection.next_line()? {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle(&line, &mut connection) {
                connection.send(&reply)?;
            }
        }
        Ok(())
    }

    /// Swaps per-session protocol state into this server, returning the previous
    /// session's state.
    pub(crate) fn swap_session(&mut self, state: &mut SessionState) {
        std::mem::swap(&mut self.legacy, &mut state.legacy);
        std::mem::swap(&mut self.legacy_elicitation, &mut state.legacy_elicitation);
        std::mem::swap(&mut self.pending, &mut state.pending);
        std::mem::swap(&mut self.subscriptions, &mut state.subscriptions);
    }

    /// Returns the protocol version active for the currently loaded session.
    pub(crate) fn negotiated_version(&self) -> &'static str {
        self.legacy.unwrap_or(MODERN)
    }

    /// Handles one parsed JSON-RPC message without interactive server-to-client
    /// requests (used by Streamable HTTP transport).
    pub(crate) fn handle_value(&mut self, message: Value) -> Option<Value> {
        let mut client = HttpClient;
        self.handle_parsed(message, &mut client)
    }

    /// Handles one message and returns the reply, if it needs one.
    fn handle(&mut self, line: &str, client: &mut dyn Client) -> Option<Value> {
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(error) => {
                return Some(error_reply(
                    Value::Null,
                    RpcError::new(PARSE_ERROR, format!("invalid JSON: {error}")),
                ));
            }
        };
        self.handle_parsed(message, client)
    }

    fn handle_parsed(&mut self, message: Value, client: &mut dyn Client) -> Option<Value> {
        let Value::Object(message) = message else {
            return Some(error_reply(
                Value::Null,
                RpcError::new(INVALID_REQUEST, "send one JSON-RPC object per line"),
            ));
        };
        let id = message.get("id").cloned();
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(error_reply(
                id.unwrap_or(Value::Null),
                RpcError::new(INVALID_REQUEST, "not a JSON-RPC 2.0 message"),
            ));
        }
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // A response that arrived after the server stopped waiting for
            // it needs no reply; anything else is invalid.
            if message.contains_key("result") || message.contains_key("error") {
                return None;
            }
            return id.map(|id| error_reply(id, RpcError::new(INVALID_REQUEST, "no method")));
        };
        let empty = Map::new();
        let params = match message.get("params") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(params)) => params,
            Some(_) => {
                return id.map(|id| {
                    error_reply(
                        id,
                        RpcError::new(INVALID_PARAMS, "params must be an object"),
                    )
                });
            }
        };
        let Some(id) = id else {
            self.notification(method);
            return None;
        };
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Some(error_reply(
                Value::Null,
                RpcError::new(INVALID_REQUEST, "the id must be a string or an integer"),
            ));
        }
        // Reflect synchronization that happened in the background.
        self.remote.refresh();
        let reply = match self.era(method, params) {
            Ok(era) => self
                .request(era, method, params, client)
                .map(|result| (era, result)),
            Err(error) => Err(error),
        };
        Some(match reply {
            Ok((era, result)) => result_reply(id, era, result),
            Err(error) => error_reply(id, error),
        })
    }

    fn notification(&mut self, method: &str) {
        // `notifications/initialized` needs no action, and requests are
        // handled one at a time, so a cancelled request has finished already.
        let _ = method;
    }

    /// Decides how a request is served.
    fn era(&self, method: &str, params: &Map<String, Value>) -> Result<Era, RpcError> {
        let meta = params.get("_meta").and_then(Value::as_object);
        match meta.and_then(|meta| meta.get(VERSION_KEY)) {
            Some(Value::String(version)) if version == MODERN => {
                if !meta
                    .is_some_and(|meta| meta.get(CAPABILITIES_KEY).is_some_and(Value::is_object))
                {
                    return Err(RpcError::new(
                        INVALID_PARAMS,
                        format!("_meta must include {CAPABILITIES_KEY}"),
                    ));
                }
                Ok(Era::Modern)
            }
            Some(requested) => Err(RpcError::new(
                UNSUPPORTED_VERSION,
                "Unsupported protocol version",
            )
            .with_data(json!({
                "supported": supported(),
                "requested": requested,
            }))),
            None if method == "initialize" || self.legacy.is_some() => Ok(Era::Legacy),
            None => Err(RpcError::new(
                INVALID_PARAMS,
                format!(
                    "_meta must include {VERSION_KEY}, or the session must begin with initialize"
                ),
            )
            .with_data(json!({ "supported": supported() }))),
        }
    }

    fn request(
        &mut self,
        era: Era,
        method: &str,
        params: &Map<String, Value>,
        client: &mut dyn Client,
    ) -> Result<Value, RpcError> {
        match (method, era) {
            ("initialize", Era::Legacy) => Ok(self.initialize(params)),
            ("server/discover", Era::Modern) => Ok(json!({
                "supportedVersions": supported(),
                "capabilities": capabilities(),
                "instructions": self.instructions(),
                "ttlMs": STATIC_TTL,
                "cacheScope": "public",
            })),
            ("ping", _) => Ok(json!({})),
            ("tools/list", _) => {
                let tools: Vec<Value> = tools::offered(&self.access)
                    .map(tools::Tool::describe)
                    .collect();
                let mut result = json!({ "tools": tools });
                cache(&mut result, era, STATIC_TTL, "public");
                Ok(result)
            }
            ("tools/call", _) => self.call_tool(era, params, client),
            ("resources/list", _) => {
                let mut result = self.list_resources(params)?;
                cache(&mut result, era, 0, "private");
                Ok(result)
            }
            ("resources/templates/list", _) => {
                let mut result = json!({ "resourceTemplates": [{
                    "uriTemplate": format!("{}{{workspace}}/{{item}}", items::URI_PREFIX),
                    "name": "document",
                    "title": "RefMD document",
                    "description": "A document of a RefMD workspace, by the identifiers of its workspace and itself.",
                    "mimeType": "text/markdown",
                }] });
                cache(&mut result, era, STATIC_TTL, "public");
                Ok(result)
            }
            ("resources/read", _) => {
                let mut result = self.read_resource(params)?;
                cache(&mut result, era, 0, "private");
                Ok(result)
            }
            ("resources/subscribe", _) => self.subscribe_resource(params),
            ("resources/unsubscribe", _) => self.unsubscribe_resource(params),
            ("prompts/list", _) => {
                let mut result = self.list_prompts();
                cache(&mut result, era, STATIC_TTL, "public");
                Ok(result)
            }
            ("prompts/get", _) => self.get_prompt(params),
            _ => Err(RpcError::new(
                METHOD_NOT_FOUND,
                format!("unknown method {method}"),
            )),
        }
    }

    fn initialize(&mut self, params: &Map<String, Value>) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let version = LEGACY
            .iter()
            .find(|version| Some(**version) == requested)
            .copied()
            .unwrap_or(LEGACY[0]);
        self.legacy = Some(version);
        self.legacy_elicitation = params
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("elicitation"))
            .is_some_and(supports_form);
        if !self.custom_name
            && let Some(client_name) = params
                .get("clientInfo")
                .and_then(|info| info.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|n| !n.is_empty())
            && let Some(presence) = self.remote.presence()
        {
            presence.set_display_name(Some(client_name.to_owned()));
        }
        json!({
            "protocolVersion": version,
            "capabilities": capabilities(),
            "serverInfo": server_info(),
            "instructions": self.instructions(),
        })
    }

    fn instructions(&self) -> String {
        let mut text = String::from(
            "Works with the user's RefMD documents, which are Markdown documents in workspaces and folders. \
             Refer to a document or folder by the `uri` from a previous result, or by its path: the \
             workspace's name, then folder titles and the title, separated by `/`, with `\\/` for a slash \
             inside a title. Read a document before changing it, and use edit_document for changes to parts \
             of it. Changes are encrypted on this device and synchronized with the user's other devices and \
             collaborators.",
        );
        if !self.access.offers(access::Action::Edit) {
            text.push_str(" This server only reads documents.");
        }
        text
    }

    fn call_tool(
        &mut self,
        era: Era,
        params: &Map<String, Value>,
        client: &mut dyn Client,
    ) -> Result<Value, RpcError> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.name must name a tool"))?;
        let Some(tool) = tools::offered(&self.access).find(|tool| tool.name == name) else {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!("Unknown tool: {name}"),
            ));
        };
        let empty = Map::new();
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(arguments)) => arguments,
            Some(_) => {
                return Err(RpcError::new(
                    INVALID_PARAMS,
                    "params.arguments must be an object",
                ));
            }
        };
        if tool.confirm {
            match self.confirm(era, name, arguments, params, client) {
                Confirmation::Given => {}
                Confirmation::Ask(result) => return Ok(result),
                Confirmation::Refused(message) => return Ok(tool_failure(&message)),
            }
        }
        let outcome = {
            let mut runner = Runner {
                remote: &mut *self.remote,
                access: &self.access,
            };
            runner.call(name, arguments)
        };
        Ok(match outcome {
            Ok(Output {
                content,
                structured,
                presence,
                updated_uri,
            }) => {
                if let Some((workspace, resource, anchor, head)) = presence {
                    self.show_presence(workspace, resource, anchor, head);
                }
                if let Some(uri) = updated_uri
                    && self.subscriptions.contains(&uri)
                {
                    client.notify("notifications/resources/updated", json!({ "uri": uri }));
                }
                let mut result = json!({ "content": content, "isError": false });
                if let Some(structured) = structured {
                    result["structuredContent"] = structured;
                }
                result
            }
            // Errors the model can act on are tool results.
            Err(error) => tool_failure(&tool_error(&error)),
        })
    }

    /// Obtains the user's confirmation of a tool call: through the client,
    /// which asks the user, if it can; otherwise from the `confirm`
    /// argument, which the model sets after asking the user.
    fn confirm(
        &mut self,
        era: Era,
        name: &str,
        arguments: &Map<String, Value>,
        params: &Map<String, Value>,
        client: &mut dyn Client,
    ) -> Confirmation {
        let mut runner = Runner {
            remote: &mut *self.remote,
            access: &self.access,
        };
        let question = match runner.question(name, arguments) {
            Ok(question) => question,
            Err(error) => return Confirmation::Refused(tool_error(&error)),
        };
        let declined = || {
            Confirmation::Refused(format!(
                "The user did not confirm: {question} Nothing was changed."
            ))
        };
        let schema = json!({
            "type": "object",
            "properties": { "confirm": {
                "type": "boolean",
                "title": "Confirm",
                "description": question,
                "default": false,
            } },
            "required": ["confirm"],
        });
        let modern_elicitation = era == Era::Modern
            && params
                .get("_meta")
                .and_then(|meta| meta.get(CAPABILITIES_KEY))
                .and_then(|capabilities| capabilities.get("elicitation"))
                .is_some_and(supports_form);
        if modern_elicitation {
            // A retry carries the user's answer and the state handed out.
            let state = params.get("requestState").and_then(Value::as_str);
            let pending = state.and_then(|state| self.pending.remove(state));
            let valid = pending.is_some_and(|pending| {
                pending.tool == name
                    && without_confirm(&pending.arguments) == without_confirm(arguments)
                    && pending.expires > Instant::now()
            });
            if valid {
                let answer = params
                    .get("inputResponses")
                    .and_then(|responses| responses.get("confirm"));
                return if answer.is_some_and(accepted) {
                    Confirmation::Given
                } else {
                    declined()
                };
            }
            let Ok(nonce) = refmd_engine::Id::random() else {
                return Confirmation::Refused("the server could not ask for confirmation".into());
            };
            let state = refmd_engine::session::auth::encode_id(&nonce);
            self.remember(state.clone(), name, arguments);
            return Confirmation::Ask(json!({
                "resultType": "input_required",
                "inputRequests": { "confirm": {
                    "method": "elicitation/create",
                    "params": { "mode": "form", "message": question, "requestedSchema": schema },
                } },
                "requestState": state,
            }));
        }
        if era == Era::Legacy && self.legacy_elicitation {
            let answer = client.request(
                "elicitation/create",
                json!({ "message": question, "requestedSchema": schema }),
            );
            return if answer.as_ref().is_some_and(accepted) {
                Confirmation::Given
            } else {
                declined()
            };
        }
        if arguments.get("confirm") == Some(&Value::Bool(true)) {
            Confirmation::Given
        } else {
            Confirmation::Refused(format!(
                "This needs the user's confirmation: {question} Ask the user, and only if they agree, \
                 call {name} again with the same arguments and `confirm: true`."
            ))
        }
    }

    fn remember(&mut self, state: String, tool: &str, arguments: &Map<String, Value>) {
        let now = Instant::now();
        self.pending.retain(|_, pending| pending.expires > now);
        while self.pending.len() >= PENDING_CONFIRMATIONS {
            let oldest = self
                .pending
                .iter()
                .min_by_key(|(_, pending)| pending.expires)
                .map(|(state, _)| state.clone());
            match oldest {
                Some(oldest) => self.pending.remove(&oldest),
                None => break,
            };
        }
        self.pending.insert(
            state,
            Pending {
                tool: tool.to_owned(),
                arguments: arguments.clone(),
                expires: now + CONFIRMATION_TTL,
            },
        );
    }

    fn list_resources(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        const PAGE: usize = 1000;
        let start = match params.get("cursor") {
            None | Some(Value::Null) => 0,
            Some(Value::String(cursor)) => cursor
                .parse::<usize>()
                .map_err(|_| RpcError::new(INVALID_PARAMS, "invalid cursor"))?,
            Some(_) => return Err(RpcError::new(INVALID_PARAMS, "invalid cursor")),
        };
        let engine = self.remote.lock().map_err(internal)?;
        let mut resources = Vec::new();
        for summary in self.access.workspaces(&engine).map_err(internal)? {
            let documents = engine
                .documents(summary.workspace)
                .map_err(|error| internal(error.into()))?;
            let mut ordered = Vec::new();
            crate::commands::collect(&documents, None, true, &mut ordered);
            for item in ordered.iter().filter(|item| {
                item.kind != refmd_engine::document::KIND_FOLDER
                    && self.access.sees_item(summary.workspace, item.resource)
            }) {
                let described = items::describe(&engine, summary.workspace, &documents, item);
                resources.push(json!({
                    "uri": described["uri"],
                    "name": described["path"],
                    "title": item.title,
                    "mimeType": items::mime_type(&item.kind),
                }));
            }
        }
        let next = (start + PAGE < resources.len()).then(|| (start + PAGE).to_string());
        let page: Vec<Value> = resources.into_iter().skip(start).take(PAGE).collect();
        let mut result = json!({ "resources": page });
        if let Some(next) = next {
            result["nextCursor"] = json!(next);
        }
        Ok(result)
    }

    fn read_resource(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.uri is required"))?;
        let not_found =
            || RpcError::new(INVALID_PARAMS, "Resource not found").with_data(json!({ "uri": uri }));
        if items::parse_uri(uri).is_none() {
            return Err(not_found());
        }
        let engine = self.remote.lock().map_err(internal)?;
        let (workspace, item) =
            match items::document(&engine, &self.access, uri, access::Action::Read) {
                Ok(found) => found,
                Err(error) if error.kind == ErrorKind::NotFound => return Err(not_found()),
                Err(error) => {
                    return Err(RpcError::new(INVALID_PARAMS, error.message)
                        .with_data(json!({ "uri": uri })));
                }
            };
        let text = engine
            .document_text(workspace, item.resource)
            .map_err(|error| internal(error.into()))?;
        Ok(json!({ "contents": [{
            "uri": items::uri(workspace, item.resource),
            "mimeType": items::mime_type(&item.kind),
            "text": text,
        }] }))
    }

    fn subscribe_resource(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.uri is required"))?;
        if items::parse_uri(uri).is_none() {
            return Err(RpcError::new(INVALID_PARAMS, "Resource not found")
                .with_data(json!({ "uri": uri })));
        }
        let engine = self.remote.lock().map_err(internal)?;
        let (workspace, item) =
            match items::document(&engine, &self.access, uri, access::Action::Read) {
                Ok(found) => found,
                Err(error) if error.kind == ErrorKind::NotFound => {
                    return Err(RpcError::new(INVALID_PARAMS, "Resource not found")
                        .with_data(json!({ "uri": uri })));
                }
                Err(error) => {
                    return Err(RpcError::new(INVALID_PARAMS, error.message)
                        .with_data(json!({ "uri": uri })));
                }
            };
        let canonical = items::uri(workspace, item.resource);
        if !self.subscriptions.contains(&canonical) && self.subscriptions.len() >= 1000 {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "subscription limit (1000) reached",
            ));
        }
        self.subscriptions.insert(canonical);
        Ok(json!({}))
    }

    fn unsubscribe_resource(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.uri is required"))?;
        let key = items::parse_uri(uri)
            .map(|(ws, id)| items::uri(ws, id))
            .unwrap_or_else(|| uri.to_owned());
        self.subscriptions.remove(&key);
        Ok(json!({}))
    }

    fn list_prompts(&self) -> Value {
        json!({
            "prompts": [
                {
                    "name": "summarize-document",
                    "title": "Summarize document",
                    "description": "Read a RefMD document and summarize its key points, open questions, and action items.",
                    "arguments": [
                        {
                            "name": "document",
                            "description": "Document path or refmd:// URI",
                            "required": true
                        }
                    ]
                },
                {
                    "name": "review-comments",
                    "title": "Review document comments",
                    "description": "Inspect unresolved comment threads on a document and draft responses or edits.",
                    "arguments": [
                        {
                            "name": "document",
                            "description": "Document path or refmd:// URI",
                            "required": true
                        }
                    ]
                },
                {
                    "name": "search-notes",
                    "title": "Search workspace notes",
                    "description": "Search across RefMD notes (supports #tag, folder:, prop:, before:, after:, \"phrase\", /regex/) and synthesize findings.",
                    "arguments": [
                        {
                            "name": "query",
                            "description": "Search query",
                            "required": true
                        },
                        {
                            "name": "workspace",
                            "description": "Optional workspace name",
                            "required": false
                        }
                    ]
                }
            ]
        })
    }

    fn get_prompt(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.name is required"))?;
        let args = params
            .get("arguments")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let arg = |key: &str| -> Result<String, RpcError> {
            args.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    RpcError::new(INVALID_PARAMS, format!("argument `{key}` is required"))
                })
        };
        match name {
            "summarize-document" => {
                let doc = arg("document")?;
                let engine = self.remote.lock().map_err(internal)?;
                let (workspace, item) =
                    items::document(&engine, &self.access, &doc, access::Action::Read)
                        .map_err(|e| RpcError::new(INVALID_PARAMS, e.message))?;
                let text = engine
                    .document_text(workspace, item.resource)
                    .map_err(|e| internal(e.into()))?;
                Ok(json!({
                    "description": format!("Summarize {}", item.title),
                    "messages": [{
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": format!(
                                "Summarize the RefMD document \"{}\" ({}) into key takeaways, open questions, and action items:\n\n{}",
                                item.title,
                                items::uri(workspace, item.resource),
                                text
                            )
                        }
                    }]
                }))
            }
            "review-comments" => {
                let doc = arg("document")?;
                let engine = self.remote.lock().map_err(internal)?;
                let (workspace, item) =
                    items::document(&engine, &self.access, &doc, access::Action::Read)
                        .map_err(|e| RpcError::new(INVALID_PARAMS, e.message))?;
                let threads = engine
                    .comments(workspace, item.resource)
                    .map_err(|e| internal(e.into()))?;
                let open: Vec<String> = threads
                    .into_iter()
                    .filter(|t| !t.resolved)
                    .map(|t| {
                        let body = t
                            .comments
                            .iter()
                            .filter(|c| !c.deleted)
                            .map(|c| c.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n  - ");
                        format!(
                            "- Thread @{}: {}",
                            refmd_engine::session::auth::encode_id(&t.thread),
                            body
                        )
                    })
                    .collect();
                let summary = if open.is_empty() {
                    "No open comment threads.".to_owned()
                } else {
                    open.join("\n")
                };
                Ok(json!({
                    "description": format!("Review open comments on {}", item.title),
                    "messages": [{
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": format!(
                                "Review the unresolved comment threads on \"{}\" ({}) and suggest responses or edits:\n\n{}",
                                item.title,
                                items::uri(workspace, item.resource),
                                summary
                            )
                        }
                    }]
                }))
            }
            "search-notes" => {
                let query = arg("query")?;
                let ws = args
                    .get("workspace")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| format!(" in workspace `{s}`"))
                    .unwrap_or_default();
                Ok(json!({
                    "description": format!("Search notes for {query}"),
                    "messages": [{
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": format!(
                                "Use `search_documents` with query `{query}`{ws}, read the most relevant matches, and synthesize the findings with links to each document."
                            )
                        }
                    }]
                }))
            }
            _ => Err(RpcError::new(
                INVALID_PARAMS,
                format!("unknown prompt {name}"),
            )),
        }
    }
}

/// Whether an `elicitation` capability includes form mode: an empty object
/// stands for form mode.
fn supports_form(capability: &Value) -> bool {
    capability
        .as_object()
        .is_some_and(|modes| modes.is_empty() || modes.contains_key("form"))
}

/// Whether an elicitation result accepts with `confirm` set.
fn accepted(result: &Value) -> bool {
    result.get("action").and_then(Value::as_str) == Some("accept")
        && result
            .get("content")
            .and_then(|content| content.get("confirm"))
            == Some(&Value::Bool(true))
}

fn without_confirm(arguments: &Map<String, Value>) -> Map<String, Value> {
    let mut arguments = arguments.clone();
    arguments.remove("confirm");
    arguments
}

/// A tool result that reports a failure the model can act on.
fn tool_failure(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}

/// Every supported revision.
fn supported() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY).collect()
}

fn capabilities() -> Value {
    json!({
        "tools": {},
        "resources": { "subscribe": true },
        "prompts": {}
    })
}

fn server_info() -> Value {
    json!({
        "name": "refmd",
        "title": "RefMD",
        "version": env!("CARGO_PKG_VERSION"),
    })
}

/// Adds the caching hints of revision 2026-07-28.
fn cache(result: &mut Value, era: Era, ttl: u64, scope: &str) {
    if era == Era::Modern {
        result["ttlMs"] = json!(ttl);
        result["cacheScope"] = json!(scope);
    }
}

fn internal(error: CliError) -> RpcError {
    RpcError::new(INTERNAL_ERROR, error.message)
}

/// The text of a tool error, with what the model can do about it.
fn tool_error(error: &CliError) -> String {
    match error.kind {
        ErrorKind::SignedOut => format!("{error}. The user must sign in again with `refmd login`."),
        _ => error.message.clone(),
    }
}

fn result_reply(id: Value, era: Era, mut result: Value) -> Value {
    if era == Era::Modern
        && let Value::Object(object) = &mut result
    {
        object
            .entry("resultType")
            .or_insert_with(|| json!("complete"));
        let meta = object.entry("_meta").or_insert_with(|| json!({}));
        meta[SERVER_INFO_KEY] = server_info();
    }
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_reply(id: Value, error: RpcError) -> Value {
    let mut body = json!({ "code": error.code, "message": error.message });
    if let Some(data) = error.data {
        body["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": body })
}

#[cfg(test)]
mod tests;
