//! The host functions of plugins that use the engine (docs/plugins.md,
//! section 2.4): documents and folders, plugin data, and plugin secrets, with
//! the rules both clients apply, after the dispatcher of the plugin crate has
//! checked the plugin's grants. The desktop calls them from a plugin's
//! thread, the web client's engine worker for the page.
//!
//! Workspaces and documents are named by the base64url form of their
//! identifiers, `{workspace}` and `{workspace}.{resource}`, which are the same
//! on every device. Requests and results are the JSON of section 2.4:
//!
//! - `documents.list` and `folders.list`: `{"workspace"}`, optional;
//! - `document.get`: `{"document"}`;
//! - `document.create` and `folder.create`: `{"workspace", "parent", "title",
//!   "type", "text"}`;
//! - `document.edit`: `{"document"}` and either `{"text"}` or `{"start",
//!   "end", "insert"}` in UTF-8 bytes;
//! - `data.get` and `data.set`: `{"place"}`, and `{"value"}` to set;
//! - `credentials.get` and `credentials.set`: `{"name"}`, and `{"value"}` to
//!   set, `null` deleting it.

use std::collections::{BTreeMap, BTreeSet};

use base64ct::{Base64UrlUnpadded, Encoding as _};
use refmd_protocol::wire::{Id, Timestamp};
use serde_json::{Value, json};

use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::plugins::DataPlace;
use crate::{DocumentSummary, Engine, Error};

/// What a plugin may use during one request.
#[derive(Clone, Debug, Default)]
pub struct PluginScope {
    /// The plugin's identifier.
    pub plugin: String,
    /// The identifiers of the plugin's document types.
    pub types: Vec<String>,
    /// The workspaces whose documents the user lets the plugin read and
    /// change.
    pub workspaces: BTreeSet<Id>,
    /// The documents given to the plugin in the request, and the workspace
    /// shown, by its identifier, in which the plugin may use documents of
    /// its own types.
    pub context: BTreeSet<String>,
}

/// What a plugin opened in answer to the user, which the client shows once
/// the request is answered: a document, or one of the plugin's views, and
/// where (docs/plugins.md, section 2.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opening {
    Document { document: String, place: String },
    View { view: String, place: String },
}

impl Opening {
    /// As the web client's worker passes it to the page.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Document { document, place } => json!({ "document": document, "place": place }),
            Self::View { view, place } => json!({ "view": view, "place": place }),
        }
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let place = value["place"].as_str()?.to_owned();
        match (value["document"].as_str(), value["view"].as_str()) {
            (Some(document), None) => Some(Self::Document {
                document: document.to_owned(),
                place,
            }),
            (None, Some(view)) => Some(Self::View {
                view: view.to_owned(),
                place,
            }),
            _ => None,
        }
    }
}

/// The result of a host function.
#[derive(Clone, Debug, PartialEq)]
pub struct HostAnswer {
    pub value: Value,
    /// Whether the plugin changed documents or data, which must be sent.
    pub wrote: bool,
    /// Text inserted in a document given in the request, as at its caret:
    /// the document and the byte offset after the insertion (section 5.4).
    pub insertion: Option<(String, usize)>,
    /// What the plugin opened.
    pub opening: Option<Opening>,
}

impl HostAnswer {
    fn read(value: Value) -> Self {
        Self {
            value,
            wrote: false,
            insertion: None,
            opening: None,
        }
    }

    fn written(value: Value) -> Self {
        Self {
            value,
            wrote: true,
            insertion: None,
            opening: None,
        }
    }
}

/// A host function's failure: a code of section 2.2 and a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostError {
    pub code: &'static str,
    pub message: String,
}

impl HostError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn denied(message: impl Into<String>) -> Self {
        Self::new("denied", message)
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid", message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }
}

impl From<Error> for HostError {
    fn from(error: Error) -> Self {
        match error {
            Error::NoWorkspace => Self::not_found(error.to_string()),
            Error::Refused("forbidden") => Self::denied(error.to_string()),
            error => Self::new("failed", error.to_string()),
        }
    }
}

/// The identifier of a document or folder for plugins.
pub fn document_id(workspace: Id, resource: Id) -> String {
    format!(
        "{}.{}",
        Base64UrlUnpadded::encode_string(&workspace.0),
        Base64UrlUnpadded::encode_string(&resource.0)
    )
}

fn decode(text: &str) -> Option<Id> {
    Base64UrlUnpadded::decode_vec(text)
        .ok()?
        .try_into()
        .ok()
        .map(Id)
}

fn workspace_id(workspace: Id) -> String {
    Base64UrlUnpadded::encode_string(&workspace.0)
}

/// The workspace and resource of a plugin's document identifier.
pub fn parse_document(text: &str) -> Result<(Id, Id), HostError> {
    text.split_once('.')
        .and_then(|(workspace, resource)| Some((decode(workspace)?, decode(resource)?)))
        .ok_or_else(|| HostError::not_found(format!("no document {text}")))
}

fn parse_workspace(text: &str) -> Result<Id, HostError> {
    decode(text).ok_or_else(|| HostError::not_found(format!("no workspace {text}")))
}

/// The type of a document of a plugin's own type: the plugin's identifier
/// and the type's, joined by `/`.
pub fn plugin_kind(plugin: &str, id: &str) -> String {
    format!("{plugin}/{id}")
}

/// The plugin and type of a document of a plugin-defined type.
pub fn parse_plugin_kind(kind: &str) -> Option<(&str, &str)> {
    let (plugin, id) = kind.split_once('/')?;
    (!plugin.is_empty() && !id.is_empty() && !id.contains('/')).then_some((plugin, id))
}

/// The folder titles and title of a resource, joined by `/`.
fn path(documents: &BTreeMap<Id, DocumentSummary>, document: &DocumentSummary) -> String {
    let mut parts = vec![document.title.clone()];
    let mut parent = document.parent;
    let mut steps = 0;
    while let Some(folder) = parent.and_then(|id| documents.get(&id)) {
        parts.push(folder.title.clone());
        parent = folder.parent;
        steps += 1;
        if steps > 64 {
            break;
        }
    }
    parts.reverse();
    parts.join("/")
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, HostError> {
    params[name]
        .as_str()
        .ok_or_else(|| HostError::invalid(format!("{name} is missing")))
}

impl PluginScope {
    /// A workspace whose documents the plugin may use.
    fn allowed(&self, workspace: Id) -> Result<Id, HostError> {
        if self.workspaces.contains(&workspace) {
            Ok(workspace)
        } else {
            Err(HostError::denied(
                "the plugin may not use the documents of this workspace",
            ))
        }
    }

    /// The workspaces a listing covers.
    fn listed(&self, workspace: Option<&str>) -> Result<Vec<Id>, HostError> {
        match workspace {
            Some(text) => Ok(vec![self.allowed(parse_workspace(text)?)?]),
            None => Ok(self.workspaces.iter().copied().collect()),
        }
    }

    /// Whether the request gives the workspace, as the one shown.
    fn given_workspace(&self, workspace: Id) -> bool {
        self.context.contains(&workspace_id(workspace))
    }

    /// A document the plugin may use: given in the request, or in a
    /// workspace the user chose.
    fn document(&self, text: &str) -> Result<(Id, Id), HostError> {
        let (workspace, resource) = parse_document(text)?;
        if !self.context.contains(text) {
            self.allowed(workspace)?;
        }
        Ok((workspace, resource))
    }

    /// The type of a document the plugin creates: Markdown, or one of its
    /// own types, by its identifier or with the plugin's prefix.
    fn own_kind(&self, requested: &str) -> Result<String, HostError> {
        if requested == KIND_MARKDOWN {
            return Ok(KIND_MARKDOWN.to_owned());
        }
        let id = match parse_plugin_kind(requested) {
            Some((plugin, id)) if plugin == self.plugin => id,
            Some(_) => "",
            None => requested,
        };
        if self.types.iter().any(|own| own == id) {
            Ok(plugin_kind(&self.plugin, id))
        } else {
            Err(HostError::invalid(
                "a plugin creates Markdown documents and documents of its own types",
            ))
        }
    }

    /// The folder a plugin creates something in: a folder of the same
    /// workspace.
    fn parent(&self, params: &Value, workspace: Id) -> Result<Option<Id>, HostError> {
        match params.get("parent").and_then(Value::as_str) {
            Some(text) => {
                let (folder_workspace, folder) = parse_document(text)?;
                if folder_workspace != workspace {
                    return Err(HostError::invalid("the folder is in another workspace"));
                }
                Ok(Some(folder))
            }
            None => Ok(None),
        }
    }
}

impl Engine {
    /// Performs a host function for a plugin whose grants allow it.
    pub fn plugin_host_call(
        &mut self,
        scope: &PluginScope,
        method: &str,
        params: &Value,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        match method {
            "documents.list" => self.plugin_list(scope, params, false),
            "documents.list_own" => self.plugin_list_own(scope, params),
            "document.create_own" => self.plugin_create_own(scope, params, created),
            "workspace.open" => self.plugin_open(scope, params),
            "folders.list" => self.plugin_list(scope, params, true),
            "document.get" => self.plugin_document_get(scope, text(params, "document")?),
            "document.create" => self.plugin_create(scope, params, false, created),
            "folder.create" => self.plugin_create(scope, params, true, created),
            "document.edit" => {
                let (workspace, _) = parse_document(text(params, "document")?)?;
                scope.allowed(workspace)?;
                self.plugin_edit(scope, params, created)
            }
            // A plugin without `documents:write` edits only a document of
            // one of its own types given in the request.
            "document.edit_own" => {
                let document = text(params, "document")?;
                let (workspace, resource) = parse_document(document)?;
                let given = scope.context.contains(document) || scope.given_workspace(workspace);
                if !given || !self.own_kind(scope, workspace, resource)? {
                    return Err(HostError::denied(
                        "documents:write is not granted for this document",
                    ));
                }
                self.plugin_edit(scope, params, created)
            }
            "data.get" => {
                let (workspace, place) = self.plugin_place(scope, &params["place"])?;
                let stored = self.plugin_data(workspace, place, &scope.plugin)?;
                Ok(HostAnswer::read(
                    stored
                        .and_then(|text| serde_json::from_str(&text).ok())
                        .unwrap_or(Value::Null),
                ))
            }
            "data.set" => {
                let (workspace, place) = self.plugin_place(scope, &params["place"])?;
                let value = &params["value"];
                let text = (!value.is_null()).then(|| value.to_string());
                self.set_plugin_data(workspace, place, &scope.plugin, text.as_deref(), created)?;
                Ok(HostAnswer::written(Value::Null))
            }
            "credentials.get" => {
                let value = self.plugin_secret(&scope.plugin, text(params, "name")?)?;
                Ok(HostAnswer::read(
                    value.map(Value::String).unwrap_or(Value::Null),
                ))
            }
            "credentials.set" => {
                let value = params.get("value").and_then(Value::as_str);
                self.set_plugin_secret(&scope.plugin, text(params, "name")?, value)?;
                Ok(HostAnswer::read(Value::Null))
            }
            other => Err(HostError::not_found(format!("unknown method {other}"))),
        }
    }

    fn plugin_summary(&self, workspace: Id, resource: Id) -> Result<DocumentSummary, HostError> {
        self.documents(workspace)?
            .into_iter()
            .find(|document| document.resource == resource)
            .ok_or_else(|| HostError::not_found("no such document"))
    }

    fn plugin_list(
        &self,
        scope: &PluginScope,
        params: &Value,
        folders: bool,
    ) -> Result<HostAnswer, HostError> {
        let mut out = Vec::new();
        for workspace in scope.listed(params.get("workspace").and_then(Value::as_str))? {
            let documents: BTreeMap<Id, DocumentSummary> = self
                .documents(workspace)?
                .into_iter()
                .map(|document| (document.resource, document))
                .collect();
            for document in documents
                .values()
                .filter(|document| (document.kind == KIND_FOLDER) == folders)
            {
                let parent = document.parent.map(|parent| document_id(workspace, parent));
                let id = document_id(workspace, document.resource);
                out.push(if folders {
                    json!({
                        "workspace": workspace_id(workspace),
                        "folder": id,
                        "parent": parent,
                        "path": path(&documents, document),
                        "title": document.title,
                    })
                } else {
                    json!({
                        "workspace": workspace_id(workspace),
                        "document": id,
                        "parent": parent,
                        "path": path(&documents, document),
                        "title": document.title,
                        "type": document.kind,
                    })
                });
            }
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }

    fn plugin_document_get(
        &self,
        scope: &PluginScope,
        document: &str,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource) = self.usable(scope, document)?;
        let summary = self.plugin_summary(workspace, resource)?;
        if summary.kind == KIND_FOLDER {
            return Err(HostError::not_found("a folder has no text"));
        }
        let text = self.document_text(workspace, resource)?;
        Ok(HostAnswer::read(json!({
            "workspace": workspace_id(workspace),
            "document": document,
            "title": summary.title,
            "type": summary.kind,
            "text": text,
        })))
    }

    fn plugin_create(
        &mut self,
        scope: &PluginScope,
        params: &Value,
        folder: bool,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let workspace = scope.allowed(parse_workspace(
            params["workspace"].as_str().unwrap_or_default(),
        )?)?;
        let kind = if folder {
            KIND_FOLDER.to_owned()
        } else {
            scope.own_kind(params["type"].as_str().unwrap_or(KIND_MARKDOWN))?
        };
        let parent = scope.parent(params, workspace)?;
        let title = params["title"].as_str().unwrap_or_default();
        let resource = self.create_document(workspace, title, &kind, parent, created)?;
        if folder {
            return Ok(HostAnswer::written(
                json!({ "folder": document_id(workspace, resource) }),
            ));
        }
        if let Some(text) = params["text"].as_str().filter(|text| !text.is_empty()) {
            self.set_document_text(workspace, resource, text, created)?;
        }
        Ok(HostAnswer::written(
            json!({ "document": document_id(workspace, resource) }),
        ))
    }

    fn plugin_edit(
        &mut self,
        scope: &PluginScope,
        params: &Value,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let document = text(params, "document")?;
        let (workspace, resource) = parse_document(document)?;
        let summary = self.plugin_summary(workspace, resource)?;
        if summary.kind == KIND_FOLDER {
            return Err(HostError::invalid("a folder has no text"));
        }
        let mut inserted = None;
        let text = match params.get("text").and_then(Value::as_str) {
            Some(text) => text.to_owned(),
            None => {
                let current = self.document_text(workspace, resource)?;
                let start = params["start"].as_u64().unwrap_or(0) as usize;
                let end = params["end"].as_u64().unwrap_or(0) as usize;
                let insert = params["insert"].as_str().unwrap_or_default();
                if start > end
                    || end > current.len()
                    || !current.is_char_boundary(start)
                    || !current.is_char_boundary(end)
                {
                    return Err(HostError::invalid(
                        "the range is not within the text at character boundaries",
                    ));
                }
                inserted = Some(start + insert.len());
                format!("{}{insert}{}", &current[..start], &current[end..])
            }
        };
        let wrote = self.set_document_text(workspace, resource, &text, created)?;
        Ok(HostAnswer {
            value: Value::Null,
            wrote,
            // Text inserted in the document given in the request, as at its
            // caret: the client puts the caret after it.
            insertion: inserted
                .filter(|_| scope.context.contains(document))
                .map(|end| (document.to_owned(), end)),
            opening: None,
        })
    }

    /// A document the plugin may use: given in the request, in a workspace
    /// the user chose, or of one of its own types in the workspace shown.
    fn usable(&self, scope: &PluginScope, document: &str) -> Result<(Id, Id), HostError> {
        let (workspace, resource) = parse_document(document)?;
        if scope.given_workspace(workspace)
            && !scope.workspaces.contains(&workspace)
            && !scope.context.contains(document)
        {
            return if self.own_kind(scope, workspace, resource)? {
                Ok((workspace, resource))
            } else {
                Err(HostError::denied(
                    "the plugin may use only documents of its own types here",
                ))
            };
        }
        scope.document(document)
    }

    /// The documents of the plugin's own types in the workspaces given in
    /// the request, or in the one named, which must be given.
    fn plugin_list_own(
        &self,
        scope: &PluginScope,
        params: &Value,
    ) -> Result<HostAnswer, HostError> {
        let given: Vec<Id> = match params.get("workspace").and_then(Value::as_str) {
            Some(text) => {
                let workspace = parse_workspace(text)?;
                if !scope.given_workspace(workspace) {
                    return Err(HostError::denied("documents:read is not granted"));
                }
                vec![workspace]
            }
            None => scope
                .context
                .iter()
                .filter_map(|text| parse_workspace(text).ok())
                .collect(),
        };
        let mut out = Vec::new();
        for workspace in given {
            let documents: BTreeMap<Id, DocumentSummary> = self
                .documents(workspace)?
                .into_iter()
                .map(|document| (document.resource, document))
                .collect();
            for document in documents.values().filter(|document| {
                parse_plugin_kind(&document.kind).is_some_and(|(plugin, id)| {
                    plugin == scope.plugin && scope.types.iter().any(|own| own == id)
                })
            }) {
                out.push(json!({
                    "workspace": workspace_id(workspace),
                    "document": document_id(workspace, document.resource),
                    "parent": document.parent.map(|parent| document_id(workspace, parent)),
                    "path": path(&documents, document),
                    "title": document.title,
                    "type": document.kind,
                }));
            }
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// Creates a document of one of the plugin's own types at the top of a
    /// workspace given in the request.
    fn plugin_create_own(
        &mut self,
        scope: &PluginScope,
        params: &Value,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let workspace = parse_workspace(params["workspace"].as_str().unwrap_or_default())?;
        if !scope.given_workspace(workspace) {
            return Err(HostError::denied("documents:write is not granted"));
        }
        let kind = scope.own_kind(params["type"].as_str().unwrap_or_default())?;
        if kind == KIND_MARKDOWN {
            return Err(HostError::denied(
                "without documents:write, a plugin creates only documents of its own types",
            ));
        }
        let title = params["title"].as_str().unwrap_or_default();
        let resource = self.create_document(workspace, title, &kind, None, created)?;
        if let Some(text) = params["text"].as_str().filter(|text| !text.is_empty()) {
            self.set_document_text(workspace, resource, text, created)?;
        }
        Ok(HostAnswer::written(
            json!({ "document": document_id(workspace, resource) }),
        ))
    }

    /// Opens a document the plugin may use, or one of its views: where the
    /// client shows it once the request is answered.
    fn plugin_open(&self, scope: &PluginScope, params: &Value) -> Result<HostAnswer, HostError> {
        let place = params["place"].as_str().unwrap_or("tab");
        if !matches!(place, "tab" | "new_tab" | "right" | "sidebar") {
            return Err(HostError::invalid(
                "a place is tab, new_tab, right, or sidebar",
            ));
        }
        let opening = match (
            params.get("document").and_then(Value::as_str),
            params.get("view").and_then(Value::as_str),
        ) {
            (Some(document), None) => {
                let (workspace, resource) = self.usable(scope, document)?;
                if self.plugin_summary(workspace, resource)?.kind == KIND_FOLDER {
                    return Err(HostError::invalid("a folder does not open"));
                }
                if place == "sidebar" {
                    return Err(HostError::invalid("a document opens in a tab"));
                }
                Opening::Document {
                    document: document.to_owned(),
                    place: place.to_owned(),
                }
            }
            (None, Some(view)) if !view.is_empty() => Opening::View {
                view: view.to_owned(),
                place: place.to_owned(),
            },
            _ => return Err(HostError::invalid("open a document or a view")),
        };
        Ok(HostAnswer {
            value: Value::Null,
            wrote: false,
            insertion: None,
            opening: Some(opening),
        })
    }

    /// Whether a document is of one of the plugin's own types.
    fn own_kind(
        &self,
        scope: &PluginScope,
        workspace: Id,
        resource: Id,
    ) -> Result<bool, HostError> {
        let kind = self.plugin_summary(workspace, resource)?.kind;
        Ok(parse_plugin_kind(&kind).is_some_and(|(plugin, id)| {
            plugin == scope.plugin && scope.types.iter().any(|own| own == id)
        }))
    }

    /// The place of plugin data a request names: the data resource of a
    /// workspace the user chose for the plugin, or a document in one, or a
    /// document given in the request. A plugin cannot keep data where it
    /// cannot read, which would let it copy text from one workspace into
    /// another's members' hands.
    fn plugin_place(
        &self,
        scope: &PluginScope,
        place: &Value,
    ) -> Result<(Id, DataPlace), HostError> {
        if let Some(workspace) = place.get("workspace").and_then(Value::as_str) {
            let workspace = scope.allowed(parse_workspace(workspace)?)?;
            return Ok((workspace, DataPlace::Workspace));
        }
        if let Some(document) = place.get("type_document").and_then(Value::as_str) {
            // The collaborative state of a document of one of the plugin's
            // own types.
            let (workspace, resource) = self.usable(scope, document)?;
            if !self.own_kind(scope, workspace, resource)? {
                return Err(HostError::invalid(
                    "the document is not of one of the plugin's types",
                ));
            }
            return Ok((workspace, DataPlace::Document(resource)));
        }
        let document = place
            .get("document")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::invalid("a place names a workspace or a document"))?;
        let (workspace, resource) = scope.document(document)?;
        Ok((workspace, DataPlace::Document(resource)))
    }
}

#[cfg(test)]
#[path = "plugin_host_tests.rs"]
mod tests;
