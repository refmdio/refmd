//! Fine-grained `type_document` CRDT persistence for Canvas (`data.patch`),
//! keeping the Markdown fenced-JSON mirror synchronized for "Open as Markdown",
//! Git Sync, and `process.export`.

use std::collections::{BTreeMap, BTreeSet};

use refmd_sdk::host::{self, DataPlace};
use serde_json::{Map, Value, json};

use crate::board::CanvasDoc;

const PATCH_CHUNK_SIZE: usize = 800;

/// Snapshot of a Canvas board's structured CRDT representation in `type_document`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CanvasCrdtSnapshot {
    pub node_order: Vec<String>,
    pub nodes: BTreeMap<String, Map<String, Value>>,
    pub edge_order: Vec<String>,
    pub edges: BTreeMap<String, Map<String, Value>>,
    pub shape_order: Vec<String>,
    pub shapes: BTreeMap<String, Map<String, Value>>,
    pub synced_hashes: BTreeSet<String>,
}

/// Deterministic 64-bit FNV-1a hex digest of trimmed Markdown text.
pub fn markdown_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in text.trim().as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

impl CanvasCrdtSnapshot {
    pub fn from_board(board: &CanvasDoc, synced_hash: Option<String>) -> Self {
        let (node_order, nodes) = index_entities(&board.persisted_nodes(), "node");
        let (edge_order, edges) = index_entities(&board.edges, "edge");
        let (shape_order, shapes) = index_entities(&board.shapes, "shape");
        let mut synced_hashes = BTreeSet::new();
        if let Some(h) = synced_hash {
            synced_hashes.insert(h);
        }
        Self {
            node_order,
            nodes,
            edge_order,
            edges,
            shape_order,
            shapes,
            synced_hashes,
        }
    }

    pub fn from_crdt_value(val: &Value) -> Option<Self> {
        let obj = val.as_object()?;
        if !obj.contains_key("nodes") && !obj.contains_key("node_order") {
            return None;
        }
        let (node_order, nodes) = extract_entities(obj.get("node_order"), obj.get("nodes"));
        let (edge_order, edges) = extract_entities(obj.get("edge_order"), obj.get("edges"));
        let (shape_order, shapes) = extract_entities(obj.get("shape_order"), obj.get("shapes"));
        let synced_hashes = obj
            .get("synced_hashes")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter(|(_, v)| v.as_bool() == Some(true))
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            node_order,
            nodes,
            edge_order,
            edges,
            shape_order,
            shapes,
            synced_hashes,
        })
    }

    pub fn to_board(&self) -> CanvasDoc {
        CanvasDoc {
            version: 2,
            nodes: ordered_values(&self.node_order, &self.nodes),
            edges: ordered_values(&self.edge_order, &self.edges),
            shapes: ordered_values(&self.shape_order, &self.shapes),
        }
    }

    /// Computes minimal `data.patch` operations transforming `prev` into `self`.
    pub fn diff_ops(&self, prev: Option<&Self>) -> Vec<Value> {
        let mut ops = Vec::new();
        if prev.is_none() {
            ops.push(json!({ "op": "set", "path": ["version"], "value": 2 }));
        }
        diff_entity_collection(
            &mut ops,
            "node_order",
            "nodes",
            prev.map(|p| (p.node_order.as_slice(), &p.nodes)),
            (self.node_order.as_slice(), &self.nodes),
            true,
        );
        diff_entity_collection(
            &mut ops,
            "edge_order",
            "edges",
            prev.map(|p| (p.edge_order.as_slice(), &p.edges)),
            (self.edge_order.as_slice(), &self.edges),
            false,
        );
        diff_entity_collection(
            &mut ops,
            "shape_order",
            "shapes",
            prev.map(|p| (p.shape_order.as_slice(), &p.shapes)),
            (self.shape_order.as_slice(), &self.shapes),
            false,
        );

        // Maintain `synced_hashes` so concurrent CRDT writes leave >= 2 hashes
        // while single-writer saves collapse `synced_hashes` to `{ current_hash }`.
        if let Some(prev) = prev {
            for old_hash in &prev.synced_hashes {
                if !self.synced_hashes.contains(old_hash) {
                    ops.push(json!({
                        "op": "delete",
                        "path": ["synced_hashes", old_hash],
                    }));
                }
            }
        }
        for new_hash in &self.synced_hashes {
            let already = prev.is_some_and(|p| p.synced_hashes.contains(new_hash));
            if !already {
                ops.push(json!({
                    "op": "set",
                    "path": ["synced_hashes", new_hash],
                    "value": true,
                }));
            }
        }
        ops
    }
}

/// Resolves the authoritative `CanvasDoc` from `type_document` CRDT data and
/// the Markdown `body_text` ("Open as Markdown" / Git Sync mirror).
///
/// Returns `(board, baseline_crdt_snapshot, needs_heal)`:
/// - When `crdt` is absent, parses `body_text` (`baseline = None`).
/// - When `crdt.synced_hashes` has a single entry matching `crdt`'s rendered
///   Markdown hash, no concurrent CRDT merge is pending; if `body_text` differs
///   and contains valid fenced JSON, the user edited the Markdown directly, so
///   `body_text` wins and `needs_heal = true` syncs it back into CRDT.
/// - Otherwise (including when concurrent offline CRDT edits left multiple
///   `synced_hashes` or a new merged board hash, or corrupted `LoroText`),
///   `crdt` wins and `needs_heal = (body_hash != crdt_hash || synced_hashes.len() != 1)`.
pub fn resolve_loaded_board(
    crdt_raw: Option<&Value>,
    body_text: &str,
) -> (CanvasDoc, Option<CanvasCrdtSnapshot>, bool) {
    let Some(crdt_snap) = crdt_raw.and_then(CanvasCrdtSnapshot::from_crdt_value) else {
        return (CanvasDoc::from_document(body_text), None, false);
    };
    let crdt_board = crdt_snap.to_board();
    let crdt_md = crdt_board.to_document();
    let crdt_hash = markdown_hash(&crdt_md);
    let body_hash = markdown_hash(body_text);

    let single_clean_sync =
        crdt_snap.synced_hashes.len() == 1 && crdt_snap.synced_hashes.contains(&crdt_hash);
    if single_clean_sync
        && body_hash != crdt_hash
        && refmd_sdk::parse_fenced_json::<Value>(body_text).is_some()
    {
        let from_md = CanvasDoc::from_document(body_text);
        return (from_md, Some(crdt_snap), true);
    }
    let needs_heal = body_hash != crdt_hash || !single_clean_sync;
    (crdt_board, Some(crdt_snap), needs_heal)
}

/// Applies `ops` to `DataPlace::TypeDocument(document)` in bounded chunks.
pub fn apply_type_document_patch(document: &str, ops: &[Value]) -> bool {
    if ops.is_empty() {
        return true;
    }
    let place = DataPlace::TypeDocument(document.to_owned());
    for chunk in ops.chunks(PATCH_CHUNK_SIZE) {
        if host::data_patch(&place, chunk).is_err() {
            return false;
        }
    }
    true
}

fn index_entities(
    items: &[Value],
    fallback_prefix: &str,
) -> (Vec<String>, BTreeMap<String, Map<String, Value>>) {
    let mut order = Vec::with_capacity(items.len());
    let mut map = BTreeMap::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(mut obj) = item.as_object().cloned() else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{fallback_prefix}-{idx}"));
        obj.insert("id".into(), Value::String(id.clone()));
        if !map.contains_key(&id) {
            order.push(id.clone());
        }
        map.insert(id, obj);
    }
    (order, map)
}

fn extract_entities(
    raw_order: Option<&Value>,
    raw_map: Option<&Value>,
) -> (Vec<String>, BTreeMap<String, Map<String, Value>>) {
    let mut map = BTreeMap::new();
    if let Some(entries) = raw_map.and_then(Value::as_object) {
        for (id, val) in entries {
            if let Some(mut obj) = val.as_object().cloned() {
                obj.entry("id".to_owned())
                    .or_insert_with(|| Value::String(id.clone()));
                map.insert(id.clone(), obj);
            }
        }
    }
    let mut order = Vec::with_capacity(map.len());
    let mut seen = BTreeSet::new();
    if let Some(arr) = raw_order.and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.as_str()
                && map.contains_key(id)
                && seen.insert(id.to_owned())
            {
                order.push(id.to_owned());
            }
        }
    }
    for id in map.keys() {
        if seen.insert(id.clone()) {
            order.push(id.clone());
        }
    }
    (order, map)
}

fn ordered_values(order: &[String], map: &BTreeMap<String, Map<String, Value>>) -> Vec<Value> {
    let mut out = Vec::with_capacity(map.len());
    let mut seen = BTreeSet::new();
    for id in order {
        if let Some(obj) = map.get(id)
            && seen.insert(id.as_str())
        {
            out.push(Value::Object(obj.clone()));
        }
    }
    for (id, obj) in map {
        if seen.insert(id.as_str()) {
            out.push(Value::Object(obj.clone()));
        }
    }
    out
}

type EntityMap = BTreeMap<String, Map<String, Value>>;

fn diff_entity_collection(
    ops: &mut Vec<Value>,
    order_key: &str,
    map_key: &str,
    prev: Option<(&[String], &EntityMap)>,
    next: (&[String], &EntityMap),
    splice_text_field: bool,
) {
    let (next_order, next_map) = next;
    let mut working_order: Vec<String> = Vec::new();

    if let Some((prev_order, prev_map)) = prev {
        for id in prev_order {
            if next_map.contains_key(id) && !working_order.contains(id) {
                working_order.push(id.clone());
            }
        }
        for old_id in prev_map.keys() {
            if !next_map.contains_key(old_id) {
                ops.push(json!({
                    "op": "delete",
                    "path": [map_key, old_id],
                }));
                ops.push(json!({
                    "op": "list_remove",
                    "path": [order_key],
                    "value": old_id,
                }));
            }
        }
    }

    for (id, next_obj) in next_map {
        match prev.and_then(|(_, pm)| pm.get(id)) {
            None => {
                ops.push(json!({
                    "op": "set",
                    "path": [map_key, id],
                    "value": Value::Object(next_obj.clone()),
                }));
            }
            Some(prev_obj) => {
                for old_field in prev_obj.keys() {
                    if !next_obj.contains_key(old_field) {
                        ops.push(json!({
                            "op": "delete",
                            "path": [map_key, id, old_field],
                        }));
                    }
                }
                for (field, next_val) in next_obj {
                    let prev_val = prev_obj.get(field);
                    if prev_val == Some(next_val) {
                        continue;
                    }
                    if splice_text_field
                        && field == "text"
                        && let (Some(Value::String(old_s)), Value::String(new_s)) =
                            (prev_val, next_val)
                        && let Some((start, del, ins)) = utf8_splice(old_s, new_s)
                    {
                        ops.push(json!({
                            "op": "text_splice",
                            "path": [map_key, id, field],
                            "start": start,
                            "delete": del,
                            "insert": ins,
                        }));
                        continue;
                    }
                    ops.push(json!({
                        "op": "set",
                        "path": [map_key, id, field],
                        "value": next_val,
                    }));
                }
            }
        }
    }

    for (target_idx, id) in next_order.iter().enumerate() {
        if working_order.get(target_idx) == Some(id) {
            continue;
        }
        if let Some(cur_idx) = working_order.iter().position(|x| x == id) {
            ops.push(json!({
                "op": "list_move",
                "path": [order_key],
                "value": id,
                "to": target_idx,
            }));
            let moved = working_order.remove(cur_idx);
            working_order.insert(target_idx, moved);
        } else if target_idx == working_order.len() {
            ops.push(json!({
                "op": "list_push",
                "path": [order_key],
                "value": id,
                "unique": true,
            }));
            working_order.push(id.clone());
        } else {
            ops.push(json!({
                "op": "list_insert",
                "path": [order_key],
                "index": target_idx,
                "value": id,
            }));
            working_order.insert(target_idx, id.clone());
        }
    }
}

/// Computes `(byte_start, delete_byte_len, inserted_slice)` between two UTF-8 strings.
fn utf8_splice<'a>(before: &str, after: &'a str) -> Option<(usize, usize, &'a str)> {
    if before == after {
        return None;
    }
    let mut prefix = 0;
    for (ca, cb) in before.chars().zip(after.chars()) {
        if ca == cb {
            prefix += ca.len_utf8();
        } else {
            break;
        }
    }
    let before_tail = &before[prefix..];
    let after_tail = &after[prefix..];
    let mut suffix = 0;
    for (ca, cb) in before_tail.chars().rev().zip(after_tail.chars().rev()) {
        if ca == cb {
            suffix += ca.len_utf8();
        } else {
            break;
        }
    }
    let del = before.len() - prefix - suffix;
    let ins_end = after.len() - suffix;
    Some((prefix, del, &after[prefix..ins_end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_ops_emits_field_level_moves_and_text_splices_and_resolves_markdown_vs_crdt() {
        let mut b1 = CanvasDoc::default();
        b1.nodes.push(json!({
            "id": "card-1",
            "type": "text",
            "x": 100.0,
            "y": 120.0,
            "width": 260.0,
            "height": 140.0,
            "text": "Hello 世界"
        }));
        let h1 = markdown_hash(&b1.to_document());
        let s1 = CanvasCrdtSnapshot::from_board(&b1, Some(h1.clone()));
        let seed_ops = s1.diff_ops(None);
        assert!(seed_ops.iter().any(|op| op["op"] == "list_push"));

        // Move `x` and edit `text` on `card-1` (multi-byte UTF-8), plus insert a group at index 0.
        let mut b2 = b1.clone();
        b2.nodes[0]["x"] = json!(240.0);
        b2.nodes[0]["text"] = json!("Hello 新しい世界");
        b2.nodes.insert(
            0,
            json!({
                "id": "group-1",
                "type": "group",
                "x": 40.0,
                "y": 40.0,
                "width": 400.0,
                "height": 300.0,
                "label": "Sprint"
            }),
        );
        let h2 = markdown_hash(&b2.to_document());
        let s2 = CanvasCrdtSnapshot::from_board(&b2, Some(h2.clone()));
        let delta_ops = s2.diff_ops(Some(&s1));
        assert!(
            delta_ops
                .iter()
                .any(|op| { op["op"] == "set" && op["path"] == json!(["nodes", "card-1", "x"]) })
        );
        let splice_op = delta_ops
            .iter()
            .find(|op| {
                op["op"] == "text_splice" && op["path"] == json!(["nodes", "card-1", "text"])
            })
            .expect("expected text_splice op");
        assert_eq!(splice_op["start"], 6);
        assert_eq!(splice_op["delete"], 0);
        assert_eq!(splice_op["insert"], "新しい");
        // Unchanged `y` field on `card-1` must NOT be re-emitted.
        assert!(
            !delta_ops
                .iter()
                .any(|op| { op["path"] == json!(["nodes", "card-1", "y"]) })
        );
        assert!(delta_ops.iter().any(|op| {
            op["op"] == "list_insert" && op["index"] == 0 && op["value"] == "group-1"
        }));

        // 1. Clean single-writer CRDT + manual "Open as Markdown" edit -> Markdown wins!
        let crdt_clean = json!({
            "version": 2,
            "node_order": ["card-1"],
            "nodes": { "card-1": b1.nodes[0] },
            "edge_order": [],
            "edges": {},
            "shape_order": [],
            "shapes": {},
            "synced_hashes": { h1.clone(): true }
        });
        let manual_md = r#"```json
{"version":2,"nodes":[{"id":"card-1","type":"text","x":999.0,"y":120.0,"width":260.0,"height":140.0,"text":"Edited in Markdown"}],"edges":[]}
```"#;
        let (resolved_md, _, heal_md) = resolve_loaded_board(Some(&crdt_clean), manual_md);
        assert!(heal_md);
        assert_eq!(resolved_md.nodes[0]["x"], json!(999.0));
        assert_eq!(resolved_md.nodes[0]["text"], "Edited in Markdown");

        // 2. Concurrent CRDT merge (`synced_hashes` has 2 peer hashes, and LoroText
        //    was corrupted into invalid JSON) -> CRDT wins and schedules heal!
        let crdt_merged = json!({
            "version": 2,
            "node_order": ["card-1", "card-a", "card-b"],
            "nodes": {
                "card-1": b1.nodes[0],
                "card-a": { "id": "card-a", "type": "text", "x": 10.0, "y": 10.0, "width": 200.0, "height": 100.0, "text": "A" },
                "card-b": { "id": "card-b", "type": "text", "x": 20.0, "y": 20.0, "width": 200.0, "height": 100.0, "text": "B" }
            },
            "synced_hashes": { h1: true, h2: true }
        });
        let mangled_body = "```json\n{\"version\":2,\"nodes\":[BROKEN CRDT TEXT SPLICE";
        let (resolved_crdt, _, heal_crdt) = resolve_loaded_board(Some(&crdt_merged), mangled_body);
        assert!(heal_crdt);
        assert_eq!(resolved_crdt.nodes.len(), 3);
    }
}
