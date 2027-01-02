//! The official Canvas plugin (`org.refmd.canvas`): a JSON Canvas 1.0 infinite
//! board built purely on RefMD's generic plugin view primitives (`<svg>`,
//! CSS absolute positioning, `<refmd-markdown>`, and element-local pointer /
//! wheel events).

pub mod board;
pub mod crdt;
mod handlers;
mod render;
mod state;

use std::collections::HashMap;

use base64ct::{Base64, Encoding as _};
use refmd_sdk::host::{self, CreateDocument, DataPlace, OpenTarget};
use refmd_sdk::{Error, Plugin};
use serde_json::{Value, json};

use board::CanvasDoc;
use crdt::{CanvasCrdtSnapshot, apply_type_document_patch, markdown_hash, resolve_loaded_board};
use render::export_canvas_svg;
use state::ViewState;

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
    "canvas" => include_str!("../templates/canvas.html"),
}

refmd_sdk::style!(include_str!("../style.css"));

refmd_sdk::plugin!(crate::CanvasPlugin);

#[derive(Default)]
pub struct CanvasPlugin {
    views: HashMap<String, ViewState>,
    language: String,
    can_read_documents: Option<bool>,
}

impl Plugin for CanvasPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        if let Some(language) = params["language"].as_str() {
            self.language = language.to_owned();
        }
        let key = refmd_sdk::view_key(&params);
        match method {
            "plugin.activate" => {
                if let Some(caps) = params["capabilities"].as_array() {
                    let granted = caps.iter().any(|c| c.as_str() == Some("documents:read"));
                    self.can_read_documents = Some(granted);
                    for view in self.views.values_mut() {
                        view.can_read_documents = granted;
                    }
                }
                Ok(Value::Null)
            }
            "plugin.deactivate" | "event" => Ok(Value::Null),
            "command.run" if params["command"] == "new-canvas" => {
                if let Some(ws) = params["workspace"].as_str() {
                    let title = crate::locale::t(&self.language, "untitled_canvas");
                    let board = CanvasDoc::default();
                    let md = board.to_document();
                    let created = host::document_create(&CreateDocument {
                        workspace: ws.to_owned(),
                        title,
                        kind: Some("canvas".into()),
                        parent: None,
                        text: Some(md.clone()),
                    })?;
                    let snap = CanvasCrdtSnapshot::from_board(&board, Some(markdown_hash(&md)));
                    let _ = apply_type_document_patch(&created.document, &snap.diff_ops(None));
                    let _ = host::workspace_open(&OpenTarget {
                        document: Some(created.document),
                        place: Some("new_tab".into()),
                        ..Default::default()
                    });
                }
                Ok(Value::Null)
            }
            "view.open" | "view.update" => {
                let state = self.views.entry(key).or_default();
                state.can_read_documents = self.can_read_documents != Some(false);
                if let Some(editable) = params["editable"].as_bool() {
                    state.editable = editable;
                }
                if let Some(ws) = params["workspace"].as_str() {
                    state.workspace = Some(ws.to_owned());
                }
                if let Some(mode) = params["theme"]["mode"].as_str() {
                    state.dark_theme = mode == "dark";
                }
                state.update_stage_size(&params["viewport"]);
                if let Some(doc) = params["document"].as_str() {
                    state.load(doc);
                }
                Ok(state.render())
            }
            "view.theme" => {
                let state = self.views.entry(key).or_default();
                if let Some(mode) = params["theme"]["mode"].as_str() {
                    state.dark_theme = mode == "dark";
                }
                Ok(state.render())
            }
            "view.event" => {
                let state = self.views.entry(key).or_default();
                let lang = self.language.clone();
                Ok(handlers::handle_view_event(state, &params["event"], &lang))
            }
            "process.export" => {
                let title = params["title"].as_str().unwrap_or("canvas").trim();
                let text = params["text"].as_str().unwrap_or_default();
                let crdt = params["document"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .and_then(|d| {
                        host::data_get::<Value>(&DataPlace::TypeDocument(d.to_owned())).ok()
                    })
                    .flatten();
                let (doc, _, _) = resolve_loaded_board(crdt.as_ref(), text);
                let svg = export_canvas_svg(&doc);
                let safe: String = if title.is_empty() {
                    "canvas".to_owned()
                } else {
                    title
                        .chars()
                        .map(|c| {
                            if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ') {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect()
                };
                Ok(json!({
                    "name": format!("{safe}.svg"),
                    "content": Base64::encode_string(svg.as_bytes()),
                }))
            }
            "view.close" => {
                self.views.remove(&key);
                Ok(Value::Null)
            }
            _ => Err(Error::new("not_found", method)),
        }
    }
}

#[cfg(test)]
mod canvas_extra_tests {
    use super::*;

    #[test]
    fn group_rename_children_bounds_edge_ops_eraser_and_svg_export() {
        let mut board = CanvasDoc::default();
        let group = board.add_group_node_at((200.0, 200.0), "Backend");
        let card = board.add_text_node_at((200.0, 200.0));
        let link = board.add_link_node_at((500.0, 200.0), "https://refmd.io");
        let edge_id = board.add_edge(&card, &link).unwrap();
        assert!(board.set_edge_label(&edge_id, "depends on"));
        let children = board.enclosed_children(&group);
        assert!(children.iter().any(|(id, _)| id == &card));

        let stroke = board.add_pen_stroke(&[(900.0, 900.0), (950.0, 950.0)]);
        assert!(stroke.is_some());
        let (_, _, max_x, max_y) = board.content_bounds().unwrap();
        assert!(max_x >= 950.0 && max_y >= 950.0);

        let svg = export_canvas_svg(&board);
        assert!(svg.contains("<svg") && svg.contains("depends on") && svg.contains("Backend"));

        assert!(board.erase_stroke_near((905.0, 905.0), 15.0));
        assert!(board.shapes.is_empty());
        assert!(board.delete_edge(&edge_id));
        assert!(board.edges.is_empty());
    }
}
