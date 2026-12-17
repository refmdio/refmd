//! The tools of the MCP server (docs/mcp.md, section 2).

use base64ct::{Base64, Encoding as _};
use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::session::auth::encode_id;
use refmd_engine::{DocumentSummary, Engine, Id};
use serde_json::{Map, Value, json};

use super::access::{Access, Action};
use super::items;
use crate::commands::{self, now};
use crate::error::{CliError, ErrorKind};
use crate::path::{self, Path, Segment};
use crate::remote::Remote;

/// The most items `list_documents` returns at once.
const MAX_ITEMS: u64 = 5000;
/// The most results `search_documents` returns at once.
const MAX_RESULTS: u64 = 100;

/// A tool's definition.
pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// What the tool does to a workspace.
    pub action: Action,
    pub destructive: bool,
    pub idempotent: bool,
    /// Whether the user must confirm each call (docs/mcp.md, section 2).
    pub confirm: bool,
    pub input: fn() -> Value,
}

impl Tool {
    /// The tool as `tools/list` describes it.
    pub fn describe(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": (self.input)(),
            "annotations": {
                "title": self.title,
                "readOnlyHint": self.action == Action::Read,
                "destructiveHint": self.destructive,
                "idempotentHint": self.idempotent,
                "openWorldHint": false,
            },
        })
    }
}

const DOCUMENT: &str = "The document: its `uri` from a previous result, such as refmd://items/..., or its \
     path, such as `Notes/Projects/Plan`.";
const ITEM: &str = "The document or folder: its `uri` from a previous result, or its path.";
const PATH: &str = "A path: the workspace's name, then folder titles and the title, separated by `/`, such \
     as `Notes/Projects/Plan`. Write `\\/` for a slash inside a title.";

const CONFIRM: &str = "Set to true only after the user has confirmed this exact change in the \
     conversation. Clients that can ask the user themselves are asked instead, and this argument is \
     ignored.";

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// Every tool, in a stable order.
pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_workspaces",
        title: "List workspaces",
        description: "Lists the user's RefMD workspaces with their names and identifiers.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || schema(json!({}), &[]),
    },
    Tool {
        name: "list_documents",
        title: "List documents",
        description: "Lists the documents and folders of a workspace or folder, with their paths and URIs. \
                      Without arguments, lists every workspace's items.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "workspace": { "type": "string", "description": "The workspace's name." },
                    "folder": { "type": "string", "description": "A folder's path or URI, to list only what it contains." },
                    "recursive": { "type": "boolean", "default": true, "description": "Includes the contents of folders." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_ITEMS, "default": 500 },
                }),
                &[],
            )
        },
    },
    Tool {
        name: "search_documents",
        title: "Search documents",
        description: "Searches the titles and text of documents for a word or phrase, ignoring case, and \
                      returns the matching documents with an excerpt.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "query": { "type": "string", "minLength": 1, "description": "The word or phrase." },
                    "workspace": { "type": "string", "description": "The workspace's name, to search only it." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_RESULTS, "default": 20 },
                }),
                &["query"],
            )
        },
    },
    Tool {
        name: "read_document",
        title: "Read a document",
        description: "Returns a document's text, which is Markdown for Markdown documents.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({ "document": { "type": "string", "description": DOCUMENT } }),
                &["document"],
            )
        },
    },
    Tool {
        name: "create_document",
        title: "Create a document",
        description: "Creates a document at a path that does not exist yet (defaults to Markdown; set `type` for plugin document types such as `org.refmd.bases/base`).",
        action: Action::Edit,
        destructive: false,
        idempotent: false,
        confirm: false,
        input: || {
            schema(
                json!({
                    "path": { "type": "string", "description": PATH },
                    "text": { "type": "string", "default": "", "description": "The document's text." },
                    "type": { "type": "string", "description": "Optional document kind (defaults to `markdown`)." },
                    "create_folders": { "type": "boolean", "default": false, "description": "Creates missing folders on the path." },
                }),
                &["path"],
            )
        },
    },
    Tool {
        name: "edit_document",
        title: "Edit a document",
        description: "Changes parts of a document's text. Each edit replaces `old_text`, which must occur \
                      exactly once in the text as it is after the previous edits, with `new_text`. Include \
                      enough surrounding text to make `old_text` unique. Read the document first. Either \
                      every edit applies or none does.",
        action: Action::Edit,
        destructive: false,
        idempotent: false,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_text": { "type": "string", "minLength": 1 },
                                "new_text": { "type": "string" },
                            },
                            "required": ["old_text", "new_text"],
                            "additionalProperties": false,
                        },
                    },
                }),
                &["document", "edits"],
            )
        },
    },
    Tool {
        name: "replace_document",
        title: "Replace a document's text",
        description: "Replaces a document's whole text, after the user confirms it. Prefer edit_document \
                      for changes to parts of it; concurrent edits by others to the replaced parts are \
                      overwritten.",
        action: Action::Edit,
        destructive: true,
        idempotent: true,
        confirm: true,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "text": { "type": "string", "description": "The new Markdown text." },
                    "confirm": { "type": "boolean", "default": false, "description": CONFIRM },
                }),
                &["document", "text"],
            )
        },
    },
    Tool {
        name: "create_folder",
        title: "Create a folder",
        description: "Creates a folder at a path.",
        action: Action::Edit,
        destructive: false,
        idempotent: false,
        confirm: false,
        input: || {
            schema(
                json!({
                    "path": { "type": "string", "description": PATH },
                    "create_folders": { "type": "boolean", "default": false, "description": "Creates missing folders on the path and accepts an existing folder." },
                }),
                &["path"],
            )
        },
    },
    Tool {
        name: "move_item",
        title: "Move a document or folder",
        description: "Moves a document or folder into another folder of the same workspace, or to the top of \
                      the workspace when no destination is given.",
        action: Action::Edit,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "item": { "type": "string", "description": ITEM },
                    "destination": { "type": "string", "description": "The destination folder's path or URI, or the workspace's name for its top level." },
                }),
                &["item"],
            )
        },
    },
    Tool {
        name: "rename_item",
        title: "Rename a document or folder",
        description: "Gives a document or folder a new title.",
        action: Action::Edit,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "item": { "type": "string", "description": ITEM },
                    "title": { "type": "string", "minLength": 1, "description": "The new title, taken as it is." },
                }),
                &["item", "title"],
            )
        },
    },
    Tool {
        name: "trash_item",
        title: "Move to the trash",
        description: "Moves a document or folder, with everything in it, to the trash, from which the user can \
                      restore it, after the user confirms it.",
        action: Action::Delete,
        destructive: true,
        idempotent: true,
        confirm: true,
        input: || {
            schema(
                json!({
                    "item": { "type": "string", "description": ITEM },
                    "confirm": { "type": "boolean", "default": false, "description": CONFIRM },
                }),
                &["item"],
            )
        },
    },
    Tool {
        name: "get_tags",
        title: "Get document tags",
        description: "Returns the tags assigned to a document.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({ "document": { "type": "string", "description": DOCUMENT } }),
                &["document"],
            )
        },
    },
    Tool {
        name: "set_tags",
        title: "Set document tags",
        description: "Replaces the explicit tags assigned to a document.",
        action: Action::Edit,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Tag names (leading `#` is optional)."
                    },
                }),
                &["document", "tags"],
            )
        },
    },
    Tool {
        name: "list_workspace_tags",
        title: "List workspace tags",
        description: "Lists every tag used in a workspace with the number of documents using each tag.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({ "workspace": { "type": "string", "description": "The workspace's name or @id." } }),
                &["workspace"],
            )
        },
    },
    Tool {
        name: "list_comments",
        title: "List document comments",
        description: "Lists comment threads on a document.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({ "document": { "type": "string", "description": DOCUMENT } }),
                &["document"],
            )
        },
    },
    Tool {
        name: "post_comment",
        title: "Post a comment",
        description: "Posts a new comment thread on a document or replies to an existing thread.",
        action: Action::Comment,
        destructive: false,
        idempotent: false,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "text": { "type": "string", "minLength": 1, "description": "Comment text." },
                    "thread": { "type": "string", "description": "Optional thread @id to reply to." },
                }),
                &["document", "text"],
            )
        },
    },
    Tool {
        name: "resolve_comment_thread",
        title: "Resolve or reopen a comment thread",
        description: "Marks a comment thread resolved or reopens it.",
        action: Action::Comment,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "thread": { "type": "string", "description": "Thread @id from list_comments." },
                    "resolved": { "type": "boolean", "default": true, "description": "True to resolve, false to reopen." },
                }),
                &["document", "thread"],
            )
        },
    },
    Tool {
        name: "list_attachments",
        title: "List document attachments",
        description: "Lists encrypted attachments registered on a document.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({ "document": { "type": "string", "description": DOCUMENT } }),
                &["document"],
            )
        },
    },
    Tool {
        name: "get_attachment",
        title: "Read an attachment",
        description: "Reads a cached encrypted attachment's content as base64.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "attachment": { "type": "string", "description": "Attachment @id or relative path from list_attachments." },
                }),
                &["document", "attachment"],
            )
        },
    },
    Tool {
        name: "add_attachment",
        title: "Add an attachment",
        description: "Encrypts base64-encoded bytes and attaches them to a document, returning its relative Markdown path.",
        action: Action::Edit,
        destructive: false,
        idempotent: false,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "name": { "type": "string", "minLength": 1, "description": "Filename (e.g. diagram.png)." },
                    "content_base64": { "type": "string", "description": "Standard base64-encoded file bytes." },
                }),
                &["document", "name", "content_base64"],
            )
        },
    },
    Tool {
        name: "delete_attachment",
        title: "Delete an attachment",
        description: "Detaches an attachment from a document and cleans up unreferenced local cache chunks, after user confirmation.",
        action: Action::Edit,
        destructive: true,
        idempotent: true,
        confirm: true,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "attachment": { "type": "string", "description": "Attachment @id or relative path from list_attachments." },
                    "confirm": { "type": "boolean", "default": false, "description": CONFIRM },
                }),
                &["document", "attachment"],
            )
        },
    },
    Tool {
        name: "list_versions",
        title: "List document history versions",
        description: "Lists recorded CRDT versions of a document, newest first.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 },
                }),
                &["document"],
            )
        },
    },
    Tool {
        name: "get_version_text",
        title: "Read a past version",
        description: "Returns a document's text at a specific version (`peer:counter` from list_versions).",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "version": { "type": "string", "description": "Version identifier `<peer>:<counter>` from list_versions." },
                }),
                &["document", "version"],
            )
        },
    },
    Tool {
        name: "restore_version",
        title: "Restore a past version",
        description: "Restores a document to a past version as a new change, after user confirmation.",
        action: Action::Edit,
        destructive: true,
        idempotent: true,
        confirm: true,
        input: || {
            schema(
                json!({
                    "document": { "type": "string", "description": DOCUMENT },
                    "version": { "type": "string", "description": "Version identifier `<peer>:<counter>` from list_versions." },
                    "confirm": { "type": "boolean", "default": false, "description": CONFIRM },
                }),
                &["document", "version"],
            )
        },
    },
    Tool {
        name: "list_trash",
        title: "List trashed items",
        description: "Lists trashed documents and folders in a workspace or across all visible workspaces.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "workspace": { "type": "string", "description": "Optional workspace name or @id." },
                }),
                &[],
            )
        },
    },
    Tool {
        name: "restore_from_trash",
        title: "Restore from trash",
        description: "Restores a trashed document or folder by its URI or path.",
        action: Action::Edit,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({
                    "item": { "type": "string", "description": "The trashed item's URI from list_trash or its path." },
                }),
                &["item"],
            )
        },
    },
    Tool {
        name: "get_backlinks",
        title: "Get backlinks",
        description: "Lists documents in the workspace that link to the given document.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({ "document": { "type": "string", "description": DOCUMENT } }),
                &["document"],
            )
        },
    },
    Tool {
        name: "get_workspace_graph",
        title: "Get workspace link graph",
        description: "Returns nodes (documents with tags) and directed document-link edges for a workspace.",
        action: Action::Read,
        destructive: false,
        idempotent: true,
        confirm: false,
        input: || {
            schema(
                json!({ "workspace": { "type": "string", "description": "The workspace's name or @id." } }),
                &["workspace"],
            )
        },
    },
];

/// The tools offered within `access`.
pub fn offered(access: &Access) -> impl Iterator<Item = &'static Tool> {
    TOOLS.iter().filter(|tool| access.offers(tool.action))
}

/// The result of a tool.
pub struct Output {
    pub content: Vec<Value>,
    pub structured: Option<Value>,
    /// Document and character selection `(workspace, resource, anchor, head)` to
    /// advertise over live presence after this tool runs.
    pub presence: Option<(Id, Id, usize, usize)>,
    /// Resource URI modified by this tool, if any (for `resources/subscribe`).
    pub updated_uri: Option<String>,
}

impl Output {
    /// Structured data, with its JSON as the text content.
    fn data(value: Value) -> Self {
        Self {
            content: vec![text(&value.to_string())],
            structured: Some(value),
            presence: None,
            updated_uri: None,
        }
    }

    fn with_presence(mut self, workspace: Id, resource: Id, anchor: usize, head: usize) -> Self {
        self.presence = Some((workspace, resource, anchor, head));
        self
    }

    fn with_updated_uri(mut self, uri: String) -> Self {
        self.updated_uri = Some(uri);
        self
    }
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// Arguments of a tool call.
struct Arguments<'a>(&'a Map<String, Value>);

impl Arguments<'_> {
    fn string(&self, name: &str) -> Result<String, CliError> {
        self.optional_string(name)?
            .ok_or_else(|| CliError::usage(format!("`{name}` is required")))
    }

    fn optional_string(&self, name: &str) -> Result<Option<String>, CliError> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(CliError::usage(format!("`{name}` must be a string"))),
        }
    }

    fn boolean(&self, name: &str, default: bool) -> Result<bool, CliError> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(CliError::usage(format!("`{name}` must be true or false"))),
        }
    }

    fn limit(&self, default: u64, maximum: u64) -> Result<usize, CliError> {
        match self.0.get("limit") {
            None | Some(Value::Null) => Ok(default as usize),
            Some(value) => match value.as_u64() {
                Some(limit) if (1..=maximum).contains(&limit) => Ok(limit as usize),
                _ => Err(CliError::usage(format!(
                    "`limit` must be from 1 to {maximum}"
                ))),
            },
        }
    }
}

/// Runs the tools against an engine within a scope.
pub struct Runner<'a> {
    pub remote: &'a mut dyn Remote,
    pub access: &'a Access,
}

impl Runner<'_> {
    /// Calls the tool `name`, which must be offered.
    pub fn call(&mut self, name: &str, arguments: &Map<String, Value>) -> Result<Output, CliError> {
        let arguments = Arguments(arguments);
        match name {
            "list_workspaces" => self.list_workspaces(),
            "list_documents" => self.list_documents(&arguments),
            "search_documents" => self.search(&arguments),
            "read_document" => self.read(&arguments),
            "create_document" => self.create_document(&arguments),
            "edit_document" => self.edit(&arguments),
            "replace_document" => self.replace(&arguments),
            "create_folder" => self.create_folder(&arguments),
            "move_item" => self.move_item(&arguments),
            "rename_item" => self.rename(&arguments),
            "trash_item" => self.trash(&arguments),
            "get_tags" => self.get_tags(&arguments),
            "set_tags" => self.set_tags(&arguments),
            "list_workspace_tags" => self.list_workspace_tags(&arguments),
            "list_comments" => self.list_comments(&arguments),
            "post_comment" => self.post_comment(&arguments),
            "resolve_comment_thread" => self.resolve_comment_thread(&arguments),
            "list_attachments" => self.list_attachments(&arguments),
            "get_attachment" => self.get_attachment(&arguments),
            "add_attachment" => self.add_attachment(&arguments),
            "delete_attachment" => self.delete_attachment(&arguments),
            "list_versions" => self.list_versions(&arguments),
            "get_version_text" => self.get_version_text(&arguments),
            "restore_version" => self.restore_version(&arguments),
            "list_trash" => self.list_trash(&arguments),
            "restore_from_trash" => self.restore_from_trash(&arguments),
            "get_backlinks" => self.get_backlinks(&arguments),
            "get_workspace_graph" => self.get_workspace_graph(&arguments),
            _ => Err(CliError::usage(format!("unknown tool {name}"))),
        }
    }

    fn list_workspaces(&mut self) -> Result<Output, CliError> {
        let engine = self.remote.lock()?;
        let workspaces: Vec<Value> = self
            .access
            .workspaces(&engine)?
            .iter()
            .map(|summary| {
                json!({
                    "id": encode_id(&summary.workspace),
                    "name": summary.name,
                })
            })
            .collect();
        Ok(Output::data(json!({ "workspaces": workspaces })))
    }

    fn list_documents(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let limit = arguments.limit(500, MAX_ITEMS)?;
        let recursive = arguments.boolean("recursive", true)?;
        let engine = self.remote.lock()?;
        let roots: Vec<(Id, Option<Id>)> = match (
            arguments.optional_string("folder")?,
            arguments.optional_string("workspace")?,
        ) {
            (Some(folder), _) => vec![items::folder(&engine, self.access, &folder, Action::Read)?],
            (None, Some(workspace)) => {
                vec![(
                    items::workspace(&engine, self.access, &workspace, Action::Read)?,
                    None,
                )]
            }
            (None, None) => self
                .access
                .workspaces(&engine)?
                .into_iter()
                .map(|summary| (summary.workspace, None))
                .collect(),
        };
        let mut listed = Vec::new();
        let mut truncated = false;
        'roots: for (workspace, parent) in roots {
            let documents = engine.documents(workspace)?;
            let mut found = Vec::new();
            commands::collect(&documents, parent, recursive, &mut found);
            for item in found
                .into_iter()
                .filter(|item| self.access.sees_item(workspace, item.resource))
            {
                if listed.len() == limit {
                    truncated = true;
                    break 'roots;
                }
                listed.push(items::describe(&engine, workspace, &documents, &item));
            }
        }
        Ok(Output::data(
            json!({ "items": listed, "truncated": truncated }),
        ))
    }

    fn search(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let query = arguments.string("query")?;
        if query.trim().is_empty() {
            return Err(CliError::usage("`query` is empty"));
        }
        let limit = arguments.limit(20, MAX_RESULTS)?;
        let engine = self.remote.lock()?;
        let only = arguments
            .optional_string("workspace")?
            .map(|workspace| items::workspace(&engine, self.access, &workspace, Action::Read))
            .transpose()?;
        let mut results = Vec::new();
        // A tool's caller expects complete results, so every changed
        // document is indexed first.
        engine.index_documents()?;
        for hit in engine.search(query.trim())? {
            if !self.access.sees_item(hit.workspace, hit.resource)
                || only.is_some_and(|only| only != hit.workspace)
            {
                continue;
            }
            let documents = engine.documents(hit.workspace)?;
            let Some(item) = documents.iter().find(|item| item.resource == hit.resource) else {
                continue;
            };
            let mut result = items::describe(&engine, hit.workspace, &documents, item);
            if let Some(snippet) = hit.snippet {
                result["excerpt"] = json!(snippet);
            } else {
                let text = engine
                    .document_text(hit.workspace, item.resource)
                    .unwrap_or_default();
                result["excerpt"] = json!(items::snippet(&text, query.trim()));
            }
            if let Some(line) = hit.line {
                result["line"] = json!(line);
            }
            results.push(result);
            if results.len() == limit {
                break;
            }
        }
        Ok(Output::data(json!({ "results": results })))
    }

    fn read(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let documents = engine.documents(workspace)?;
        let text = engine.document_text(workspace, item.resource)?;
        let mut metadata = items::describe(&engine, workspace, &documents, &item);
        metadata["characters"] = json!(text.chars().count());
        Ok(Output {
            content: vec![self::text(&metadata.to_string()), self::text(&text)],
            structured: Some(json!({ "document": metadata, "text": text })),
            presence: Some((workspace, item.resource, 0, 0)),
            updated_uri: None,
        })
    }

    /// Sends a change to the server. A change that cannot be sent now stays
    /// on this device and is sent later, so it is reported as a warning.
    fn send(&mut self) -> Vec<String> {
        match self.remote.sync() {
            Ok(warnings) => warnings,
            Err(error)
                if error.kind == ErrorKind::Offline || error.kind == ErrorKind::SignedOut =>
            {
                vec![format!(
                    "the change is kept on this device and sent later: {error}"
                )]
            }
            Err(error) => vec![error.message],
        }
    }

    /// The description of an item after a change, with the warnings of
    /// sending it.
    fn changed(
        &mut self,
        workspace: Id,
        resource: Id,
        mut extra: Map<String, Value>,
    ) -> Result<Output, CliError> {
        let warnings = self.send();
        let engine = self.remote.lock()?;
        let documents = engine.all_documents(workspace)?;
        let mut value = documents
            .iter()
            .find(|item| item.resource == resource)
            .map(|item| items::describe(&engine, workspace, &documents, item))
            .unwrap_or_else(|| json!({ "uri": items::uri(workspace, resource) }));
        if let Value::Object(object) = &mut value {
            object.append(&mut extra);
            if !warnings.is_empty() {
                object.insert("warnings".into(), json!(warnings));
            }
        }
        Ok(Output::data(value).with_updated_uri(items::uri(workspace, resource)))
    }

    /// Checks a change to an item that a share link may expose.
    fn check_shared_item(
        &self,
        engine: &Engine,
        workspace: Id,
        resource: Id,
        reference: &str,
    ) -> Result<(), CliError> {
        let documents = engine.documents(workspace)?;
        let level = items::shared_by(engine, workspace, &documents, Some(resource));
        self.access.check_shared(level, reference)
    }

    /// Checks creating an item at `path`, in the deepest folder on it that
    /// exists, which a share link may expose.
    fn check_shared_place(
        &self,
        engine: &Engine,
        workspace: Id,
        path: &Path,
        reference: &str,
    ) -> Result<(), CliError> {
        let place = items::existing_parent(engine, workspace, path)?;
        let documents = engine.documents(workspace)?;
        let level = items::shared_by(engine, workspace, &documents, place);
        self.access.check_shared(level, reference)
    }

    /// The question to ask the user before calling a tool that needs
    /// confirmation. Fails, without asking, if the call would fail anyway.
    pub fn question(
        &mut self,
        name: &str,
        arguments: &Map<String, Value>,
    ) -> Result<String, CliError> {
        let arguments = Arguments(arguments);
        let engine = self.remote.lock()?;
        match name {
            "replace_document" => {
                let reference = arguments.string("document")?;
                arguments.string("text")?;
                let (workspace, item) =
                    items::document(&engine, self.access, &reference, Action::Edit)?;
                self.check_shared_item(&engine, workspace, item.resource, &reference)?;
                let documents = engine.documents(workspace)?;
                let shown = items::describe(&engine, workspace, &documents, &item);
                Ok(format!(
                    "Replace the whole text of {}? Its current text is overwritten.",
                    shown["path"].as_str().unwrap_or(&reference)
                ))
            }
            "trash_item" => {
                let reference = arguments.string("item")?;
                let (workspace, item) =
                    items::item(&engine, self.access, &reference, Action::Delete)?;
                let documents = engine.documents(workspace)?;
                let shown = items::describe(&engine, workspace, &documents, &item);
                let path = shown["path"].as_str().unwrap_or(&reference);
                Ok(if item.kind == KIND_FOLDER {
                    format!("Move the folder {path}, with everything in it, to the trash?")
                } else {
                    format!("Move {path} to the trash?")
                })
            }
            "restore_version" => {
                let reference = arguments.string("document")?;
                let version = arguments.string("version")?;
                let (workspace, item) =
                    items::document(&engine, self.access, &reference, Action::Edit)?;
                self.check_shared_item(&engine, workspace, item.resource, &reference)?;
                let documents = engine.documents(workspace)?;
                let shown = items::describe(&engine, workspace, &documents, &item);
                Ok(format!(
                    "Restore {} to version {version}? Current text will be replaced as a new change.",
                    shown["path"].as_str().unwrap_or(&reference)
                ))
            }
            "delete_attachment" => {
                let reference = arguments.string("document")?;
                let wanted = arguments.string("attachment")?;
                let (workspace, item) =
                    items::document(&engine, self.access, &reference, Action::Edit)?;
                self.check_shared_item(&engine, workspace, item.resource, &reference)?;
                let map = engine.document_attachments(workspace, item.resource)?;
                let (rel_path, _) = resolve_attachment_ref(&map, &wanted)?;
                let documents = engine.documents(workspace)?;
                let shown = items::describe(&engine, workspace, &documents, &item);
                Ok(format!(
                    "Remove attachment {rel_path} from {}?",
                    shown["path"].as_str().unwrap_or(&reference)
                ))
            }
            _ => Err(CliError::usage(format!("{name} needs no confirmation"))),
        }
    }

    fn create_document(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let target = arguments.string("path")?;
        let text = arguments.optional_string("text")?.unwrap_or_default();
        let doc_type = arguments.optional_string("type")?;
        let kind = doc_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(KIND_MARKDOWN);
        if kind == KIND_FOLDER {
            return Err(CliError::usage("use create_folder to create a folder"));
        }
        let create_folders = arguments.boolean("create_folders", false)?;
        let parsed = Path::parse(&target)?;
        let (workspace, resource, head) = {
            let mut engine = self.remote.lock()?;
            let workspace = items::visible_workspace(&engine, self.access, &parsed, &target)?;
            items::check(&engine, self.access, workspace, None, Action::Edit, &target)?;
            let anchored = items::anchored(&parsed, workspace);
            self.check_shared_place(&engine, workspace, &anchored, &target)?;
            let (workspace, parent, last) =
                commands::parent_of(&mut engine, &anchored, create_folders)?;
            let documents = engine.documents(workspace)?;
            if path::find_child(&documents, parent, last)?.is_some() {
                return Err(CliError::usage(format!(
                    "{target} already exists; use edit_document or replace_document to change it"
                )));
            }
            let Segment::Title(title) = last else {
                return Err(CliError::usage(
                    "give the new document's title, not an identifier",
                ));
            };
            let resource = engine.create_document(workspace, title, kind, parent, now())?;
            engine.set_document_text(workspace, resource, &text, now())?;
            (workspace, resource, text.chars().count())
        };
        Ok(self
            .changed(workspace, resource, Map::new())?
            .with_presence(workspace, resource, 0, head))
    }

    fn edit(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let edits = match arguments.0.get("edits") {
            Some(Value::Array(edits)) if !edits.is_empty() => edits,
            _ => return Err(CliError::usage("`edits` must list at least one edit")),
        };
        let (workspace, resource, anchor, head) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let mut text = engine.document_text(workspace, item.resource)?;
            let mut last_range = (0usize, 0usize);
            for (index, edit) in edits.iter().enumerate() {
                let number = index + 1;
                let (Some(old), Some(new)) = (
                    edit.get("old_text").and_then(Value::as_str),
                    edit.get("new_text").and_then(Value::as_str),
                ) else {
                    return Err(CliError::usage(format!(
                        "edit {number} needs the strings `old_text` and `new_text`"
                    )));
                };
                if old.is_empty() {
                    return Err(CliError::usage(format!(
                        "edit {number} has an empty `old_text`"
                    )));
                }
                let found: Vec<usize> = text
                    .match_indices(old)
                    .map(|(position, _)| position)
                    .collect();
                match found.as_slice() {
                    [position] => {
                        let start_chars = text[..*position].chars().count();
                        let end_chars = start_chars + new.chars().count();
                        text.replace_range(*position..position + old.len(), new);
                        last_range = (start_chars, end_chars);
                    }
                    [] => {
                        return Err(CliError::usage(format!(
                            "edit {number}: `old_text` does not occur in the document; read it again and copy \
                             the text exactly; no edit was applied"
                        )));
                    }
                    several => {
                        return Err(CliError::usage(format!(
                            "edit {number}: `old_text` occurs {} times; include more surrounding text; no \
                             edit was applied",
                            several.len()
                        )));
                    }
                }
            }
            engine.set_document_text(workspace, item.resource, &text, now())?;
            (workspace, item.resource, last_range.0, last_range.1)
        };
        let mut extra = Map::new();
        extra.insert("edits".into(), json!(edits.len()));
        Ok(self
            .changed(workspace, resource, extra)?
            .with_presence(workspace, resource, anchor, head))
    }

    fn replace(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let text = arguments.string("text")?;
        let (workspace, resource, changed, head) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let changed = engine.set_document_text(workspace, item.resource, &text, now())?;
            (workspace, item.resource, changed, text.chars().count())
        };
        let mut extra = Map::new();
        extra.insert("changed".into(), json!(changed));
        Ok(self
            .changed(workspace, resource, extra)?
            .with_presence(workspace, resource, 0, head))
    }

    fn create_folder(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let target = arguments.string("path")?;
        let create_folders = arguments.boolean("create_folders", false)?;
        let parsed = Path::parse(&target)?;
        let (workspace, folder) = {
            let mut engine = self.remote.lock()?;
            let workspace = items::visible_workspace(&engine, self.access, &parsed, &target)?;
            items::check(&engine, self.access, workspace, None, Action::Edit, &target)?;
            let anchored = items::anchored(&parsed, workspace);
            self.check_shared_place(&engine, workspace, &anchored, &target)?;
            let (workspace, parent, last) =
                commands::parent_of(&mut engine, &anchored, create_folders)?;
            let documents = engine.documents(workspace)?;
            let folder = match path::find_child(&documents, parent, last)? {
                Some(item) if item.kind == KIND_FOLDER && create_folders => item.resource,
                Some(_) => return Err(CliError::usage(format!("{target} already exists"))),
                None => {
                    let Segment::Title(title) = last else {
                        return Err(CliError::usage(
                            "give the new folder's title, not an identifier",
                        ));
                    };
                    engine.create_document(workspace, title, KIND_FOLDER, parent, now())?
                }
            };
            (workspace, folder)
        };
        self.changed(workspace, folder, Map::new())
    }

    fn move_item(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let destination = arguments.optional_string("destination")?;
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) = items::item(&engine, self.access, &reference, Action::Edit)?;
            let parent = match &destination {
                None => None,
                Some(destination) => {
                    let (target, parent) =
                        items::folder(&engine, self.access, destination, Action::Edit)?;
                    if target != workspace {
                        return Err(CliError::usage("items move only within their workspace"));
                    }
                    let documents = engine.documents(workspace)?;
                    let level = items::shared_by(&engine, workspace, &documents, parent);
                    self.access.check_shared(level, destination)?;
                    parent
                }
            };
            engine.move_document(workspace, item.resource, parent, now())?;
            (workspace, item.resource)
        };
        self.changed(workspace, resource, Map::new())
    }

    fn rename(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let title = arguments.string("title")?;
        if title.trim().is_empty() {
            return Err(CliError::usage("`title` is empty"));
        }
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) = items::item(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            engine.rename_document(workspace, item.resource, &title, now())?;
            (workspace, item.resource)
        };
        self.changed(workspace, resource, Map::new())
    }

    fn trash(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let (workspace, item) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item): (Id, DocumentSummary) =
                items::item(&engine, self.access, &reference, Action::Delete)?;
            engine.trash_document(workspace, item.resource, now())?;
            (workspace, item)
        };
        let mut extra = Map::new();
        extra.insert("trashed".into(), json!(true));
        if item.kind == KIND_FOLDER {
            extra.insert("folder".into(), json!(true));
        }
        self.changed(workspace, item.resource, extra)
    }

    fn get_tags(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let tags = engine.document_tags(workspace, item.resource)?;
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "tags": tags,
        })))
    }

    fn set_tags(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let tags: Vec<String> = match arguments.0.get("tags") {
            Some(Value::Array(list)) => list
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| CliError::usage("`tags` entries must be strings"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(CliError::usage("`tags` must be an array of strings")),
        };
        let (workspace, resource, saved) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            engine.set_document_tags(workspace, item.resource, &tags, now())?;
            let saved = engine.document_tags(workspace, item.resource)?;
            (workspace, item.resource, saved)
        };
        let mut extra = Map::new();
        extra.insert("tags".into(), json!(saved));
        self.changed(workspace, resource, extra)
    }

    fn list_workspace_tags(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("workspace")?;
        let engine = self.remote.lock()?;
        let workspace = items::workspace(&engine, self.access, &reference, Action::Read)?;
        let tags: Vec<Value> = if self.access.is_restricted() {
            let mut counts: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            for doc in engine.documents(workspace)? {
                if doc.kind == KIND_FOLDER || !self.access.sees_item(workspace, doc.resource) {
                    continue;
                }
                for tag in engine.document_tags(workspace, doc.resource)? {
                    *counts.entry(tag).or_insert(0) += 1;
                }
            }
            counts
                .into_iter()
                .map(|(tag, count)| json!({ "tag": tag, "count": count }))
                .collect()
        } else {
            engine
                .workspace_tags(workspace)?
                .into_iter()
                .map(|(tag, count)| json!({ "tag": tag, "count": count }))
                .collect()
        };
        Ok(Output::data(json!({
            "workspace": encode_id(&workspace),
            "tags": tags,
        })))
    }

    fn list_comments(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let threads: Vec<Value> = engine
            .comments(workspace, item.resource)?
            .into_iter()
            .map(|thread| {
                let comments: Vec<Value> = thread
                    .comments
                    .into_iter()
                    .map(|c| {
                        let author_name = c.author.and_then(|acct| {
                            engine
                                .member_display_name(acct)
                                .or_else(|| engine.member_email(acct))
                        });
                        json!({
                            "id": encode_id(&c.comment),
                            "author": c.author.as_ref().map(encode_id),
                            "author_name": author_name,
                            "mine": c.mine,
                            "created": c.created,
                            "edited": c.edited,
                            "deleted": c.deleted,
                            "text": c.text,
                        })
                    })
                    .collect();
                json!({
                    "id": encode_id(&thread.thread),
                    "resolved": thread.resolved,
                    "range": thread.range.map(|r| json!({ "start": r.start, "end": r.end })),
                    "comments": comments,
                })
            })
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "threads": threads,
        })))
    }

    fn post_comment(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let text = arguments.string("text")?;
        let thread = arguments
            .optional_string("thread")?
            .map(|raw| path::parse_id(&raw))
            .transpose()?;
        let (workspace, resource, comment_id, thread_id) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Comment)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let comment_id =
                engine.post_comment(workspace, item.resource, thread, None, &text, now())?;
            (
                workspace,
                item.resource,
                comment_id,
                thread.unwrap_or(comment_id),
            )
        };
        let mut extra = Map::new();
        extra.insert("comment_id".into(), json!(encode_id(&comment_id)));
        extra.insert("thread_id".into(), json!(encode_id(&thread_id)));
        self.changed(workspace, resource, extra)
    }

    fn resolve_comment_thread(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let thread = path::parse_id(&arguments.string("thread")?)?;
        let resolved = arguments.boolean("resolved", true)?;
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Comment)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            engine.resolve_thread(workspace, item.resource, thread, resolved, now())?;
            (workspace, item.resource)
        };
        let mut extra = Map::new();
        extra.insert("thread_id".into(), json!(encode_id(&thread)));
        extra.insert("resolved".into(), json!(resolved));
        self.changed(workspace, resource, extra)
    }

    fn list_attachments(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let attachments: Vec<Value> = engine
            .document_attachments(workspace, item.resource)?
            .into_iter()
            .map(|(rel_path, id)| {
                let status = engine.attachment_status(workspace, id).ok().flatten();
                json!({
                    "id": encode_id(&id),
                    "path": rel_path,
                    "chunks": status.as_ref().map_or(0, |s| s.chunks),
                    "size": status.and_then(|s| s.size),
                })
            })
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "attachments": attachments,
        })))
    }

    fn get_attachment(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let wanted = arguments.string("attachment")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let map = engine.document_attachments(workspace, item.resource)?;
        let (rel_path, attachment_id) = resolve_attachment_ref(&map, &wanted)?;
        let data = engine
            .attachment_data(workspace, attachment_id)?
            .ok_or_else(|| {
                CliError::not_found(
                    "attachment bytes are not cached locally yet; run `refmd sync` first",
                )
            })?;
        Ok(Output::data(json!({
            "id": encode_id(&attachment_id),
            "path": rel_path,
            "size": data.len(),
            "content_base64": Base64::encode_string(data.as_slice()),
        })))
    }

    fn add_attachment(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let name = arguments.string("name")?;
        let trimmed_name = name.trim();
        if trimmed_name.is_empty()
            || trimmed_name.len() > 255
            || trimmed_name.contains(['/', '\\', '\n', '\r', '\0'])
        {
            return Err(CliError::usage(
                "`name` must be a non-empty filename without path separators or control characters",
            ));
        }
        let content_b64 = arguments.string("content_base64")?;
        let trimmed_b64 = content_b64.trim();
        let max_b64_len = (refmd_engine::MAX_ATTACHMENT / 3 + 2) * 4;
        if trimmed_b64.len() > max_b64_len {
            return Err(CliError::usage("attachment exceeds maximum allowed size"));
        }
        let bytes = Base64::decode_vec(trimmed_b64)
            .map_err(|_| CliError::usage("`content_base64` is not valid base64"))?;
        let (workspace, resource, attachment_id, rel_path) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let (id, rel_path) = engine.add_named_attachment(
                workspace,
                item.resource,
                trimmed_name,
                &bytes,
                now(),
            )?;
            (workspace, item.resource, id, rel_path)
        };
        let mut extra = Map::new();
        extra.insert("attachment_id".into(), json!(encode_id(&attachment_id)));
        extra.insert("attachment_path".into(), json!(rel_path));
        extra.insert("bytes".into(), json!(bytes.len()));
        self.changed(workspace, resource, extra)
    }

    fn delete_attachment(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let wanted = arguments.string("attachment")?;
        let (workspace, resource, attachment_id, deleted) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let map = engine.document_attachments(workspace, item.resource)?;
            let (_, attachment_id) = resolve_attachment_ref(&map, &wanted)?;
            let deleted =
                engine.delete_attachment(workspace, item.resource, attachment_id, now())?;
            (workspace, item.resource, attachment_id, deleted)
        };
        let mut extra = Map::new();
        extra.insert("attachment_id".into(), json!(encode_id(&attachment_id)));
        extra.insert("deleted".into(), json!(deleted));
        self.changed(workspace, resource, extra)
    }

    fn list_versions(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let limit = arguments.limit(50, 200)?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let versions: Vec<Value> = engine
            .document_versions(workspace, item.resource)?
            .into_iter()
            .take(limit)
            .map(|v| {
                json!({
                    "version": format!("{}:{}", v.peer, v.counter),
                    "peer": v.peer,
                    "counter": v.counter,
                    "at": v.at,
                    "author": v.author.as_ref().map(encode_id),
                    "mine": v.mine,
                })
            })
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "versions": versions,
        })))
    }

    fn get_version_text(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let version_spec = arguments.string("version")?;
        let (peer, counter) = parse_version_spec(&version_spec)?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let version = engine
            .document_versions(workspace, item.resource)?
            .into_iter()
            .find(|v| v.peer == peer && v.counter == counter)
            .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
        let text = engine
            .document_text_at(workspace, item.resource, &version)?
            .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "version": version_spec,
            "at": version.at,
            "text": text,
        })))
    }

    fn restore_version(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let version_spec = arguments.string("version")?;
        let (peer, counter) = parse_version_spec(&version_spec)?;
        let (workspace, resource, changed) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) =
                items::document(&engine, self.access, &reference, Action::Edit)?;
            self.check_shared_item(&engine, workspace, item.resource, &reference)?;
            let version = engine
                .document_versions(workspace, item.resource)?
                .into_iter()
                .find(|v| v.peer == peer && v.counter == counter)
                .ok_or_else(|| CliError::not_found(format!("no version {version_spec}")))?;
            let changed = engine.restore_version(workspace, item.resource, &version, now())?;
            (workspace, item.resource, changed)
        };
        let mut extra = Map::new();
        extra.insert("version".into(), json!(version_spec));
        extra.insert("restored".into(), json!(changed));
        self.changed(workspace, resource, extra)
    }

    fn list_trash(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let engine = self.remote.lock()?;
        let workspaces: Vec<Id> = match arguments.optional_string("workspace")? {
            Some(ws) => vec![items::workspace(&engine, self.access, &ws, Action::Read)?],
            None => self
                .access
                .workspaces(&engine)?
                .into_iter()
                .map(|s| s.workspace)
                .collect(),
        };
        let mut trashed = Vec::new();
        for workspace in workspaces {
            let all = engine.all_documents(workspace)?;
            for item in engine.trashed_documents(workspace)? {
                if !self.access.sees_item(workspace, item.resource) {
                    continue;
                }
                let mut value = items::describe(&engine, workspace, &all, &item);
                value["trashed"] = json!(item.trashed);
                trashed.push(value);
            }
        }
        Ok(Output::data(json!({ "items": trashed })))
    }

    fn restore_from_trash(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("item")?;
        let (workspace, resource) = {
            let mut engine = self.remote.lock()?;
            let (workspace, item) = if let Some((workspace, id)) = items::parse_uri(&reference) {
                items::check(
                    &engine,
                    self.access,
                    workspace,
                    Some(id),
                    Action::Edit,
                    &reference,
                )?;
                let found = engine
                    .trashed_documents(workspace)?
                    .into_iter()
                    .find(|item| item.resource == id)
                    .ok_or_else(|| {
                        CliError::not_found(format!("{reference} is not in the trash"))
                    })?;
                (workspace, found)
            } else {
                let parsed = Path::parse(&reference)?;
                let workspace =
                    items::visible_workspace(&engine, self.access, &parsed, &reference)?;
                items::check(
                    &engine,
                    self.access,
                    workspace,
                    None,
                    Action::Read,
                    &reference,
                )?;
                match path::resolve_with_trash(&engine, &items::anchored(&parsed, workspace))? {
                    path::Target::Item { workspace, item } => {
                        items::check(
                            &engine,
                            self.access,
                            workspace,
                            Some(item.resource),
                            Action::Edit,
                            &reference,
                        )?;
                        (workspace, item)
                    }
                    path::Target::Workspace(_) => {
                        return Err(CliError::usage(format!(
                            "{reference} is a workspace; give a trashed document or folder"
                        )));
                    }
                }
            };
            if item.trashed.is_none() {
                return Err(CliError::usage(format!(
                    "{reference} is not in the trash itself; restore the folder that is"
                )));
            }
            let all_docs = engine.all_documents(workspace)?;
            let level = items::shared_by(&engine, workspace, &all_docs, Some(item.resource));
            self.access.check_shared(level, &reference)?;
            engine.restore_document(workspace, item.resource, now())?;
            (workspace, item.resource)
        };
        let mut extra = Map::new();
        extra.insert("restored".into(), json!(true));
        self.changed(workspace, resource, extra)
    }

    fn get_backlinks(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("document")?;
        let engine = self.remote.lock()?;
        let (workspace, item) = items::document(&engine, self.access, &reference, Action::Read)?;
        let documents = engine.documents(workspace)?;
        let backlinks: Vec<Value> = engine
            .backlinks(workspace, item.resource)?
            .into_iter()
            .filter(|doc| self.access.sees_item(workspace, doc.resource))
            .map(|doc| items::describe(&engine, workspace, &documents, &doc))
            .collect();
        Ok(Output::data(json!({
            "uri": items::uri(workspace, item.resource),
            "backlinks": backlinks,
        })))
    }

    fn get_workspace_graph(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let reference = arguments.string("workspace")?;
        let engine = self.remote.lock()?;
        let workspace = items::workspace(&engine, self.access, &reference, Action::Read)?;
        let graph = engine.workspace_graph(workspace)?;
        let nodes: Vec<Value> = graph
            .nodes
            .into_iter()
            .filter(|n| self.access.sees_item(workspace, n.resource))
            .map(|n| {
                json!({
                    "id": encode_id(&n.resource),
                    "uri": items::uri(workspace, n.resource),
                    "title": n.title,
                    "tags": n.tags,
                })
            })
            .collect();
        let edges: Vec<Value> = graph
            .edges
            .into_iter()
            .filter(|(from, to)| {
                self.access.sees_item(workspace, *from) && self.access.sees_item(workspace, *to)
            })
            .map(|(from, to)| {
                json!({
                    "from": encode_id(&from),
                    "to": encode_id(&to),
                })
            })
            .collect();
        Ok(Output::data(json!({
            "workspace": encode_id(&workspace),
            "nodes": nodes,
            "edges": edges,
        })))
    }
}

fn parse_version_spec(spec: &str) -> Result<(u64, i32), CliError> {
    let (peer, counter) = spec.trim().split_once(':').ok_or_else(|| {
        CliError::usage(format!(
            "invalid version {spec:?}; expected `<peer>:<counter>` from list_versions"
        ))
    })?;
    let peer = peer
        .parse::<u64>()
        .map_err(|_| CliError::usage(format!("invalid version peer in {spec:?}")))?;
    let counter = counter
        .parse::<i32>()
        .map_err(|_| CliError::usage(format!("invalid version counter in {spec:?}")))?;
    Ok((peer, counter))
}

fn resolve_attachment_ref(
    map: &std::collections::BTreeMap<String, Id>,
    wanted: &str,
) -> Result<(String, Id), CliError> {
    let trimmed = wanted.trim();
    if let Some(id) = map.get(trimmed) {
        return Ok((trimmed.to_owned(), *id));
    }
    if let Some(stripped) = trimmed.strip_prefix("./")
        && let Some(id) = map.get(stripped)
    {
        return Ok((stripped.to_owned(), *id));
    }
    if let Ok(parsed_id) = path::parse_id(trimmed)
        && let Some((rel, id)) = map.iter().find(|(_, id)| **id == parsed_id)
    {
        return Ok((rel.clone(), *id));
    }
    Err(CliError::not_found(format!(
        "no attachment matching {wanted:?}"
    )))
}
