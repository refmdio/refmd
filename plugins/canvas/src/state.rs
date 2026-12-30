//! Canvas viewport, tool, selection, undo/redo, and host document state.

use refmd_sdk::host::{self, DataPlace, DocumentQuery};
use serde_json::Value;

use crate::board::CanvasDoc;
use crate::crdt::{
    CanvasCrdtSnapshot, apply_type_document_patch, markdown_hash, resolve_loaded_board,
};

pub(crate) const MAX_UNDO: usize = 50;
pub(crate) const MIN_ZOOM: f64 = 0.25;
pub(crate) const MAX_ZOOM: f64 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Tool {
    #[default]
    Select,
    Pan,
    Pen,
    Eraser,
}

impl Tool {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Pan => "pan",
            Self::Pen => "pen",
            Self::Eraser => "eraser",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum DragMode {
    Pan {
        start_x: f64,
        start_y: f64,
        orig_pan: (f64, f64),
    },
    MoveNode {
        id: String,
        start_world: (f64, f64),
        orig_pos: (f64, f64),
        peers: Vec<(String, (f64, f64))>,
        moved: bool,
    },
    ResizeNode {
        id: String,
        start_world: (f64, f64),
        orig_size: (f64, f64),
        moved: bool,
    },
    DrawPen {
        points: Vec<(f64, f64)>,
    },
    Erase {
        erased: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct WorkspaceNote {
    pub(crate) document: String,
    pub(crate) title: String,
    pub(crate) path: String,
}

pub(crate) struct ViewState {
    pub(crate) document: String,
    pub(crate) workspace: Option<String>,
    pub(crate) editable: bool,
    pub(crate) board: CanvasDoc,
    pub(crate) crdt_baseline: Option<CanvasCrdtSnapshot>,
    pub(crate) undo: Vec<CanvasDoc>,
    pub(crate) redo: Vec<CanvasDoc>,
    pub(crate) pan: (f64, f64),
    pub(crate) zoom: f64,
    pub(crate) stage_size: (f64, f64),
    pub(crate) tool: Tool,
    pub(crate) selected: Option<String>,
    pub(crate) selected_nodes: Vec<String>,
    pub(crate) selected_edge: Option<String>,
    pub(crate) edge_label_draft: String,
    pub(crate) editing: Option<String>,
    pub(crate) editing_text: String,
    pub(crate) connecting_from: Option<String>,
    pub(crate) drag: Option<DragMode>,
    pub(crate) dark_theme: bool,
    pub(crate) picking_note: bool,
    pub(crate) pending_file_pos: Option<(f64, f64)>,
    pub(crate) note_filter: String,
    pub(crate) notes: Vec<WorkspaceNote>,
    pub(crate) can_read_documents: bool,
    pub(crate) needs_read_grant: bool,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            document: String::new(),
            workspace: None,
            editable: false,
            board: CanvasDoc::default(),
            crdt_baseline: None,
            undo: Vec::new(),
            redo: Vec::new(),
            pan: (60.0, 60.0),
            zoom: 1.0,
            stage_size: (960.0, 640.0),
            tool: Tool::Select,
            selected: None,
            selected_nodes: Vec::new(),
            selected_edge: None,
            edge_label_draft: String::new(),
            editing: None,
            editing_text: String::new(),
            connecting_from: None,
            drag: None,
            dark_theme: false,
            picking_note: false,
            pending_file_pos: None,
            note_filter: String::new(),
            notes: Vec::new(),
            can_read_documents: true,
            needs_read_grant: false,
        }
    }
}

impl ViewState {
    pub(crate) fn screen_to_world(&self, sx: f64, sy: f64) -> (f64, f64) {
        ((sx - self.pan.0) / self.zoom, (sy - self.pan.1) / self.zoom)
    }

    pub(crate) fn world_to_screen(&self, wx: f64, wy: f64) -> (f64, f64) {
        (wx * self.zoom + self.pan.0, wy * self.zoom + self.pan.1)
    }

    pub(crate) fn viewport_center_world(&self) -> (f64, f64) {
        self.screen_to_world(self.stage_size.0 * 0.5, self.stage_size.1 * 0.5)
    }

    pub(crate) fn push_undo(&mut self) {
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(self.board.clone());
        self.redo.clear();
    }

    pub(crate) fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.board.clone());
        self.board = prev;
        self.editing = None;
        true
    }

    pub(crate) fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.board.clone());
        self.board = next;
        self.editing = None;
        true
    }

    pub(crate) fn fit_to_content(&mut self) {
        let Some((min_x, min_y, max_x, max_y)) = self.board.content_bounds() else {
            self.pan = (60.0, 60.0);
            self.zoom = 1.0;
            return;
        };
        let cw = (max_x - min_x).max(120.0);
        let ch = (max_y - min_y).max(80.0);
        let pad = 80.0;
        let vw = (self.stage_size.0 - pad * 2.0).max(200.0);
        let vh = (self.stage_size.1 - pad * 2.0).max(160.0);
        let zoom = (vw / cw).min(vh / ch).clamp(MIN_ZOOM, 1.25);
        self.zoom = zoom;
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        self.pan = (
            self.stage_size.0 * 0.5 - cx * zoom,
            self.stage_size.1 * 0.5 - cy * zoom,
        );
    }

    pub(crate) fn zoom_at(&mut self, factor: f64, sx: f64, sy: f64) {
        let next = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let ratio = next / self.zoom;
        self.pan.0 = sx - (sx - self.pan.0) * ratio;
        self.pan.1 = sy - (sy - self.pan.1) * ratio;
        self.zoom = next;
    }

    pub(crate) fn load(&mut self, document: &str) {
        self.document = document.to_owned();
        if let Ok(got) = host::document_get(document) {
            if !got.workspace.is_empty() {
                self.workspace = Some(got.workspace);
            }
            let crdt = host::data_get::<Value>(&DataPlace::TypeDocument(document.to_owned()))
                .ok()
                .flatten();
            let (board, baseline, needs_heal) = resolve_loaded_board(crdt.as_ref(), &got.text);
            self.board = board;
            self.crdt_baseline = baseline;
            if needs_heal && self.editable {
                self.save();
            }
        }
        self.refresh_file_previews();
    }

    pub(crate) fn save(&mut self) {
        if self.editable && !self.document.is_empty() {
            let markdown = self.board.to_document();
            let next_snap =
                CanvasCrdtSnapshot::from_board(&self.board, Some(markdown_hash(&markdown)));
            let ops = next_snap.diff_ops(self.crdt_baseline.as_ref());
            if apply_type_document_patch(&self.document, &ops) {
                self.crdt_baseline = Some(next_snap);
            }
            let _ = refmd_sdk::save_document_if_changed(&self.document, &markdown);
        }
    }

    pub(crate) fn load_notes(&mut self, language: &str) {
        if !self.can_read_documents {
            self.needs_read_grant = true;
            self.notes.clear();
            return;
        }
        let query = DocumentQuery {
            workspace: self.workspace.clone(),
            fields: Some(vec!["modified".into()]),
            ..Default::default()
        };
        let untitled = crate::locale::t(language, "untitled_note");
        match host::documents_query(&query) {
            Ok(items) => {
                self.needs_read_grant = false;
                self.notes = items
                    .into_iter()
                    .filter(|item| item.document != self.document)
                    .map(|item| {
                        let title = if item.title.trim().is_empty() {
                            untitled.clone()
                        } else {
                            item.title
                        };
                        let path = if item.path.is_empty() {
                            title.clone()
                        } else {
                            item.path
                        };
                        WorkspaceNote {
                            document: item.document,
                            title,
                            path,
                        }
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

    fn refresh_file_previews(&mut self) {
        for node in &mut self.board.nodes {
            if node["type"].as_str() != Some("file") {
                continue;
            }
            let Some(file_doc) = node["file"].as_str().map(str::to_owned) else {
                continue;
            };
            if let Ok(got) = host::document_get(&file_doc) {
                if !got.title.trim().is_empty() {
                    node["title"] = Value::String(got.title);
                }
                node["preview"] = Value::String(excerpt(&got.text));
            }
        }
    }

    pub(crate) fn start_editing(&mut self, id: &str) {
        let Some(node) = self
            .board
            .nodes
            .iter()
            .find(|n| n["id"].as_str() == Some(id))
        else {
            return;
        };
        let kind = node["type"].as_str().unwrap_or("text");
        if !matches!(kind, "text" | "group" | "link" | "image") {
            return;
        }
        self.selected = Some(id.to_owned());
        self.selected_nodes = vec![id.to_owned()];
        self.selected_edge = None;
        self.editing = Some(id.to_owned());
        self.editing_text = match kind {
            "group" => node["label"].as_str().unwrap_or_default().to_owned(),
            "link" | "image" => node["url"].as_str().unwrap_or_default().to_owned(),
            _ => node["text"].as_str().unwrap_or_default().to_owned(),
        };
    }

    pub(crate) fn commit_edit(&mut self, fields: Option<&serde_json::Map<String, Value>>) -> bool {
        let Some(id) = self.editing.take() else {
            return false;
        };
        let field_id = format!("edit-text:{id}");
        let next_text = fields
            .and_then(|f| f.get(&field_id))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| self.editing_text.clone());
        let field_key = self
            .board
            .nodes
            .iter()
            .find(|n| n["id"].as_str() == Some(id.as_str()))
            .map(|n| match n["type"].as_str().unwrap_or("text") {
                "group" => "label",
                "link" | "image" => "url",
                _ => "text",
            });
        let Some(field_key) = field_key else {
            return false;
        };
        let prev = self
            .board
            .nodes
            .iter()
            .find(|n| n["id"].as_str() == Some(id.as_str()))
            .and_then(|n| n[field_key].as_str())
            .unwrap_or_default()
            .to_owned();
        if prev != next_text {
            self.push_undo();
            if let Some(node) = self
                .board
                .nodes
                .iter_mut()
                .find(|n| n["id"].as_str() == Some(id.as_str()))
            {
                node[field_key] = Value::String(next_text);
            }
            return true;
        }
        false
    }

    pub(crate) fn is_selected_node(&self, id: &str) -> bool {
        self.selected.as_deref() == Some(id) || self.selected_nodes.iter().any(|s| s == id)
    }

    pub(crate) fn select_single_node(&mut self, id: String) {
        self.selected = Some(id.clone());
        self.selected_nodes = vec![id];
        self.selected_edge = None;
    }

    pub(crate) fn toggle_node_selection(&mut self, id: String) {
        self.selected_edge = None;
        if let Some(pos) = self.selected_nodes.iter().position(|s| s == &id) {
            self.selected_nodes.remove(pos);
            self.selected = self.selected_nodes.last().cloned();
        } else {
            self.selected_nodes.push(id.clone());
            self.selected = Some(id);
        }
    }

    pub(crate) fn update_stage_size(&mut self, value: &Value) {
        if let (Some(w), Some(h)) = (value["width"].as_f64(), value["height"].as_f64())
            && w > 50.0
            && h > 50.0
        {
            self.stage_size = (w, h);
        }
    }
}

pub(crate) fn excerpt(markdown: &str) -> String {
    let body = refmd_sdk::split_frontmatter(markdown).body.trim_start();
    body.chars().take(600).collect()
}
