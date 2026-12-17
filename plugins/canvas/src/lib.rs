//! The official Canvas plugin (`org.refmd.canvas`): a JSON Canvas 1.0 infinite
//! board built purely on RefMD's generic plugin view primitives (`<svg>`,
//! CSS absolute positioning, `<refmd-markdown>`, and element-local pointer /
//! wheel events).

pub mod board;

use std::collections::HashMap;

use base64ct::{Base64, Encoding as _};
use refmd_plugin_sdk::host::{self, CreateDocument, DocumentQuery, OpenTarget};
use refmd_plugin_sdk::{Error, Plugin};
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

const MAX_UNDO: usize = 50;
const MIN_ZOOM: f64 = 0.25;
const MAX_ZOOM: f64 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Tool {
    #[default]
    Select,
    Pan,
    Pen,
    Eraser,
}

impl Tool {
    fn as_str(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Pan => "pan",
            Self::Pen => "pen",
            Self::Eraser => "eraser",
        }
    }
}

#[derive(Clone, Debug)]
enum DragMode {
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
struct WorkspaceNote {
    document: String,
    title: String,
    path: String,
}

struct ViewState {
    document: String,
    workspace: Option<String>,
    editable: bool,
    board: CanvasDoc,
    undo: Vec<CanvasDoc>,
    redo: Vec<CanvasDoc>,
    pan: (f64, f64),
    zoom: f64,
    stage_size: (f64, f64),
    tool: Tool,
    selected: Option<String>,
    selected_nodes: Vec<String>,
    selected_edge: Option<String>,
    edge_label_draft: String,
    editing: Option<String>,
    editing_text: String,
    connecting_from: Option<String>,
    drag: Option<DragMode>,
    dark_theme: bool,
    picking_note: bool,
    pending_file_pos: Option<(f64, f64)>,
    note_filter: String,
    notes: Vec<WorkspaceNote>,
    needs_read_grant: bool,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            document: String::new(),
            workspace: None,
            editable: false,
            board: CanvasDoc::default(),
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
            needs_read_grant: false,
        }
    }
}

impl ViewState {
    fn screen_to_world(&self, sx: f64, sy: f64) -> (f64, f64) {
        ((sx - self.pan.0) / self.zoom, (sy - self.pan.1) / self.zoom)
    }

    fn world_to_screen(&self, wx: f64, wy: f64) -> (f64, f64) {
        (wx * self.zoom + self.pan.0, wy * self.zoom + self.pan.1)
    }

    fn viewport_center_world(&self) -> (f64, f64) {
        self.screen_to_world(self.stage_size.0 * 0.5, self.stage_size.1 * 0.5)
    }

    fn push_undo(&mut self) {
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(self.board.clone());
        self.redo.clear();
    }

    fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.board.clone());
        self.board = prev;
        self.editing = None;
        true
    }

    fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.board.clone());
        self.board = next;
        self.editing = None;
        true
    }

    fn fit_to_content(&mut self) {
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

    fn zoom_at(&mut self, factor: f64, sx: f64, sy: f64) {
        let next = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let ratio = next / self.zoom;
        self.pan.0 = sx - (sx - self.pan.0) * ratio;
        self.pan.1 = sy - (sy - self.pan.1) * ratio;
        self.zoom = next;
    }

    fn load(&mut self, document: &str) {
        self.document = document.to_owned();
        if let Ok(got) = host::document_get(document) {
            if !got.workspace.is_empty() {
                self.workspace = Some(got.workspace);
            }
            self.board = CanvasDoc::from_document(&got.text);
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

    fn start_editing(&mut self, id: &str) {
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

    fn commit_edit(&mut self, fields: Option<&serde_json::Map<String, Value>>) -> bool {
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

    fn is_selected_node(&self, id: &str) -> bool {
        self.selected.as_deref() == Some(id) || self.selected_nodes.iter().any(|s| s == id)
    }

    fn select_single_node(&mut self, id: String) {
        self.selected = Some(id.clone());
        self.selected_nodes = vec![id];
        self.selected_edge = None;
    }

    fn toggle_node_selection(&mut self, id: String) {
        self.selected_edge = None;
        if let Some(pos) = self.selected_nodes.iter().position(|s| s == &id) {
            self.selected_nodes.remove(pos);
            self.selected = self.selected_nodes.last().cloned();
        } else {
            self.selected_nodes.push(id.clone());
            self.selected = Some(id);
        }
    }

    fn update_stage_size(&mut self, value: &Value) {
        if let (Some(w), Some(h)) = (value["width"].as_f64(), value["height"].as_f64())
            && w > 50.0
            && h > 50.0
        {
            self.stage_size = (w, h);
        }
    }

    fn render(&self) -> Value {
        let (sw, sh) = self.stage_size;
        let dot_step = (28.0 * self.zoom).clamp(16.0, 56.0);
        let grid_ox = self.pan.0.rem_euclid(dot_step);
        let grid_oy = self.pan.1.rem_euclid(dot_step);

        let mut rendered_shapes = Vec::new();
        let stroke_color = if self.dark_theme {
            "#cbd5e1"
        } else {
            "#334155"
        };
        for shape in &self.board.shapes {
            if let Some(pts) = shape["points"].as_array()
                && let Some(d) = svg_polyline(pts, |wx, wy| self.world_to_screen(wx, wy))
            {
                let width = shape["strokeWidth"].as_f64().unwrap_or(2.0) * self.zoom;
                rendered_shapes.push(json!({
                    "d": d,
                    "color": stroke_color,
                    "width": format!("{:.1}", width.clamp(1.0, 8.0)),
                }));
            }
        }
        if let Some(DragMode::DrawPen { points }) = &self.drag
            && points.len() >= 2
        {
            let mut d = String::new();
            for (i, &(wx, wy)) in points.iter().enumerate() {
                let (px, py) = self.world_to_screen(wx, wy);
                if i == 0 {
                    d.push_str(&format!("M{:.1} {:.1}", px, py));
                } else {
                    d.push_str(&format!(" L{:.1} {:.1}", px, py));
                }
            }
            rendered_shapes.push(json!({
                "d": d,
                "color": stroke_color,
                "width": format!("{:.1}", (2.5 * self.zoom).clamp(1.0, 8.0)),
            }));
        }

        let edge_default = if self.dark_theme {
            "#94a3b8"
        } else {
            "#64748b"
        };
        let mut rendered_edges = Vec::new();
        for edge in &self.board.edges {
            let Some(from_id) = edge["fromNode"].as_str() else {
                continue;
            };
            let Some(to_id) = edge["toNode"].as_str() else {
                continue;
            };
            let Some(a) = self.board.node_rect(from_id) else {
                continue;
            };
            let Some(b) = self.board.node_rect(to_id) else {
                continue;
            };
            let from_side = edge["fromSide"].as_str().unwrap_or("right");
            let to_side = edge["toSide"].as_str().unwrap_or("left");
            let (ax, ay) = anchor_point(a, from_side);
            let (bx, by) = anchor_point(b, to_side);
            let (sax, say) = self.world_to_screen(ax, ay);
            let (sbx, sby) = self.world_to_screen(bx, by);
            let dist = ((sbx - sax).hypot(sby - say) * 0.45).clamp(32.0, 180.0);
            let (c1x, c1y) = offset_side(sax, say, from_side, dist);
            let (c2x, c2y) = offset_side(sbx, sby, to_side, dist);
            let d = format!(
                "M{:.1} {:.1} C{:.1} {:.1}, {:.1} {:.1}, {:.1} {:.1}",
                sax, say, c1x, c1y, c2x, c2y, sbx, sby
            );
            let arrow_d = if edge["toEnd"].as_str().unwrap_or("arrow") == "arrow" {
                Some(arrow_head(c2x, c2y, sbx, sby))
            } else {
                None
            };
            let edge_id = edge["id"].as_str().unwrap_or_default();
            let edge_label = edge["label"].as_str().unwrap_or_default();
            let is_selected_edge = self.selected_edge.as_deref() == Some(edge_id);
            let color = if is_selected_edge {
                "#3b82f6"
            } else {
                preset_hex(edge["color"].as_str()).unwrap_or(edge_default)
            };
            let mx = ((sax + 3.0 * c1x + 3.0 * c2x + sbx) / 8.0).round() as i64;
            let my = ((say + 3.0 * c1y + 3.0 * c2y + sby) / 8.0).round() as i64;
            rendered_edges.push(json!({
                "id": edge_id,
                "d": d,
                "arrow_d": arrow_d,
                "color": color,
                "selected": is_selected_edge,
                "label": edge_label,
                "mx": mx,
                "my": my,
            }));
        }

        // Render groups first, then cards/files on top.
        let mut ordered: Vec<&Value> = self.board.nodes.iter().collect();
        ordered.sort_by_key(|n| {
            if n["type"].as_str() == Some("group") {
                0
            } else {
                1
            }
        });

        let mut rendered_nodes = Vec::with_capacity(ordered.len());
        for node in ordered {
            let Some(id) = node["id"].as_str() else {
                continue;
            };
            let kind = node["type"].as_str().unwrap_or("text");
            let wx = node["x"].as_f64().unwrap_or(0.0);
            let wy = node["y"].as_f64().unwrap_or(0.0);
            let ww = node["width"].as_f64().unwrap_or(240.0).max(80.0);
            let wh = node["height"].as_f64().unwrap_or(120.0).max(50.0);
            let (sx, sy) = self.world_to_screen(wx, wy);
            let color_hex = preset_hex(node["color"].as_str());
            let raw_url = node["url"].as_str().unwrap_or_default().trim();
            let link_md = if kind == "link"
                && (raw_url.starts_with("https://")
                    || raw_url.starts_with("http://")
                    || raw_url.starts_with("refmd:"))
                && !raw_url.chars().any(char::is_whitespace)
            {
                let escaped_label = raw_url.replace('[', "\\[").replace(']', "\\]");
                format!("[{escaped_label}](<{raw_url}>)")
            } else {
                String::new()
            };
            let image_url = if kind == "image"
                && raw_url.starts_with("data:image/")
                && !raw_url.chars().any(char::is_whitespace)
            {
                raw_url
            } else {
                ""
            };
            rendered_nodes.push(json!({
                "id": id,
                "kind": kind,
                "sx": sx.round() as i64,
                "sy": sy.round() as i64,
                "sw": (ww * self.zoom).round().max(48.0) as i64,
                "sh": (wh * self.zoom).round().max(32.0) as i64,
                "selected": self.is_selected_node(id),
                "connecting": self.connecting_from.as_deref() == Some(id),
                "editing": self.editing.as_deref() == Some(id),
                "text": node["text"].as_str().unwrap_or_default(),
                "title": node["title"].as_str().unwrap_or_default(),
                "preview": node["preview"].as_str().unwrap_or_default(),
                "label": node["label"].as_str().unwrap_or_default(),
                "url": raw_url,
                "link_md": link_md,
                "image_url": image_url,
                "border_color": color_hex,
                "bg_color": Value::Null,
            }));
        }

        let selected_node = self.selected.as_deref().and_then(|sid| {
            self.board
                .nodes
                .iter()
                .find(|n| n["id"].as_str() == Some(sid))
        });
        let selected_kind = selected_node.and_then(|n| n["type"].as_str());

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
                "stage_w": sw.round() as i64,
                "stage_h": sh.round() as i64,
                "grid_step": format!("{dot_step:.2}"),
                "grid_ox": format!("{grid_ox:.2}"),
                "grid_oy": format!("{grid_oy:.2}"),
                "dot_color": if self.dark_theme { "#ffffff" } else { "#0f172a" },
                "dot_opacity": if self.dark_theme { "0.14" } else { "0.16" },
                "rendered_shapes": rendered_shapes,
                "rendered_edges": rendered_edges,
                "rendered_nodes": rendered_nodes,
                "is_empty": self.board.nodes.is_empty() && self.board.shapes.is_empty(),
                "tool": self.tool.as_str(),
                "zoom_pct": (self.zoom * 100.0).round() as i64,
                "selected_id": self.selected,
                "selected_count": self.selected_nodes.len(),
                "selected_edge": self.selected_edge,
                "edge_label_draft": self.edge_label_draft,
                "selected_is_text": matches!(selected_kind, Some("text" | "group" | "link" | "image")),
                "selected_is_file": selected_kind == Some("file"),
                "editing_text": self.editing_text,
                "connecting_from": self.connecting_from,
                "picking_note": self.picking_note,
                "note_filter": self.note_filter,
                "notes": filtered_notes,
                "needs_read_grant": self.needs_read_grant,
            }
        })
    }
}

fn preset_hex(code: Option<&str>) -> Option<&'static str> {
    match code? {
        "1" => Some("#ef4444"),
        "2" => Some("#f97316"),
        "3" => Some("#eab308"),
        "4" => Some("#22c55e"),
        "5" => Some("#06b6d4"),
        "6" => Some("#a855f7"),
        _ => None,
    }
}

fn anchor_point(rect: (f64, f64, f64, f64), side: &str) -> (f64, f64) {
    let (x, y, w, h) = rect;
    match side {
        "top" => (x + w * 0.5, y),
        "bottom" => (x + w * 0.5, y + h),
        "left" => (x, y + h * 0.5),
        _ => (x + w, y + h * 0.5),
    }
}

fn offset_side(x: f64, y: f64, side: &str, dist: f64) -> (f64, f64) {
    match side {
        "top" => (x, y - dist),
        "bottom" => (x, y + dist),
        "left" => (x - dist, y),
        _ => (x + dist, y),
    }
}

fn arrow_head(cx: f64, cy: f64, tx: f64, ty: f64) -> String {
    let angle = (ty - cy).atan2(tx - cx);
    let len = 10.0;
    let spread = 0.42;
    let p1x = tx - len * (angle - spread).cos();
    let p1y = ty - len * (angle - spread).sin();
    let p2x = tx - len * (angle + spread).cos();
    let p2y = ty - len * (angle + spread).sin();
    format!(
        "M{:.1} {:.1} L{:.1} {:.1} L{:.1} {:.1} Z",
        tx, ty, p1x, p1y, p2x, p2y
    )
}

fn svg_polyline(pts: &[Value], map: impl Fn(f64, f64) -> (f64, f64)) -> Option<String> {
    if pts.len() < 2 {
        return None;
    }
    let mut d = String::new();
    for (i, pt) in pts.iter().enumerate() {
        let (wx, wy) = if let Some(arr) = pt.as_array() {
            (arr.first()?.as_f64()?, arr.get(1)?.as_f64()?)
        } else {
            (pt["x"].as_f64()?, pt["y"].as_f64()?)
        };
        let (sx, sy) = map(wx, wy);
        if i == 0 {
            d.push_str(&format!("M{:.1} {:.1}", sx, sy));
        } else {
            d.push_str(&format!(" L{:.1} {:.1}", sx, sy));
        }
    }
    Some(d)
}

fn excerpt(markdown: &str) -> String {
    let body = refmd_plugin_sdk::split_frontmatter(markdown)
        .body
        .trim_start();
    body.chars().take(600).collect()
}

fn has_modifier(event: &Value, name: &str) -> bool {
    event["modifiers"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|m| m.as_str() == Some(name)))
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
                    let created = host::document_create(&CreateDocument {
                        workspace: ws.to_owned(),
                        title,
                        kind: Some("canvas".into()),
                        parent: None,
                        text: Some(CanvasDoc::default().to_document()),
                    })?;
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
                let event = &params["event"];
                let fields = event["fields"].as_object();
                if let Some(filter) = fields
                    .and_then(|f| f.get("note-filter"))
                    .and_then(Value::as_str)
                {
                    state.note_filter = filter.to_owned();
                }
                if let Some(editing_id) = state.editing.as_deref() {
                    let field_id = format!("edit-text:{editing_id}");
                    if let Some(text) = fields
                        .and_then(|f| f.get(&field_id))
                        .and_then(Value::as_str)
                    {
                        state.editing_text = text.to_owned();
                    }
                }
                let target = event["target"].as_str().unwrap_or_default();
                let kind = event["type"].as_str().unwrap_or_default();
                let val = &event["value"];
                let mut mutated = false;

                match (target, kind) {
                    ("stage", "resize") => {
                        state.update_stage_size(val);
                    }
                    // Viewport wheel: pan or Ctrl/Meta+wheel zoom
                    ("stage", "wheel") => {
                        state.update_stage_size(val);
                        let sx = val["x"].as_f64().unwrap_or(state.stage_size.0 * 0.5);
                        let sy = val["y"].as_f64().unwrap_or(state.stage_size.1 * 0.5);
                        let dx = val["dx"].as_f64().unwrap_or(0.0);
                        let dy = val["dy"].as_f64().unwrap_or(0.0);
                        if has_modifier(event, "ctrl") || has_modifier(event, "meta") {
                            let factor = (1.0 + dy.clamp(-80.0, 80.0) * 0.0045).clamp(0.75, 1.35);
                            state.zoom_at(factor, sx, sy);
                        } else if has_modifier(event, "shift") && dx.abs() < 0.01 {
                            state.pan.0 += dy;
                        } else {
                            state.pan.0 += dx;
                            state.pan.1 += dy;
                        }
                    }
                    // Stage pointer down: pan or freehand pen
                    ("stage", "pointerdown") => {
                        state.update_stage_size(val);
                        if state.editing.is_some() && state.commit_edit(fields) {
                            mutated = true;
                        }
                        state.selected = None;
                        state.connecting_from = None;
                        let sx = val["x"].as_f64().unwrap_or(0.0);
                        let sy = val["y"].as_f64().unwrap_or(0.0);
                        let click_count = val["click_count"].as_u64().unwrap_or(1);
                        if click_count == 2 && state.editable && state.tool == Tool::Select {
                            state.push_undo();
                            let world = state.screen_to_world(sx, sy);
                            let id = state.board.add_text_node_at(world);
                            state.start_editing(&id);
                            mutated = true;
                        } else if state.tool == Tool::Pen && state.editable {
                            let world = state.screen_to_world(sx, sy);
                            state.drag = Some(DragMode::DrawPen {
                                points: vec![world],
                            });
                        } else if state.tool == Tool::Eraser && state.editable {
                            let world = state.screen_to_world(sx, sy);
                            let radius = (14.0 / state.zoom).max(8.0);
                            let mut erased = false;
                            let snapshot = state.board.clone();
                            if state.board.erase_stroke_near(world, radius) {
                                state.undo.push(snapshot);
                                if state.undo.len() > MAX_UNDO {
                                    state.undo.remove(0);
                                }
                                state.redo.clear();
                                erased = true;
                                mutated = true;
                            }
                            state.drag = Some(DragMode::Erase { erased });
                        } else {
                            state.selected = None;
                            state.selected_nodes.clear();
                            state.selected_edge = None;
                            state.drag = Some(DragMode::Pan {
                                start_x: sx,
                                start_y: sy,
                                orig_pan: state.pan,
                            });
                        }
                    }
                    // Stage pointer move: update active pan/move/resize/pen drag
                    ("stage", "pointermove") => {
                        state.update_stage_size(val);
                        let sx = val["x"].as_f64().unwrap_or(0.0);
                        let sy = val["y"].as_f64().unwrap_or(0.0);
                        let world = state.screen_to_world(sx, sy);
                        match state.drag.as_mut() {
                            Some(DragMode::Pan {
                                start_x,
                                start_y,
                                orig_pan,
                            }) => {
                                state.pan =
                                    (orig_pan.0 + (sx - *start_x), orig_pan.1 + (sy - *start_y));
                            }
                            Some(DragMode::MoveNode {
                                id,
                                start_world,
                                orig_pos,
                                peers,
                                moved,
                            }) => {
                                let id = id.clone();
                                let peers = peers.clone();
                                let dx = (world.0 - start_world.0).round();
                                let dy = (world.1 - start_world.1).round();
                                let nx = (orig_pos.0 + dx).round();
                                let ny = (orig_pos.1 + dy).round();
                                if !*moved {
                                    *moved = true;
                                    let snapshot = state.board.clone();
                                    state.undo.push(snapshot);
                                    if state.undo.len() > MAX_UNDO {
                                        state.undo.remove(0);
                                    }
                                    state.redo.clear();
                                }
                                if let Some(node) = state
                                    .board
                                    .nodes
                                    .iter_mut()
                                    .find(|n| n["id"].as_str() == Some(id.as_str()))
                                {
                                    node["x"] = json!(nx);
                                    node["y"] = json!(ny);
                                }
                                for (peer_id, (px, py)) in peers {
                                    if let Some(peer) = state
                                        .board
                                        .nodes
                                        .iter_mut()
                                        .find(|n| n["id"].as_str() == Some(peer_id.as_str()))
                                    {
                                        peer["x"] = json!((px + dx).round());
                                        peer["y"] = json!((py + dy).round());
                                    }
                                }
                            }
                            Some(DragMode::ResizeNode {
                                id,
                                start_world,
                                orig_size,
                                moved,
                            }) => {
                                let id = id.clone();
                                let nw =
                                    (orig_size.0 + (world.0 - start_world.0)).max(100.0).round();
                                let nh =
                                    (orig_size.1 + (world.1 - start_world.1)).max(64.0).round();
                                if !*moved {
                                    *moved = true;
                                    let snapshot = state.board.clone();
                                    state.undo.push(snapshot);
                                    if state.undo.len() > MAX_UNDO {
                                        state.undo.remove(0);
                                    }
                                    state.redo.clear();
                                }
                                if let Some(node) = state
                                    .board
                                    .nodes
                                    .iter_mut()
                                    .find(|n| n["id"].as_str() == Some(id.as_str()))
                                {
                                    node["width"] = json!(nw);
                                    node["height"] = json!(nh);
                                }
                            }
                            Some(DragMode::DrawPen { points })
                                if points.last().is_none_or(|(px, py)| {
                                    (world.0 - px).hypot(world.1 - py) >= 3.0
                                }) =>
                            {
                                points.push(world);
                            }
                            Some(DragMode::Erase { erased }) => {
                                let radius = (14.0 / state.zoom).max(8.0);
                                if !*erased {
                                    let snapshot = state.board.clone();
                                    if state.board.erase_stroke_near(world, radius) {
                                        *erased = true;
                                        state.undo.push(snapshot);
                                        if state.undo.len() > MAX_UNDO {
                                            state.undo.remove(0);
                                        }
                                        state.redo.clear();
                                        mutated = true;
                                    }
                                } else if state.board.erase_stroke_near(world, radius) {
                                    mutated = true;
                                }
                            }
                            Some(DragMode::DrawPen { .. }) | None => {}
                        }
                    }
                    ("stage", "pointerup") => match state.drag.take() {
                        Some(DragMode::MoveNode { moved: true, .. })
                        | Some(DragMode::ResizeNode { moved: true, .. }) => {
                            mutated = true;
                        }
                        Some(DragMode::DrawPen { points }) if points.len() >= 2 => {
                            state.push_undo();
                            if state.board.add_pen_stroke(&points).is_some() {
                                mutated = true;
                            }
                        }
                        Some(DragMode::Erase { erased: true }) => {
                            mutated = true;
                        }
                        _ => {}
                    },
                    // Node pointer down: select, edit on double-click, connect, or start moving
                    (t, "pointerdown") if t.starts_with("node:") => {
                        let node_id = t["node:".len()..].to_owned();
                        if state.editing.as_deref() == Some(node_id.as_str()) {
                            // Keep the active editor undisturbed while clicking inside it.
                        } else {
                            if state.editing.is_some() && state.commit_edit(fields) {
                                mutated = true;
                            }
                            let click_count = val["click_count"].as_u64().unwrap_or(1);
                            if click_count >= 2 && state.connecting_from.is_none() {
                                state.drag = None;
                                if let Some(node) = state
                                    .board
                                    .nodes
                                    .iter()
                                    .find(|n| n["id"].as_str() == Some(node_id.as_str()))
                                    .cloned()
                                {
                                    if node["type"].as_str() == Some("file") {
                                        if let Some(doc) = node["file"].as_str() {
                                            let _ = host::workspace_open(&OpenTarget {
                                                document: Some(doc.to_owned()),
                                                place: Some("new_tab".into()),
                                                ..Default::default()
                                            });
                                        }
                                    } else if state.editable {
                                        state.start_editing(&node_id);
                                    }
                                }
                            } else if let Some(from) = state.connecting_from.take()
                                && state.editable
                            {
                                state.push_undo();
                                if state.board.add_edge(&from, &node_id).is_some() {
                                    mutated = true;
                                }
                                state.select_single_node(node_id);
                            } else {
                                let shift = val["shift"].as_bool().unwrap_or(false);
                                if shift {
                                    state.toggle_node_selection(node_id.clone());
                                } else if !state.is_selected_node(&node_id) {
                                    state.select_single_node(node_id.clone());
                                } else {
                                    state.selected = Some(node_id.clone());
                                    state.selected_edge = None;
                                }
                                if state.editable
                                    && state.tool == Tool::Select
                                    && let Some((nx, ny, _, _)) = state.board.node_rect(&node_id)
                                {
                                    let lx = val["x"].as_f64().unwrap_or(0.0);
                                    let ly = val["y"].as_f64().unwrap_or(0.0);
                                    let (sx, sy) = state.world_to_screen(nx, ny);
                                    let start_world =
                                        state.screen_to_world(sx.round() + lx, sy.round() + ly);
                                    let mut peers: Vec<(String, (f64, f64))> = Vec::new();
                                    let is_group = state
                                        .board
                                        .nodes
                                        .iter()
                                        .find(|n| n["id"].as_str() == Some(node_id.as_str()))
                                        .and_then(|n| n["type"].as_str())
                                        == Some("group");
                                    if is_group {
                                        peers.extend(state.board.enclosed_children(&node_id));
                                    }
                                    for sel_id in &state.selected_nodes {
                                        if sel_id != &node_id
                                            && !peers.iter().any(|(pid, _)| pid == sel_id)
                                            && let Some((px, py, _, _)) =
                                                state.board.node_rect(sel_id)
                                        {
                                            peers.push((sel_id.clone(), (px, py)));
                                        }
                                    }
                                    state.drag = Some(DragMode::MoveNode {
                                        id: node_id,
                                        start_world,
                                        orig_pos: (nx, ny),
                                        peers,
                                        moved: false,
                                    });
                                }
                            }
                        }
                    }
                    (t, "pointerdown") if t.starts_with("resize:") && state.editable => {
                        let node_id = t["resize:".len()..].to_owned();
                        if let Some((nx, ny, nw, nh)) = state.board.node_rect(&node_id) {
                            let lx = val["x"].as_f64().unwrap_or(0.0);
                            let ly = val["y"].as_f64().unwrap_or(0.0);
                            let hw = val["width"].as_f64().unwrap_or(12.0);
                            let hh = val["height"].as_f64().unwrap_or(12.0);
                            let (sx, sy) = state.world_to_screen(nx, ny);
                            let sw = (nw * state.zoom).round().max(48.0);
                            let sh = (nh * state.zoom).round().max(32.0);
                            let px = sx.round() + sw - 2.0 - hw + lx;
                            let py = sy.round() + sh - 2.0 - hh + ly;
                            let start_world = state.screen_to_world(px, py);
                            state.drag = Some(DragMode::ResizeNode {
                                id: node_id,
                                start_world,
                                orig_size: (nw, nh),
                                moved: false,
                            });
                        }
                    }
                    // Toolbar & action buttons
                    ("save-edit", "click") if state.editable => {
                        if state.commit_edit(fields) {
                            mutated = true;
                        }
                    }
                    (t, "submit") if t.starts_with("edit-form:") && state.editable => {
                        if state.commit_edit(fields) {
                            mutated = true;
                        }
                    }
                    ("tool:select", "click") => state.tool = Tool::Select,
                    ("tool:pan", "click") => state.tool = Tool::Pan,
                    ("tool:pen", "click") => state.tool = Tool::Pen,
                    ("tool:eraser", "click") => state.tool = Tool::Eraser,
                    (t, "click") if t.starts_with("edge:") => {
                        let edge_id = t["edge:".len()..].to_owned();
                        state.selected = None;
                        state.selected_nodes.clear();
                        state.edge_label_draft = state
                            .board
                            .edges
                            .iter()
                            .find(|e| e["id"].as_str() == Some(edge_id.as_str()))
                            .and_then(|e| e["label"].as_str())
                            .unwrap_or_default()
                            .to_owned();
                        state.selected_edge = Some(edge_id);
                    }
                    ("edge-label-input", "input" | "change") => {
                        state.edge_label_draft = val.as_str().unwrap_or_default().to_owned();
                    }
                    ("edge-label-form", "submit") | ("save-edge-label", "click")
                        if state.editable =>
                    {
                        if let Some(edge_id) = state.selected_edge.clone() {
                            let label = fields
                                .and_then(|f| f.get("edge-label-input"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| state.edge_label_draft.clone());
                            state.push_undo();
                            if state.board.set_edge_label(&edge_id, &label) {
                                state.edge_label_draft = label;
                                mutated = true;
                            }
                        }
                    }
                    ("add-link", "click") if state.editable => {
                        state.push_undo();
                        let center = state.viewport_center_world();
                        let id = state.board.add_link_node_at(center, "https://");
                        state.start_editing(&id);
                        mutated = true;
                    }
                    ("add-image", "click") if state.editable => {
                        state.push_undo();
                        let center = state.viewport_center_world();
                        let id = state.board.add_image_node_at(center, "");
                        state.start_editing(&id);
                        mutated = true;
                    }
                    ("add-card", "click") if state.editable => {
                        state.push_undo();
                        let center = state.viewport_center_world();
                        let id = state.board.add_text_node_at(center);
                        state.start_editing(&id);
                        mutated = true;
                    }
                    ("add-group", "click") if state.editable => {
                        state.push_undo();
                        let center = state.viewport_center_world();
                        let label = crate::locale::t(&self.language, "default_group");
                        let id = state.board.add_group_node_at(center, &label);
                        state.select_single_node(id);
                        mutated = true;
                    }
                    ("add-note", "click") if state.editable => {
                        state.pending_file_pos = Some(state.viewport_center_world());
                        state.picking_note = !state.picking_note;
                        if state.picking_note {
                            state.note_filter.clear();
                            state.load_notes(&self.language);
                        }
                    }
                    ("act-edit", "click") if state.editable => {
                        if let Some(id) = state.selected.clone() {
                            state.start_editing(&id);
                        }
                    }
                    ("act-open", "click") => {
                        if let Some(id) = state.selected.as_deref()
                            && let Some(doc) = state
                                .board
                                .nodes
                                .iter()
                                .find(|n| n["id"].as_str() == Some(id))
                                .and_then(|n| n["file"].as_str())
                        {
                            let _ = host::workspace_open(&OpenTarget {
                                document: Some(doc.to_owned()),
                                place: Some("new_tab".into()),
                                ..Default::default()
                            });
                        }
                    }
                    (t, "click") if t.starts_with("open-node:") => {
                        let node_id = &t["open-node:".len()..];
                        if let Some(doc) = state
                            .board
                            .nodes
                            .iter()
                            .find(|n| n["id"].as_str() == Some(node_id))
                            .and_then(|n| n["file"].as_str())
                        {
                            let _ = host::workspace_open(&OpenTarget {
                                document: Some(doc.to_owned()),
                                place: Some("new_tab".into()),
                                ..Default::default()
                            });
                        }
                    }
                    ("act-connect", "click") if state.editable => {
                        state.connecting_from = state.selected.clone();
                    }
                    ("cancel-connect", "click") => {
                        state.connecting_from = None;
                    }
                    ("act-dup", "click") if state.editable => {
                        if let Some(id) = state.selected.clone() {
                            state.push_undo();
                            if let Some(new_id) = state.board.duplicate_node(&id) {
                                state.select_single_node(new_id);
                                mutated = true;
                            }
                        }
                    }
                    ("act-del", "click") if state.editable => {
                        if let Some(edge_id) = state.selected_edge.take() {
                            state.push_undo();
                            if state.board.delete_edge(&edge_id) {
                                mutated = true;
                            }
                        } else if !state.selected_nodes.is_empty() {
                            let targets = std::mem::take(&mut state.selected_nodes);
                            state.selected = None;
                            state.push_undo();
                            for id in targets {
                                if state.board.delete_node(&id) {
                                    mutated = true;
                                }
                            }
                            state.editing = None;
                        } else if let Some(id) = state.selected.take() {
                            state.push_undo();
                            if state.board.delete_node(&id) {
                                state.editing = None;
                                mutated = true;
                            }
                        }
                    }
                    (t, "click") if t.starts_with("color:") && state.editable => {
                        let code = &t["color:".len()..];
                        if let Some(id) = state.selected.clone() {
                            state.push_undo();
                            let color = (code != "0").then_some(code);
                            if state.board.set_node_color(&id, color) {
                                mutated = true;
                            }
                        }
                    }
                    ("act-undo", "click") if state.editable => {
                        if state.undo() {
                            mutated = true;
                        }
                    }
                    ("act-redo", "click") if state.editable => {
                        if state.redo() {
                            mutated = true;
                        }
                    }
                    ("zoom-in", "click") => {
                        state.zoom_at(1.2, state.stage_size.0 * 0.5, state.stage_size.1 * 0.5);
                    }
                    ("zoom-out", "click") => {
                        state.zoom_at(
                            1.0 / 1.2,
                            state.stage_size.0 * 0.5,
                            state.stage_size.1 * 0.5,
                        );
                    }
                    ("zoom-reset", "click") => {
                        let factor = 1.0 / state.zoom;
                        state.zoom_at(factor, state.stage_size.0 * 0.5, state.stage_size.1 * 0.5);
                    }
                    ("zoom-fit", "click") => state.fit_to_content(),
                    // Keyboard shortcuts
                    ("canvas-root", "key") => match val.as_str().unwrap_or_default() {
                        "Escape" => {
                            if state.editing.is_some() && state.commit_edit(fields) {
                                mutated = true;
                            }
                            state.connecting_from = None;
                            state.picking_note = false;
                            state.selected = None;
                            state.selected_nodes.clear();
                            state.selected_edge = None;
                        }
                        "Backspace" | "Delete" if state.editable && state.editing.is_none() => {
                            if let Some(edge_id) = state.selected_edge.take() {
                                state.push_undo();
                                if state.board.delete_edge(&edge_id) {
                                    mutated = true;
                                }
                            } else if !state.selected_nodes.is_empty() {
                                let targets = std::mem::take(&mut state.selected_nodes);
                                state.selected = None;
                                state.push_undo();
                                for id in targets {
                                    if state.board.delete_node(&id) {
                                        mutated = true;
                                    }
                                }
                            } else if let Some(id) = state.selected.take() {
                                state.push_undo();
                                if state.board.delete_node(&id) {
                                    mutated = true;
                                }
                            }
                        }
                        "Mod+z" if state.editable => {
                            if state.undo() {
                                mutated = true;
                            }
                        }
                        "Mod+Shift+z" if state.editable => {
                            if state.redo() {
                                mutated = true;
                            }
                        }
                        "Mod+d" if state.editable => {
                            if let Some(id) = state.selected.clone() {
                                state.push_undo();
                                if let Some(new_id) = state.board.duplicate_node(&id) {
                                    state.selected = Some(new_id);
                                    mutated = true;
                                }
                            }
                        }
                        _ => {}
                    },
                    // Note picker
                    ("close-note-picker" | "picker-backdrop", "click") => {
                        state.picking_note = false;
                        state.pending_file_pos = None;
                    }
                    ("note-picker-form", "key") => {
                        if val.as_str() == Some("Escape") {
                            state.picking_note = false;
                            state.pending_file_pos = None;
                        }
                    }
                    ("note-filter", "input" | "change") => {
                        state.note_filter = val.as_str().unwrap_or_default().to_owned();
                    }
                    (t, "click") if t.starts_with("pick-note:") && state.editable => {
                        if let Ok(idx) = t["pick-note:".len()..].parse::<usize>()
                            && let Some(note) = state.notes.get(idx).cloned()
                        {
                            let preview = host::document_get(&note.document)
                                .ok()
                                .map(|g| excerpt(&g.text))
                                .unwrap_or_default();
                            state.push_undo();
                            let pos = state.pending_file_pos.take();
                            let id = state.board.add_file_node_at(
                                &note.document,
                                &note.title,
                                &preview,
                                pos,
                            );
                            state.selected = Some(id);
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
            "process.export" => {
                let title = params["title"].as_str().unwrap_or("canvas").trim();
                let text = params["text"].as_str().unwrap_or_default();
                let doc = CanvasDoc::from_document(text);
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

fn escape_svg_text(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn export_canvas_svg(board: &CanvasDoc) -> String {
    let (min_x, min_y, max_x, max_y) = board.content_bounds().unwrap_or((0.0, 0.0, 640.0, 400.0));
    let pad = 40.0;
    let vx = min_x - pad;
    let vy = min_y - pad;
    let vw = (max_x - min_x + pad * 2.0).max(200.0);
    let vh = (max_y - min_y + pad * 2.0).max(120.0);

    let mut body = String::new();
    for node in &board.nodes {
        let kind = node["type"].as_str().unwrap_or("text");
        let x = node["x"].as_f64().unwrap_or(0.0);
        let y = node["y"].as_f64().unwrap_or(0.0);
        let w = node["width"].as_f64().unwrap_or(240.0);
        let h = node["height"].as_f64().unwrap_or(120.0);
        let stroke = preset_hex(node["color"].as_str()).unwrap_or("#cbd5e1");
        let fill = if kind == "group" {
            "#f8fafc"
        } else {
            "#ffffff"
        };
        let dash = if kind == "group" {
            " stroke-dasharray=\"6 4\""
        } else {
            ""
        };
        body.push_str(&format!(
            "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{w:.1}\" height=\"{h:.1}\" rx=\"8\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"1.5\"{dash}/>\n"
        ));
        if kind == "image" {
            if let Some(url) = node["url"]
                .as_str()
                .map(str::trim)
                .filter(|u| u.starts_with("data:image/") && !u.chars().any(char::is_whitespace))
            {
                body.push_str(&format!(
                    "<image x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" href=\"{}\" preserveAspectRatio=\"xMidYMid meet\"/>\n",
                    x + 4.0,
                    y + 4.0,
                    (w - 8.0).max(16.0),
                    (h - 8.0).max(16.0),
                    escape_svg_text(url)
                ));
            }
            continue;
        }
        let caption = match kind {
            "group" => node["label"].as_str().unwrap_or_default(),
            "file" => node["title"].as_str().unwrap_or_default(),
            "link" => node["url"].as_str().unwrap_or_default(),
            _ => node["text"].as_str().unwrap_or_default(),
        };
        let first_line = caption.lines().next().unwrap_or_default();
        if !first_line.is_empty() {
            body.push_str(&format!(
                "<text x=\"{:.1}\" y=\"{:.1}\" font-family=\"sans-serif\" font-size=\"13\" fill=\"#0f172a\">{}</text>\n",
                x + 12.0,
                y + 24.0,
                escape_svg_text(first_line)
            ));
        }
    }
    for edge in &board.edges {
        let (Some(from_id), Some(to_id)) = (edge["fromNode"].as_str(), edge["toNode"].as_str())
        else {
            continue;
        };
        let (Some(a), Some(b)) = (board.node_rect(from_id), board.node_rect(to_id)) else {
            continue;
        };
        let from_side = edge["fromSide"].as_str().unwrap_or("right");
        let to_side = edge["toSide"].as_str().unwrap_or("left");
        let (ax, ay) = anchor_point(a, from_side);
        let (bx, by) = anchor_point(b, to_side);
        let dist = ((bx - ax).hypot(by - ay) * 0.45).clamp(32.0, 180.0);
        let (c1x, c1y) = offset_side(ax, ay, from_side, dist);
        let (c2x, c2y) = offset_side(bx, by, to_side, dist);
        let color = preset_hex(edge["color"].as_str()).unwrap_or("#64748b");
        body.push_str(&format!(
            "<path d=\"M{ax:.1} {ay:.1} C{c1x:.1} {c1y:.1}, {c2x:.1} {c2y:.1}, {bx:.1} {by:.1}\" stroke=\"{color}\" stroke-width=\"2\" fill=\"none\"/>\n"
        ));
        if edge["toEnd"].as_str().unwrap_or("arrow") == "arrow" {
            let arrow = arrow_head(c2x, c2y, bx, by);
            body.push_str(&format!("<path d=\"{arrow}\" fill=\"{color}\"/>\n"));
        }
        if let Some(label) = edge["label"].as_str().filter(|s| !s.is_empty()) {
            let mx = (ax + 3.0 * c1x + 3.0 * c2x + bx) / 8.0;
            let my = (ay + 3.0 * c1y + 3.0 * c2y + by) / 8.0;
            body.push_str(&format!(
                "<text x=\"{mx:.1}\" y=\"{my:.1}\" text-anchor=\"middle\" font-family=\"sans-serif\" font-size=\"11\" fill=\"{color}\">{}</text>\n",
                escape_svg_text(label)
            ));
        }
    }
    for shape in &board.shapes {
        if let Some(pts) = shape["points"].as_array()
            && let Some(d) = svg_polyline(pts, |wx, wy| (wx, wy))
        {
            let sw = shape["strokeWidth"].as_f64().unwrap_or(2.0);
            body.push_str(&format!(
                "<path d=\"{d}\" stroke=\"#334155\" stroke-width=\"{sw:.1}\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>\n"
            ));
        }
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{vx:.1} {vy:.1} {vw:.1} {vh:.1}\" width=\"{vw:.0}\" height=\"{vh:.0}\">\n<rect x=\"{vx:.1}\" y=\"{vy:.1}\" width=\"{vw:.1}\" height=\"{vh:.1}\" fill=\"#ffffff\"/>\n{body}</svg>"
    )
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
