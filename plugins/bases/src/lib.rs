//! The official Bases plugin (`org.refmd.bases`): a property-driven database
//! view (Table, Cards, and Kanban) over workspace documents' front matter,
//! tags, and tasks. View configuration is saved directly in the Base document's
//! text so it syncs end-to-end encrypted with the workspace.

pub mod model;

use std::collections::HashMap;

use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

use model::{BaseConfig, DocRow, build_view_data};

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.bases","name":{"en":"Bases","ja":"ベース (データベース)"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Property-driven database views (Table, Cards, Kanban) over your workspace's Markdown documents and front matter.","ja":"ワークスペース内の文書のフロントマターやタグを集約し、テーブル・カード・カンバン形式で一覧・絞り込みできます。"},"format":1,"capabilities":["documents:read"],"messages":{"en":{"table":"Table","cards":"Cards","kanban":"Kanban","search":"Filter documents…","group_by":"Group by","all_tags":"All","title":"Title","path":"Path","tags":"Tags","tasks":"Tasks","refresh":"Refresh","count":"items","empty":"No matching documents.","grant_hint":"Grant \"Read documents\" to Bases in Settings → Plugins to query workspace documents."},"ja":{"table":"テーブル","cards":"カード","kanban":"カンバン","search":"文書を絞り込み…","group_by":"グループ軸","all_tags":"すべて","title":"タイトル","path":"パス","tags":"タグ","tasks":"タスク","refresh":"更新","count":"件","empty":"一致する文書がありません。","grant_hint":"ワークスペースの文書を集約するには、設定 → プラグインで「ベース」に文書の読み取り権限を許可してください。"}},"contributes":{"document_types":[{"id":"base","name":{"en":"Base","ja":"ベース"},"icon":"file-spreadsheet"}],"commands":[{"id":"new-base","title":{"en":"New Base","ja":"新規ベース"},"icon":"file-spreadsheet","ribbon":true}]}}"#
);

refmd_plugin_sdk::templates! {
    "base" => include_str!("../templates/base.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::BasesPlugin);

#[derive(Default)]
struct ViewState {
    document: String,
    workspace: Option<String>,
    editable: bool,
    config: BaseConfig,
    rows: Vec<DocRow>,
    needs_grant: bool,
    message: Option<String>,
}

impl ViewState {
    fn load_document(&mut self, document: &str) {
        self.document = document.to_owned();
        if let Ok(got) = call::<_, Value>("document.get", &json!({ "document": document })) {
            if let Some(ws) = got["workspace"].as_str() {
                self.workspace = Some(ws.to_owned());
            }
            if let Some(text) = got["text"].as_str() {
                self.config = BaseConfig::from_document(text);
            }
        }
    }

    fn save_config(&self) {
        if !self.editable || self.document.is_empty() {
            return;
        }
        let Ok(got) = call::<_, Value>("document.get", &json!({ "document": self.document }))
        else {
            return;
        };
        let current = got["text"].as_str().unwrap_or("");
        let next = self.config.to_document();
        if current == next {
            return;
        }
        let _ = call::<_, Value>(
            "document.edit",
            &json!({
                "document": self.document,
                "start": 0,
                "end": current.len(),
                "insert": next,
            }),
        );
    }

    fn query_workspace(&mut self) {
        let mut params = json!({
            "fields": ["tags", "front_matter", "tasks", "modified"]
        });
        if let Some(ws) = &self.workspace {
            params["workspace"] = Value::String(ws.clone());
        }
        match call::<_, Value>("documents.query", &params) {
            Ok(val) => {
                self.needs_grant = false;
                self.rows = val
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(DocRow::from_query_item)
                    .filter(|row| row.document != self.document && row.doc_type != "org.refmd.bases/base")
                    .collect();
            }
            Err(_) => {
                self.needs_grant = true;
                self.rows.clear();
            }
        }
    }

    fn render(&self) -> Value {
        json!({
            "template": "base",
            "data": build_view_data(&self.config, &self.rows, self.needs_grant, self.message.as_deref()),
        })
    }
}

#[derive(Default)]
pub struct BasesPlugin {
    views: HashMap<String, ViewState>,
}

impl BasesPlugin {
    fn key(params: &Value) -> String {
        params["instance"]
            .as_str()
            .or_else(|| params["document"].as_str())
            .unwrap_or("default")
            .to_owned()
    }
}

impl Plugin for BasesPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let key = Self::key(&params);
        match method {
            "plugin.activate" | "plugin.deactivate" | "event" => Ok(Value::Null),
            "command.run" if params["command"] == "new-base" => {
                if let Some(ws) = params["workspace"].as_str() {
                    let created = call::<_, Value>(
                        "document.create",
                        &json!({
                            "workspace": ws,
                            "title": "Untitled Base",
                            "type": "base",
                            "text": BaseConfig::default().to_document(),
                        }),
                    )?;
                    if let Some(doc) = created["document"].as_str() {
                        let _ = call::<_, Value>(
                            "workspace.open",
                            &json!({ "document": doc, "place": "new_tab" }),
                        );
                    }
                }
                Ok(Value::Null)
            }
            "view.open" | "view.update" => {
                let state = self.views.entry(key).or_default();
                if let Some(editable) = params["editable"].as_bool() {
                    state.editable = editable;
                }
                if let Some(ws) = params["workspace"].as_str() {
                    state.workspace = Some(ws.to_owned());
                }
                if let Some(doc) = params["document"].as_str() {
                    state.load_document(doc);
                }
                state.query_workspace();
                Ok(state.render())
            }
            "view.event" => {
                let state = self.views.entry(key).or_default();
                let event = &params["event"];
                if let Some(fields) = event["fields"].as_object() {
                    if let Some(search) = fields.get("search").and_then(Value::as_str) {
                        state.config.search = search.to_owned();
                    }
                    if let Some(group_by) = fields.get("group-by").and_then(Value::as_str) {
                        let trimmed = group_by.trim();
                        if !trimmed.is_empty() {
                            state.config.group_by = trimmed.to_owned();
                        }
                    }
                }
                let target = event["target"].as_str().unwrap_or_default();
                let kind = event["type"].as_str().unwrap_or_default();
                let mut persist = false;

                match (target, kind) {
                    ("search", "input" | "change") => {
                        state.config.search =
                            event["value"].as_str().unwrap_or_default().to_owned();
                        persist = true;
                    }
                    ("group-by", "change" | "submit") => {
                        let val = event["value"].as_str().unwrap_or_default().trim();
                        if !val.is_empty() {
                            state.config.group_by = val.to_owned();
                            persist = true;
                        }
                    }
                    ("view-table", "click") => {
                        state.config.view = "table".to_owned();
                        persist = true;
                    }
                    ("view-cards", "click") => {
                        state.config.view = "cards".to_owned();
                        persist = true;
                    }
                    ("view-kanban", "click") => {
                        state.config.view = "kanban".to_owned();
                        persist = true;
                    }
                    ("refresh", "click") => {
                        state.query_workspace();
                    }
                    ("tag-all", "click") => {
                        state.config.tag.clear();
                        persist = true;
                    }
                    (t, "click") if t.starts_with("tag:") => {
                        let chosen = &t["tag:".len()..];
                        if state.config.tag.eq_ignore_ascii_case(chosen) {
                            state.config.tag.clear();
                        } else {
                            state.config.tag = chosen.to_owned();
                        }
                        persist = true;
                    }
                    (t, "click") if t.starts_with("sort:") => {
                        let col = &t["sort:".len()..];
                        if state.config.sort_by == col {
                            state.config.sort_desc = !state.config.sort_desc;
                        } else {
                            state.config.sort_by = col.to_owned();
                            state.config.sort_desc = false;
                        }
                        persist = true;
                    }
                    (t, "click") if t.starts_with("open:") => {
                        let doc_id = &t["open:".len()..];
                        let _ = call::<_, Value>(
                            "workspace.open",
                            &json!({ "document": doc_id }),
                        );
                    }
                    _ => {}
                }

                if persist {
                    state.save_config();
                }
                Ok(state.render())
            }
            "view.theme" => {
                let state = self.views.entry(key).or_default();
                Ok(state.render())
            }
            "view.close" => {
                self.views.remove(&key);
                Ok(Value::Null)
            }
            _ => Err(Error::new("not_found", method)),
        }
    }
}
