//! Stdio MCP server scoped strictly to one share link (`refmd share mcp`).
//!
//! Shares the newline-delimited JSON-RPC 2.0 transport and protocol constants
//! of [`crate::mcp`].

use std::io;
use std::time::Duration;

use refmd_engine::document::KIND_FOLDER;
use refmd_engine::guest::GuestEngine;
use refmd_engine::session::auth::encode_id;
use refmd_engine::session::guest::GuestLinkSession;
use refmd_engine::session::run_blocking;
use refmd_protocol::authorization::ShareLevel;
use serde_json::{Map, Value, json};

use super::{
    Connection, INTERNAL_ERROR, INVALID_PARAMS, LEGACY, METHOD_NOT_FOUND, MODERN, PARSE_ERROR,
};
use crate::commands::now;
use crate::error::CliError;
use crate::share::{
    apply_single_replacement, block, comments_report, info_report, parse_id, read_report,
    resolve_document,
};

/// Serves MCP requests for a single share-link session over standard input and
/// output.
pub fn serve(session: &mut GuestLinkSession, timeout: Duration) -> Result<(), CliError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut connection = Connection::new(stdin.lock(), stdout.lock());

    while let Some(line) = connection.next_line()? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => {
                connection.send(&json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": PARSE_ERROR, "message": "parse error" }
                }))?;
                continue;
            }
        };
        let Some(id) = message.get("id").cloned() else {
            // Notification; no response.
            continue;
        };
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let response = match handle_request(session, timeout, method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, msg)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": msg }
            }),
        };
        connection.send(&response)?;
    }
    Ok(())
}

fn negotiate_version(requested: Option<&str>) -> &'static str {
    match requested {
        Some(MODERN) => MODERN,
        Some(version) => LEGACY
            .iter()
            .copied()
            .find(|&supported| supported == version)
            .unwrap_or(LEGACY[0]),
        None => LEGACY[0],
    }
}

fn handle_request(
    session: &mut GuestLinkSession,
    timeout: Duration,
    method: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => {
            let negotiated =
                negotiate_version(params.get("protocolVersion").and_then(Value::as_str));
            Ok(json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "refmd-share",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools(session.engine()) })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or((INVALID_PARAMS, "missing tool name".to_owned()))?;
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            Ok(call_tool(session, timeout, name, &args))
        }
        "resources/list" => {
            let _ = run_blocking(session.sync(timeout));
            let items = session
                .engine()
                .documents()
                .map_err(|error| (INTERNAL_ERROR, error.to_string()))?;
            let resources: Vec<Value> = items
                .into_iter()
                .filter(|item| item.trashed.is_none() && item.kind != KIND_FOLDER)
                .map(|item| {
                    json!({
                        "uri": format!("refmd-share://document/{}", encode_id(&item.resource)),
                        "name": item.title,
                        "mimeType": "text/markdown",
                    })
                })
                .collect();
            Ok(json!({ "resources": resources }))
        }
        "resources/read" => {
            let uri = params
                .get("uri")
                .and_then(Value::as_str)
                .ok_or((INVALID_PARAMS, "missing uri".to_owned()))?;
            let id_str = uri
                .strip_prefix("refmd-share://document/")
                .ok_or((INVALID_PARAMS, "unsupported resource uri".to_owned()))?;
            let _ = run_blocking(session.sync(timeout));
            let item = resolve_document(session.engine(), Some(id_str))
                .map_err(|error| (INVALID_PARAMS, error.to_string()))?;
            let text = session
                .engine()
                .document_text(item.resource)
                .map_err(|error| (INTERNAL_ERROR, error.to_string()))?;
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": text,
                }]
            }))
        }
        _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
    }
}

fn tools(engine: &GuestEngine) -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "list_documents",
            "description": "List the documents shared by this link.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "read_document",
            "description": "Read a shared document's Markdown text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "doc": { "type": "string", "description": "Document title or @id (optional for single-document links)." }
                }
            },
            "annotations": { "readOnlyHint": true }
        }),
        json!({
            "name": "list_comments",
            "description": "List comment threads on a shared document.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "doc": { "type": "string", "description": "Document title or @id (optional for single-document links)." }
                }
            },
            "annotations": { "readOnlyHint": true }
        }),
    ];
    if engine.can_comment() {
        tools.push(json!({
            "name": "add_comment",
            "description": "Post a comment or reply to a comment thread on a shared document.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "doc": { "type": "string", "description": "Document title or @id (optional for single-document links)." },
                    "text": { "type": "string", "description": "Comment text." },
                    "thread": { "type": "string", "description": "Optional thread @id to reply to." }
                },
                "required": ["text"]
            }
        }));
    }
    if engine.level() == ShareLevel::Edit {
        tools.push(json!({
            "name": "edit_document",
            "description": "Replace a unique substring `old_text` with `new_text` in a shared document.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "doc": { "type": "string", "description": "Document title or @id (optional for single-document links)." },
                    "old_text": { "type": "string", "description": "Exact substring to replace (must occur once)." },
                    "new_text": { "type": "string", "description": "Replacement text." }
                },
                "required": ["old_text", "new_text"]
            }
        }));
        tools.push(json!({
            "name": "replace_document",
            "description": "Replace a shared document's entire Markdown text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "doc": { "type": "string", "description": "Document title or @id (optional for single-document links)." },
                    "text": { "type": "string", "description": "Full replacement Markdown." }
                },
                "required": ["text"]
            }
        }));
    }
    tools
}

fn call_tool(
    session: &mut GuestLinkSession,
    timeout: Duration,
    name: &str,
    args: &Map<String, Value>,
) -> Value {
    let result = (|| -> Result<Value, CliError> {
        block(session.sync(timeout))?;
        let doc = args.get("doc").and_then(Value::as_str);
        match name {
            "list_documents" => Ok(info_report(session.engine())?.json),
            "read_document" => Ok(read_report(session.engine(), doc)?.json),
            "list_comments" => Ok(comments_report(session.engine(), doc)?.json),
            "add_comment" => {
                if !session.engine().can_comment() {
                    return Err(CliError::failure(
                        "this share link does not allow commenting",
                    ));
                }
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `text`"))?;
                let thread = match args.get("thread").and_then(Value::as_str) {
                    Some(raw) => Some(parse_id(raw)?),
                    None => None,
                };
                let item = resolve_document(session.engine(), doc)?;
                let comment_id = session
                    .engine_mut()
                    .post_comment(item.resource, thread, None, text, now())
                    .map_err(|error| CliError::failure(error.to_string()))?;
                let resolved_thread = thread.unwrap_or(comment_id);
                block(session.sync(timeout))?;
                Ok(json!({
                    "document_id": encode_id(&item.resource),
                    "thread": encode_id(&resolved_thread),
                    "comment": encode_id(&comment_id),
                }))
            }
            "edit_document" => {
                if session.engine().level() != ShareLevel::Edit {
                    return Err(CliError::failure("this share link does not allow editing"));
                }
                let old = args
                    .get("old_text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `old_text`"))?;
                let new = args
                    .get("new_text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `new_text`"))?;
                let item = resolve_document(session.engine(), doc)?;
                let current = session
                    .engine()
                    .document_text(item.resource)
                    .map_err(|error| CliError::failure(error.to_string()))?;
                let replaced = apply_single_replacement(&current, old, new)?;
                let changed = session
                    .engine_mut()
                    .set_document_text(item.resource, &replaced, now())
                    .map_err(|error| CliError::failure(error.to_string()))?;
                if changed {
                    block(session.sync(timeout))?;
                }
                Ok(json!({
                    "id": encode_id(&item.resource),
                    "title": item.title,
                    "changed": changed,
                }))
            }
            "replace_document" => {
                if session.engine().level() != ShareLevel::Edit {
                    return Err(CliError::failure("this share link does not allow editing"));
                }
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `text`"))?;
                let item = resolve_document(session.engine(), doc)?;
                let changed = session
                    .engine_mut()
                    .set_document_text(item.resource, text, now())
                    .map_err(|error| CliError::failure(error.to_string()))?;
                if changed {
                    block(session.sync(timeout))?;
                }
                Ok(json!({
                    "id": encode_id(&item.resource),
                    "title": item.title,
                    "changed": changed,
                }))
            }
            other => Err(CliError::usage(format!("unknown tool: {other}"))),
        }
    })();

    match result {
        Ok(value) => json!({
            "content": [{ "type": "text", "text": value.to_string() }],
            "structuredContent": value,
            "isError": false
        }),
        Err(error) => json!({
            "content": [{ "type": "text", "text": error.to_string() }],
            "isError": true
        }),
    }
}
