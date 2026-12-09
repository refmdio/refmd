//! Document storage and shape manipulation for the official Canvas
//! (`org.refmd.canvas`) plugin.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Persisted whiteboard state stored in the Canvas document's text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CanvasDoc {
    pub version: u32,
    pub shapes: Vec<Value>,
}

impl CanvasDoc {
    pub fn from_document(text: &str) -> Self {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Self {
                version: 1,
                shapes: Vec::new(),
            };
        }
        if let Ok(doc) = serde_json::from_str::<Self>(trimmed) {
            return doc;
        }
        if let Some(start) = trimmed.find("```json") {
            let after = &trimmed[start + "```json".len()..];
            if let Some(end) = after.find("```")
                && let Ok(doc) = serde_json::from_str::<Self>(after[..end].trim())
            {
                return doc;
            }
        }
        Self {
            version: 1,
            shapes: Vec::new(),
        }
    }

    pub fn to_document(&self) -> String {
        let doc = Self {
            version: if self.version == 0 { 1 } else { self.version },
            shapes: self.shapes.clone(),
        };
        let body = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
        format!("```json\n{body}\n```\n")
    }

    /// Applies a `shapes` delta event (`{"added", "changed", "removed"}`) from
    /// `refmd-canvas`.
    pub fn apply_delta(&mut self, delta: &Value) -> bool {
        let mut mutated = false;

        if let Some(removed) = delta["removed"].as_array() {
            let remove_ids: Vec<&str> = removed
                .iter()
                .filter_map(|v| v.as_str().or_else(|| v["id"].as_str()))
                .collect();
            if !remove_ids.is_empty() {
                let before = self.shapes.len();
                self.shapes.retain(|shape| {
                    shape["id"]
                        .as_str()
                        .is_none_or(|id| !remove_ids.contains(&id))
                });
                mutated |= self.shapes.len() != before;
            }
        }

        if let Some(changed) = delta["changed"].as_array() {
            for item in changed {
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                if let Some(existing) = self
                    .shapes
                    .iter_mut()
                    .find(|s| s["id"].as_str() == Some(id))
                {
                    *existing = item.clone();
                    mutated = true;
                }
            }
        }

        if let Some(added) = delta["added"].as_array() {
            for item in added {
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                if let Some(existing) = self
                    .shapes
                    .iter_mut()
                    .find(|s| s["id"].as_str() == Some(id))
                {
                    *existing = item.clone();
                } else {
                    self.shapes.push(item.clone());
                }
                mutated = true;
            }
        }

        mutated
    }

    /// Adds a note card (`rect` + `text`) at a staggered canvas coordinate.
    pub fn add_card(&mut self, label: &str) {
        let n = self.shapes.len();
        let x = 60.0 + ((n % 5) as f64) * 44.0;
        let y = 60.0 + ((n / 5) as f64) * 44.0;
        let card_id = format!("card-{}", n + 1);
        let text_id = format!("card-text-{}", n + 1);
        self.shapes.push(json!({
            "id": card_id,
            "kind": "rect",
            "x": x,
            "y": y,
            "width": 220.0,
            "height": 110.0,
            "stroke": "#5e81ac",
            "fill": "#5e81ac1a",
            "stroke_width": 2.0,
        }));
        self.shapes.push(json!({
            "id": text_id,
            "kind": "text",
            "x": x + 14.0,
            "y": y + 16.0,
            "width": 192.0,
            "height": 78.0,
            "text": label,
        }));
    }

    /// Adds a larger group container rectangle.
    pub fn add_group(&mut self, label: &str) {
        let n = self.shapes.len();
        let x = 40.0 + ((n % 4) as f64) * 48.0;
        let y = 40.0 + ((n / 4) as f64) * 48.0;
        self.shapes.push(json!({
            "id": format!("group-{}", n + 1),
            "kind": "rect",
            "x": x,
            "y": y,
            "width": 380.0,
            "height": 260.0,
            "stroke": "#7fb37a",
            "fill": "#7fb37a12",
            "stroke_width": 2.0,
            "text": label,
        }));
    }

    /// Adds a connector arrow.
    pub fn add_arrow(&mut self) {
        let n = self.shapes.len();
        let x = 120.0 + ((n % 5) as f64) * 32.0;
        let y = 120.0 + ((n / 5) as f64) * 32.0;
        self.shapes.push(json!({
            "id": format!("arrow-{}", n + 1),
            "kind": "arrow",
            "points": [[x, y], [x + 140.0, y]],
            "stroke": "#5e81ac",
            "stroke_width": 2.0,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_applies_shape_deltas() {
        let mut doc = CanvasDoc::from_document("");
        doc.add_card("Architecture");
        assert_eq!(doc.shapes.len(), 2);

        let serialized = doc.to_document();
        let mut reloaded = CanvasDoc::from_document(&serialized);
        assert_eq!(reloaded, doc);

        let changed = reloaded.apply_delta(&json!({
            "added": [{ "id": "s3", "kind": "ellipse", "x": 10.0, "y": 20.0, "width": 50.0, "height": 50.0 }],
            "changed": [{ "id": "card-1", "kind": "rect", "x": 99.0, "y": 60.0, "width": 220.0, "height": 110.0 }],
            "removed": ["card-text-1"],
        }));
        assert!(changed);
        assert_eq!(reloaded.shapes.len(), 2);
        assert_eq!(reloaded.shapes[0]["x"], 99.0);
        assert_eq!(reloaded.shapes[1]["id"], "s3");
    }
}
