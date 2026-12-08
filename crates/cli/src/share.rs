//! `refmd share`: read, edit, comment on, or serve via MCP the documents of a
//! share link as a guest, decrypting and signing locally in an isolated store.

use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand};
use refmd_engine::document::KIND_FOLDER;
use refmd_engine::guest::GuestEngine;
use refmd_engine::keystore::{KeyStorage, load_or_create};
use refmd_engine::session::auth::encode_id;
use refmd_engine::session::guest::GuestLinkSession;
use refmd_engine::session::run_blocking;
use refmd_engine::DocumentSummary;
use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::keys::ShareLinkUrl;
use refmd_protocol::wire::Id;
use serde_json::{Map, Value, json};

use crate::commands::{Report, now};
use crate::error::CliError;

#[derive(Args)]
pub struct ShareArgs {
    /// The share link URL (`https://host/s/<workspace>/<link>#<secret>`).
    #[arg(long, global = true, env = "REFMD_SHARE_LINK")]
    pub link: Option<String>,

    /// Password for a password-protected share link (`#p....`).
    #[arg(long, global = true, env = "REFMD_SHARE_PASSWORD")]
    pub password: Option<String>,

    /// Guest display name recorded with edits or comments (e.g. "AI Agent").
    #[arg(long, global = true, env = "REFMD_SHARE_NAME")]
    pub name: Option<String>,

    #[command(subcommand)]
    pub command: ShareCommand,
}

#[derive(Subcommand)]
pub enum ShareCommand {
    /// Shows the link's permission level, shared documents, and folders.
    Info,
    /// Prints a shared document's Markdown text.
    Read {
        /// Document title, path, or `@id` (optional for single-document links).
        doc: Option<String>,
    },
    /// Edits a shared document (requires an edit-level share link).
    Edit {
        /// Document title, path, or `@id` (optional for single-document links).
        doc: Option<String>,
        /// Exact text to replace (must occur once in the document).
        #[arg(long, requires = "new")]
        old: Option<String>,
        /// Replacement text for `--old`.
        #[arg(long, requires = "old")]
        new: Option<String>,
        /// Replaces the whole document with this text.
        #[arg(long, conflicts_with_all = ["old", "new", "replace_stdin"])]
        replace: Option<String>,
        /// Replaces the whole document with text read from standard input.
        #[arg(long, conflicts_with_all = ["old", "new", "replace"])]
        replace_stdin: bool,
    },
    /// Lists comment threads on a shared document.
    Comments {
        /// Document title, path, or `@id` (optional for single-document links).
        doc: Option<String>,
    },
    /// Posts a new comment or replies to a thread (requires comment or edit level).
    Comment {
        /// Comment text.
        text: String,
        /// Document title, path, or `@id` (optional for single-document links).
        #[arg(long)]
        doc: Option<String>,
        /// Thread identifier to reply to; omit to start a new thread.
        #[arg(long)]
        thread: Option<String>,
    },
    /// Serves this share link's documents over Model Context Protocol (stdio).
    Mcp,
}

pub fn run(
    args: ShareArgs,
    guest_root: PathBuf,
    keys: &dyn KeyStorage,
    timeout: Duration,
) -> Result<Report, CliError> {
    let raw_link = args
        .link
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CliError::usage("give the share link with --link <URL> or REFMD_SHARE_LINK")
        })?;
    let parsed = parse_link(raw_link, args.password.as_deref())?;
    let mut session = open_and_sync(&guest_root, keys, &parsed, timeout)?;
    if let Some(name) = args.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        maybe_set_display_name(&mut session, name, timeout)?;
    }

    match args.command {
        ShareCommand::Info => info_report(session.engine()),
        ShareCommand::Read { doc } => read_report(session.engine(), doc.as_deref()),
        ShareCommand::Edit {
            doc,
            old,
            new,
            replace,
            replace_stdin,
        } => {
            if session.engine().level() != ShareLevel::Edit {
                return Err(CliError::failure("this share link does not allow editing"));
            }
            let item = resolve_document(session.engine(), doc.as_deref())?;
            let current = session
                .engine()
                .document_text(item.resource)
                .map_err(|error| CliError::failure(error.to_string()))?;
            let next_text = if let (Some(old), Some(new)) = (old, new) {
                apply_single_replacement(&current, &old, &new)?
            } else if let Some(text) = replace {
                text
            } else if replace_stdin {
                let mut text = String::new();
                io::stdin().read_to_string(&mut text)?;
                text
            } else {
                return Err(CliError::usage(
                    "give --old and --new, --replace <TEXT>, or --replace-stdin",
                ));
            };
            let changed = session
                .engine_mut()
                .set_document_text(item.resource, &next_text, now())
                .map_err(|error| CliError::failure(error.to_string()))?;
            if changed {
                block(session.sync(timeout))?;
            }
            Ok(Report {
                text: if changed {
                    format!("Updated {}", item.title)
                } else {
                    format!("No changes to {}", item.title)
                },
                json: json!({
                    "id": encode_id(&item.resource),
                    "title": item.title,
                    "changed": changed,
                }),
                ..Report::default()
            })
        }
        ShareCommand::Comments { doc } => comments_report(session.engine(), doc.as_deref()),
        ShareCommand::Comment { text, doc, thread } => {
            if !session.engine().can_comment() {
                return Err(CliError::failure(
                    "this share link does not allow commenting",
                ));
            }
            let item = resolve_document(session.engine(), doc.as_deref())?;
            let thread_id = match thread.as_deref() {
                Some(raw) => Some(parse_id(raw)?),
                None => None,
            };
            let comment_id = session
                .engine_mut()
                .post_comment(item.resource, thread_id, None, &text, now())
                .map_err(|error| CliError::failure(error.to_string()))?;
            let resolved_thread = thread_id.unwrap_or(comment_id);
            block(session.sync(timeout))?;
            Ok(Report {
                text: format!(
                    "Posted comment {} on thread {}",
                    encode_id(&comment_id),
                    encode_id(&resolved_thread)
                ),
                json: json!({
                    "document_id": encode_id(&item.resource),
                    "thread": encode_id(&resolved_thread),
                    "comment": encode_id(&comment_id),
                }),
                ..Report::default()
            })
        }
        ShareCommand::Mcp => {
            serve_mcp(&mut session, timeout)?;
            Ok(Report {
                silent: true,
                ..Report::default()
            })
        }
    }
}

fn parse_link(raw: &str, password: Option<&str>) -> Result<ShareLinkUrl, CliError> {
    if ShareLinkUrl::is_password_protected(raw) {
        let password = password
            .filter(|pw| !pw.is_empty())
            .ok_or_else(|| {
                CliError::usage(
                    "this share link is password-protected; pass --password or REFMD_SHARE_PASSWORD",
                )
            })?;
        ShareLinkUrl::parse_with_password(raw, password)
            .map_err(|_| CliError::failure("wrong password or invalid share link"))
    } else {
        ShareLinkUrl::parse(raw).map_err(|_| CliError::usage("invalid share link URL"))
    }
}

fn block<T>(future: impl std::future::Future<Output = Result<T, String>>) -> Result<T, CliError> {
    run_blocking(future)
        .map_err(|error| CliError::failure(error.to_string()))?
        .map_err(CliError::failure)
}

fn open_and_sync(
    guest_root: &std::path::Path,
    keys: &dyn KeyStorage,
    url: &ShareLinkUrl,
    timeout: Duration,
) -> Result<GuestLinkSession, CliError> {
    std::fs::create_dir_all(guest_root)?;
    let link_id = encode_id(&url.link);
    let db_path = guest_root.join(format!("{link_id}.sqlite"));
    let key_name = format!("guest.{link_id}");
    let db_key = load_or_create(keys, &key_name)
        .map_err(|error| CliError::failure(format!("database key: {error}")))?;
    let mut session = block(GuestLinkSession::open_path(&db_path, &db_key, url))?;
    block(session.sync(timeout))?;
    Ok(session)
}

fn maybe_set_display_name(
    session: &mut GuestLinkSession,
    name: &str,
    timeout: Duration,
) -> Result<(), CliError> {
    let current = session
        .engine()
        .display_name()
        .map_err(|error| CliError::failure(error.to_string()))?;
    if current.as_deref() == Some(name) {
        return Ok(());
    }
    session
        .engine_mut()
        .set_display_name(name, now())
        .map_err(|error| CliError::failure(error.to_string()))?;
    block(session.sync(timeout))?;
    Ok(())
}

fn level_name(level: ShareLevel) -> &'static str {
    match level {
        ShareLevel::View => "view",
        ShareLevel::Comment => "comment",
        ShareLevel::Edit => "edit",
    }
}

fn info_report(engine: &GuestEngine) -> Result<Report, CliError> {
    let items = engine
        .documents()
        .map_err(|error| CliError::failure(error.to_string()))?;
    let docs: Vec<&DocumentSummary> = items
        .iter()
        .filter(|item| item.trashed.is_none() && item.kind != KIND_FOLDER)
        .collect();
    let folders: Vec<&DocumentSummary> = items
        .iter()
        .filter(|item| item.trashed.is_none() && item.kind == KIND_FOLDER)
        .collect();
    let mut lines = vec![format!("Level: {}", level_name(engine.level()))];
    for doc in &docs {
        lines.push(format!("  {}  @{}", doc.title, encode_id(&doc.resource)));
    }
    let json = json!({
        "workspace": encode_id(&engine.workspace()),
        "link": encode_id(&engine.link()),
        "level": level_name(engine.level()),
        "can_comment": engine.can_comment(),
        "can_edit": engine.level() == ShareLevel::Edit,
        "documents": docs.iter().map(|doc| json!({
            "id": encode_id(&doc.resource),
            "title": doc.title,
            "kind": doc.kind,
        })).collect::<Vec<_>>(),
        "folders": folders.iter().map(|folder| json!({
            "id": encode_id(&folder.resource),
            "title": folder.title,
        })).collect::<Vec<_>>(),
    });
    Ok(Report {
        text: lines.join("\n"),
        json,
        ..Report::default()
    })
}

fn read_report(engine: &GuestEngine, doc: Option<&str>) -> Result<Report, CliError> {
    let item = resolve_document(engine, doc)?;
    let text = engine
        .document_text(item.resource)
        .map_err(|error| CliError::failure(error.to_string()))?;
    Ok(Report {
        text: text.clone(),
        json: json!({
            "id": encode_id(&item.resource),
            "title": item.title,
            "text": text,
        }),
        ..Report::default()
    })
}

fn comments_report(engine: &GuestEngine, doc: Option<&str>) -> Result<Report, CliError> {
    let item = resolve_document(engine, doc)?;
    let threads = engine
        .comments(item.resource)
        .map_err(|error| CliError::failure(error.to_string()))?;
    let mut lines = Vec::new();
    let mut json_threads = Vec::new();
    for thread in &threads {
        let status = if thread.resolved { "resolved" } else { "open" };
        lines.push(format!(
            "Thread @{} ({status}):",
            encode_id(&thread.thread)
        ));
        let mut json_comments = Vec::new();
        for comment in &thread.comments {
            let author = comment
                .guest_name
                .as_deref()
                .unwrap_or(if comment.mine { "you" } else { "member" });
            lines.push(format!("  [{author}] {}", comment.text));
            json_comments.push(json!({
                "id": encode_id(&comment.comment),
                "author": author,
                "mine": comment.mine,
                "text": comment.text,
                "created": comment.created,
            }));
        }
        json_threads.push(json!({
            "thread": encode_id(&thread.thread),
            "resolved": thread.resolved,
            "comments": json_comments,
        }));
    }
    Ok(Report {
        text: if lines.is_empty() {
            "No comments.".to_owned()
        } else {
            lines.join("\n")
        },
        json: json!({
            "document_id": encode_id(&item.resource),
            "title": item.title,
            "threads": json_threads,
        }),
        ..Report::default()
    })
}

fn resolve_document(engine: &GuestEngine, query: Option<&str>) -> Result<DocumentSummary, CliError> {
    let docs: Vec<DocumentSummary> = engine
        .documents()
        .map_err(|error| CliError::failure(error.to_string()))?
        .into_iter()
        .filter(|item| item.trashed.is_none() && item.kind != KIND_FOLDER)
        .collect();
    if docs.is_empty() {
        return Err(CliError::failure(
            "no documents are available through this share link",
        ));
    }
    let Some(query) = query.map(str::trim).filter(|q| !q.is_empty()) else {
        if docs.len() == 1 {
            return Ok(docs.into_iter().next().expect("checked length 1"));
        }
        let listing = docs
            .iter()
            .map(|doc| format!("{} (@{})", doc.title, encode_id(&doc.resource)))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(CliError::usage(format!(
            "multiple documents are shared; specify one of: {listing}"
        )));
    };
    let bare_id = query.strip_prefix('@').unwrap_or(query);
    if let Some(found) = docs.iter().find(|doc| encode_id(&doc.resource) == bare_id) {
        return Ok(found.clone());
    }
    if let Some(found) = docs.iter().find(|doc| doc.title == query) {
        return Ok(found.clone());
    }
    let lower = query.to_lowercase();
    let matches: Vec<&DocumentSummary> = docs
        .iter()
        .filter(|doc| doc.title.to_lowercase() == lower)
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    Err(CliError::failure(format!(
        "no shared document matched `{query}`"
    )))
}

fn apply_single_replacement(current: &str, old: &str, new: &str) -> Result<String, CliError> {
    if old.is_empty() {
        return Err(CliError::usage("`--old` must not be empty"));
    }
    let count = current.matches(old).count();
    match count {
        0 => Err(CliError::failure(
            "`--old` text was not found in the document",
        )),
        1 => Ok(current.replacen(old, new, 1)),
        n => Err(CliError::failure(format!(
            "`--old` text matched {n} places; include more surrounding context so it matches once"
        ))),
    }
}

fn parse_id(raw: &str) -> Result<Id, CliError> {
    use base64ct::{Base64UrlUnpadded, Encoding};
    let bare = raw.strip_prefix('@').unwrap_or(raw);
    let bytes = Base64UrlUnpadded::decode_vec(bare)
        .map_err(|_| CliError::usage(format!("invalid identifier `{raw}`")))?;
    let array: [u8; 16] = bytes
        .try_into()
        .map_err(|_| CliError::usage(format!("invalid identifier `{raw}`")))?;
    Ok(Id(array))
}

/// Minimal stdio MCP server scoped strictly to one share link.
fn serve_mcp(session: &mut GuestLinkSession, timeout: Duration) -> Result<(), CliError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => {
                write_json_line(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": "parse error" }
                    }),
                )?;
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
        let response = match handle_mcp_request(session, timeout, method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, msg)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": msg }
            }),
        };
        write_json_line(&mut out, &response)?;
    }
    Ok(())
}

fn write_json_line(out: &mut impl Write, value: &Value) -> io::Result<()> {
    let mut text = value.to_string();
    text.push('\n');
    out.write_all(text.as_bytes())?;
    out.flush()
}

fn handle_mcp_request(
    session: &mut GuestLinkSession,
    timeout: Duration,
    method: &str,
    params: &Value,
) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-11-25");
            Ok(json!({
                "protocolVersion": requested,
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
        "tools/list" => Ok(json!({ "tools": mcp_tools(session.engine()) })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or((-32602, "missing tool name".to_owned()))?;
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            Ok(call_mcp_tool(session, timeout, name, &args))
        }
        "resources/list" => {
            let _ = run_blocking(session.sync(timeout));
            let items = session
                .engine()
                .documents()
                .map_err(|error| (-32603, error.to_string()))?;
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
                .ok_or((-32602, "missing uri".to_owned()))?;
            let id_str = uri
                .strip_prefix("refmd-share://document/")
                .ok_or((-32602, "unsupported resource uri".to_owned()))?;
            let _ = run_blocking(session.sync(timeout));
            let item = resolve_document(session.engine(), Some(id_str))
                .map_err(|error| (-32602, error.to_string()))?;
            let text = session
                .engine()
                .document_text(item.resource)
                .map_err(|error| (-32603, error.to_string()))?;
            Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/markdown",
                    "text": text,
                }]
            }))
        }
        _ => Err((-32601, format!("method not found: {method}"))),
    }
}

fn mcp_tools(engine: &GuestEngine) -> Vec<Value> {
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

fn call_mcp_tool(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_replacement_requires_unique_match() {
        let updated = apply_single_replacement("hello world", "world", "RefMD").unwrap();
        assert_eq!(updated, "hello RefMD");
        assert!(apply_single_replacement("a a", "a", "b").is_err());
        assert!(apply_single_replacement("hello", "missing", "x").is_err());
        assert!(apply_single_replacement("hello", "", "x").is_err());
    }
}
