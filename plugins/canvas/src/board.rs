//! JSON Canvas 1.0 storage model (`nodes`, `edges`, and optional freehand
//! `shapes`) with automatic migration from legacy v1 `shapes`-only boards.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Persisted infinite canvas document stored inside the Canvas document's text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CanvasDoc {
    pub version: u32,
    pub nodes: Vec<Value>,
    pub edges: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shapes: Vec<Value>,
}

impl CanvasDoc {
    pub fn from_document(text: &str) -> Self {
        let mut doc = refmd_sdk::parse_fenced_json::<Self>(text).unwrap_or_else(|| Self {
            version: 2,
            nodes: Vec::new(),
            edges: Vec::new(),
            shapes: Vec::new(),
        });
        doc.migrate_legacy_shapes();
        doc.version = 2;
        doc
    }

    /// Returns a persistable clone of `self.nodes` with transient `preview`
    /// fields stripped from `file` nodes so foreign document bodies are never
    /// duplicated into the canvas document.
    pub fn persisted_nodes(&self) -> Vec<Value> {
        self.nodes
            .iter()
            .map(|n| {
                if n["type"].as_str() == Some("file")
                    && let Some(mut obj) = n.as_object().cloned()
                {
                    obj.remove("preview");
                    return Value::Object(obj);
                }
                n.clone()
            })
            .collect()
    }

    /// Serializes board state, stripping transient `preview` text from `file`
    /// nodes so foreign document bodies are never duplicated into the canvas
    /// file on disk.
    pub fn to_document(&self) -> String {
        let doc = Self {
            version: 2,
            nodes: self.persisted_nodes(),
            edges: self.edges.clone(),
            shapes: self.shapes.clone(),
        };
        refmd_sdk::format_fenced_json(&doc)
    }

    /// Migrates legacy v1 (`version < 2`) `card-N` (`rect` + `card-text-N`)
    /// and `group-N` shapes into unified JSON Canvas `nodes`.
    fn migrate_legacy_shapes(&mut self) {
        if self.version >= 2 || !self.nodes.is_empty() || self.shapes.is_empty() {
            return;
        }
        let mut consumed = Vec::new();
        let shapes_clone = self.shapes.clone();
        for shape in &shapes_clone {
            let Some(id) = shape["id"].as_str() else {
                continue;
            };
            if let Some(suffix) = id.strip_prefix("card-")
                && !id.starts_with("card-text-")
                && shape["kind"].as_str() == Some("rect")
            {
                let text_id = format!("card-text-{suffix}");
                let label = shapes_clone
                    .iter()
                    .find(|s| s["id"].as_str() == Some(text_id.as_str()))
                    .and_then(|s| s["text"].as_str())
                    .unwrap_or("")
                    .to_owned();
                self.nodes.push(json!({
                    "id": id,
                    "type": "text",
                    "x": shape["x"].as_f64().unwrap_or(60.0),
                    "y": shape["y"].as_f64().unwrap_or(60.0),
                    "width": shape["width"].as_f64().unwrap_or(240.0),
                    "height": shape["height"].as_f64().unwrap_or(120.0),
                    "text": label,
                }));
                consumed.push(id.to_owned());
                consumed.push(text_id);
            } else if id.starts_with("group-") && shape["kind"].as_str() == Some("rect") {
                self.nodes.push(json!({
                    "id": id,
                    "type": "group",
                    "x": shape["x"].as_f64().unwrap_or(40.0),
                    "y": shape["y"].as_f64().unwrap_or(40.0),
                    "width": shape["width"].as_f64().unwrap_or(380.0),
                    "height": shape["height"].as_f64().unwrap_or(260.0),
                    "color": "4",
                    "label": shape["text"].as_str().unwrap_or("Group"),
                }));
                consumed.push(id.to_owned());
            }
        }
        if !consumed.is_empty() {
            self.shapes.retain(|s| {
                s["id"]
                    .as_str()
                    .is_none_or(|id| !consumed.iter().any(|c| c == id))
            });
        }
    }

    fn next_id(&self, prefix: &str) -> String {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        let mut n = self.nodes.len() + self.edges.len() + self.shapes.len() + 1;
        loop {
            let rand_tag = RandomState::new().build_hasher().finish() as u32;
            let candidate = format!("{prefix}-{n}-{rand_tag:08x}");
            let used = self
                .nodes
                .iter()
                .chain(self.edges.iter())
                .chain(self.shapes.iter())
                .any(|item| item["id"].as_str() == Some(candidate.as_str()));
            if !used {
                return candidate;
            }
            n += 1;
        }
    }

    pub fn add_text_node_at(&mut self, center: (f64, f64)) -> String {
        let width = 260.0;
        let height = 140.0;
        let id = self.next_id("card");
        self.nodes.push(json!({
            "id": id,
            "type": "text",
            "x": (center.0 - width * 0.5).round(),
            "y": (center.1 - height * 0.5).round(),
            "width": width,
            "height": height,
            "text": "",
        }));
        id
    }

    pub fn add_group_node_at(&mut self, center: (f64, f64), label: &str) -> String {
        let width = 380.0;
        let height = 260.0;
        let id = self.next_id("group");
        self.nodes.insert(
            0,
            json!({
                "id": id,
                "type": "group",
                "x": (center.0 - width * 0.5).round(),
                "y": (center.1 - height * 0.5).round(),
                "width": width,
                "height": height,
                "label": label,
            }),
        );
        id
    }

    pub fn add_file_node_at(
        &mut self,
        doc_id: &str,
        title: &str,
        preview: &str,
        center: Option<(f64, f64)>,
    ) -> String {
        let width = 300.0;
        let height = 200.0;
        let (x, y) = match center {
            Some((cx, cy)) => ((cx - width * 0.5).round(), (cy - height * 0.5).round()),
            None => {
                let n = self.nodes.len();
                (
                    80.0 + ((n % 5) as f64) * 48.0,
                    80.0 + ((n / 5) as f64) * 48.0,
                )
            }
        };
        let id = self.next_id("file");
        self.nodes.push(json!({
            "id": id,
            "type": "file",
            "x": x,
            "y": y,
            "width": width,
            "height": height,
            "file": doc_id,
            "title": title,
            "preview": preview,
        }));
        id
    }

    pub fn add_file_node(&mut self, doc_id: &str, title: &str, preview: &str) -> String {
        self.add_file_node_at(doc_id, title, preview, None)
    }

    pub fn add_edge(&mut self, from_id: &str, to_id: &str) -> Option<String> {
        if from_id == to_id {
            return None;
        }
        let exists = self.edges.iter().any(|e| {
            e["fromNode"].as_str() == Some(from_id) && e["toNode"].as_str() == Some(to_id)
        });
        if exists {
            return None;
        }
        let (from_side, to_side) = self.best_sides(from_id, to_id);
        let id = self.next_id("edge");
        self.edges.push(json!({
            "id": id,
            "fromNode": from_id,
            "fromSide": from_side,
            "toNode": to_id,
            "toSide": to_side,
            "toEnd": "arrow",
        }));
        Some(id)
    }

    fn best_sides(&self, from_id: &str, to_id: &str) -> (&'static str, &'static str) {
        let Some(a) = self.node_rect(from_id) else {
            return ("right", "left");
        };
        let Some(b) = self.node_rect(to_id) else {
            return ("right", "left");
        };
        let dx = (b.0 + b.2 * 0.5) - (a.0 + a.2 * 0.5);
        let dy = (b.1 + b.3 * 0.5) - (a.1 + a.3 * 0.5);
        if dx.abs() >= dy.abs() {
            if dx >= 0.0 {
                ("right", "left")
            } else {
                ("left", "right")
            }
        } else if dy >= 0.0 {
            ("bottom", "top")
        } else {
            ("top", "bottom")
        }
    }

    pub fn node_rect(&self, id: &str) -> Option<(f64, f64, f64, f64)> {
        let node = self.nodes.iter().find(|n| n["id"].as_str() == Some(id))?;
        Some((
            node["x"].as_f64().unwrap_or(0.0),
            node["y"].as_f64().unwrap_or(0.0),
            node["width"].as_f64().unwrap_or(240.0).max(80.0),
            node["height"].as_f64().unwrap_or(120.0).max(50.0),
        ))
    }

    pub fn delete_node(&mut self, id: &str) -> bool {
        let before = self.nodes.len();
        self.nodes.retain(|n| n["id"].as_str() != Some(id));
        self.edges
            .retain(|e| e["fromNode"].as_str() != Some(id) && e["toNode"].as_str() != Some(id));
        self.nodes.len() != before
    }

    pub fn delete_edge(&mut self, id: &str) -> bool {
        let before = self.edges.len();
        self.edges.retain(|e| e["id"].as_str() != Some(id));
        self.edges.len() != before
    }

    pub fn set_edge_label(&mut self, id: &str, label: &str) -> bool {
        let Some(edge) = self.edges.iter_mut().find(|e| e["id"].as_str() == Some(id)) else {
            return false;
        };
        if let Some(obj) = edge.as_object_mut() {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                obj.remove("label");
            } else {
                obj.insert("label".into(), Value::String(trimmed.to_owned()));
            }
            return true;
        }
        false
    }

    pub fn add_link_node_at(&mut self, center: (f64, f64), url: &str) -> String {
        let id = self.next_id("link");
        let w = 260.0;
        let h = 110.0;
        self.nodes.push(json!({
            "id": id,
            "type": "link",
            "x": (center.0 - w * 0.5).round(),
            "y": (center.1 - h * 0.5).round(),
            "width": w,
            "height": h,
            "url": url,
        }));
        id
    }

    pub fn add_image_node_at(&mut self, center: (f64, f64), url: &str) -> String {
        let id = self.next_id("image");
        let w = 280.0;
        let h = 200.0;
        self.nodes.push(json!({
            "id": id,
            "type": "image",
            "x": (center.0 - w * 0.5).round(),
            "y": (center.1 - h * 0.5).round(),
            "width": w,
            "height": h,
            "url": url,
        }));
        id
    }

    /// Returns the IDs and positions of non-group nodes whose centers fall
    /// inside group `group_id`.
    pub fn enclosed_children(&self, group_id: &str) -> Vec<(String, (f64, f64))> {
        let Some((gx, gy, gw, gh)) = self.node_rect(group_id) else {
            return Vec::new();
        };
        self.nodes
            .iter()
            .filter_map(|n| {
                let id = n["id"].as_str()?;
                if id == group_id || n["type"].as_str() == Some("group") {
                    return None;
                }
                let nx = n["x"].as_f64().unwrap_or(0.0);
                let ny = n["y"].as_f64().unwrap_or(0.0);
                let nw = n["width"].as_f64().unwrap_or(240.0);
                let nh = n["height"].as_f64().unwrap_or(120.0);
                let cx = nx + nw * 0.5;
                let cy = ny + nh * 0.5;
                (cx >= gx && cx <= gx + gw && cy >= gy && cy <= gy + gh)
                    .then(|| (id.to_owned(), (nx, ny)))
            })
            .collect()
    }

    /// Removes the first pen stroke within `radius` world units of `point`.
    pub fn erase_stroke_near(&mut self, point: (f64, f64), radius: f64) -> bool {
        let before = self.shapes.len();
        self.shapes.retain(|shape| {
            let Some(pts) = shape["points"].as_array() else {
                return true;
            };
            !pts.iter().any(|pt| {
                let coords = if let Some(arr) = pt.as_array() {
                    arr.first()
                        .and_then(Value::as_f64)
                        .zip(arr.get(1).and_then(Value::as_f64))
                } else {
                    pt["x"].as_f64().zip(pt["y"].as_f64())
                };
                coords.is_some_and(|(x, y)| (x - point.0).hypot(y - point.1) <= radius)
            })
        });
        self.shapes.len() != before
    }

    pub fn duplicate_node(&mut self, id: &str) -> Option<String> {
        let mut cloned = self
            .nodes
            .iter()
            .find(|n| n["id"].as_str() == Some(id))?
            .clone();
        let new_id = self.next_id("node");
        cloned["id"] = Value::String(new_id.clone());
        let x = cloned["x"].as_f64().unwrap_or(0.0) + 32.0;
        let y = cloned["y"].as_f64().unwrap_or(0.0) + 32.0;
        cloned["x"] = json!(x);
        cloned["y"] = json!(y);
        self.nodes.push(cloned);
        Some(new_id)
    }

    pub fn set_node_color(&mut self, id: &str, color: Option<&str>) -> bool {
        let Some(node) = self.nodes.iter_mut().find(|n| n["id"].as_str() == Some(id)) else {
            return false;
        };
        if let Some(obj) = node.as_object_mut() {
            match color {
                Some(c) if !c.is_empty() => {
                    obj.insert("color".into(), Value::String(c.to_owned()));
                }
                _ => {
                    obj.remove("color");
                }
            }
            return true;
        }
        false
    }

    pub fn add_pen_stroke(&mut self, points: &[(f64, f64)]) -> Option<String> {
        if points.len() < 2 {
            return None;
        }
        let id = self.next_id("stroke");
        let pts: Vec<Value> = points
            .iter()
            .map(|(x, y)| json!([x.round(), y.round()]))
            .collect();
        self.shapes.push(json!({
            "id": id,
            "kind": "pen",
            "points": pts,
            "strokeWidth": 2.5,
        }));
        Some(id)
    }

    pub fn content_bounds(&self) -> Option<(f64, f64, f64, f64)> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for n in &self.nodes {
            let x = n["x"].as_f64().unwrap_or(0.0);
            let y = n["y"].as_f64().unwrap_or(0.0);
            let w = n["width"].as_f64().unwrap_or(240.0);
            let h = n["height"].as_f64().unwrap_or(120.0);
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
        }
        for shape in &self.shapes {
            if let Some(pts) = shape["points"].as_array() {
                for pt in pts {
                    let coords = if let Some(arr) = pt.as_array() {
                        arr.first()
                            .and_then(Value::as_f64)
                            .zip(arr.get(1).and_then(Value::as_f64))
                    } else {
                        pt["x"].as_f64().zip(pt["y"].as_f64())
                    };
                    if let Some((px, py)) = coords {
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                    }
                }
            }
        }
        if min_x.is_finite() {
            Some((min_x, min_y, max_x, max_y))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_cards_strips_file_preview_and_avoids_id_collisions() {
        let legacy = r#"```json
{
  "version": 1,
  "shapes": [
    { "id": "card-1", "kind": "rect", "x": 60, "y": 60, "width": 220, "height": 110 },
    { "id": "card-text-1", "kind": "text", "x": 74, "y": 76, "width": 192, "height": 78, "text": "Hello" },
    { "id": "group-3", "kind": "rect", "x": 40, "y": 40, "width": 380, "height": 260, "text": "Area" }
  ]
}
```"#;
        let mut doc = CanvasDoc::from_document(legacy);
        assert_eq!(doc.version, 2);
        assert_eq!(doc.nodes.len(), 2);
        assert!(doc.shapes.is_empty());

        doc.add_file_node("ws/doc1", "Architecture", "# Secret excerpt");
        let serialized = doc.to_document();
        assert!(
            !serialized.contains("Secret excerpt"),
            "transient file preview must not be persisted into canvas JSON"
        );

        let mut reloaded = CanvasDoc::from_document(&serialized);
        reloaded.nodes.remove(0);
        reloaded.add_file_node("ws/doc2", "Second", "body");
        let ids: Vec<&str> = reloaded
            .nodes
            .iter()
            .filter_map(|n| n["id"].as_str())
            .collect();
        let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "node ids must be unique: {ids:?}");

        let v2_empty = r#"```json
{"version":2,"nodes":[],"edges":[],"shapes":[{"id":"card-1","kind":"rect","x":0,"y":0,"width":10,"height":10}]}
```"#;
        let parsed = CanvasDoc::from_document(v2_empty);
        assert!(parsed.nodes.is_empty());
        assert_eq!(parsed.shapes.len(), 1);
    }

    #[test]
    fn edges_and_duplicates_maintain_consistency() {
        let mut doc = CanvasDoc::default();
        let a = doc.add_text_node_at((100.0, 100.0));
        let b = doc.add_text_node_at((500.0, 100.0));
        let edge = doc.add_edge(&a, &b).unwrap();
        assert!(!edge.is_empty());
        assert!(doc.add_edge(&a, &b).is_none());
        let dup = doc.duplicate_node(&a).unwrap();
        assert_ne!(dup, a);
        assert!(doc.delete_node(&a));
        assert!(doc.edges.is_empty());
    }
}
