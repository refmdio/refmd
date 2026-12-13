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
        let mut doc = refmd_plugin_sdk::parse_fenced_json::<Self>(text).unwrap_or_else(|| Self {
            version: 2,
            nodes: Vec::new(),
            edges: Vec::new(),
            shapes: Vec::new(),
        });
        doc.migrate_legacy_shapes();
        doc.version = 2;
        doc
    }

    /// Serializes board state, stripping transient `preview` text from `file`
    /// nodes so foreign document bodies are never duplicated into the canvas
    /// file on disk.
    pub fn to_document(&self) -> String {
        let nodes: Vec<Value> = self
            .nodes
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
            .collect();
        let doc = Self {
            version: 2,
            nodes,
            edges: self.edges.clone(),
            shapes: self.shapes.clone(),
        };
        refmd_plugin_sdk::format_fenced_json(&doc)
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

    /// Replaces board state from an atomic `board` event emitted by `refmd-canvas`.
    pub fn apply_board(&mut self, value: &Value) -> bool {
        let mut mutated = false;
        if let Some(nodes) = value["nodes"].as_array()
            && self.nodes != *nodes
        {
            self.nodes = nodes.clone();
            mutated = true;
        }
        if let Some(edges) = value["edges"].as_array()
            && self.edges != *edges
        {
            self.edges = edges.clone();
            mutated = true;
        }
        if let Some(shapes) = value["shapes"].as_array()
            && self.shapes != *shapes
        {
            self.shapes = shapes.clone();
            mutated = true;
        }
        mutated
    }

    /// Generates a unique node id that never collides with existing nodes.
    fn next_file_id(&self) -> String {
        let mut n = self.nodes.len() + 1;
        loop {
            let candidate = format!("file-{n}");
            if !self
                .nodes
                .iter()
                .any(|node| node["id"].as_str() == Some(candidate.as_str()))
            {
                return candidate;
            }
            n += 1;
        }
    }

    /// Adds a workspace document reference (`file`) node at the requested
    /// canvas center coordinate (or a staggered fallback position).
    pub fn add_file_node_at(
        &mut self,
        doc_id: &str,
        title: &str,
        preview: &str,
        center: Option<(f64, f64)>,
    ) {
        let width = 300.0;
        let height = 200.0;
        let (x, y) = match center {
            Some((cx, cy)) => (cx - width * 0.5, cy - height * 0.5),
            None => {
                let n = self.nodes.len();
                (
                    80.0 + ((n % 5) as f64) * 48.0,
                    80.0 + ((n / 5) as f64) * 48.0,
                )
            }
        };
        let id = self.next_file_id();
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
    }

    /// Adds a workspace document reference (`file`) node at a staggered position.
    pub fn add_file_node(&mut self, doc_id: &str, title: &str, preview: &str) {
        self.add_file_node_at(doc_id, title, preview, None);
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
        // Deleting an earlier node must not cause next file id to collide with `file-3`.
        reloaded.nodes.remove(0);
        reloaded.add_file_node("ws/doc2", "Second", "body");
        let ids: Vec<&str> = reloaded
            .nodes
            .iter()
            .filter_map(|n| n["id"].as_str())
            .collect();
        let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "node ids must be unique: {ids:?}");

        // A v2 board with empty nodes must NOT re-migrate freehand shapes.
        let v2_empty = r#"```json
{"version":2,"nodes":[],"edges":[],"shapes":[{"id":"card-1","kind":"rect","x":0,"y":0,"width":10,"height":10}]}
```"#;
        let parsed = CanvasDoc::from_document(v2_empty);
        assert!(parsed.nodes.is_empty());
        assert_eq!(parsed.shapes.len(), 1);
    }
}
