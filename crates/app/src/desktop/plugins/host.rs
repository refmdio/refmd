//! The host functions of plugins on the desktop (docs/plugins.md, section
//! 2.4), performed with the engine after the dispatcher has checked the
//! plugin's grants. Workspaces and documents are named by the base64url
//! form of their identifiers, `{workspace}` and `{workspace}.{resource}`,
//! which are the same on every device.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use base64ct::{Base64, Encoding as _};
use futures::channel::mpsc::UnboundedSender;
use refmd_engine::plugin_host::{HostError, PluginScope};
use refmd_engine::session::fetch::{FetchRequest, MAX_BODY, fetch};
use refmd_engine::{Engine, Id};
use refmd_plugins::PluginError;
use refmd_plugins::dispatch::Services;
use serde_json::{Map, Value, json};

use super::super::backend::now;

pub use refmd_engine::plugin_host::{document_id, parse_document};

/// A notification a plugin shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub plugin: String,
    pub title: String,
    pub body: String,
}

/// The services of one plugin instance: the engine's host functions
/// (`refmd_engine::plugin_host`), network requests, and notifications.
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
    /// Text the plugin inserted in documents given to it (section 6.5).
    insertions: Arc<Mutex<Vec<crate::shared::plugins::Insertion>>>,
    /// What it opened in answer to the user.
    openings: Arc<Mutex<Vec<crate::shared::plugins::Opened>>>,
}

fn host_error(error: HostError) -> PluginError {
    PluginError::new(error.code, error.message)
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
            openings: Arc::default(),
        }
    }

    /// The services of one plugin, with its document types and where its
    /// insertions are recorded.
    pub fn for_plugin(
        mut self,
        plugin: &str,
        types: Vec<String>,
        insertions: Arc<Mutex<Vec<crate::shared::plugins::Insertion>>>,
        openings: Arc<Mutex<Vec<crate::shared::plugins::Opened>>>,
    ) -> Self {
        self.plugin = plugin.to_owned();
        self.types = types;
        self.insertions = insertions;
        self.openings = openings;
        self
    }

    /// Performs a host function with the engine.
    fn call(&self, plugin: &str, method: &str, params: Value) -> Result<Value, PluginError> {
        let engine = self
            .engine
            .upgrade()
            .ok_or_else(|| PluginError::failed("the account is closed"))?;
        let scope = PluginScope {
            plugin: plugin.to_owned(),
            types: self.types.clone(),
            workspaces: self.workspaces.clone(),
            context: self.context.clone(),
        };
        let answer = engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .plugin_host_call(&scope, method, &params, now())
            .map_err(host_error)?;
        if answer.wrote {
            self.wrote.store(true, Ordering::Relaxed);
        }
        if let Some(opening) = answer
            .opening
            .and_then(|opening| crate::shared::plugins::Opening::from_json(&opening.to_json()))
        {
            self.openings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(crate::shared::plugins::Opened {
                    plugin: plugin.to_owned(),
                    opening,
                });
        }
        if let Some((document, end)) = answer.insertion {
            self.insertions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(crate::shared::plugins::Insertion {
                    plugin: plugin.to_owned(),
                    document,
                    end,
                });
        }
        Ok(answer.value)
    }
}

impl Services for HostServices {
    fn documents_list(&mut self, workspace: Option<&str>) -> Result<Value, PluginError> {
        self.call(
            &self.plugin.clone(),
            "documents.list",
            json!({ "workspace": workspace }),
        )
    }

    fn folders_list(&mut self, workspace: Option<&str>) -> Result<Value, PluginError> {
        self.call(
            &self.plugin.clone(),
            "folders.list",
            json!({ "workspace": workspace }),
        )
    }

    fn document_get(&mut self, document: &str) -> Result<Value, PluginError> {
        self.call(
            &self.plugin.clone(),
            "document.get",
            json!({ "document": document }),
        )
    }

    fn document_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.call(&self.plugin.clone(), "document.create", request.clone())
    }

    fn folder_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.call(&self.plugin.clone(), "folder.create", request.clone())
    }

    fn document_edit(&mut self, document: &str, edit: &Value) -> Result<Value, PluginError> {
        let mut params = edit.clone();
        params["document"] = document.into();
        self.call(&self.plugin.clone(), "document.edit", params)
    }

    fn documents_list_own(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.call(&self.plugin.clone(), "documents.list_own", request.clone())
    }

    fn document_create_own(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.call(&self.plugin.clone(), "document.create_own", request.clone())
    }

    fn workspace_open(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.call(&self.plugin.clone(), "workspace.open", request.clone())
    }

    fn document_edit_own(&mut self, document: &str, edit: &Value) -> Result<Value, PluginError> {
        let mut params = edit.clone();
        params["document"] = document.into();
        self.call(&self.plugin.clone(), "document.edit_own", params)
    }

    fn data_get(&mut self, plugin: &str, place: &Value) -> Result<Value, PluginError> {
        self.call(plugin, "data.get", json!({ "place": place }))
    }

    fn data_set(
        &mut self,
        plugin: &str,
        place: &Value,
        value: &Value,
    ) -> Result<Value, PluginError> {
        self.call(
            plugin,
            "data.set",
            json!({ "place": place, "value": value }),
        )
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
        self.call(plugin, "credentials.get", json!({ "name": name }))
    }

    fn credential_set(
        &mut self,
        plugin: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<Value, PluginError> {
        self.call(
            plugin,
            "credentials.set",
            json!({ "name": name, "value": value }),
        )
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
        .for_plugin(
            plugin,
            vec!["board".to_owned()],
            insertions.clone(),
            Default::default(),
        );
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
