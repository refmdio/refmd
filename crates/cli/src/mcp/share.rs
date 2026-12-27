//! Stdio MCP server scoped strictly to one share link (`refmd share mcp`).
//!
//! Shares the newline-delimited JSON-RPC 2.0 transport and protocol constants
//! of [`crate::mcp`].

use std::io::{self, BufRead, Write};
use std::time::Duration;

use refmd_engine::document::KIND_FOLDER;
use refmd_engine::guest::GuestEngine;
use refmd_engine::session::auth::encode_id;
use refmd_protocol::authorization::ShareLevel;
use serde_json::{Map, Value, json};

use super::{
    Connection, INTERNAL_ERROR, INVALID_PARAMS, LEGACY, METHOD_NOT_FOUND, MODERN, PARSE_ERROR,
};
use crate::error::CliError;
use crate::share::{
    GuestSession, comment_report, comments_report, edit_report, info_report, read_report,
    replace_report, resolve_document,
};

/// Serves MCP requests for a single share-link session over standard input and
/// output.
pub fn serve(session: &mut dyn GuestSession, timeout: Duration) -> Result<(), CliError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_io(session, timeout, stdin.lock(), stdout.lock())
}

pub(crate) fn serve_io<R: BufRead, W: Write>(
    session: &mut dyn GuestSession,
    timeout: Duration,
    reader: R,
    writer: W,
) -> Result<(), CliError> {
    let mut connection = Connection::new(reader, writer);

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
        let Some(response) = handle_value(session, timeout, message) else {
            continue;
        };
        connection.send(&response)?;
    }
    Ok(())
}

/// Handles one parsed JSON-RPC message against a guest share-link session.
pub(crate) fn handle_value(
    session: &mut dyn GuestSession,
    timeout: Duration,
    message: Value,
) -> Option<Value> {
    let Some(id) = message.get("id").cloned() else {
        // Notification; no response.
        return None;
    };
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    Some(match handle_request(session, timeout, method, &params) {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, msg)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": msg }
        }),
    })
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
    session: &mut dyn GuestSession,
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
            session
                .sync_session(timeout)
                .map_err(|error| (INTERNAL_ERROR, error.to_string()))?;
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
            session
                .sync_session(timeout)
                .map_err(|error| (INTERNAL_ERROR, error.to_string()))?;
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
    session: &mut dyn GuestSession,
    timeout: Duration,
    name: &str,
    args: &Map<String, Value>,
) -> Value {
    let result = (|| -> Result<Value, CliError> {
        session.sync_session(timeout)?;
        let doc = args.get("doc").and_then(Value::as_str);
        match name {
            "list_documents" => Ok(info_report(session.engine())?.json),
            "read_document" => Ok(read_report(session.engine(), doc)?.json),
            "list_comments" => Ok(comments_report(session.engine(), doc)?.json),
            "add_comment" => {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `text`"))?;
                let thread = args.get("thread").and_then(Value::as_str);
                Ok(comment_report(session, timeout, doc, text, thread)?.json)
            }
            "edit_document" => {
                let old = args
                    .get("old_text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `old_text`"))?;
                let new = args
                    .get("new_text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `new_text`"))?;
                Ok(edit_report(session, timeout, doc, old, new)?.json)
            }
            "replace_document" => {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CliError::usage("missing `text`"))?;
                Ok(replace_report(session, timeout, doc, text)?.json)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{links_create, write};
    use crate::path::{self, Segment};
    use crate::remote::Remote;
    use crate::testing::{LocalGuest, device};

    fn make_guest(level: &str) -> (crate::testing::Local, LocalGuest) {
        let mut owner = device();
        write(&owner, "Notes/Doc", "hello world", false).unwrap();
        owner.sync().unwrap();
        let created = links_create(
            &owner,
            "Notes/Doc",
            level,
            None,
            None,
            "https://refmd.example",
        )
        .unwrap();
        owner.sync().unwrap();
        let ws = path::resolve_workspace(&owner.lock().unwrap(), &Segment::Title("Notes".into()))
            .unwrap();
        let link = path::parse_id(created.json["id"].as_str().unwrap()).unwrap();
        let guest = LocalGuest::join(&mut owner, ws, link);
        (owner, guest)
    }

    fn tool_names(resp: &Value) -> Vec<String> {
        resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn share_mcp_initialize_ping_framing_and_error_handling() {
        let (_owner, mut guest) = make_guest("view");
        let timeout = Duration::from_secs(5);

        // Drive serve_io with blank line, invalid JSON, notification, initialize, ping, unknown method.
        let input = [
            "",
            "{bad json",
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": MODERN } }).to_string(),
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }).to_string(),
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "initialize", "params": {} }).to_string(),
            &json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }).to_string(),
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "no/such" }).to_string(),
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        serve_io(&mut guest, timeout, input.as_bytes(), &mut output).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 6);
        assert_eq!(replies[0]["error"]["code"], PARSE_ERROR);
        assert_eq!(replies[1]["result"]["protocolVersion"], MODERN);
        assert_eq!(replies[1]["result"]["serverInfo"]["name"], "refmd-share");
        assert_eq!(replies[2]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(replies[3]["result"]["protocolVersion"], LEGACY[0]);
        assert_eq!(replies[4]["result"], json!({}));
        assert_eq!(replies[5]["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn share_mcp_gates_tools_by_share_level_and_enforces_refusal() {
        let timeout = Duration::from_secs(5);

        let (_o1, mut view_guest) = make_guest("view");
        let view_list = handle_value(
            &mut view_guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .unwrap();
        assert_eq!(
            tool_names(&view_list),
            ["list_documents", "read_document", "list_comments"]
        );
        // Attempting add_comment / edit_document on a view link returns isError = true.
        let denied_comment = handle_value(
            &mut view_guest,
            timeout,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "add_comment", "arguments": { "text": "nope" } }
            }),
        )
        .unwrap();
        assert_eq!(denied_comment["result"]["isError"], true);

        let (_o2, mut comment_guest) = make_guest("comment");
        let comment_list = handle_value(
            &mut comment_guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .unwrap();
        assert_eq!(
            tool_names(&comment_list),
            [
                "list_documents",
                "read_document",
                "list_comments",
                "add_comment"
            ]
        );
        let denied_edit = handle_value(
            &mut comment_guest,
            timeout,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "replace_document", "arguments": { "text": "nope" } }
            }),
        )
        .unwrap();
        assert_eq!(denied_edit["result"]["isError"], true);
    }

    #[test]
    fn share_mcp_edit_link_runs_all_tools_and_resources() {
        let (_owner, mut guest) = make_guest("edit");
        let timeout = Duration::from_secs(5);

        let list = handle_value(
            &mut guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .unwrap();
        assert_eq!(tool_names(&list).len(), 6);

        // list_documents & read_document.
        let docs = handle_value(
            &mut guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "list_documents" } }),
        )
        .unwrap();
        assert_eq!(docs["result"]["isError"], false);

        let read = handle_value(
            &mut guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "read_document" } }),
        )
        .unwrap();
        assert_eq!(read["result"]["structuredContent"]["text"], "hello world");

        // edit_document & replace_document.
        let edited = handle_value(
            &mut guest,
            timeout,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "edit_document",
                    "arguments": { "old_text": "world", "new_text": "RefMD" }
                }
            }),
        )
        .unwrap();
        assert_eq!(edited["result"]["isError"], false);
        assert_eq!(edited["result"]["structuredContent"]["changed"], true);

        let replaced = handle_value(
            &mut guest,
            timeout,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "replace_document",
                    "arguments": { "text": "# Fresh" }
                }
            }),
        )
        .unwrap();
        assert_eq!(replaced["result"]["isError"], false);

        // add_comment & list_comments.
        let commented = handle_value(
            &mut guest,
            timeout,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "add_comment", "arguments": { "text": "Great!" } }
            }),
        )
        .unwrap();
        assert_eq!(commented["result"]["isError"], false);
        let comments = handle_value(
            &mut guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "list_comments" } }),
        )
        .unwrap();
        assert_eq!(
            comments["result"]["structuredContent"]["threads"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // resources/list and resources/read.
        let res_list = handle_value(
            &mut guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 8, "method": "resources/list" }),
        )
        .unwrap();
        let uri = res_list["result"]["resources"][0]["uri"]
            .as_str()
            .unwrap()
            .to_owned();
        let res_read = handle_value(
            &mut guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 9, "method": "resources/read", "params": { "uri": uri } }),
        )
        .unwrap();
        assert_eq!(res_read["result"]["contents"][0]["text"], "# Fresh");

        // Error paths: missing tool name, unknown tool, missing required args, bad resource URI.
        assert_eq!(
            handle_value(
                &mut guest,
                timeout,
                json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {} }),
            )
            .unwrap()["error"]["code"],
            INVALID_PARAMS
        );
        assert_eq!(
            handle_value(
                &mut guest,
                timeout,
                json!({ "jsonrpc": "2.0", "id": 11, "method": "tools/call", "params": { "name": "nope" } }),
            )
            .unwrap()["result"]["isError"],
            true
        );
        assert_eq!(
            handle_value(
                &mut guest,
                timeout,
                json!({ "jsonrpc": "2.0", "id": 12, "method": "tools/call", "params": { "name": "add_comment", "arguments": {} } }),
            )
            .unwrap()["result"]["isError"],
            true
        );
        assert_eq!(
            handle_value(
                &mut guest,
                timeout,
                json!({ "jsonrpc": "2.0", "id": 13, "method": "resources/read", "params": { "uri": "http://bad" } }),
            )
            .unwrap()["error"]["code"],
            INVALID_PARAMS
        );
    }

    #[test]
    fn share_mcp_resources_propagate_sync_session_errors() {
        struct FailingGuestSession {
            inner: LocalGuest,
        }

        impl GuestSession for FailingGuestSession {
            fn engine(&self) -> &GuestEngine {
                self.inner.engine()
            }

            fn engine_mut(&mut self) -> &mut GuestEngine {
                self.inner.engine_mut()
            }

            fn sync_session(&mut self, _timeout: Duration) -> Result<(), CliError> {
                Err(CliError::failure("share link revoked"))
            }
        }

        let (_owner, mut guest) = make_guest("view");
        let timeout = Duration::from_secs(5);
        let initial_list = handle_value(
            &mut guest,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "resources/list" }),
        )
        .unwrap();
        let uri = initial_list["result"]["resources"][0]["uri"]
            .as_str()
            .unwrap()
            .to_owned();

        let mut failing = FailingGuestSession { inner: guest };

        let list_reply = handle_value(
            &mut failing,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }),
        )
        .unwrap();
        assert!(
            list_reply.get("error").is_some() && list_reply.get("result").is_none(),
            "resources/list must return error on sync_session failure: {list_reply}"
        );
        assert!(
            list_reply["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("share link revoked"),
            "{list_reply}"
        );

        let read_reply = handle_value(
            &mut failing,
            timeout,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": { "uri": uri } }),
        )
        .unwrap();
        assert!(
            read_reply.get("error").is_some() && read_reply.get("result").is_none(),
            "resources/read must return error on sync_session failure: {read_reply}"
        );
        assert!(
            read_reply["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("share link revoked"),
            "{read_reply}"
        );
    }
}
