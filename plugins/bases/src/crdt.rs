//! Fine-grained `type_document` CRDT persistence for Bases (`data.patch`),
//! keeping the Markdown fenced-JSON mirror synchronized for "Open as Markdown",
//! Git Sync, and `process.export`.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, Hasher};

use refmd_sdk::host::{self, DataPlace};
use serde_json::{Map, Value, json};

use crate::model::{BaseConfig, BaseView};

const PATCH_CHUNK_SIZE: usize = 800;

/// Generates a collision-resistant view ID across offline peers using WASI / OS randomness.
pub fn new_view_id(index_hint: usize) -> String {
    let rand_tag = RandomState::new().build_hasher().finish() as u32;
    format!("view-{}-{rand_tag:08x}", index_hint + 1)
}

/// Deterministic view ID when bootstrapping an unseeded Markdown-only Base document
/// so concurrent readers derive identical initial IDs for existing views.
pub fn deterministic_view_id(index: usize, name: &str) -> String {
    let digest = &markdown_hash(name)[..8];
    format!("view-{}-{digest}", index + 1)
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

/// Snapshot of a Base document's structured CRDT state in `type_document`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BasesCrdtSnapshot {
    pub active_view_id: String,
    pub view_order: Vec<String>,
    pub views: BTreeMap<String, Map<String, Value>>,
    pub synced_hashes: BTreeSet<String>,
}

impl BasesCrdtSnapshot {
    pub fn from_config(
        config: &BaseConfig,
        view_ids: &[String],
        synced_hash: Option<String>,
    ) -> Self {
        let normalized = config.clone().normalized();
        let mut order = Vec::with_capacity(normalized.views.len());
        let mut views = BTreeMap::new();
        for (idx, view) in normalized.views.iter().enumerate() {
            let id = view_ids
                .get(idx)
                .filter(|s| !s.is_empty() && !views.contains_key(*s))
                .cloned()
                .unwrap_or_else(|| deterministic_view_id(idx, &view.name));
            if let Ok(Value::Object(obj)) = serde_json::to_value(view) {
                order.push(id.clone());
                views.insert(id, obj);
            }
        }
        let active_view_id = order
            .get(normalized.active_view)
            .or_else(|| order.first())
            .cloned()
            .unwrap_or_default();
        let mut synced_hashes = BTreeSet::new();
        if let Some(h) = synced_hash {
            synced_hashes.insert(h);
        }
        Self {
            active_view_id,
            view_order: order,
            views,
            synced_hashes,
        }
    }

    pub fn from_crdt_value(val: &Value) -> Option<Self> {
        let obj = val.as_object()?;
        let raw_views = obj.get("views")?.as_object()?;
        if raw_views.is_empty() {
            return None;
        }
        let mut views = BTreeMap::new();
        for (id, v) in raw_views {
            if let Some(v_obj) = v.as_object().cloned() {
                views.insert(id.clone(), v_obj);
            }
        }
        if views.is_empty() {
            return None;
        }
        let mut view_order = Vec::with_capacity(views.len());
        let mut seen = BTreeSet::new();
        if let Some(arr) = obj.get("view_order").and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item.as_str()
                    && views.contains_key(id)
                    && seen.insert(id.to_owned())
                {
                    view_order.push(id.to_owned());
                }
            }
        }
        for id in views.keys() {
            if seen.insert(id.clone()) {
                view_order.push(id.clone());
            }
        }
        let active_view_id = obj
            .get("active_view_id")
            .and_then(Value::as_str)
            .filter(|id| views.contains_key(*id))
            .map(str::to_owned)
            .or_else(|| view_order.first().cloned())
            .unwrap_or_default();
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
            active_view_id,
            view_order,
            views,
            synced_hashes,
        })
    }

    pub fn to_config_and_ids(&self) -> (BaseConfig, Vec<String>) {
        let mut views = Vec::with_capacity(self.view_order.len());
        let mut ids = Vec::with_capacity(self.view_order.len());
        for id in &self.view_order {
            if let Some(obj) = self.views.get(id)
                && let Ok(view) = serde_json::from_value::<BaseView>(Value::Object(obj.clone()))
            {
                views.push(view.normalized());
                ids.push(id.clone());
            }
        }
        if views.is_empty() {
            let def = BaseView::default();
            let id = deterministic_view_id(0, &def.name);
            views.push(def);
            ids.push(id);
        }
        let active_view = ids
            .iter()
            .position(|id| id == &self.active_view_id)
            .unwrap_or(0);
        (
            BaseConfig {
                version: 2,
                active_view,
                views,
            }
            .normalized(),
            ids,
        )
    }

    pub fn diff_ops(&self, prev: Option<&Self>) -> Vec<Value> {
        let mut ops = Vec::new();
        if prev.is_none() {
            ops.push(json!({ "op": "set", "path": ["version"], "value": 2 }));
        }
        if prev.map(|p| p.active_view_id.as_str()) != Some(self.active_view_id.as_str()) {
            ops.push(json!({
                "op": "set",
                "path": ["active_view_id"],
                "value": self.active_view_id,
            }));
        }

        let mut working_order = Vec::new();
        if let Some(prev) = prev {
            for id in &prev.view_order {
                if self.views.contains_key(id) && !working_order.contains(id) {
                    working_order.push(id.clone());
                }
            }
            for old_id in prev.views.keys() {
                if !self.views.contains_key(old_id) {
                    ops.push(json!({
                        "op": "delete",
                        "path": ["views", old_id],
                    }));
                    ops.push(json!({
                        "op": "list_remove",
                        "path": ["view_order"],
                        "value": old_id,
                    }));
                }
            }
        }

        for (id, next_obj) in &self.views {
            match prev.and_then(|p| p.views.get(id)) {
                None => {
                    ops.push(json!({
                        "op": "set",
                        "path": ["views", id],
                        "value": Value::Object(next_obj.clone()),
                    }));
                }
                Some(prev_obj) => {
                    for old_field in prev_obj.keys() {
                        if !next_obj.contains_key(old_field) {
                            ops.push(json!({
                                "op": "delete",
                                "path": ["views", id, old_field],
                            }));
                        }
                    }
                    for (field, next_val) in next_obj {
                        if prev_obj.get(field) != Some(next_val) {
                            ops.push(json!({
                                "op": "set",
                                "path": ["views", id, field],
                                "value": next_val,
                            }));
                        }
                    }
                }
            }
        }

        for (target_idx, id) in self.view_order.iter().enumerate() {
            if working_order.get(target_idx) == Some(id) {
                continue;
            }
            if let Some(cur_idx) = working_order.iter().position(|x| x == id) {
                ops.push(json!({
                    "op": "list_move",
                    "path": ["view_order"],
                    "value": id,
                    "to": target_idx,
                }));
                let moved = working_order.remove(cur_idx);
                working_order.insert(target_idx, moved);
            } else if target_idx == working_order.len() {
                ops.push(json!({
                    "op": "list_push",
                    "path": ["view_order"],
                    "value": id,
                    "unique": true,
                }));
                working_order.push(id.clone());
            } else {
                ops.push(json!({
                    "op": "list_insert",
                    "path": ["view_order"],
                    "index": target_idx,
                    "value": id,
                }));
                working_order.insert(target_idx, id.clone());
            }
        }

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

/// Resolves the authoritative `(BaseConfig, view_ids, baseline, needs_heal)`
/// from `type_document` CRDT data and the Markdown `body_text` mirror.
pub fn resolve_loaded_config(
    crdt_raw: Option<&Value>,
    body_text: &str,
) -> (BaseConfig, Vec<String>, Option<BasesCrdtSnapshot>, bool) {
    let Some(crdt_snap) = crdt_raw.and_then(BasesCrdtSnapshot::from_crdt_value) else {
        let cfg = BaseConfig::from_document(body_text);
        let ids: Vec<String> = cfg
            .views
            .iter()
            .enumerate()
            .map(|(i, v)| deterministic_view_id(i, &v.name))
            .collect();
        return (cfg, ids, None, false);
    };
    let (crdt_cfg, crdt_ids) = crdt_snap.to_config_and_ids();
    let crdt_md = crdt_cfg.to_document();
    let crdt_hash = markdown_hash(&crdt_md);
    let body_hash = markdown_hash(body_text);

    let single_clean_sync =
        crdt_snap.synced_hashes.len() == 1 && crdt_snap.synced_hashes.contains(&crdt_hash);
    if single_clean_sync
        && body_hash != crdt_hash
        && refmd_sdk::parse_fenced_json::<Value>(body_text).is_some()
    {
        let md_cfg = BaseConfig::from_document(body_text);
        let mut ids = Vec::with_capacity(md_cfg.views.len());
        for (i, v) in md_cfg.views.iter().enumerate() {
            let id = crdt_ids
                .get(i)
                .cloned()
                .unwrap_or_else(|| deterministic_view_id(i, &v.name));
            ids.push(id);
        }
        return (md_cfg, ids, Some(crdt_snap), true);
    }
    let needs_heal = body_hash != crdt_hash || !single_clean_sync;
    (crdt_cfg, crdt_ids, Some(crdt_snap), needs_heal)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_ops_patches_individual_view_fields_and_merges_vs_manual_markdown_edit() {
        let cfg1 = BaseConfig::default();
        let ids1 = vec![deterministic_view_id(0, "Table")];
        let h1 = markdown_hash(&cfg1.to_document());
        let s1 = BasesCrdtSnapshot::from_config(&cfg1, &ids1, Some(h1.clone()));

        let mut cfg2 = cfg1.clone();
        cfg2.views[0].search = "roadmap".to_owned();
        cfg2.views.push(BaseView {
            name: "Kanban".to_owned(),
            layout: "kanban".to_owned(),
            ..BaseView::default()
        });
        let mut ids2 = ids1.clone();
        ids2.push("view-2-deadbeef".to_owned());
        cfg2.active_view = 1;
        let h2 = markdown_hash(&cfg2.to_document());
        let s2 = BasesCrdtSnapshot::from_config(&cfg2, &ids2, Some(h2.clone()));

        let ops = s2.diff_ops(Some(&s1));
        assert!(ops.iter().any(|op| {
            op["op"] == "set"
                && op["path"] == json!(["views", &ids1[0], "search"])
                && op["value"] == "roadmap"
        }));
        assert!(
            !ops.iter()
                .any(|op| { op["path"] == json!(["views", &ids1[0], "layout"]) })
        );
        assert!(
            ops.iter()
                .any(|op| { op["op"] == "list_push" && op["value"] == "view-2-deadbeef" })
        );

        // Manual Markdown edit when single synced hash matches CRDT -> Markdown wins!
        let crdt_clean = json!({
            "version": 2,
            "active_view_id": ids1[0],
            "view_order": [ids1[0]],
            "views": { &ids1[0]: serde_json::to_value(&cfg1.views[0]).unwrap() },
            "synced_hashes": { h1.clone(): true }
        });
        let edited_md = r#"```json
{"version":2,"active_view":0,"views":[{"name":"Edited Table","layout":"cards","search":"urgent","tag":"","folder":"","filter_mode":"and","filters":[],"sort_by":"title","sort_desc":false,"group_by":"status","columns":[]}]}
```"#;
        let (resolved, _, _, heal) = resolve_loaded_config(Some(&crdt_clean), edited_md);
        assert!(heal);
        assert_eq!(resolved.views[0].name, "Edited Table");
        assert_eq!(resolved.views[0].layout, "cards");

        // Concurrent CRDT merge (`synced_hashes` has 2 hashes) -> CRDT wins over mangled LoroText!
        let crdt_concurrent = json!({
            "version": 2,
            "active_view_id": "view-2-deadbeef",
            "view_order": [&ids1[0], "view-2-deadbeef"],
            "views": {
                &ids1[0]: serde_json::to_value(&cfg2.views[0]).unwrap(),
                "view-2-deadbeef": serde_json::to_value(&cfg2.views[1]).unwrap()
            },
            "synced_hashes": { h1: true, h2: true }
        });
        let (merged_cfg, merged_ids, _, heal_crdt) =
            resolve_loaded_config(Some(&crdt_concurrent), "```json\n{corrupted");
        assert!(heal_crdt);
        assert_eq!(merged_cfg.views.len(), 2);
        assert_eq!(merged_ids.len(), 2);
        assert_eq!(merged_cfg.active_view, 1);
    }
}
