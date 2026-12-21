//! The tools of the MCP server (docs/mcp.md, section 2).

mod collaboration;
mod documents;
mod registry;
mod workspace;

use refmd_engine::document::KIND_FOLDER;
use refmd_engine::{Engine, Id};
use serde_json::{Map, Value, json};

use super::access::{Access, Action};
use super::items;
use crate::error::{CliError, ErrorKind};
use crate::path::Path;
use crate::remote::Remote;

pub use registry::TOOLS;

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
    pub(super) fn data(value: Value) -> Self {
        Self {
            content: vec![text(&value.to_string())],
            structured: Some(value),
            presence: None,
            updated_uri: None,
        }
    }

    pub(super) fn with_presence(
        mut self,
        workspace: Id,
        resource: Id,
        anchor: usize,
        head: usize,
    ) -> Self {
        self.presence = Some((workspace, resource, anchor, head));
        self
    }

    pub(super) fn with_updated_uri(mut self, uri: String) -> Self {
        self.updated_uri = Some(uri);
        self
    }
}

pub(super) fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// Arguments of a tool call.
pub(super) struct Arguments<'a>(pub(super) &'a Map<String, Value>);

impl Arguments<'_> {
    pub(super) fn string(&self, name: &str) -> Result<String, CliError> {
        self.optional_string(name)?
            .ok_or_else(|| CliError::usage(format!("`{name}` is required")))
    }

    pub(super) fn optional_string(&self, name: &str) -> Result<Option<String>, CliError> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(CliError::usage(format!("`{name}` must be a string"))),
        }
    }

    pub(super) fn boolean(&self, name: &str, default: bool) -> Result<bool, CliError> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(CliError::usage(format!("`{name}` must be true or false"))),
        }
    }

    pub(super) fn limit(&self, default: u64, maximum: u64) -> Result<usize, CliError> {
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
    pub(super) fn changed(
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
    pub(super) fn check_shared_item(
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
    pub(super) fn check_shared_place(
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
                let (rel_path, _) = collaboration::resolve_attachment_ref(&map, &wanted)?;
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
}
