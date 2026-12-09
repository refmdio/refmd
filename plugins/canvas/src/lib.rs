//! The official Canvas plugin (`org.refmd.canvas`): an infinite whiteboard
//! document type built on RefMD's `refmd-canvas` drawing surface, storing
//! cards, groups, arrows, and freehand vector shapes directly in the document
//! text for E2EE sync.

pub mod board;

use std::collections::HashMap;

use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

use board::CanvasDoc;

refmd_plugin_sdk::manifest!(
    r#"{"id":"org.refmd.canvas","name":{"en":"Canvas","ja":"キャンバス"},"version":"0.1.0","publisher":"RefMD","description":{"en":"Infinite whiteboard with cards, groups, arrows, and freehand vector shapes synced inside a RefMD document.","ja":"カード・グループ・矢印・手描き図形を無限キャンバス上に配置し、文書として E2EE 同期します。"},"format":1,"capabilities":[],"messages":{"en":{"card_placeholder":"New card text…","add_card":"Add card","add_group":"Add group","add_arrow":"Add arrow","clear":"Clear","items":"shapes","default_card":"Note card","default_group":"Group"},"ja":{"card_placeholder":"新しいカードのテキスト…","add_card":"カード追加","add_group":"グループ追加","add_arrow":"矢印追加","clear":"すべて消去","items":"図形","default_card":"メモカード","default_group":"グループ"}},"contributes":{"document_types":[{"id":"canvas","name":{"en":"Canvas","ja":"キャンバス"},"icon":"palette"}],"commands":[{"id":"new-canvas","title":{"en":"New Canvas","ja":"新規キャンバス"},"icon":"palette","ribbon":true}]}}"#
);

refmd_plugin_sdk::templates! {
    "canvas" => include_str!("../templates/canvas.html"),
}

refmd_plugin_sdk::style!(include_str!("../style.css"));

refmd_plugin_sdk::plugin!(crate::CanvasPlugin);

#[derive(Default)]
struct ViewState {
    document: String,
    editable: bool,
    draft: String,
    board: CanvasDoc,
}

impl ViewState {
    fn load(&mut self, document: &str) {
        self.document = document.to_owned();
        if let Ok(got) = call::<_, Value>("document.get", &json!({ "document": document }))
            && let Some(text) = got["text"].as_str()
        {
            self.board = CanvasDoc::from_document(text);
        }
    }

    fn save(&self) {
        if !self.editable || self.document.is_empty() {
            return;
        }
        let Ok(got) = call::<_, Value>("document.get", &json!({ "document": self.document }))
        else {
            return;
        };
        let current = got["text"].as_str().unwrap_or("");
        let next = self.board.to_document();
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

    fn render(&self) -> Value {
        json!({
            "template": "canvas",
            "data": {
                "editable": self.editable,
                "draft": self.draft,
                "count": self.board.shapes.len(),
                "shapes": self.board.shapes,
            }
        })
    }
}

#[derive(Default)]
pub struct CanvasPlugin {
    views: HashMap<String, ViewState>,
}

impl CanvasPlugin {
    fn key(params: &Value) -> String {
        params["instance"]
            .as_str()
            .or_else(|| params["document"].as_str())
            .unwrap_or("default")
            .to_owned()
    }
}

impl Plugin for CanvasPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let key = Self::key(&params);
        match method {
            "plugin.activate" | "plugin.deactivate" | "event" => Ok(Value::Null),
            "command.run" if params["command"] == "new-canvas" => {
                if let Some(ws) = params["workspace"].as_str() {
                    let created = call::<_, Value>(
                        "document.create",
                        &json!({
                            "workspace": ws,
                            "title": "Untitled Canvas",
                            "type": "canvas",
                            "text": CanvasDoc::default().to_document(),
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
                if let Some(doc) = params["document"].as_str() {
                    state.load(doc);
                }
                Ok(state.render())
            }
            "view.event" => {
                let state = self.views.entry(key).or_default();
                let event = &params["event"];
                if let Some(draft) = event["fields"]["draft"].as_str() {
                    state.draft = draft.to_owned();
                }
                let target = event["target"].as_str().unwrap_or_default();
                let kind = event["type"].as_str().unwrap_or_default();
                let mut mutated = false;

                match (target, kind) {
                    ("draft", "input" | "change") => {
                        state.draft = event["value"].as_str().unwrap_or_default().to_owned();
                    }
                    ("board", "shapes") if state.editable => {
                        mutated = state.board.apply_delta(&event["value"]);
                    }
                    ("add-card", "click") | ("draft", "submit") if state.editable => {
                        let label = state.draft.trim();
                        let text = if label.is_empty() { "Note card" } else { label };
                        state.board.add_card(text);
                        state.draft.clear();
                        mutated = true;
                    }
                    ("add-group", "click") if state.editable => {
                        let label = state.draft.trim();
                        let text = if label.is_empty() { "Group" } else { label };
                        state.board.add_group(text);
                        state.draft.clear();
                        mutated = true;
                    }
                    ("add-arrow", "click") if state.editable => {
                        state.board.add_arrow();
                        mutated = true;
                    }
                    ("clear", "click") if state.editable && !state.board.shapes.is_empty() => {
                        state.board.shapes.clear();
                        mutated = true;
                    }
                    _ => {}
                }

                if mutated {
                    state.save();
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
