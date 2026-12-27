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
use refmd_engine::session::http::{
    FetchRequest, HttpError, MAX_FETCH_BODY as MAX_BODY, PLUGIN_FETCH_TIMEOUT, fetch_with_timeout,
};
use refmd_engine::{Engine, Id};
use refmd_plugins::PluginError;
use refmd_plugins::capability::{Capability, is_forbidden_target_origin};
use refmd_plugins::dispatch::Services;
use serde_json::{Map, Value, json};

use super::super::backend::now;

#[cfg(test)]
pub use refmd_engine::plugin_host::document_id;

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
    /// Whether `documents:read` and `documents:write` are granted, which
    /// the engine checks again.
    reads: bool,
    writes: bool,
    /// Whether this plugin instance runs in personal scope (so document access
    /// and network calls are gated by `Permission::PersonalPlugins`).
    personal: bool,
    /// The active workspace when this instance was started, used to enforce
    /// `Permission::PersonalPlugins` on personal-plugin network requests.
    active_workspace: Option<Id>,
    /// The client's own RefMD server origin (if configured), which plugins
    /// must never reach (including loopback aliases on the same port).
    forbidden_origin: Option<String>,
    /// Remaining wall-clock budget for the current plugin request.
    wall_deadline: std::time::Duration,
    /// What the interface shares with plugins.
    client_calls: crate::shared::plugins::client::ClientCalls,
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
            reads: false,
            writes: false,
            personal: false,
            active_workspace: None,
            forbidden_origin: None,
            wall_deadline: PLUGIN_FETCH_TIMEOUT,
            client_calls: Default::default(),
        }
    }

    /// Marks whether this plugin instance executes in personal scope and which
    /// workspace is currently active.
    pub fn with_scope(mut self, personal: bool, active_workspace: Option<Id>) -> Self {
        self.personal = personal;
        self.active_workspace = active_workspace;
        self
    }

    /// Configures the client's own RefMD server origin so plugins cannot issue
    /// requests to it (including across `localhost` / `127.0.0.1` / `[::1]`
    /// aliases on the same port).
    pub fn with_forbidden_origin(mut self, origin: Option<String>) -> Self {
        self.forbidden_origin = origin;
        self
    }

    fn check_personal_network_allowed(&self) -> Result<(), PluginError> {
        if self.personal
            && let Some(workspace) = self.active_workspace
        {
            let allowed = self.engine.upgrade().is_some_and(|engine| {
                engine
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .permissions(workspace)
                    .is_some_and(|perms| {
                        perms.contains(refmd_protocol::authorization::Permission::PersonalPlugins)
                    })
            });
            if !allowed {
                return Err(PluginError::denied(
                    "personal plugins with network access are not permitted in this workspace",
                ));
            }
        }
        Ok(())
    }

    /// The services of one plugin, with its document types, its document
    /// capabilities, and where what it does for the interface goes.
    pub fn for_plugin(
        mut self,
        plugin: &str,
        types: Vec<String>,
        grants: &refmd_plugins::capability::Grants,
        insertions: Arc<Mutex<Vec<crate::shared::plugins::Insertion>>>,
        openings: Arc<Mutex<Vec<crate::shared::plugins::Opened>>>,
        client_calls: crate::shared::plugins::client::ClientCalls,
    ) -> Self {
        use refmd_plugins::capability::Capability;
        self.plugin = plugin.to_owned();
        self.types = types;
        self.reads = grants.allows(&Capability::ReadDocuments);
        self.writes = grants.allows(&Capability::WriteDocuments);
        self.insertions = insertions;
        self.openings = openings;
        self.client_calls = client_calls;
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
            reads: self.reads,
            writes: self.writes,
            personal: self.personal,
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
    fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError> {
        self.call(&self.plugin.clone(), method, params.clone())
    }

    fn client(&mut self, method: &str, params: &Value, reads: bool) -> Result<Value, PluginError> {
        let workspaces: BTreeSet<String> = self
            .workspaces
            .iter()
            .map(refmd_engine::session::auth::encode_id)
            .collect();
        let caller = crate::shared::plugins::client::Caller {
            plugin: &self.plugin,
            types: &self.types,
            workspaces: &workspaces,
            context: &self.context,
            reads,
        };
        self.client_calls.call(&caller, method, params)
    }

    fn set_wall_deadline(&mut self, remaining: std::time::Duration) {
        self.wall_deadline = remaining;
    }

    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.check_personal_network_allowed()?;
        let raw_url = request["url"].as_str().unwrap_or_default();
        if Capability::network_for(raw_url).is_none() {
            return Err(PluginError::invalid(
                "not an HTTPS or explicit-port loopback HTTP URL without user information",
            ));
        }
        if let Some(forbidden) = self.forbidden_origin.as_deref()
            && is_forbidden_target_origin(raw_url, forbidden)
        {
            return Err(PluginError::denied(
                "plugins cannot reach the client's server",
            ));
        }
        let url: url::Url = raw_url
            .parse()
            .map_err(|_| PluginError::invalid("not a URL"))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(PluginError::invalid(
                "not an HTTPS or explicit-port loopback HTTP URL without user information",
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
                let decoded = Base64::decode_vec(body)
                    .map_err(|_| PluginError::invalid("the body is not base64"))?;
                if decoded.len() > MAX_BODY {
                    return Err(PluginError::limit("the request body is larger than 64 MiB"));
                }
                decoded
            }
            None => Vec::new(),
        };
        let clamped_wall = self.wall_deadline < PLUGIN_FETCH_TIMEOUT;
        let timeout = PLUGIN_FETCH_TIMEOUT.min(self.wall_deadline);
        let response = refmd_engine::session::run_blocking(fetch_with_timeout(
            FetchRequest {
                method,
                url,
                headers,
                body,
            },
            timeout,
        ))
        .map_err(|error| PluginError::failed(error.to_string()))?
        .map_err(|error| match error {
            HttpError::Timeout if clamped_wall => {
                PluginError::limit("request wall-clock deadline exceeded")
            }
            HttpError::Timeout => {
                PluginError::failed("the server did not answer within 30 seconds")
            }
            other => PluginError::failed(other.to_string()),
        })?;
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
        let plugin = "org.example.board";
        let mut services = HostServices::new(
            Arc::downgrade(&engine),
            BTreeSet::from([granted]),
            notices,
            Arc::new(AtomicBool::new(false)),
        )
        .for_plugin(
            plugin,
            Vec::new(),
            &refmd_plugins::capability::Grants::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        );

        // The chosen workspace's data resource.
        let place = json!({ "workspace": encode_id(&granted) });
        services
            .engine("data.set", &json!({ "place": place, "value": { "a": 1 } }))
            .unwrap();
        assert_eq!(
            services
                .engine("data.get", &json!({ "place": place }))
                .unwrap(),
            json!({ "a": 1 })
        );

        // Not another workspace's, nor a document there.
        let place = json!({ "workspace": encode_id(&other) });
        assert_eq!(
            services
                .engine("data.set", &json!({ "place": place, "value": "copied" }))
                .unwrap_err()
                .code,
            "denied"
        );
        assert_eq!(
            services
                .engine("data.get", &json!({ "place": place }))
                .unwrap_err()
                .code,
            "denied"
        );
        let document = document_id(other, elsewhere);
        let place = json!({ "document": document });
        assert_eq!(
            services
                .engine("data.set", &json!({ "place": place, "value": "copied" }))
                .unwrap_err()
                .code,
            "denied"
        );

        // Unless the document was given in the request.
        services.context = BTreeSet::from([document]);
        services
            .engine("data.set", &json!({ "place": place, "value": "noted" }))
            .unwrap();
        assert_eq!(
            services
                .engine("data.get", &json!({ "place": place }))
                .unwrap(),
            json!("noted")
        );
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
        let grants = refmd_plugins::capability::Grants(
            [
                refmd_plugins::capability::Capability::ReadDocuments,
                refmd_plugins::capability::Capability::WriteDocuments,
            ]
            .into(),
        );
        let mut services = HostServices::new(
            Arc::downgrade(&engine),
            BTreeSet::from([workspace]),
            notices,
            Arc::new(AtomicBool::new(false)),
        )
        .for_plugin(
            plugin,
            vec!["board".to_owned()],
            &grants,
            insertions.clone(),
            Default::default(),
            Default::default(),
        );
        let ws = encode_id(&workspace);

        // Its own type, by its identifier or with its prefix; nothing else.
        let created = services
            .engine(
                "document.create",
                &json!({ "workspace": ws, "title": "Q3", "type": "board" }),
            )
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
                .engine(
                    "document.create",
                    &json!({ "workspace": ws, "type": "org.example.kanban/board" }),
                )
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
                    .engine("document.create", &json!({ "workspace": ws, "type": kind }))
                    .unwrap_err()
                    .code,
                "invalid",
                "{kind}"
            );
        }

        // Data in the state of documents of its own types only.
        let place = json!({ "type_document": board });
        services
            .engine("data.set", &json!({ "place": place, "value": 3 }))
            .unwrap();
        assert_eq!(
            services
                .engine("data.get", &json!({ "place": place }))
                .unwrap(),
            json!(3)
        );
        let not_own = json!({ "type_document": document_id(workspace, plan) });
        assert_eq!(
            services
                .engine("data.get", &json!({ "place": not_own }))
                .unwrap_err()
                .code,
            "invalid"
        );

        // An edit at a range of the document given in the request is an
        // insertion, whose end is recorded for the caret; others are not.
        let document = document_id(workspace, plan);
        services
            .engine(
                "document.edit",
                &json!({ "document": document, "start": 1, "end": 1, "insert": "XYZ" }),
            )
            .unwrap();
        assert!(insertions.lock().unwrap().is_empty());
        services.context = BTreeSet::from([document.clone()]);
        services
            .engine(
                "document.edit",
                &json!({ "document": document, "start": 0, "end": 1, "insert": "é" }),
            )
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

    #[test]
    fn desktop_fetch_supports_loopback_http_blocks_server_origin_aliases_and_clamps_timeout() {
        use base64ct::{Base64, Encoding as _};
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let mut server = LocalServer::default();
        let mut engine =
            Engine::open(Store::open_in_memory(&DatabaseKey::generate().unwrap()).unwrap())
                .unwrap();
        engine.create_account(1).unwrap();
        server.sync(&mut engine).unwrap();
        let workspace = engine.create_workspace("Notes", 2).unwrap();
        server.sync(&mut engine).unwrap();
        let engine = Arc::new(Mutex::new(engine));
        let (notices, _) = futures::channel::mpsc::unbounded();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect_hit = Arc::new(AtomicBool::new(false));
        let evil_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let evil_port = evil_listener.local_addr().unwrap().port();
        let evil_hit = redirect_hit.clone();
        std::thread::spawn(move || {
            if evil_listener.accept().is_ok() {
                evil_hit.store(true, Ordering::SeqCst);
            }
        });

        std::thread::spawn(move || {
            for idx in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /redirect ") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{evil_port}/leak\r\nContent-Length: 0\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else if req.starts_with("GET /slow ") {
                    std::thread::sleep(Duration::from_millis(250));
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                } else {
                    let body = format!("{{\"call\":{idx}}}");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });

        let mut services = HostServices::new(
            Arc::downgrade(&engine),
            BTreeSet::from([workspace]),
            notices,
            Arc::new(AtomicBool::new(false)),
        )
        .for_plugin(
            "org.example.local",
            Vec::new(),
            &refmd_plugins::capability::Grants::default(),
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .with_forbidden_origin(Some("http://localhost:4000".into()));

        // 1. Self-origin and cross-alias loopback on port 4000 are denied.
        for blocked in [
            "http://localhost:4000/api",
            "http://127.0.0.1:4000/api",
            "http://[::1]:4000/api",
        ] {
            let err = services.fetch(&json!({ "url": blocked })).unwrap_err();
            assert_eq!(err.code, "denied", "{blocked}");
        }

        // 2. Allowed loopback port succeeds via pinned socket without DNS.
        let ok = services
            .fetch(&json!({ "url": format!("http://localhost:{port}/v1/models") }))
            .unwrap();
        assert_eq!(ok["status"], 200);
        let decoded = Base64::decode_vec(ok["body"].as_str().unwrap()).unwrap();
        assert_eq!(decoded, br#"{"call":0}"#);

        // 3. Cross-port redirect is NOT followed (evil_listener never contacted).
        let redir = services
            .fetch(&json!({ "url": format!("http://127.0.0.1:{port}/redirect") }))
            .unwrap();
        assert_eq!(redir["status"], 302);
        assert!(
            !redirect_hit.load(Ordering::SeqCst),
            "redirect to unapproved port must never be contacted"
        );

        // 4. Request wall-clock deadline clamping interrupts slow loopback I/O.
        services.set_wall_deadline(Duration::from_millis(40));
        let timed_out = services
            .fetch(&json!({ "url": format!("http://127.0.0.1:{port}/slow") }))
            .unwrap_err();
        assert_eq!(timed_out.code, "limit");
    }
}
