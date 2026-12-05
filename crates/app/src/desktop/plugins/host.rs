//! The host functions of plugins on the desktop (docs/plugins.md, section
//! 2.4), performed with the engine after the dispatcher has checked the
//! plugin's grants. Workspaces and documents are named by the base64url
//! form of their identifiers, `{workspace}` and `{workspace}.{resource}`,
//! which are the same on every device.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use base64ct::{Base64, Encoding as _};
use futures::channel::mpsc::UnboundedSender;
use refmd_engine::document::{KIND_FOLDER, KIND_MARKDOWN};
use refmd_engine::plugins::DataPlace;
use refmd_engine::session::auth::{decode_id, encode_id};
use refmd_engine::session::fetch::{FetchRequest, MAX_BODY, fetch};
use refmd_engine::{DocumentSummary, Engine, Id};
use refmd_plugins::PluginError;
use refmd_plugins::dispatch::Services;
use serde_json::{Map, Value, json};

use super::super::backend::{describe, now};

/// A notification a plugin shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub plugin: String,
    pub title: String,
    pub body: String,
}

/// The engine, for the length of one host function.
struct Shared(Arc<Mutex<Engine>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Engine> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The services of one plugin instance.
pub struct HostServices {
    /// Held weakly, so that the engine is closed by the interface's thread
    /// and never by a plugin's thread, which may outlive it at exit.
    engine: Weak<Mutex<Engine>>,
    /// The workspaces whose documents the user lets the plugin read and
    /// change.
    workspaces: BTreeSet<Id>,
    /// The documents given to the plugin in the current request.
    pub context: BTreeSet<String>,
    /// Set when the plugin changed something that must be sent.
    pub wrote: Arc<AtomicBool>,
    notices: UnboundedSender<Notice>,
    /// The plugin, and the identifiers of its document types.
    plugin: String,
    types: Vec<String>,
    /// Text the plugin inserted in documents given to it (section 5.4).
    insertions: Arc<Mutex<Vec<crate::shared::plugins::Insertion>>>,
}

/// The identifier of a document or folder for plugins.
pub fn document_id(workspace: Id, resource: Id) -> String {
    format!("{}.{}", encode_id(&workspace), encode_id(&resource))
}

/// The workspace and resource of a plugin's document identifier.
pub fn parse_document(text: &str) -> Result<(Id, Id), PluginError> {
    text.split_once('.')
        .and_then(|(workspace, resource)| Some((decode_id(workspace)?, decode_id(resource)?)))
        .ok_or_else(|| PluginError::new("not_found", format!("no document {text}")))
}

fn parse_workspace(text: &str) -> Result<Id, PluginError> {
    decode_id(text).ok_or_else(|| PluginError::new("not_found", format!("no workspace {text}")))
}

fn engine_error(error: refmd_engine::Error) -> PluginError {
    match error {
        refmd_engine::Error::NoWorkspace => PluginError::new("not_found", describe(&error)),
        refmd_engine::Error::Refused("forbidden") => PluginError::denied(describe(&error)),
        error => PluginError::failed(describe(&error)),
    }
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

impl HostServices {
    pub fn new(
        engine: Weak<Mutex<Engine>>,
        workspaces: BTreeSet<Id>,
        notices: UnboundedSender<Notice>,
        wrote: Arc<AtomicBool>,
    ) -> Self {
        Self {
            engine,
            workspaces,
            context: BTreeSet::new(),
            wrote,
            notices,
            plugin: String::new(),
            types: Vec::new(),
            insertions: Arc::default(),
        }
    }

    /// The services of one plugin, with its document types and where its
    /// insertions are recorded.
    pub fn for_plugin(
        mut self,
        plugin: &str,
        types: Vec<String>,
        insertions: Arc<Mutex<Vec<crate::shared::plugins::Insertion>>>,
    ) -> Self {
        self.plugin = plugin.to_owned();
        self.types = types;
        self.insertions = insertions;
        self
    }

    /// The type of a document the plugin creates: Markdown, or one of its
    /// own types, by its identifier or with the plugin's prefix.
    fn own_kind(&self, requested: &str) -> Result<String, PluginError> {
        if requested == KIND_MARKDOWN {
            return Ok(KIND_MARKDOWN.to_owned());
        }
        let id = match crate::shared::plugins::parse_kind(requested) {
            Some((plugin, id)) if plugin == self.plugin => id,
            Some(_) => "",
            None => requested,
        };
        if self.types.iter().any(|own| own == id) {
            Ok(crate::shared::plugins::kind(&self.plugin, id))
        } else {
            Err(PluginError::invalid(
                "a plugin creates Markdown documents and documents of its own types",
            ))
        }
    }

    fn engine(&self) -> Result<Shared, PluginError> {
        self.engine
            .upgrade()
            .map(Shared)
            .ok_or_else(|| PluginError::failed("the account is closed"))
    }

    /// A workspace whose documents the plugin may use.
    fn allowed(&self, workspace: Id) -> Result<Id, PluginError> {
        if self.workspaces.contains(&workspace) {
            Ok(workspace)
        } else {
            Err(PluginError::denied(
                "the plugin may not use the documents of this workspace",
            ))
        }
    }

    /// The workspaces a listing covers.
    fn listed(&self, workspace: Option<&str>) -> Result<Vec<Id>, PluginError> {
        match workspace {
            Some(text) => Ok(vec![self.allowed(parse_workspace(text)?)?]),
            None => Ok(self.workspaces.iter().copied().collect()),
        }
    }

    /// A document the plugin may use: given in the request, or in a
    /// workspace the user chose.
    fn document(&self, text: &str) -> Result<(Id, Id), PluginError> {
        let (workspace, resource) = parse_document(text)?;
        if !self.context.contains(text) {
            self.allowed(workspace)?;
        }
        Ok((workspace, resource))
    }

    fn summary(&self, workspace: Id, resource: Id) -> Result<DocumentSummary, PluginError> {
        self.engine()?
            .lock()
            .documents(workspace)
            .map_err(engine_error)?
            .into_iter()
            .find(|document| document.resource == resource)
            .ok_or_else(|| PluginError::new("not_found", "no such document"))
    }

    /// The place of plugin data a request names: the data resource of a
    /// workspace the user chose for the plugin, or a document in one, or a
    /// document given in the request. A plugin cannot keep data where it
    /// cannot read, which would let it copy text from one workspace into
    /// another's members' hands.
    fn place(&self, place: &Value) -> Result<(Id, DataPlace), PluginError> {
        if let Some(workspace) = place.get("workspace").and_then(Value::as_str) {
            let workspace = self.allowed(parse_workspace(workspace)?)?;
            return Ok((workspace, DataPlace::Workspace));
        }
        if let Some(document) = place.get("type_document").and_then(Value::as_str) {
            // The collaborative state of a document of one of the plugin's
            // own types.
            let (workspace, resource) = self.document(document)?;
            let kind = self.summary(workspace, resource)?.kind;
            let own = crate::shared::plugins::parse_kind(&kind).is_some_and(|(plugin, id)| {
                plugin == self.plugin && self.types.iter().any(|own| own == id)
            });
            if !own {
                return Err(PluginError::invalid(
                    "the document is not of one of the plugin's types",
                ));
            }
            return Ok((workspace, DataPlace::Document(resource)));
        }
        let document = place
            .get("document")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid("a place names a workspace or a document"))?;
        let (workspace, resource) = self.document(document)?;
        Ok((workspace, DataPlace::Document(resource)))
    }

    fn wrote(&self) {
        self.wrote.store(true, Ordering::Relaxed);
    }
}

impl Services for HostServices {
    fn documents_list(&mut self, workspace: Option<&str>) -> Result<Value, PluginError> {
        let mut out = Vec::new();
        for workspace in self.listed(workspace)? {
            let documents: BTreeMap<Id, DocumentSummary> = self
                .engine()?
                .lock()
                .documents(workspace)
                .map_err(engine_error)?
                .into_iter()
                .map(|document| (document.resource, document))
                .collect();
            for document in documents.values().filter(|d| d.kind != KIND_FOLDER) {
                out.push(json!({
                    "workspace": encode_id(&workspace),
                    "document": document_id(workspace, document.resource),
                    "parent": document.parent.map(|parent| document_id(workspace, parent)),
                    "path": path(&documents, document),
                    "title": document.title,
                    "type": document.kind,
                }));
            }
        }
        Ok(Value::Array(out))
    }

    fn folders_list(&mut self, workspace: Option<&str>) -> Result<Value, PluginError> {
        let mut out = Vec::new();
        for workspace in self.listed(workspace)? {
            let documents: BTreeMap<Id, DocumentSummary> = self
                .engine()?
                .lock()
                .documents(workspace)
                .map_err(engine_error)?
                .into_iter()
                .map(|document| (document.resource, document))
                .collect();
            for folder in documents.values().filter(|d| d.kind == KIND_FOLDER) {
                out.push(json!({
                    "workspace": encode_id(&workspace),
                    "folder": document_id(workspace, folder.resource),
                    "parent": folder.parent.map(|parent| document_id(workspace, parent)),
                    "path": path(&documents, folder),
                    "title": folder.title,
                }));
            }
        }
        Ok(Value::Array(out))
    }

    fn document_get(&mut self, document: &str) -> Result<Value, PluginError> {
        let (workspace, resource) = self.document(document)?;
        let summary = self.summary(workspace, resource)?;
        if summary.kind == KIND_FOLDER {
            return Err(PluginError::new("not_found", "a folder has no text"));
        }
        let text = self
            .engine()?
            .lock()
            .document_text(workspace, resource)
            .map_err(engine_error)?;
        Ok(json!({
            "workspace": encode_id(&workspace),
            "document": document,
            "title": summary.title,
            "type": summary.kind,
            "text": text,
        }))
    }

    fn document_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        let workspace = self.allowed(parse_workspace(
            request["workspace"].as_str().unwrap_or_default(),
        )?)?;
        let kind = self.own_kind(request["type"].as_str().unwrap_or(KIND_MARKDOWN))?;
        let kind = kind.as_str();
        let parent = parent(request, workspace)?;
        let title = request["title"].as_str().unwrap_or_default();
        let shared = self.engine()?;
        let mut engine = shared.lock();
        let resource = engine
            .create_document(workspace, title, kind, parent, now())
            .map_err(engine_error)?;
        if let Some(text) = request["text"].as_str().filter(|text| !text.is_empty()) {
            engine
                .set_document_text(workspace, resource, text, now())
                .map_err(engine_error)?;
        }
        drop(engine);
        self.wrote();
        Ok(json!({ "document": document_id(workspace, resource) }))
    }

    fn folder_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        let workspace = self.allowed(parse_workspace(
            request["workspace"].as_str().unwrap_or_default(),
        )?)?;
        let parent = parent(request, workspace)?;
        let title = request["title"].as_str().unwrap_or_default();
        let resource = self
            .engine()?
            .lock()
            .create_document(workspace, title, KIND_FOLDER, parent, now())
            .map_err(engine_error)?;
        self.wrote();
        Ok(json!({ "folder": document_id(workspace, resource) }))
    }

    fn document_edit(&mut self, document: &str, edit: &Value) -> Result<Value, PluginError> {
        let (workspace, resource) = parse_document(document)?;
        self.allowed(workspace)?;
        let summary = self.summary(workspace, resource)?;
        if summary.kind == KIND_FOLDER {
            return Err(PluginError::invalid("a folder has no text"));
        }
        let shared = self.engine()?;
        let mut engine = shared.lock();
        let mut inserted = None;
        let text = match edit.get("text").and_then(Value::as_str) {
            Some(text) => text.to_owned(),
            None => {
                let current = engine
                    .document_text(workspace, resource)
                    .map_err(engine_error)?;
                let start = edit["start"].as_u64().unwrap_or(0) as usize;
                let end = edit["end"].as_u64().unwrap_or(0) as usize;
                let insert = edit["insert"].as_str().unwrap_or_default();
                if start > end
                    || end > current.len()
                    || !current.is_char_boundary(start)
                    || !current.is_char_boundary(end)
                {
                    return Err(PluginError::invalid(
                        "the range is not within the text at character boundaries",
                    ));
                }
                inserted = Some(start + insert.len());
                format!("{}{insert}{}", &current[..start], &current[end..])
            }
        };
        // Text inserted in the document given in the request, as at its
        // caret: the client puts the caret after it.
        if let Some(end) = inserted
            && self.context.contains(document)
        {
            self.insertions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(crate::shared::plugins::Insertion {
                    plugin: self.plugin.clone(),
                    document: document.to_owned(),
                    end,
                });
        }
        if engine
            .set_document_text(workspace, resource, &text, now())
            .map_err(engine_error)?
        {
            drop(engine);
            self.wrote();
        }
        Ok(Value::Null)
    }

    fn data_get(&mut self, plugin: &str, place: &Value) -> Result<Value, PluginError> {
        let (workspace, place) = self.place(place)?;
        let stored = self
            .engine()?
            .lock()
            .plugin_data(workspace, place, plugin)
            .map_err(engine_error)?;
        Ok(stored
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null))
    }

    fn data_set(
        &mut self,
        plugin: &str,
        place: &Value,
        value: &Value,
    ) -> Result<Value, PluginError> {
        let (workspace, place) = self.place(place)?;
        let text = (!value.is_null()).then(|| value.to_string());
        self.engine()?
            .lock()
            .set_plugin_data(workspace, place, plugin, text.as_deref(), now())
            .map_err(engine_error)?;
        self.wrote();
        Ok(Value::Null)
    }

    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError> {
        let url: url::Url = request["url"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .map_err(|_| PluginError::invalid("not a URL"))?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err(PluginError::invalid(
                "an https:// URL without user information",
            ));
        }
        let method = request["method"]
            .as_str()
            .unwrap_or("GET")
            .to_ascii_uppercase();
        if !["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].contains(&method.as_str()) {
            return Err(PluginError::invalid(format!("method {method}")));
        }
        let headers = match request.get("headers") {
            Some(Value::Object(headers)) => headers
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect(),
            _ => Vec::new(),
        };
        let body = match request["body"].as_str() {
            Some(body) => {
                if body.len() > MAX_BODY / 3 * 4 + 4 {
                    return Err(PluginError::limit("the request body is larger than 64 MiB"));
                }
                Base64::decode_vec(body)
                    .map_err(|_| PluginError::invalid("the body is not base64"))?
            }
            None => Vec::new(),
        };
        let response = refmd_engine::session::run_blocking(fetch(FetchRequest {
            method,
            url,
            headers,
            body,
        }))
        .map_err(|error| PluginError::failed(error.to_string()))?
        .map_err(|error| PluginError::failed(error.to_string()))?;
        let headers: Map<String, Value> = response
            .headers
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();
        Ok(json!({
            "status": response.status,
            "headers": headers,
            "body": Base64::encode_string(&response.body),
        }))
    }

    fn credential_get(&mut self, plugin: &str, name: &str) -> Result<Value, PluginError> {
        let value = self
            .engine()?
            .lock()
            .plugin_secret(plugin, name)
            .map_err(engine_error)?;
        Ok(value.map(Value::String).unwrap_or(Value::Null))
    }

    fn credential_set(
        &mut self,
        plugin: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<Value, PluginError> {
        self.engine()?
            .lock()
            .set_plugin_secret(plugin, name, value)
            .map_err(engine_error)?;
        Ok(Value::Null)
    }

    fn notify(&mut self, plugin: &str, message: &Value) -> Result<Value, PluginError> {
        let text = |name: &str| crate::shared::plugins::localized(&message[name]);
        let _ = self.notices.unbounded_send(Notice {
            plugin: plugin.to_owned(),
            title: text("title"),
            body: text("body"),
        });
        Ok(Value::Null)
    }
}

/// The folder a plugin creates something in: a folder of the same workspace.
fn parent(request: &Value, workspace: Id) -> Result<Option<Id>, PluginError> {
    match request.get("parent").and_then(Value::as_str) {
        Some(text) => {
            let (folder_workspace, folder) = parse_document(text)?;
            if folder_workspace != workspace {
                return Err(PluginError::invalid("the folder is in another workspace"));
            }
            Ok(Some(folder))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use refmd_engine::Engine;
    use refmd_engine::document::KIND_MARKDOWN;
    use refmd_engine::session::auth::encode_id;
    use refmd_engine::store::{DatabaseKey, Store};
    use refmd_engine::testing::LocalServer;
    use refmd_plugins::dispatch::Services;
    use serde_json::json;

    use super::{HostServices, document_id};

    #[test]
    fn plugin_data_stays_in_the_workspaces_the_plugin_may_use() {
        let mut server = LocalServer::default();
        let mut engine =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();
        let granted = engine.create_workspace("Granted", 2).unwrap();
        let other = engine.create_workspace("Other", 2).unwrap();
        server.sync(&mut engine).unwrap();
        let elsewhere = engine
            .create_document(other, "Elsewhere", KIND_MARKDOWN, None, 3)
            .unwrap();
        server.sync(&mut engine).unwrap();
        let engine = Arc::new(Mutex::new(engine));
        let (notices, _) = futures::channel::mpsc::unbounded();
        let mut services = HostServices::new(
            Arc::downgrade(&engine),
            BTreeSet::from([granted]),
            notices,
            Arc::new(AtomicBool::new(false)),
        );
        let plugin = "org.example.board";

        // The chosen workspace's data resource.
        let place = json!({ "workspace": encode_id(&granted) });
        services
            .data_set(plugin, &place, &json!({ "a": 1 }))
            .unwrap();
        assert_eq!(
            services.data_get(plugin, &place).unwrap(),
            json!({ "a": 1 })
        );

        // Not another workspace's, nor a document there.
        let place = json!({ "workspace": encode_id(&other) });
        assert_eq!(
            services
                .data_set(plugin, &place, &json!("copied"))
                .unwrap_err()
                .code,
            "denied"
        );
        assert_eq!(
            services.data_get(plugin, &place).unwrap_err().code,
            "denied"
        );
        let document = document_id(other, elsewhere);
        let place = json!({ "document": document });
        assert_eq!(
            services
                .data_set(plugin, &place, &json!("copied"))
                .unwrap_err()
                .code,
            "denied"
        );

        // Unless the document was given in the request.
        services.context = BTreeSet::from([document]);
        services.data_set(plugin, &place, &json!("noted")).unwrap();
        assert_eq!(services.data_get(plugin, &place).unwrap(), json!("noted"));
    }

    #[test]
    fn plugins_make_and_keep_data_only_in_their_own_types_and_record_insertions() {
        let mut server = LocalServer::default();
        let mut engine =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();
        let workspace = engine.create_workspace("Notes", 2).unwrap();
        server.sync(&mut engine).unwrap();
        let plan = engine
            .create_document(workspace, "Plan", KIND_MARKDOWN, None, 3)
            .unwrap();
        engine.set_document_text(workspace, plan, "ab", 3).unwrap();
        let engine = Arc::new(Mutex::new(engine));
        let (notices, _) = futures::channel::mpsc::unbounded();
        let insertions = Arc::new(Mutex::new(Vec::new()));
        let plugin = "org.example.kanban";
        let mut services = HostServices::new(
            Arc::downgrade(&engine),
            BTreeSet::from([workspace]),
            notices,
            Arc::new(AtomicBool::new(false)),
        )
        .for_plugin(plugin, vec!["board".to_owned()], insertions.clone());
        let ws = encode_id(&workspace);

        // Its own type, by its identifier or with its prefix; nothing else.
        let created = services
            .document_create(&json!({ "workspace": ws, "title": "Q3", "type": "board" }))
            .unwrap();
        let board = created["document"].as_str().unwrap().to_owned();
        let kinds: Vec<String> = engine
            .lock()
            .unwrap()
            .documents(workspace)
            .unwrap()
            .into_iter()
            .map(|document| document.kind)
            .collect();
        assert!(
            kinds.contains(&"org.example.kanban/board".to_owned()),
            "{kinds:?}"
        );
        assert!(
            services
                .document_create(&json!({ "workspace": ws, "type": "org.example.kanban/board" }))
                .is_ok()
        );
        for kind in [
            "folder",
            "plugin-data",
            "org.other/board",
            "list",
            "org.example.kanban/list",
        ] {
            assert_eq!(
                services
                    .document_create(&json!({ "workspace": ws, "type": kind }))
                    .unwrap_err()
                    .code,
                "invalid",
                "{kind}"
            );
        }

        // Data in the state of documents of its own types only.
        let place = json!({ "type_document": board });
        services.data_set(plugin, &place, &json!(3)).unwrap();
        assert_eq!(services.data_get(plugin, &place).unwrap(), json!(3));
        let not_own = json!({ "type_document": document_id(workspace, plan) });
        assert_eq!(
            services.data_get(plugin, &not_own).unwrap_err().code,
            "invalid"
        );

        // An edit at a range of the document given in the request is an
        // insertion, whose end is recorded for the caret; others are not.
        let document = document_id(workspace, plan);
        services
            .document_edit(&document, &json!({ "start": 1, "end": 1, "insert": "XYZ" }))
            .unwrap();
        assert!(insertions.lock().unwrap().is_empty());
        services.context = BTreeSet::from([document.clone()]);
        services
            .document_edit(&document, &json!({ "start": 0, "end": 1, "insert": "é" }))
            .unwrap();
        assert_eq!(
            *insertions.lock().unwrap(),
            vec![crate::shared::plugins::Insertion {
                plugin: plugin.to_owned(),
                document,
                end: "é".len(),
            }]
        );
    }
}
