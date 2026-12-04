//! `refmd mcp`: a Model Context Protocol server over standard input and
//! output (docs/mcp.md).
//!
//! It serves revision 2026-07-28 statelessly, with the protocol version in
//! each request's `_meta`, and earlier revisions after an `initialize`
//! handshake. Messages are JSON-RPC 2.0, one per line.

pub mod access;
pub mod items;
pub mod tools;

use std::io::{BufRead, Write};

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

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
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

/// The MCP server.
pub struct Server<'a> {
    remote: &'a mut dyn Remote,
    access: Access,
    /// The revision agreed by an `initialize` handshake.
    legacy: Option<&'static str>,
}

impl<'a> Server<'a> {
    pub fn new(remote: &'a mut dyn Remote, access: Access) -> Self {
        Self {
            remote,
            access,
            legacy: None,
        }
    }

    /// Serves messages from `input` until it ends, writing replies to
    /// `output`.
    pub fn serve(&mut self, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle(&line) {
                let mut text = reply.to_string();
                text.push('\n');
                output.write_all(text.as_bytes())?;
                output.flush()?;
            }
        }
        Ok(())
    }

    /// Handles one message and returns the reply, if it needs one.
    pub fn handle(&mut self, line: &str) -> Option<Value> {
        let message: Value = match serde_json::from_str(line) {
            Ok(message) => message,
            Err(error) => {
                return Some(error_reply(
                    Value::Null,
                    RpcError::new(PARSE_ERROR, format!("invalid JSON: {error}")),
                ));
            }
        };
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
            // A response or an invalid message; clients send no responses.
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
                .request(era, method, params)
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
            ("tools/call", _) => self.call_tool(params),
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

    fn call_tool(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.name must name a tool"))?;
        if !tools::offered(&self.access).any(|tool| tool.name == name) {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!("Unknown tool: {name}"),
            ));
        }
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
        let mut runner = Runner {
            remote: &mut *self.remote,
            access: &self.access,
        };
        Ok(match runner.call(name, arguments) {
            Ok(Output {
                content,
                structured,
            }) => {
                let mut result = json!({ "content": content, "isError": false });
                if let Some(structured) = structured {
                    result["structuredContent"] = structured;
                }
                result
            }
            // Errors the model can act on are tool results.
            Err(error) => json!({
                "content": [{ "type": "text", "text": tool_error(&error) }],
                "isError": true,
            }),
        })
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
}

/// Every supported revision.
fn supported() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY).collect()
}

fn capabilities() -> Value {
    json!({ "tools": {}, "resources": {} })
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
        object.insert("resultType".into(), json!("complete"));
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
