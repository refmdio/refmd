#![recursion_limit = "256"]
//! The official Journal plugin (`org.refmd.journal`): quick-capture
//! micro-journal with Stream / Moments / Gallery / Table / Calendar / Chat
//! layouts, clickable 5-level activity heatmap, collapsible & pinnable
//! hierarchical tag tree, content-type filters, saved queries, pins, archive,
//! recycle bin (trash), daily review stage, compact sidebar pane, and
//! ```journal code block embedding.

pub mod clock;
pub mod entries;
mod handlers;
mod storage;
pub mod view;

use std::collections::HashMap;

use refmd_sdk::host;
use refmd_sdk::{Error, Plugin};
use serde_json::{Value, json};

use handlers::parse_embed_state;
use storage::{
    find_or_create_journal, list_workspace_journals, now, read, read_meta, text_of,
    workspace_from_params,
};
use view::State;

refmd_sdk::manifest!(include_str!("../manifest.json"));

refmd_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
    "de" => include_str!("../locales/de.json"),
    "fr" => include_str!("../locales/fr.json"),
    "ko" => include_str!("../locales/ko.json"),
    "zh-CN" => include_str!("../locales/zh-CN.json"),
}

refmd_sdk::templates! {
    "journal" => include_str!("../templates/journal.html"),
    "entry" => include_str!("../templates/entry.html"),
}

refmd_sdk::style!(include_str!("../style.css"));

refmd_sdk::plugin!(crate::Journal);

/// The view of each journal shown, keyed by unique `instance_key`.
#[derive(Default)]
pub struct Journal {
    pub(crate) views: HashMap<String, State>,
    /// Maps `(instance_key, workspace)` to its resolved Journal document id.
    pub(crate) pane_documents: HashMap<(String, String), String>,
    pub(crate) language: String,
}

impl Plugin for Journal {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let view_name = params["view"].as_str().unwrap_or_default();
        let instance_key = refmd_sdk::view_key(&params);
        let document = text_of(&params["document"]);
        match method {
            "plugin.activate" => {
                self.language = text_of(&params["language"]);
                Ok(Value::Null)
            }
            "render" => {
                let source = params["source"].as_str().unwrap_or_default();
                let state = parse_embed_state(source);
                let today = now()?.days;
                let title = self.default_title();
                let journal_doc = workspace_from_params(&params)
                    .and_then(|ws| find_or_create_journal(&ws, &title, false));
                let (text, meta, doc_id) = match journal_doc {
                    Some(doc) => (read(&doc).unwrap_or_default(), read_meta(&doc), doc),
                    None => (String::new(), view::Meta::default(), String::new()),
                };
                let (mut data, _) =
                    view::data_with_meta(&text, &state, &meta, today, &self.language);
                data["document"] = Value::String(doc_id);
                Ok(json!({
                    "template": "journal",
                    "data": data,
                }))
            }
            "command.run" if params["command"] == "open-journal" => {
                if let Some(workspace) = params["workspace"].as_str() {
                    let title = self.default_title();
                    if let Some(doc) = find_or_create_journal(workspace, &title, true) {
                        let _ = host::workspace_open(&host::OpenTarget {
                            document: Some(doc),
                            place: Some("tab".to_owned()),
                            ..Default::default()
                        });
                    }
                }
                Ok(Value::Null)
            }
            "view.open" | "view.theme" if view_name == "journal" => {
                if let Some(language) = params["language"].as_str() {
                    self.language = language.to_owned();
                }
                self.sync_user(&instance_key, &params, false);
                self.view(&instance_key, &document)
            }
            "view.event" if view_name == "journal" && !document.is_empty() => {
                self.sync_user(&instance_key, &params, false);
                let target = params["event"]["target"].as_str().unwrap_or_default();
                let target = target.strip_prefix("d-").unwrap_or(target);
                if let Some(idx_s) = target.strip_prefix("switch-journal:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(next_doc) = self
                        .views
                        .get(&instance_key)
                        .and_then(|s| s.index.journals.get(idx))
                        .cloned()
                {
                    let _ = host::workspace_open(&host::OpenTarget {
                        document: Some(next_doc),
                        place: Some("tab".to_owned()),
                        ..Default::default()
                    });
                    return self.view(&instance_key, &document);
                }
                if target == "new-journal"
                    && self.views.get(&instance_key).is_some_and(|s| s.editable)
                    && let Some(ws) = workspace_from_params(&params)
                {
                    let count = list_workspace_journals(&ws).len();
                    let title = format!("{} {}", self.default_title(), count + 1);
                    if let Ok(created) = host::document_create(&host::CreateDocument {
                        workspace: ws,
                        title,
                        kind: Some("journal".to_owned()),
                        parent: None,
                        text: None,
                    }) {
                        let _ = host::workspace_open(&host::OpenTarget {
                            document: Some(created.document),
                            place: Some("tab".to_owned()),
                            ..Default::default()
                        });
                        return self.view(&instance_key, &document);
                    }
                }
                if let Some(partial) = self.event(&instance_key, &document, &params["event"])? {
                    return Ok(partial);
                }
                self.view(&instance_key, &document)
            }
            "view.open" | "view.theme" if view_name == "journal-pane" => {
                if let Some(language) = params["language"].as_str() {
                    self.language = language.to_owned();
                }
                self.sync_user(&instance_key, &params, true);
                if let Some(journal_doc) = self.resolve_pane_journal(&instance_key, &params) {
                    return self.view(&instance_key, &journal_doc);
                }
                let today = now()?.days;
                let mut state = self.views.get(&instance_key).cloned().unwrap_or_default();
                state.editable = false;
                let (data, _) =
                    view::data_with_meta("", &state, &view::Meta::default(), today, &self.language);
                Ok(json!({ "template": "journal", "data": data }))
            }
            "view.event" if view_name == "journal-pane" => {
                self.sync_user(&instance_key, &params, true);
                let target = params["event"]["target"].as_str().unwrap_or_default();
                let target = target.strip_prefix("d-").unwrap_or(target);
                if let Some(idx_s) = target.strip_prefix("switch-journal:")
                    && let Ok(idx) = idx_s.parse::<usize>()
                    && let Some(ws) = workspace_from_params(&params)
                    && let Some(next_doc) = self
                        .views
                        .get(&instance_key)
                        .and_then(|s| s.index.journals.get(idx))
                        .cloned()
                {
                    self.pane_documents
                        .insert((instance_key.clone(), ws), next_doc.clone());
                    return self.view(&instance_key, &next_doc);
                }
                if target == "new-journal"
                    && self.views.get(&instance_key).is_some_and(|s| s.editable)
                    && let Some(ws) = workspace_from_params(&params)
                {
                    let count = list_workspace_journals(&ws).len();
                    let title = format!("{} {}", self.default_title(), count + 1);
                    if let Ok(created) = host::document_create(&host::CreateDocument {
                        workspace: ws.clone(),
                        title,
                        kind: Some("journal".to_owned()),
                        parent: None,
                        text: None,
                    }) {
                        self.pane_documents
                            .insert((instance_key.clone(), ws), created.document.clone());
                        return self.view(&instance_key, &created.document);
                    }
                }
                if let Some(journal_doc) = self.resolve_pane_journal(&instance_key, &params) {
                    if let Some(partial) =
                        self.event(&instance_key, &journal_doc, &params["event"])?
                    {
                        return Ok(partial);
                    }
                    return self.view(&instance_key, &journal_doc);
                }
                Ok(Value::Null)
            }
            "view.event" => Ok(Value::Null),
            "view.close" => {
                self.views.remove(&instance_key);
                self.pane_documents
                    .retain(|(inst, _), _| inst != &instance_key);
                Ok(Value::Null)
            }
            other => Err(Error::new("not_found", other)),
        }
    }
}
