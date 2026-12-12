//! The official Canvas plugin (`org.refmd.canvas`): an infinite whiteboard
//! document type built on RefMD's `refmd-canvas` drawing surface, storing
//! cards, groups, arrows, and freehand vector shapes directly in the document
//! text for E2EE sync.

pub mod board;

use std::collections::HashMap;

use refmd_plugin_sdk::{Error, Plugin, call};
use serde_json::{Value, json};

use board::CanvasDoc;

refmd_plugin_sdk::manifest!(include_str!("../manifest.json"));

refmd_plugin_sdk::locales! {
    "en" => include_str!("../locales/en.json"),
    "ja" => include_str!("../locales/ja.json"),
}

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
        if self.editable {
            let _ = refmd_plugin_sdk::save_document_if_changed(
                &self.document,
                &self.board.to_document(),
            );
        }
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

impl Plugin for CanvasPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let key = refmd_plugin_sdk::view_key(&params);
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
