//! The tools of the MCP server (docs/mcp.md, section 2).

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
        description: "Creates a Markdown document at a path that does not exist yet.",
        action: Action::Edit,
        destructive: false,
        idempotent: false,
        confirm: false,
        input: || {
            schema(
                json!({
                    "path": { "type": "string", "description": PATH },
                    "text": { "type": "string", "default": "", "description": "The document's Markdown text." },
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
}

impl Output {
    /// Structured data, with its JSON as the text content.
    fn data(value: Value) -> Self {
        Self {
            content: vec![text(&value.to_string())],
            structured: Some(value),
            presence: None,
        }
    }

    fn with_presence(mut self, workspace: Id, resource: Id, anchor: usize, head: usize) -> Self {
        self.presence = Some((workspace, resource, anchor, head));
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
            let text = engine
                .document_text(hit.workspace, item.resource)
                .unwrap_or_default();
            result["excerpt"] = json!(items::snippet(&text, query.trim()));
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
        Ok(Output::data(value))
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
            _ => Err(CliError::usage(format!("{name} needs no confirmation"))),
        }
    }

    fn create_document(&mut self, arguments: &Arguments<'_>) -> Result<Output, CliError> {
        let target = arguments.string("path")?;
        let text = arguments.optional_string("text")?.unwrap_or_default();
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
            let resource =
                engine.create_document(workspace, title, KIND_MARKDOWN, parent, now())?;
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
}
