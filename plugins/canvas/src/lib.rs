//! The official Canvas plugin (`org.refmd.canvas`): a JSON Canvas infinite
//! board built on RefMD's `refmd-canvas` surface, storing unified Markdown cards, workspace document cards, groups, connected Bezier
//! edges, and optional freehand shapes directly in the document for E2EE sync.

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

#[derive(Clone, Debug)]
struct WorkspaceNote {
    document: String,
    title: String,
    path: String,
}

#[derive(Default)]
struct ViewState {
    document: String,
    workspace: Option<String>,
    editable: bool,
    board: CanvasDoc,
    picking_note: bool,
    pending_file_pos: Option<(f64, f64)>,
    note_filter: String,
    notes: Vec<WorkspaceNote>,
    needs_read_grant: bool,
}

impl ViewState {
    fn load(&mut self, document: &str) {
        self.document = document.to_owned();
        if let Ok(got) = call::<_, Value>("document.get", &json!({ "document": document })) {
            if let Some(ws) = got["workspace"].as_str() {
                self.workspace = Some(ws.to_owned());
            }
            if let Some(text) = got["text"].as_str() {
                self.board = CanvasDoc::from_document(text);
            }
        }
        self.refresh_file_previews();
    }

    fn save(&self) {
        if self.editable && !self.document.is_empty() {
            let _ = refmd_plugin_sdk::save_document_if_changed(
                &self.document,
                &self.board.to_document(),
            );
        }
    }

    fn load_notes(&mut self, language: &str) {
        let mut params = json!({ "fields": ["modified"] });
        if let Some(ws) = &self.workspace {
            params["workspace"] = Value::String(ws.clone());
        }
        let untitled = crate::locale::t(language, "untitled_note");
        match call::<_, Value>("documents.query", &params) {
            Ok(val) => {
                self.needs_read_grant = false;
                self.notes = val
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| {
                        let document = item["document"].as_str()?.to_owned();
                        if document == self.document {
                            return None;
                        }
                        let title = item["title"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| untitled.clone());
                        let path = item["path"].as_str().unwrap_or(&title).to_owned();
                        Some(WorkspaceNote {
                            document,
                            title,
                            path,
                        })
                    })
                    .collect();
                self.notes.sort_by_key(|a| a.title.to_lowercase());
            }
            Err(_) => {
                self.needs_read_grant = true;
                self.notes.clear();
            }
        }
    }

    /// Updates cached title/preview snippets for any `file` nodes on the board.
    fn refresh_file_previews(&mut self) {
        for node in &mut self.board.nodes {
            if node["type"].as_str() != Some("file") {
                continue;
            }
            let Some(file_doc) = node["file"].as_str().map(str::to_owned) else {
                continue;
            };
            if let Ok(got) = call::<_, Value>("document.get", &json!({ "document": file_doc })) {
                if let Some(title) = got["title"].as_str().filter(|s| !s.trim().is_empty()) {
                    node["title"] = Value::String(title.to_owned());
                }
                if let Some(text) = got["text"].as_str() {
                    node["preview"] = Value::String(excerpt(text));
                }
            }
        }
    }

    fn render(&self) -> Value {
        let q = self.note_filter.trim().to_lowercase();
        let filtered_notes: Vec<Value> = self
            .notes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                q.is_empty()
                    || n.title.to_lowercase().contains(&q)
                    || n.path.to_lowercase().contains(&q)
            })
            .take(50)
            .map(|(idx, n)| {
                json!({
                    "index": idx,
                    "title": n.title,
                    "path": n.path,
                })
            })
            .collect();
        json!({
            "template": "canvas",
            "data": {
                "editable": self.editable,
                "nodes": self.board.nodes,
                "edges": self.board.edges,
                "shapes": self.board.shapes,
                "picking_note": self.picking_note,
                "note_filter": self.note_filter,
                "notes": filtered_notes,
                "needs_read_grant": self.needs_read_grant,
            }
        })
    }
}

fn excerpt(markdown: &str) -> String {
    let body = strip_frontmatter(markdown);
    body.chars().take(600).collect()
}

fn strip_frontmatter(markdown: &str) -> &str {
    let Some(rest) = markdown
        .strip_prefix("---\n")
        .or_else(|| markdown.strip_prefix("---\r\n"))
    else {
        return markdown;
    };
    let mut offset = 0usize;
    for raw in rest.split_inclusive('\n') {
        let trimmed = raw.trim();
        offset += raw.len();
        if trimmed == "---" || trimmed == "..." {
            return rest[offset..].trim_start();
        }
    }
    markdown
}

#[derive(Default)]
pub struct CanvasPlugin {
    views: HashMap<String, ViewState>,
    language: String,
}

impl Plugin for CanvasPlugin {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        if let Some(language) = params["language"].as_str() {
            self.language = language.to_owned();
        }
        let key = refmd_plugin_sdk::view_key(&params);
        match method {
            "plugin.activate" | "plugin.deactivate" | "event" => Ok(Value::Null),
            "command.run" if params["command"] == "new-canvas" => {
                if let Some(ws) = params["workspace"].as_str() {
                    let title = crate::locale::t(&self.language, "untitled_canvas");
                    let created = call::<_, Value>(
                        "document.create",
                        &json!({
                            "workspace": ws,
                            "title": title,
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
                if let Some(ws) = params["workspace"].as_str() {
                    state.workspace = Some(ws.to_owned());
                }
                if let Some(doc) = params["document"].as_str() {
                    state.load(doc);
                }
                Ok(state.render())
            }
            "view.event" => {
                let state = self.views.entry(key).or_default();
                let event = &params["event"];
                if let Some(filter) = event["fields"]["note-filter"].as_str() {
                    state.note_filter = filter.to_owned();
                }
                let target = event["target"].as_str().unwrap_or_default();
                let kind = event["type"].as_str().unwrap_or_default();
                let mut mutated = false;

                match (target, kind) {
                    ("board", "board") if state.editable => {
                        mutated = state.board.apply_board(&event["value"]);
                    }
                    ("board", "open-file") => {
                        if let Some(doc_id) = event["value"].as_str() {
                            let _ = call::<_, Value>(
                                "workspace.open",
                                &json!({ "document": doc_id, "place": "new_tab" }),
                            );
                        }
                    }
                    ("board", "request-add-file") if state.editable => {
                        let pos = event["value"]["x"]
                            .as_f64()
                            .zip(event["value"]["y"].as_f64());
                        let force_open = event["value"]["force_open"].as_bool().unwrap_or(false);
                        state.pending_file_pos = pos;
                        state.picking_note = if force_open {
                            true
                        } else {
                            !state.picking_note
                        };
                        if state.picking_note {
                            state.note_filter.clear();
                            state.load_notes(&self.language);
                        }
                    }
                    ("close-note-picker" | "picker-backdrop", "click") => {
                        state.picking_note = false;
                        state.pending_file_pos = None;
                    }
                    ("note-picker-form", "key") => {
                        if event["value"].as_str() == Some("Escape") {
                            state.picking_note = false;
                            state.pending_file_pos = None;
                        }
                    }
                    ("note-filter", "input" | "change") => {
                        state.note_filter = event["value"].as_str().unwrap_or_default().to_owned();
                    }
                    (t, "click") if t.starts_with("pick-note:") && state.editable => {
                        if let Ok(idx) = t["pick-note:".len()..].parse::<usize>()
                            && let Some(note) = state.notes.get(idx).cloned()
                        {
                            let preview = call::<_, Value>(
                                "document.get",
                                &json!({ "document": note.document }),
                            )
                            .ok()
                            .and_then(|g| g["text"].as_str().map(excerpt))
                            .unwrap_or_default();
                            let pos = state.pending_file_pos.take();
                            state.board.add_file_node_at(
                                &note.document,
                                &note.title,
                                &preview,
                                pos,
                            );
                            state.picking_note = false;
                            mutated = true;
                        }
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
