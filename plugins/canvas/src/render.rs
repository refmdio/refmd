//! Canvas view template projection and standalone SVG export.

use serde_json::{Value, json};

use crate::board::CanvasDoc;
use crate::state::{DragMode, ViewState};

impl ViewState {
    pub(crate) fn render(&self) -> Value {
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

fn escape_svg_text(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) fn export_canvas_svg(board: &CanvasDoc) -> String {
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
