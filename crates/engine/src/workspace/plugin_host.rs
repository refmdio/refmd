//! The host functions of plugins that use the engine (docs/plugins.md,
//! section 2.4): documents, folders, their metadata, search, attachments,
//! plugin data, plugin secrets, and opening documents and views. The engine
//! checks every rule here, once for both clients, after the dispatcher of
//! the plugin crate has checked the plugin's grants. The desktop calls them
//! from a plugin's thread, the web client's engine worker for the page.
//!
//! Workspaces and documents are named by the base64url form of their
//! identifiers, `{workspace}` and `{workspace}.{resource}`, which are the same
//! on every device; attachments by `{workspace}.{resource}.{attachment}`,
//! with the document that refers to them. Requests and results are the JSON
//! of section 2.4.

use std::collections::{BTreeMap, BTreeSet};

use base64ct::{Base64, Base64UrlUnpadded, Encoding as _};
use refmd_protocol::wire::{Id, Timestamp};
use serde_json::{Map, Value, json};

use crate::attachments::MAX_ATTACHMENT;
use crate::document::{KIND_FOLDER, KIND_MARKDOWN};
use crate::plugins::DataPlace;
use crate::transfer::item_reference;
use crate::transfer::markdown::{Link, rewrite_links};
use crate::{DocumentSummary, Engine, Error};

/// The prefix that marks a document given in a request as one the plugin
/// may also change, as its preview's document (docs/plugins.md, section
/// 6.12): the client names it in the request's documents both as itself and
/// with this prefix.
pub const EDITABLE: &str = "editable:";

/// The prefix that marks a document given by a passive lifecycle event
/// (`document.opened`, `document.saved`, `document.created`) as eligible for
/// plugin data (`data.get` / `data.set`) WITHOUT granting implicit plaintext
/// `document.get` / `attachments.list` access when `documents:read` is absent.
pub const DATA_ONLY: &str = "data:";

/// Extracts the workspace `Id` from a `PluginScope::context` token (`{ws}`,
/// `{ws}.{doc}`, `{ws}.{doc}.{att}`, `editable:{ws}.{doc}`, or `data:{ws}.{doc}`).
fn context_workspace(token: &str) -> Option<Id> {
    let bare = token
        .strip_prefix(EDITABLE)
        .or_else(|| token.strip_prefix(DATA_ONLY))
        .unwrap_or(token);
    let ws = bare.split('.').next()?;
    parse_workspace(ws).ok()
}

/// The most results of a search.
const MAX_SEARCH: usize = 1000;
/// The characters of a search result's excerpt.
const EXCERPT: usize = 160;

/// What a plugin may use during one request.
#[derive(Clone, Debug, Default)]
pub struct PluginScope {
    /// The plugin's identifier.
    pub plugin: String,
    /// The identifiers of the plugin's document types.
    pub types: Vec<String>,
    /// The workspaces the user chose for the plugin, whose documents it reads
    /// with `reads` and changes with `writes`, and in which it keeps data.
    pub workspaces: BTreeSet<Id>,
    /// Whether `documents:read` and `documents:write` are granted.
    pub reads: bool,
    pub writes: bool,
    /// Whether this plugin is executing in personal scope rather than as a
    /// workspace-enabled plugin. When `true`, `workspaces` is filtered to
    /// workspaces where the account holds `Permission::PersonalPlugins`.
    pub personal: bool,
    /// The documents given to the plugin in the request, and the workspace
    /// shown, by its identifier, in which the plugin may use documents of
    /// its own types; documents it may also change are named again with
    /// [`EDITABLE`] before them.
    pub context: BTreeSet<String>,
}

/// What a plugin opened in answer to the user, which the client shows once
/// the request is answered: a document, at a position, or one of the
/// plugin's views, and where (docs/plugins.md, section 2.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opening {
    Document {
        document: String,
        place: String,
        /// `{"heading"}`, `{"line"}`, or `{"offset"}`, with `select`, or
        /// `null`.
        position: Value,
    },
    View {
        view: String,
        place: String,
    },
}

impl Opening {
    /// As the web client's worker passes it to the page.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Document {
                document,
                place,
                position,
            } => json!({ "document": document, "place": place, "position": position }),
            Self::View { view, place } => json!({ "view": view, "place": place }),
        }
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let place = value["place"].as_str()?.to_owned();
        match (value["document"].as_str(), value["view"].as_str()) {
            (Some(document), None) => Some(Self::Document {
                document: document.to_owned(),
                place,
                position: value["position"].clone(),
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
    /// the document and the byte offset after the insertion (section 6.5).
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
            Error::Refused("too_large") => Self::new("limit", error.to_string()),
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

/// The identifier of an attachment for plugins: with the document that
/// refers to it.
pub fn attachment_id(workspace: Id, resource: Id, attachment: Id) -> String {
    format!(
        "{}.{}",
        document_id(workspace, resource),
        Base64UrlUnpadded::encode_string(&attachment.0)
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

/// The document and attachment of a plugin's attachment identifier.
fn parse_attachment(text: &str) -> Result<(String, Id), HostError> {
    text.rsplit_once('.')
        .and_then(|(document, attachment)| {
            parse_document(document).ok()?;
            Some((document.to_owned(), decode(attachment)?))
        })
        .ok_or_else(|| HostError::not_found(format!("no attachment {text}")))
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

/// Whether `document` is beneath the folder `folder`, at any depth.
fn beneath(
    documents: &BTreeMap<Id, DocumentSummary>,
    document: &DocumentSummary,
    folder: Id,
) -> bool {
    let mut parent = document.parent;
    let mut steps = 0;
    while let Some(id) = parent {
        if id == folder {
            return true;
        }
        parent = documents.get(&id).and_then(|folder| folder.parent);
        steps += 1;
        if steps > 64 {
            break;
        }
    }
    false
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, HostError> {
    params[name]
        .as_str()
        .ok_or_else(|| HostError::invalid(format!("{name} is missing")))
}

impl PluginScope {
    /// A workspace the user chose for the plugin.
    fn allowed(&self, workspace: Id) -> Result<Id, HostError> {
        if self.workspaces.contains(&workspace) {
            Ok(workspace)
        } else {
            Err(HostError::denied(
                "the plugin may not use the documents of this workspace",
            ))
        }
    }

    /// Whether the request gives the workspace, as the one shown.
    fn given_workspace(&self, workspace: Id) -> bool {
        self.context.contains(&workspace_id(workspace))
    }

    /// Whether the plugin's type is `kind`.
    fn owns(&self, kind: &str) -> bool {
        parse_plugin_kind(kind).is_some_and(|(plugin, id)| {
            plugin == self.plugin && self.types.iter().any(|own| own == id)
        })
    }

    /// The workspaces a listing covers, and whether it covers only the
    /// plugin's own types: with `documents:read`, the workspaces the user
    /// chose; without, those given in the request.
    fn listed(&self, workspace: Option<&str>) -> Result<(Vec<Id>, bool), HostError> {
        if self.reads {
            return Ok(match workspace {
                Some(text) => (vec![self.allowed(parse_workspace(text)?)?], false),
                None => (self.workspaces.iter().copied().collect(), false),
            });
        }
        let given = match workspace {
            Some(text) => {
                let workspace = parse_workspace(text)?;
                if !self.given_workspace(workspace) {
                    return Err(HostError::denied("documents:read is not granted"));
                }
                vec![workspace]
            }
            None => self
                .context
                .iter()
                .filter_map(|text| parse_workspace(text).ok())
                .collect(),
        };
        Ok((given, true))
    }

    /// A document named in a place of plugin data: given in the request
    /// (including passive `DATA_ONLY` lifecycle events), or in a workspace the
    /// user chose.
    fn data_document(&self, text: &str) -> Result<(Id, Id), HostError> {
        let (workspace, resource) = parse_document(text)?;
        if !self.context.contains(text) && !self.context.contains(&format!("{DATA_ONLY}{text}")) {
            self.allowed(workspace)?;
        }
        Ok((workspace, resource))
    }

    /// The type of a document the plugin creates: Markdown, or one of its
    /// own types, by its identifier or with the plugin's prefix.
    fn kind_to_create(&self, requested: &str) -> Result<String, HostError> {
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

    /// The folder a request names in `parent`: a folder of `workspace`, or
    /// `None` for the top.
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
        let filtered;
        let scope = if scope.personal {
            let allows_personal = |workspace: Id| {
                self.permissions(workspace).is_some_and(|perms| {
                    perms.contains(refmd_protocol::authorization::Permission::PersonalPlugins)
                })
            };
            let allowed: BTreeSet<Id> = scope
                .workspaces
                .iter()
                .copied()
                .filter(|workspace| allows_personal(*workspace))
                .collect();
            let allowed_context: BTreeSet<String> = scope
                .context
                .iter()
                .filter(|token| context_workspace(token).is_some_and(&allows_personal))
                .cloned()
                .collect();
            filtered = PluginScope {
                workspaces: allowed,
                context: allowed_context,
                ..scope.clone()
            };
            &filtered
        } else {
            scope
        };
        match method {
            "documents.list" => self.plugin_list(scope, params, false),
            "folders.list" => {
                if !scope.reads {
                    return Err(HostError::denied("documents:read is not granted"));
                }
                self.plugin_list(scope, params, true)
            }
            "documents.query" => self.plugin_query(scope, params),
            "search" => self.plugin_search(scope, params),
            "document.get" => self.plugin_document_get(scope, text(params, "document")?),
            "document.create" => self.plugin_create(scope, params, false, created),
            "folder.create" => self.plugin_create(scope, params, true, created),
            "document.edit" => self.plugin_edit(scope, params, created),
            "document.rename" | "folder.rename" => {
                let folder = method == "folder.rename";
                let (workspace, resource) = self.plugin_item(scope, params, folder)?;
                if folder {
                    self.organizable(scope, workspace)?;
                } else {
                    self.writable(scope, &document_id(workspace, resource))?;
                }
                self.rename_document(workspace, resource, text(params, "title")?, created)?;
                Ok(HostAnswer::written(Value::Null))
            }
            "document.move" | "folder.move" => {
                let (workspace, resource) =
                    self.plugin_item(scope, params, method == "folder.move")?;
                self.organizable(scope, workspace)?;
                let parent = match params.get("parent") {
                    Some(Value::String(_)) => scope.parent(params, workspace)?,
                    Some(Value::Null) | None => None,
                    Some(_) => return Err(HostError::invalid("parent is a folder or null")),
                };
                self.move_document(workspace, resource, parent, created)?;
                Ok(HostAnswer::written(Value::Null))
            }
            "document.delete" | "folder.delete" => {
                let folder = method == "folder.delete";
                let (workspace, resource) = self.plugin_item(scope, params, folder)?;
                let doc = document_id(workspace, resource);
                if folder || !self.own_document(scope, workspace, resource)? {
                    self.organizable(scope, workspace)?;
                } else if !scope.given_workspace(workspace)
                    && !scope.context.contains(&doc)
                    && !scope.workspaces.contains(&workspace)
                {
                    return Err(HostError::denied(
                        "the plugin may not use the documents of this workspace",
                    ));
                }
                self.trash_document(workspace, resource, created)?;
                Ok(HostAnswer::written(Value::Null))
            }
            "attachments.list" => self.plugin_attachments(scope, text(params, "document")?),
            "attachment.get" => self.plugin_attachment_get(scope, text(params, "attachment")?),
            "attachment.create" => self.plugin_attachment_create(scope, params, created),
            "attachment.delete" => {
                self.plugin_attachment_delete(scope, text(params, "attachment")?, created)
            }
            "workspace.open" => self.plugin_open(scope, params),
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
                if scope.plugin == crate::preferences::GIT_SYNC_PLUGIN_ID {
                    let _ = self.backfill_synced_preferences()?;
                }
                Ok(HostAnswer::written(Value::Null))
            }
            "credentials.get" => {
                let name = text(params, "name")?;
                let value = if scope.plugin == crate::preferences::GIT_SYNC_PLUGIN_ID {
                    self.git_credential(name)?
                } else {
                    self.plugin_secret(&scope.plugin, name)?
                };
                Ok(HostAnswer::read(
                    value.map(Value::String).unwrap_or(Value::Null),
                ))
            }
            "credentials.set" => {
                let name = text(params, "name")?;
                let value = params.get("value").and_then(Value::as_str);
                if scope.plugin == crate::preferences::GIT_SYNC_PLUGIN_ID {
                    let queued = self.set_git_credential(name, value, created)?;
                    Ok(if queued {
                        HostAnswer::written(Value::Null)
                    } else {
                        HostAnswer::read(Value::Null)
                    })
                } else {
                    self.set_plugin_secret(&scope.plugin, name, value)?;
                    Ok(HostAnswer::read(Value::Null))
                }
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

    /// The documents of a workspace by their resources.
    fn plugin_documents(&self, workspace: Id) -> Result<BTreeMap<Id, DocumentSummary>, HostError> {
        Ok(self
            .documents(workspace)?
            .into_iter()
            .map(|document| (document.resource, document))
            .collect())
    }

    /// Whether a document is of one of the plugin's own types.
    fn own_document(
        &self,
        scope: &PluginScope,
        workspace: Id,
        resource: Id,
    ) -> Result<bool, HostError> {
        Ok(scope.owns(&self.plugin_summary(workspace, resource)?.kind))
    }

    /// A document the plugin may read: given in the request, in a workspace
    /// the user chose with `documents:read`, or of one of its own types in
    /// the workspace given.
    fn readable(&self, scope: &PluginScope, document: &str) -> Result<(Id, Id), HostError> {
        let (workspace, resource) = parse_document(document)?;
        if scope.context.contains(document)
            || (scope.reads && scope.workspaces.contains(&workspace))
            || (scope.given_workspace(workspace)
                && self.own_document(scope, workspace, resource)?)
        {
            return Ok((workspace, resource));
        }
        Err(HostError::denied(if scope.reads {
            "the plugin may not use the documents of this workspace"
        } else {
            "documents:read is not granted for this document"
        }))
    }

    /// A document whose text the plugin may change: in a workspace the user
    /// chose with `documents:write`, or given in the request, or in the
    /// workspace given, and of one of its own types or shown in its preview.
    fn writable(&self, scope: &PluginScope, document: &str) -> Result<(Id, Id), HostError> {
        let (workspace, resource) = parse_document(document)?;
        if scope.writes && scope.workspaces.contains(&workspace) {
            return Ok((workspace, resource));
        }
        let given = scope.context.contains(document) || scope.given_workspace(workspace);
        let preview = scope.context.contains(&format!("{EDITABLE}{document}"));
        if given && (preview || self.own_document(scope, workspace, resource)?) {
            return Ok((workspace, resource));
        }
        Err(HostError::denied(if scope.writes {
            "the plugin may not use the documents of this workspace"
        } else {
            "documents:write is not granted for this document"
        }))
    }

    /// A workspace whose folders and documents the plugin may organize: one
    /// the user chose, with `documents:write`.
    fn organizable(&self, scope: &PluginScope, workspace: Id) -> Result<Id, HostError> {
        if !scope.writes {
            return Err(HostError::denied("documents:write is not granted"));
        }
        scope.allowed(workspace)
    }

    /// The document or folder a request names, checked to be one or the
    /// other.
    fn plugin_item(
        &self,
        _scope: &PluginScope,
        params: &Value,
        folder: bool,
    ) -> Result<(Id, Id), HostError> {
        let name = if folder { "folder" } else { "document" };
        let (workspace, resource) = parse_document(text(params, name)?)?;
        let kind = self.plugin_summary(workspace, resource)?.kind;
        if (kind == KIND_FOLDER) != folder {
            return Err(HostError::invalid(if folder {
                "not a folder"
            } else {
                "a folder, not a document"
            }));
        }
        Ok((workspace, resource))
    }

    fn plugin_list(
        &self,
        scope: &PluginScope,
        params: &Value,
        folders: bool,
    ) -> Result<HostAnswer, HostError> {
        let (workspaces, own) = scope.listed(params.get("workspace").and_then(Value::as_str))?;
        let mut out = Vec::new();
        for workspace in workspaces {
            let documents = self.plugin_documents(workspace)?;
            for document in documents.values().filter(|document| {
                (document.kind == KIND_FOLDER) == folders && (!own || scope.owns(&document.kind))
            }) {
                out.push(listed(&documents, workspace, document, folders));
            }
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// `documents.query` (section 2.6): the documents of `documents.list`
    /// that pass the filter, each with the fields asked for.
    fn plugin_query(&self, scope: &PluginScope, params: &Value) -> Result<HostAnswer, HostError> {
        let (workspaces, own) = scope.listed(params.get("workspace").and_then(Value::as_str))?;
        let fields: BTreeSet<&str> = params["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for field in &fields {
            if !matches!(
                *field,
                "tags"
                    | "links"
                    | "embeds"
                    | "block_ids"
                    | "headings"
                    | "front_matter"
                    | "tasks"
                    | "created"
                    | "modified"
                    | "length"
            ) {
                return Err(HostError::invalid(format!("no field {field}")));
            }
        }
        let filter = &params["filter"];
        let filter_tag = filter["tag"]
            .as_str()
            .map(|tag| tag.trim_start_matches('#'));
        let filter_type = filter["type"].as_str();
        let filter_folder = filter["folder"].as_str().map(parse_document).transpose()?;
        let filter_front: Option<&Map<String, Value>> = filter["front_matter"].as_object();
        let needs_body_ast = fields.iter().any(|field| {
            matches!(
                *field,
                "links" | "embeds" | "block_ids" | "headings" | "tasks"
            )
        });
        let wants_tags = filter_tag.is_some() || fields.contains("tags");
        let wants_front = filter_front.is_some() || fields.contains("front_matter");
        let wants_times = fields.contains("created") || fields.contains("modified");
        let wants_length = fields.contains("length");
        let needs_document =
            needs_body_ast || wants_tags || wants_front || wants_times || wants_length;
        let (_, certificate, _, _) = self.identity()?;
        let conn = self.store().connection();
        let mut out = Vec::new();
        for workspace in workspaces {
            let documents = self.plugin_documents(workspace)?;
            let titles: BTreeMap<String, Id> = if fields.contains("links") {
                documents
                    .values()
                    .filter(|document| document.kind != KIND_FOLDER)
                    .map(|document| (document.title.to_lowercase(), document.resource))
                    .collect()
            } else {
                BTreeMap::new()
            };
            let cached_rows = if needs_document {
                load_workspace_query_cache(conn, workspace)
            } else {
                BTreeMap::new()
            };
            let mut new_cache_rows: Vec<CachedQueryEntry> = Vec::new();
            for document in documents.values() {
                if document.kind == KIND_FOLDER || (own && !scope.owns(&document.kind)) {
                    continue;
                }
                if filter_type.is_some_and(|kind| kind != document.kind) {
                    continue;
                }
                if let Some((folder_workspace, folder)) = filter_folder
                    && (folder_workspace != workspace || !beneath(&documents, document, folder))
                {
                    continue;
                }
                let mut entry = listed(&documents, workspace, document, false);
                if !needs_document {
                    out.push(entry);
                    continue;
                }

                if let Some(cached) = cached_rows.get(&document.resource) {
                    let tags: Vec<String> = if wants_tags {
                        serde_json::from_str(&cached.tags).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    if filter_tag.is_some_and(|wanted| !tags.iter().any(|tag| tag == wanted)) {
                        continue;
                    }
                    let front: Value = if wants_front {
                        serde_json::from_str(&cached.front_matter).unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                    if let Some(wanted) = filter_front
                        && !wanted
                            .iter()
                            .all(|(key, value)| matches_value(&front[key], value))
                    {
                        continue;
                    }
                    let body = if needs_body_ast {
                        crate::document::load(conn, workspace, document.resource, &certificate)?
                            .body()
                            .to_string()
                    } else {
                        String::new()
                    };
                    for field in &fields {
                        let value = match *field {
                            "tags" => json!(tags),
                            "front_matter" => front.clone(),
                            "created" => json!(cached.created_ms),
                            "modified" => json!(cached.modified_ms),
                            "length" => json!(cached.body_len),
                            other => body_ast_field(other, &body, workspace, &documents, &titles),
                        };
                        entry[*field] = value;
                    }
                    out.push(entry);
                    continue;
                }

                let loaded =
                    crate::document::load(conn, workspace, document.resource, &certificate)?;
                if !needs_body_ast {
                    let body = loaded.body().to_string();
                    let tags = merged_document_tags(&loaded, &body);
                    let front = front_matter_json(&body);
                    let (created_ms, modified_ms) = doc_timestamps(&loaded);
                    let body_len = body.len();
                    new_cache_rows.push(CachedQueryEntry {
                        resource: document.resource,
                        front_matter: serde_json::to_string(&front)
                            .unwrap_or_else(|_| "null".to_owned()),
                        tags: serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_owned()),
                        created_ms,
                        modified_ms,
                        body_len,
                    });
                    if filter_tag.is_some_and(|wanted| !tags.iter().any(|tag| tag == wanted)) {
                        continue;
                    }
                    if let Some(wanted) = filter_front
                        && !wanted
                            .iter()
                            .all(|(key, value)| matches_value(&front[key], value))
                    {
                        continue;
                    }
                    for field in &fields {
                        let value = match *field {
                            "tags" => json!(tags),
                            "front_matter" => front.clone(),
                            "created" => json!(created_ms),
                            "modified" => json!(modified_ms),
                            "length" => json!(body_len),
                            _ => Value::Null,
                        };
                        entry[*field] = value;
                    }
                    out.push(entry);
                    continue;
                }

                // Fallback path when uncached body-AST fields (`links`, `embeds`,
                // `block_ids`, `headings`, `tasks`) are requested: skip
                // `front_matter_json` when neither requested nor filtered, and
                // traverse `loaded.changes()` at most once per document.
                let body = loaded.body().to_string();
                let tags = if wants_tags {
                    merged_document_tags(&loaded, &body)
                } else {
                    Vec::new()
                };
                if filter_tag.is_some_and(|wanted| !tags.iter().any(|tag| tag == wanted)) {
                    continue;
                }
                let front = wants_front.then(|| front_matter_json(&body));
                if let (Some(wanted), Some(front_val)) = (filter_front, front.as_ref())
                    && !wanted
                        .iter()
                        .all(|(key, value)| matches_value(&front_val[key], value))
                {
                    continue;
                }
                let times = wants_times.then(|| doc_timestamps(&loaded));
                if let (true, Some(front_val), Some((created_ms, modified_ms))) =
                    (wants_tags, front.as_ref(), times)
                {
                    new_cache_rows.push(CachedQueryEntry {
                        resource: document.resource,
                        front_matter: serde_json::to_string(front_val)
                            .unwrap_or_else(|_| "null".to_owned()),
                        tags: serde_json::to_string(&tags).unwrap_or_else(|_| "[]".to_owned()),
                        created_ms,
                        modified_ms,
                        body_len: body.len(),
                    });
                }
                for field in &fields {
                    let value = match *field {
                        "tags" => json!(tags),
                        "front_matter" => front.clone().unwrap_or(Value::Null),
                        "created" => json!(times.and_then(|(c, _)| c)),
                        "modified" => json!(times.and_then(|(_, m)| m)),
                        "length" => json!(body.len()),
                        other => body_ast_field(other, &body, workspace, &documents, &titles),
                    };
                    entry[*field] = value;
                }
                out.push(entry);
            }
            store_workspace_query_cache(conn, workspace, &new_cache_rows);
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// `search`: the documents the client's search finds, best first, in
    /// the workspaces the plugin may read, with an excerpt of each.
    fn plugin_search(&self, scope: &PluginScope, params: &Value) -> Result<HostAnswer, HostError> {
        if !scope.reads {
            return Err(HostError::denied("documents:read is not granted"));
        }
        let query = text(params, "query")?.trim();
        let limit = params["limit"]
            .as_u64()
            .map_or(50, |limit| limit as usize)
            .min(MAX_SEARCH);
        let only = params
            .get("workspace")
            .and_then(Value::as_str)
            .map(|workspace| scope.allowed(parse_workspace(workspace)?))
            .transpose()?;
        if query.is_empty() {
            return Ok(HostAnswer::read(json!([])));
        }
        let mut documents: BTreeMap<Id, BTreeMap<Id, DocumentSummary>> = BTreeMap::new();
        let mut out = Vec::new();
        for hit in self.search(query)? {
            if out.len() >= limit {
                break;
            }
            if !scope.workspaces.contains(&hit.workspace)
                || only.is_some_and(|only| only != hit.workspace)
            {
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(entry) =
                documents.entry(hit.workspace)
            {
                entry.insert(self.plugin_documents(hit.workspace)?);
            }
            let Some(document) = documents[&hit.workspace].get(&hit.resource) else {
                continue;
            };
            let body = if document.kind == KIND_FOLDER {
                String::new()
            } else {
                self.document_text(hit.workspace, hit.resource)
                    .unwrap_or_default()
            };
            out.push(json!({
                "workspace": workspace_id(hit.workspace),
                "document": document_id(hit.workspace, hit.resource),
                "title": hit.title,
                "path": path(&documents[&hit.workspace], document),
                "excerpt": excerpt(&body, query),
            }));
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }

    fn plugin_document_get(
        &self,
        scope: &PluginScope,
        document: &str,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource) = self.readable(scope, document)?;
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

    /// Creates a document or folder: with `documents:write`, anywhere in a
    /// workspace the user chose; without, a document of one of the plugin's
    /// own types at the top of the workspace given.
    fn plugin_create(
        &mut self,
        scope: &PluginScope,
        params: &Value,
        folder: bool,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let workspace = parse_workspace(params["workspace"].as_str().unwrap_or_default())?;
        let kind = if folder {
            KIND_FOLDER.to_owned()
        } else {
            scope.kind_to_create(params["type"].as_str().unwrap_or(KIND_MARKDOWN))?
        };
        let parent = if scope.writes {
            scope.allowed(workspace)?;
            scope.parent(params, workspace)?
        } else {
            if folder || !scope.given_workspace(workspace) {
                return Err(HostError::denied("documents:write is not granted"));
            }
            if kind == KIND_MARKDOWN {
                return Err(HostError::denied(
                    "without documents:write, a plugin creates only documents of its own types",
                ));
            }
            None
        };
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
        let (workspace, resource) = self.writable(scope, document)?;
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

    /// The attachments a document's text refers to, once each.
    fn attached(&self, workspace: Id, resource: Id) -> Result<Vec<(Id, String)>, HostError> {
        let text = self.document_text(workspace, resource)?;
        let map = self.document_attachments(workspace, resource)?;
        let mut found: Vec<(Id, String)> = Vec::new();
        rewrite_links(&text, |link| {
            if let Link::Markdown { text, url, .. } = link {
                let key = url.trim().split(['#', '?']).next().unwrap_or("");
                let key = key.strip_prefix("./").unwrap_or(key);
                if let Some(&attachment) = map.get(key)
                    && !found.iter().any(|(known, _)| *known == attachment)
                {
                    found.push((attachment, unescape(text)));
                }
            }
            None
        });
        Ok(found)
    }

    fn plugin_attachments(
        &self,
        scope: &PluginScope,
        document: &str,
    ) -> Result<HostAnswer, HostError> {
        let (workspace, resource) = self.readable(scope, document)?;
        let mut out = Vec::new();
        for (attachment, name) in self.attached(workspace, resource)? {
            let size = self
                .attachment_status(workspace, attachment)
                .ok()
                .flatten()
                .and_then(|status| status.size);
            out.push(json!({
                "attachment": attachment_id(workspace, resource, attachment),
                "name": name,
                "type": refmd_markdown::media::media_type(&name),
                "size": size,
            }));
        }
        Ok(HostAnswer::read(Value::Array(out)))
    }

    /// The contents of an attachment the plugin may read, once this device
    /// holds them; the client downloads an attachment before it opens it in
    /// a viewer (section 6.19).
    fn plugin_attachment_get(
        &self,
        scope: &PluginScope,
        attachment: &str,
    ) -> Result<HostAnswer, HostError> {
        let (document, wanted) = parse_attachment(attachment)?;
        let (workspace, resource) = self.readable(scope, &document)?;
        let name = self
            .attached(workspace, resource)?
            .into_iter()
            .find(|(known, _)| *known == wanted)
            .map(|(_, name)| name)
            .ok_or_else(|| HostError::not_found("the document does not refer to the attachment"))?;
        let data = self
            .attachment_data(workspace, wanted)?
            .ok_or_else(|| HostError::new("failed", "the attachment is not on this device yet"))?;
        Ok(HostAnswer::read(json!({
            "name": name,
            "type": refmd_markdown::media::media_type(&name),
            "content": Base64::encode_string(&data),
        })))
    }

    /// Attaches a file to a document whose text the plugin may change, and
    /// returns Markdown that embeds it, which the plugin puts in the text.
    fn plugin_attachment_create(
        &mut self,
        scope: &PluginScope,
        params: &Value,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let document = text(params, "document")?;
        let (workspace, resource) = self.writable(scope, document)?;
        let name = text(params, "name")?.trim();
        if name.is_empty() || name.len() > 255 || name.contains(['\n', '\r', '/', '\\']) {
            return Err(HostError::invalid("a name of one line, without slashes"));
        }
        let content = text(params, "content")?;
        if content.len() > MAX_ATTACHMENT / 3 * 4 + 4 {
            return Err(HostError::new(
                "limit",
                "the attachment is larger than 100 MiB",
            ));
        }
        let data = Base64::decode_vec(content)
            .map_err(|_| HostError::invalid("the content is not base64"))?;
        let (attachment, url) =
            self.add_named_attachment(workspace, resource, name, &data, created)?;
        let kind = params["type"]
            .as_str()
            .unwrap_or_else(|| refmd_markdown::media::media_type(name));
        let label = name
            .replace('\\', "\\\\")
            .replace('[', "\\[")
            .replace(']', "\\]");
        let link = if kind.starts_with("image/") {
            format!("![{label}]({url})")
        } else {
            format!("[{label}]({url})")
        };
        Ok(HostAnswer::written(json!({
            "attachment": attachment_id(workspace, resource, attachment),
            "link": link,
        })))
    }

    /// Detaches an attachment from a writable document and clears any
    /// unreferenced local cache entries for it.
    fn plugin_attachment_delete(
        &mut self,
        scope: &PluginScope,
        id: &str,
        created: Timestamp,
    ) -> Result<HostAnswer, HostError> {
        let (doc, wanted) = parse_attachment(id)?;
        let (workspace, resource) = self.writable(scope, &doc)?;
        let deleted = self.delete_attachment(workspace, resource, wanted, created)?;
        Ok(if deleted {
            HostAnswer::written(json!({ "deleted": true }))
        } else {
            HostAnswer::read(json!({ "deleted": false }))
        })
    }

    /// Opens a document the plugin may read, or one of its views: where and
    /// at what position the client shows it once the request is answered.
    fn plugin_open(&self, scope: &PluginScope, params: &Value) -> Result<HostAnswer, HostError> {
        let place = params["place"].as_str().unwrap_or("tab");
        if !matches!(
            place,
            "tab" | "new_tab" | "right" | "sidebar" | "left" | "fullscreen"
        ) {
            return Err(HostError::invalid(
                "a place is tab, new_tab, right, sidebar, left, or fullscreen",
            ));
        }
        let opening = match (
            params.get("document").and_then(Value::as_str),
            params.get("view").and_then(Value::as_str),
        ) {
            (Some(document), None) => {
                let (workspace, resource) = self.readable(scope, document)?;
                if self.plugin_summary(workspace, resource)?.kind == KIND_FOLDER {
                    return Err(HostError::invalid("a folder does not open"));
                }
                if place == "sidebar" {
                    return Err(HostError::invalid("a document opens in a tab"));
                }
                let position = params.get("position").cloned().unwrap_or(Value::Null);
                if !position.is_null() && !valid_position(&position) {
                    return Err(HostError::invalid(
                        "a position is {heading}, {line}, or {offset}, with an optional select",
                    ));
                }
                Opening::Document {
                    document: document.to_owned(),
                    place: place.to_owned(),
                    position,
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
            let (workspace, resource) = self.readable(scope, document)?;
            if !self.own_document(scope, workspace, resource)? {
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
        let (workspace, resource) = scope.data_document(document)?;
        Ok((workspace, DataPlace::Document(resource)))
    }
}

/// A document or folder as `documents.list` and `folders.list` give it.
fn listed(
    documents: &BTreeMap<Id, DocumentSummary>,
    workspace: Id,
    document: &DocumentSummary,
    folder: bool,
) -> Value {
    let parent = document.parent.map(|parent| document_id(workspace, parent));
    let id = document_id(workspace, document.resource);
    if folder {
        json!({
            "workspace": workspace_id(workspace),
            "folder": id,
            "parent": parent,
            "path": path(documents, document),
            "title": document.title,
        })
    } else {
        json!({
            "workspace": workspace_id(workspace),
            "document": id,
            "parent": parent,
            "path": path(documents, document),
            "title": document.title,
            "type": document.kind,
        })
    }
}

/// The front matter of a text as a JSON object, or `null` without one:
/// text as strings, lists as arrays of strings, `true` and `false` as
/// booleans, and empty values as `null`.
fn front_matter_json(text: &str) -> Value {
    use refmd_markdown::front_matter::{Value as Property, of};
    let Some(properties) = of(text) else {
        return Value::Null;
    };
    let mut object = Map::new();
    for property in properties
        .into_iter()
        .filter(|property| !property.key.is_empty())
    {
        object.insert(
            property.key,
            match property.value {
                Property::Text(text) => Value::String(text),
                Property::List(items) => json!(items),
                Property::Flag(flag) => Value::Bool(flag),
                Property::Empty => Value::Null,
            },
        );
    }
    Value::Object(object)
}

/// Whether a front matter value matches a filter's: equal, or a list that
/// holds it; text compares with numbers and booleans as written.
fn matches_value(value: &Value, wanted: &Value) -> bool {
    let text = |value: &Value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    };
    match (value, wanted) {
        (Value::Array(items), wanted) if !wanted.is_array() => items
            .iter()
            .any(|item| text(item).is_some() && text(item) == text(wanted)),
        (value, wanted) if value == wanted => true,
        (value, wanted) => text(value).is_some() && text(value) == text(wanted),
    }
}

/// The links of a text to documents, with `null` for a link to a document
/// the workspace does not have: links by address, and `[[title]]` links by
/// title.
fn links_json(
    text: &str,
    workspace: Id,
    documents: &BTreeMap<Id, DocumentSummary>,
    titles: &BTreeMap<String, Id>,
) -> Value {
    let mut out = Vec::new();
    rewrite_links(text, |link| {
        match link {
            Link::Markdown {
                image: false,
                text,
                url,
                ..
            } => {
                if let Some((linked, item)) = item_reference(url) {
                    let known = linked == workspace && documents.contains_key(&item);
                    out.push(json!({
                        "document": known.then(|| document_id(workspace, item)),
                        "text": text,
                    }));
                }
            }
            Link::Wiki {
                embed: false,
                target,
                label,
            } => {
                let title = target.split(['#', '|']).next().unwrap_or(target).trim();
                out.push(json!({
                    "document": titles.get(&title.to_lowercase()).map(|item| document_id(workspace, *item)),
                    "text": label.unwrap_or(target),
                }));
            }
            _ => {}
        }
        None
    });
    Value::Array(out)
}

/// The line around the first match of `query` in `text`, at most
/// [`EXCERPT`] characters, or the text's start without a match.
fn excerpt(text: &str, query: &str) -> String {
    let body = refmd_markdown::front_matter::split(text).1;
    let lower = body.to_lowercase();
    let at = if lower.len() == body.len() {
        lower.find(&query.to_lowercase()).unwrap_or(0)
    } else {
        body.find(query).unwrap_or(0)
    };
    let line_start = body[..at].rfind('\n').map_or(0, |index| index + 1);
    let line_end = body[at..].find('\n').map_or(body.len(), |index| at + index);
    let line = &body[line_start..line_end];
    let offset = body[line_start..at].chars().count();
    let skip = offset.saturating_sub(EXCERPT / 3);
    let mut out: String = line.chars().skip(skip).take(EXCERPT).collect();
    if skip > 0 {
        out.insert(0, '…');
    }
    if line.chars().count() > skip + EXCERPT {
        out.push('…');
    }
    out.trim().to_owned()
}

/// Markdown text without the backslashes that escape punctuation.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some(next)) if next.is_ascii_punctuation() => {
                out.push(*next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

/// Whether a position of `workspace.open` is well formed.
fn valid_position(position: &Value) -> bool {
    let Some(object) = position.as_object() else {
        return false;
    };
    let named = usize::from(object.get("heading").is_some_and(Value::is_string))
        + usize::from(object.get("line").is_some_and(Value::is_u64))
        + usize::from(object.get("offset").is_some_and(Value::is_u64));
    let select = object
        .get("select")
        .is_none_or(|select| select["start"].is_u64() && select["end"].is_u64());
    named == 1 && select && object.len() <= 2
}

struct CachedQueryEntry {
    resource: Id,
    front_matter: String,
    tags: String,
    created_ms: Option<u64>,
    modified_ms: Option<u64>,
    body_len: usize,
}

fn load_workspace_query_cache(
    connection: &rusqlite::Connection,
    workspace: Id,
) -> BTreeMap<Id, CachedQueryEntry> {
    let Ok(mut stmt) = connection.prepare_cached(
        "SELECT resource, front_matter, tags, created_ms, modified_ms, body_len
         FROM document_query_cache
         WHERE workspace = ?1",
    ) else {
        return BTreeMap::new();
    };
    let Ok(rows) = stmt.query_map([workspace.0.as_slice()], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, i64>(5)?,
        ))
    }) else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for row in rows.flatten() {
        let (raw_res, front_matter, tags, created_ms, modified_ms, body_len) = row;
        if let Ok(res_arr) = <[u8; 16]>::try_from(raw_res.as_slice()) {
            let resource = Id(res_arr);
            map.insert(
                resource,
                CachedQueryEntry {
                    resource,
                    front_matter,
                    tags,
                    created_ms: created_ms.and_then(|v| u64::try_from(v).ok()),
                    modified_ms: modified_ms.and_then(|v| u64::try_from(v).ok()),
                    body_len: usize::try_from(body_len).unwrap_or(0),
                },
            );
        }
    }
    map
}

fn store_workspace_query_cache(
    connection: &rusqlite::Connection,
    workspace: Id,
    entries: &[CachedQueryEntry],
) {
    if entries.is_empty() {
        return;
    }
    let use_savepoint = connection.is_autocommit() && entries.len() > 1;
    if use_savepoint
        && connection
            .execute_batch("SAVEPOINT doc_query_cache")
            .is_err()
    {
        return;
    }
    let res = (|| -> rusqlite::Result<()> {
        let mut stmt = connection.prepare_cached(
            "INSERT OR REPLACE INTO document_query_cache
                 (workspace, resource, front_matter, tags, created_ms, modified_ms, body_len)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for entry in entries {
            stmt.execute(rusqlite::params![
                workspace.0.as_slice(),
                entry.resource.0.as_slice(),
                entry.front_matter,
                entry.tags,
                entry.created_ms.map(|v| v as i64),
                entry.modified_ms.map(|v| v as i64),
                entry.body_len as i64,
            ])?;
        }
        Ok(())
    })();
    if use_savepoint {
        match res {
            Ok(()) => {
                let _ = connection.execute_batch("RELEASE SAVEPOINT doc_query_cache");
            }
            Err(_) => {
                let _ = connection.execute_batch(
                    "ROLLBACK TO SAVEPOINT doc_query_cache; RELEASE SAVEPOINT doc_query_cache",
                );
            }
        }
    }
}

fn merged_document_tags(loaded: &crate::document::Document, body: &str) -> Vec<String> {
    let mut tags = loaded.tags();
    for inline in refmd_markdown::references::inline_tags(body) {
        if !tags.iter().any(|t| t == &inline) {
            tags.push(inline);
        }
    }
    tags.sort();
    tags
}

fn doc_timestamps(loaded: &crate::document::Document) -> (Option<u64>, Option<u64>) {
    let mut min_ts: Option<i64> = None;
    let mut max_ts: Option<i64> = None;
    for (_, _, timestamp, _) in loaded.changes() {
        if timestamp > 0 {
            min_ts = Some(min_ts.map_or(timestamp, |cur| cur.min(timestamp)));
            max_ts = Some(max_ts.map_or(timestamp, |cur| cur.max(timestamp)));
        }
    }
    (
        min_ts.map(|time| time as u64 * 1000),
        max_ts.map(|time| time as u64 * 1000),
    )
}

fn body_ast_field(
    field: &str,
    body: &str,
    workspace: Id,
    documents: &BTreeMap<Id, DocumentSummary>,
    titles: &BTreeMap<String, Id>,
) -> Value {
    match field {
        "links" => links_json(body, workspace, documents, titles),
        "embeds" => Value::Array(
            refmd_markdown::references::embeds(body)
                .into_iter()
                .map(|embed| {
                    json!({
                        "target": embed.target,
                        "heading": embed.heading,
                        "block_id": embed.block_id,
                        "alias": embed.alias,
                        "width": embed.width,
                        "offset": embed.offset,
                    })
                })
                .collect(),
        ),
        "block_ids" => Value::Array(
            refmd_markdown::references::block_ids(body)
                .into_iter()
                .map(|bid| {
                    json!({
                        "id": bid.id,
                        "line": bid.line,
                        "offset": bid.offset,
                    })
                })
                .collect(),
        ),
        "headings" => Value::Array(
            refmd_markdown::outline::headings(body)
                .into_iter()
                .map(|heading| {
                    json!({ "level": heading.level, "text": heading.text, "offset": heading.offset })
                })
                .collect(),
        ),
        "tasks" => Value::Array(
            refmd_markdown::outline::tasks(body)
                .into_iter()
                .map(|task| {
                    json!({ "text": task.text, "done": task.done, "offset": task.offset, "line": task.line })
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}

#[cfg(test)]
#[path = "plugin_host_tests.rs"]
mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod query_cache_tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::{PluginScope, document_id};
    use crate::document::KIND_MARKDOWN;
    use crate::store::{DatabaseKey, Store};
    use crate::testing::LocalServer;
    use crate::{Engine, Id};

    fn cache_count(engine: &Engine, workspace: Id, resource: Id) -> i64 {
        engine
            .store()
            .connection()
            .query_row(
                "SELECT count(*) FROM document_query_cache WHERE workspace = ?1 AND resource = ?2",
                rusqlite::params![workspace.0.as_slice(), resource.0.as_slice()],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn poison_cached_modified(engine: &Engine, workspace: Id, resource: Id, fake_ms: i64) {
        engine
            .store()
            .connection()
            .execute(
                "UPDATE document_query_cache SET modified_ms = ?3
                 WHERE workspace = ?1 AND resource = ?2",
                rusqlite::params![workspace.0.as_slice(), resource.0.as_slice(), fake_ms],
            )
            .unwrap();
    }

    #[test]
    fn document_query_cache_invalidates_on_text_edit_tags_remote_ingest_trash_and_forget() {
        let mut server = LocalServer::default();
        let mut alice =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let alice_acct = alice.create_account(1).unwrap().account;
        server.sync(&mut alice).unwrap();

        let mut bob =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        let bob_acct = bob.create_account(2).unwrap().account;
        server.sync(&mut bob).unwrap();

        for rec in bob.account_records(bob_acct).unwrap() {
            alice.add_account_record(bob_acct, &rec).unwrap();
        }
        for rec in alice.account_records(alice_acct).unwrap() {
            bob.add_account_record(alice_acct, &rec).unwrap();
        }

        let workspace = alice.create_workspace("CacheTest", 3).unwrap();
        server.sync(&mut alice).unwrap();
        let editor_role = alice
            .roles(workspace)
            .unwrap()
            .into_iter()
            .find(|(_, name, _)| name == "Editor")
            .unwrap()
            .0;
        let bob_log = alice.account_log(&bob_acct).unwrap().clone();
        alice
            .add_member(workspace, &bob_log, editor_role, 4)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let doc = alice
            .create_document(workspace, "Spec", KIND_MARKDOWN, None, 5)
            .unwrap();
        let body_v1 = "---\nstatus: draft\nowner: alice\n---\n# Spec\n\nInitial body #inline1.\n";
        alice.set_document_text(workspace, doc, body_v1, 6).unwrap();
        alice
            .set_document_tags(workspace, doc, &["alpha".to_owned()], 7)
            .unwrap();
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();

        let scope = PluginScope {
            plugin: "org.refmd.bases".into(),
            types: vec!["base".into()],
            workspaces: BTreeSet::from([workspace]),
            reads: true,
            writes: true,
            personal: false,
            context: BTreeSet::new(),
        };
        let query = |engine: &mut Engine| -> Value {
            engine
                .plugin_host_call(
                    &scope,
                    "documents.query",
                    &json!({
                        "fields": ["front_matter", "tags", "created", "modified", "length"]
                    }),
                    10,
                )
                .unwrap()
                .value
        };

        // 1. Initial query populates `document_query_cache`.
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q1 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(q1.as_array().unwrap().len(), 1);
        assert_eq!(
            q1[0]["front_matter"],
            json!({ "status": "draft", "owner": "alice" })
        );
        assert_eq!(q1[0]["tags"], json!(["alpha", "inline1"]));
        assert_eq!(q1[0]["length"], body_v1.len());
        let real_mod = q1[0]["modified"].as_u64().expect("recorded modified_ms");
        assert!(real_mod > 1_000);

        // 2. Local `set_document_text` invalidates cache immediately and updates
        //    `front_matter`, inline `tags`, `modified`, and `length`.
        poison_cached_modified(&alice, workspace, doc, 1_000);
        let body_v2 = "---\nstatus: review\npriority: high\n---\n# Spec v2\n\nLonger updated body #inline2.\n";
        alice
            .set_document_text(workspace, doc, body_v2, 20)
            .unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q2 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(
            q2[0]["front_matter"],
            json!({ "status": "review", "priority": "high" })
        );
        assert_eq!(q2[0]["tags"], json!(["alpha", "inline2"]));
        assert_eq!(q2[0]["length"], body_v2.len());
        assert!(q2[0]["modified"].as_u64().unwrap() >= real_mod);

        // 3. Local `set_document_tags` invalidates cache immediately and updates
        //    `tags` and `modified`.
        poison_cached_modified(&alice, workspace, doc, 1_000);
        alice
            .set_document_tags(workspace, doc, &["beta".to_owned(), "gamma".to_owned()], 30)
            .unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q3 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(q3[0]["tags"], json!(["beta", "gamma", "inline2"]));
        assert!(q3[0]["modified"].as_u64().unwrap() >= real_mod);

        // 4. Remote sync `ingest` invalidates Alice's cache immediately and
        //    returns Bob's updated `front_matter`, `tags`, `modified`, and `length`.
        server.sync(&mut alice).unwrap();
        server.sync(&mut bob).unwrap();
        let _ = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        poison_cached_modified(&alice, workspace, doc, 1_000);

        let body_v3 = "---\nstatus: shipped\nreviewer: bob\n---\n# Shipped\n\nRemote peer body with extra text #remote.\n";
        bob.set_document_text(workspace, doc, body_v3, 40).unwrap();
        bob.set_document_tags(workspace, doc, &["shipped".to_owned()], 41)
            .unwrap();
        server.sync(&mut bob).unwrap();
        server.sync(&mut alice).unwrap();

        assert_eq!(cache_count(&alice, workspace, doc), 0);
        let q4 = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc), 1);
        assert_eq!(
            q4[0]["front_matter"],
            json!({ "status": "shipped", "reviewer": "bob" })
        );
        assert_eq!(q4[0]["tags"], json!(["remote", "shipped"]));
        assert_eq!(q4[0]["length"], body_v3.len());
        assert!(q4[0]["modified"].as_u64().unwrap() >= real_mod);

        // 5. Trashing hides document & invalidates cache; forgetting & workspace
        //    forget clean `document_query_cache` completely.
        alice.trash_document(workspace, doc, 50).unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        assert!(query(&mut alice).as_array().unwrap().is_empty());

        alice.restore_document(workspace, doc, 51).unwrap();
        let q5 = query(&mut alice);
        assert_eq!(q5.as_array().unwrap().len(), 1);
        assert_eq!(q5[0]["document"], document_id(workspace, doc));
        assert_eq!(cache_count(&alice, workspace, doc), 1);

        alice.forget_document(workspace, doc).unwrap();
        assert_eq!(cache_count(&alice, workspace, doc), 0);
        assert!(query(&mut alice).as_array().unwrap().is_empty());

        let doc2 = alice
            .create_document(workspace, "Ephemeral", KIND_MARKDOWN, None, 60)
            .unwrap();
        let _ = query(&mut alice);
        assert_eq!(cache_count(&alice, workspace, doc2), 1);
        alice.forget_workspace(workspace, 61).unwrap();
        assert_eq!(cache_count(&alice, workspace, doc2), 0);
    }
}
