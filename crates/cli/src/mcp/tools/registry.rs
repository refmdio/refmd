//! Static MCP tool registry and JSON Schema definitions.

use serde_json::{Value, json};

use super::Tool;
use crate::mcp::access::Action;

/// The most items `list_documents` returns at once.
pub(super) const MAX_ITEMS: u64 = 5000;
/// The most results `search_documents` returns at once.
pub(super) const MAX_RESULTS: u64 = 100;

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
