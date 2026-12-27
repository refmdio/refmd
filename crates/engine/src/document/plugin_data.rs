//! Structured Loro CRDT plugin data (`PLUGINS` map): deterministic mergeable
//! child containers (`ensure_mergeable_map`, `ensure_mergeable_movable_list`,
//! `ensure_mergeable_text`), recursive structural diffing for `data.set`, and
//! fine-grained path operations for `data.patch`.

use std::collections::{BTreeMap, BTreeSet};

use loro::{Container, LoroDoc, LoroMap, LoroMovableList, LoroText, LoroValue, ValueOrContainer};
use serde_json::{Map, Number, Value};

use super::{PLUGINS, splice};
use crate::Error;

/// Maximum number of operations in a single `data.patch` call.
pub const MAX_PATCH_OPS: usize = 1_000;
/// Maximum container / JSON nesting depth allowed in structured plugin data.
pub const MAX_DATA_DEPTH: usize = 32;
/// Maximum resulting JSON byte size for `data.patch` on `place: {"document"}` (64 KiB).
pub const MAX_DOCUMENT_PATCH_BYTES: usize = 64 * 1024;
/// Maximum resulting JSON byte size for `data.patch` on `place: {"type_document"}`
/// or `place: {"workspace"}` (8 MiB, matching view message limits).
pub const MAX_STRUCTURED_PATCH_BYTES: usize = 8 * 1024 * 1024;

/// Failure returned by [`patch_plugin_entry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatchError {
    Invalid(String),
    Limit(String),
    Internal(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PathSeg {
    Key(String),
    Index(usize),
}

/// Reads one plugin's stored data from `doc.get_map(PLUGINS)` as serialized JSON text.
pub(super) fn read_plugin_entry(doc: &LoroDoc, plugin: &str) -> Option<String> {
    let map = doc.get_map(PLUGINS);
    match map.get(plugin)? {
        ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
        ValueOrContainer::Container(Container::Map(m)) => {
            let val = loro_to_json(&m.get_deep_value(), 0)?;
            serde_json::to_string(&val).ok()
        }
        _ => None,
    }
}

/// Reads all plugin data entries in `doc.get_map(PLUGINS)` keyed by plugin ID.
pub(super) fn read_all_plugin_entries(doc: &LoroDoc) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let map = doc.get_map(PLUGINS);
    let keys: Vec<String> = map.keys().map(|k| k.to_string()).collect();
    for key in keys {
        if let Some(val) = read_plugin_entry(doc, &key) {
            out.insert(key, val);
        }
    }
    out
}

/// Writes or deletes a plugin's data entry. JSON Objects within [`MAX_DATA_DEPTH`]
/// are stored as mergeable `LoroMap` trees (diffing only changed leaves so
/// concurrent `data.set` and `data.patch` edits across peers merge cleanly);
/// non-object values are stored as `LoroValue::String`.
pub(super) fn write_plugin_entry(
    doc: &LoroDoc,
    plugin: &str,
    value: Option<&str>,
) -> Result<(), Error> {
    let plugins = doc.get_map(PLUGINS);
    let Some(raw) = value else {
        plugins
            .delete(plugin)
            .map_err(|_| Error::Internal("plugin data"))?;
        return Ok(());
    };
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw)
        && json_object_depth(&obj, 1) <= MAX_DATA_DEPTH
    {
        let root =
            ensure_root_plugin_map(&plugins, plugin).map_err(|_| Error::Internal("plugin data"))?;
        sync_loro_map(&root, &obj, 1).map_err(|_| Error::Internal("plugin data"))?;
        return Ok(());
    }
    plugins
        .insert(plugin, raw)
        .map_err(|_| Error::Internal("plugin data"))
}

/// Applies a batch of `data.patch` operations onto `target_doc`, validating
/// every operation and `max_bytes` on `dry_run_doc` first so failed or oversized
/// patches never mutate `target_doc`.
pub(super) fn patch_plugin_entry(
    target_doc: &LoroDoc,
    dry_run_doc: &LoroDoc,
    plugin: &str,
    ops: &[Value],
    max_bytes: usize,
) -> Result<bool, PatchError> {
    if ops.len() > MAX_PATCH_OPS {
        return Err(PatchError::Limit(format!(
            "data.patch accepts at most {MAX_PATCH_OPS} operations per call"
        )));
    }
    if ops.is_empty() {
        return Ok(false);
    }

    // 1. Validate & check post-patch byte size on the forked `dry_run_doc`.
    let before = read_plugin_entry(dry_run_doc, plugin);
    apply_ops_to_doc(dry_run_doc, plugin, ops)?;
    let after = read_plugin_entry(dry_run_doc, plugin);
    if let Some(serialized) = &after
        && serialized.len() > max_bytes
    {
        return Err(PatchError::Limit(format!(
            "patched plugin data exceeds {max_bytes} bytes"
        )));
    }
    if before == after {
        // Note: list moves or structure normalizations that actually changed
        // JSON produce `before != after`. Double-check oplog version vector on
        // `dry_run_doc` in case key ordering normalized an unformatted string.
    }

    // 2. Apply the validated operations onto `target_doc`.
    let vv_before = target_doc.oplog_vv();
    apply_ops_to_doc(target_doc, plugin, ops)?;
    target_doc.commit();
    Ok(target_doc.oplog_vv() != vv_before)
}

fn apply_ops_to_doc(doc: &LoroDoc, plugin: &str, ops: &[Value]) -> Result<(), PatchError> {
    for raw_op in ops {
        let Some(obj) = raw_op.as_object() else {
            return Err(PatchError::Invalid(
                "each patch op must be an object".into(),
            ));
        };
        let Some(op_name) = obj.get("op").and_then(Value::as_str) else {
            return Err(PatchError::Invalid("patch op missing \"op\" string".into()));
        };
        let path = parse_path(obj.get("path"))?;
        match op_name {
            "set" => {
                let Some(val) = obj.get("value") else {
                    return Err(PatchError::Invalid("\"set\" requires \"value\"".into()));
                };
                check_value_depth(val, path.len())?;
                apply_set(doc, plugin, &path, val)?;
            }
            "merge" => {
                let Some(Value::Object(patch_map)) = obj.get("value") else {
                    return Err(PatchError::Invalid(
                        "\"merge\" requires an object \"value\"".into(),
                    ));
                };
                if path.len().saturating_add(json_object_depth(patch_map, 0)) > MAX_DATA_DEPTH {
                    return Err(PatchError::Limit(
                        "patch exceeds maximum nesting depth".into(),
                    ));
                }
                let target_map = resolve_or_create_map(doc, plugin, &path)?;
                apply_merge_object(&target_map, patch_map, path.len())?;
            }
            "delete" => {
                apply_delete(doc, plugin, &path)?;
            }
            "list_insert" => {
                let Some(idx_u64) = obj.get("index").and_then(Value::as_u64) else {
                    return Err(PatchError::Invalid(
                        "\"list_insert\" requires non-negative \"index\"".into(),
                    ));
                };
                let index = usize::try_from(idx_u64)
                    .map_err(|_| PatchError::Invalid("index out of range".into()))?;
                let Some(val) = obj.get("value") else {
                    return Err(PatchError::Invalid(
                        "\"list_insert\" requires \"value\"".into(),
                    ));
                };
                check_value_depth(val, path.len().saturating_add(1))?;
                let list = resolve_or_create_list(doc, plugin, &path)?;
                if index > list.len() {
                    return Err(PatchError::Invalid(
                        "list_insert index exceeds list length".into(),
                    ));
                }
                insert_into_movable_list(&list, index, val, path.len() + 1)?;
            }
            "list_push" => {
                let Some(val) = obj.get("value") else {
                    return Err(PatchError::Invalid(
                        "\"list_push\" requires \"value\"".into(),
                    ));
                };
                let unique = obj.get("unique").and_then(Value::as_bool).unwrap_or(false);
                check_value_depth(val, path.len().saturating_add(1))?;
                let list = resolve_or_create_list(doc, plugin, &path)?;
                if unique && movable_list_contains_scalar(&list, val) {
                    continue;
                }
                let end = list.len();
                insert_into_movable_list(&list, end, val, path.len() + 1)?;
            }
            "list_remove" => {
                let Some(list) = resolve_existing_list(doc, plugin, &path)? else {
                    continue;
                };
                if let Some(idx_u64) = obj.get("index").and_then(Value::as_u64) {
                    let index = usize::try_from(idx_u64)
                        .map_err(|_| PatchError::Invalid("index out of range".into()))?;
                    if index >= list.len() {
                        return Err(PatchError::Invalid(
                            "list_remove index out of bounds".into(),
                        ));
                    }
                    list.delete(index, 1)
                        .map_err(|_| PatchError::Internal("list_remove"))?;
                } else if let Some(target_val) = obj.get("value") {
                    remove_matching_from_movable_list(&list, target_val)?;
                } else {
                    return Err(PatchError::Invalid(
                        "\"list_remove\" requires \"index\" or \"value\"".into(),
                    ));
                }
            }
            "list_move" => {
                let Some(list) = resolve_existing_list(doc, plugin, &path)? else {
                    return Err(PatchError::Invalid("target list does not exist".into()));
                };
                let len = list.len();
                if len == 0 {
                    continue;
                }
                let Some(to_u64) = obj.get("to").and_then(Value::as_u64) else {
                    return Err(PatchError::Invalid(
                        "\"list_move\" requires non-negative \"to\"".into(),
                    ));
                };
                let to = usize::try_from(to_u64)
                    .map_err(|_| PatchError::Invalid("\"to\" index out of range".into()))?;
                if let Some(from_u64) = obj.get("from").and_then(Value::as_u64) {
                    let from = usize::try_from(from_u64)
                        .map_err(|_| PatchError::Invalid("\"from\" index out of range".into()))?;
                    if from >= len || to >= len {
                        return Err(PatchError::Invalid(
                            "list_move \"from\" or \"to\" out of bounds".into(),
                        ));
                    }
                    if from != to {
                        list.mov(from, to)
                            .map_err(|_| PatchError::Internal("list_move"))?;
                    }
                } else if let Some(target_val) = obj.get("value") {
                    if let Some(from) = find_scalar_in_movable_list(&list, target_val) {
                        let clamped_to = to.min(len - 1);
                        if from != clamped_to {
                            list.mov(from, clamped_to)
                                .map_err(|_| PatchError::Internal("list_move"))?;
                        }
                    }
                } else {
                    return Err(PatchError::Invalid(
                        "\"list_move\" requires \"from\" or \"value\"".into(),
                    ));
                }
            }
            "text_splice" => {
                let Some(start_u64) = obj.get("start").and_then(Value::as_u64) else {
                    return Err(PatchError::Invalid(
                        "\"text_splice\" requires \"start\" byte offset".into(),
                    ));
                };
                let Some(del_u64) = obj.get("delete").and_then(Value::as_u64) else {
                    return Err(PatchError::Invalid(
                        "\"text_splice\" requires \"delete\" byte length".into(),
                    ));
                };
                let Some(insert_str) = obj.get("insert").and_then(Value::as_str) else {
                    return Err(PatchError::Invalid(
                        "\"text_splice\" requires \"insert\" string".into(),
                    ));
                };
                let start = usize::try_from(start_u64)
                    .map_err(|_| PatchError::Invalid("start offset out of range".into()))?;
                let delete = usize::try_from(del_u64)
                    .map_err(|_| PatchError::Invalid("delete length out of range".into()))?;
                let txt = resolve_or_create_text(doc, plugin, &path)?;
                let current = txt.to_string();
                let end = start
                    .checked_add(delete)
                    .filter(|&e| e <= current.len())
                    .ok_or_else(|| {
                        PatchError::Invalid("text_splice range exceeds string length".into())
                    })?;
                if !current.is_char_boundary(start) || !current.is_char_boundary(end) {
                    return Err(PatchError::Invalid(
                        "text_splice offsets must lie on UTF-8 character boundaries".into(),
                    ));
                }
                let char_start = current[..start].chars().count();
                let char_del = current[start..end].chars().count();
                if char_del > 0 {
                    txt.delete(char_start, char_del)
                        .map_err(|_| PatchError::Internal("text delete"))?;
                }
                if !insert_str.is_empty() {
                    txt.insert(char_start, insert_str)
                        .map_err(|_| PatchError::Internal("text insert"))?;
                }
            }
            other => {
                return Err(PatchError::Invalid(format!("unknown patch op {other:?}")));
            }
        }
    }
    Ok(())
}

fn parse_path(raw: Option<&Value>) -> Result<Vec<PathSeg>, PatchError> {
    let Some(Value::Array(items)) = raw else {
        return Err(PatchError::Invalid("\"path\" must be an array".into()));
    };
    if items.len() > MAX_DATA_DEPTH {
        return Err(PatchError::Limit(format!(
            "\"path\" depth exceeds {MAX_DATA_DEPTH}"
        )));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Some(s) = item.as_str() {
            out.push(PathSeg::Key(s.to_owned()));
        } else if let Some(n) = item.as_u64() {
            let idx = usize::try_from(n)
                .map_err(|_| PatchError::Invalid("path index out of range".into()))?;
            out.push(PathSeg::Index(idx));
        } else {
            return Err(PatchError::Invalid(
                "path segments must be strings or non-negative integers".into(),
            ));
        }
    }
    Ok(out)
}

fn check_value_depth(value: &Value, base_depth: usize) -> Result<(), PatchError> {
    if base_depth.saturating_add(json_value_depth(value, 0)) > MAX_DATA_DEPTH {
        return Err(PatchError::Limit(
            "value exceeds maximum nesting depth".into(),
        ));
    }
    Ok(())
}

fn json_value_depth(value: &Value, current: usize) -> usize {
    if current > MAX_DATA_DEPTH + 1 {
        return current;
    }
    match value {
        Value::Object(obj) => json_object_depth(obj, current + 1),
        Value::Array(arr) => arr
            .iter()
            .map(|v| json_value_depth(v, current + 1))
            .max()
            .unwrap_or(current + 1),
        _ => current,
    }
}

fn json_object_depth(obj: &Map<String, Value>, current: usize) -> usize {
    if current > MAX_DATA_DEPTH + 1 {
        return current;
    }
    obj.values()
        .map(|v| json_value_depth(v, current))
        .max()
        .unwrap_or(current)
}

/// Ensures `plugins_map[plugin]` is a mergeable `LoroMap`, seeding from an
/// existing JSON Object string if `plugins_map[plugin]` previously held a
/// `LoroValue::String`.
fn ensure_root_plugin_map(plugins_map: &LoroMap, plugin: &str) -> Result<LoroMap, PatchError> {
    match plugins_map.get(plugin) {
        Some(ValueOrContainer::Container(Container::Map(m))) => Ok(m),
        Some(ValueOrContainer::Value(LoroValue::String(s))) => {
            let parsed = serde_json::from_str::<Value>(s.as_str()).ok();
            plugins_map
                .delete(plugin)
                .map_err(|_| PatchError::Internal("delete root string"))?;
            let root = plugins_map
                .ensure_mergeable_map(plugin)
                .map_err(|_| PatchError::Internal("ensure root map"))?;
            if let Some(Value::Object(obj)) = parsed
                && json_object_depth(&obj, 1) <= MAX_DATA_DEPTH
            {
                sync_loro_map(&root, &obj, 1)?;
            }
            Ok(root)
        }
        Some(_) => {
            plugins_map
                .delete(plugin)
                .map_err(|_| PatchError::Internal("clear root slot"))?;
            plugins_map
                .ensure_mergeable_map(plugin)
                .map_err(|_| PatchError::Internal("ensure root map"))
        }
        None => plugins_map
            .ensure_mergeable_map(plugin)
            .map_err(|_| PatchError::Internal("ensure root map")),
    }
}

fn ensure_child_map(parent: &LoroMap, key: &str) -> Result<LoroMap, PatchError> {
    match parent.get(key) {
        Some(ValueOrContainer::Container(Container::Map(m))) => Ok(m),
        Some(ValueOrContainer::Value(_)) => {
            parent
                .delete(key)
                .map_err(|_| PatchError::Internal("clear scalar for map"))?;
            parent
                .ensure_mergeable_map(key)
                .map_err(|_| PatchError::Internal("ensure child map"))
        }
        Some(ValueOrContainer::Container(_)) => parent
            .ensure_mergeable_map(key)
            .map_err(|_| PatchError::Internal("switch child to map")),
        None => parent
            .ensure_mergeable_map(key)
            .map_err(|_| PatchError::Internal("ensure child map")),
    }
}

fn ensure_child_movable_list(parent: &LoroMap, key: &str) -> Result<LoroMovableList, PatchError> {
    match parent.get(key) {
        Some(ValueOrContainer::Container(Container::MovableList(l))) => Ok(l),
        Some(ValueOrContainer::Value(_)) => {
            parent
                .delete(key)
                .map_err(|_| PatchError::Internal("clear scalar for list"))?;
            parent
                .ensure_mergeable_movable_list(key)
                .map_err(|_| PatchError::Internal("ensure child list"))
        }
        Some(ValueOrContainer::Container(_)) => parent
            .ensure_mergeable_movable_list(key)
            .map_err(|_| PatchError::Internal("switch child to list")),
        None => parent
            .ensure_mergeable_movable_list(key)
            .map_err(|_| PatchError::Internal("ensure child list")),
    }
}

fn ensure_child_text(parent: &LoroMap, key: &str) -> Result<LoroText, PatchError> {
    match parent.get(key) {
        Some(ValueOrContainer::Container(Container::Text(t))) => Ok(t),
        Some(ValueOrContainer::Value(LoroValue::String(s))) => {
            let seed = s.to_string();
            parent
                .delete(key)
                .map_err(|_| PatchError::Internal("upgrade string to text"))?;
            let txt = parent
                .ensure_mergeable_text(key)
                .map_err(|_| PatchError::Internal("ensure child text"))?;
            if txt.is_empty() && !seed.is_empty() {
                txt.insert(0, &seed)
                    .map_err(|_| PatchError::Internal("seed child text"))?;
            }
            Ok(txt)
        }
        Some(ValueOrContainer::Value(_)) => {
            parent
                .delete(key)
                .map_err(|_| PatchError::Internal("clear scalar for text"))?;
            parent
                .ensure_mergeable_text(key)
                .map_err(|_| PatchError::Internal("ensure child text"))
        }
        Some(ValueOrContainer::Container(_)) => parent
            .ensure_mergeable_text(key)
            .map_err(|_| PatchError::Internal("switch child to text")),
        None => parent
            .ensure_mergeable_text(key)
            .map_err(|_| PatchError::Internal("ensure child text")),
    }
}

enum ResolvedParent {
    Map(LoroMap),
    List(LoroMovableList),
}

fn resolve_parent_for_write(
    doc: &LoroDoc,
    plugin: &str,
    parent_path: &[PathSeg],
) -> Result<ResolvedParent, PatchError> {
    let plugins = doc.get_map(PLUGINS);
    let mut cur = ResolvedParent::Map(ensure_root_plugin_map(&plugins, plugin)?);
    for seg in parent_path {
        cur = match (cur, seg) {
            (ResolvedParent::Map(m), PathSeg::Key(k)) => {
                ResolvedParent::Map(ensure_child_map(&m, k)?)
            }
            (ResolvedParent::Map(_), PathSeg::Index(_)) => {
                return Err(PatchError::Invalid(
                    "cannot index into an object with an integer path segment".into(),
                ));
            }
            (ResolvedParent::List(l), PathSeg::Index(idx)) => {
                let Some(item) = l.get(*idx) else {
                    return Err(PatchError::Invalid("list path index out of bounds".into()));
                };
                match item {
                    ValueOrContainer::Container(Container::Map(m)) => ResolvedParent::Map(m),
                    ValueOrContainer::Container(Container::MovableList(sub)) => {
                        ResolvedParent::List(sub)
                    }
                    _ => {
                        return Err(PatchError::Invalid(
                            "cannot traverse into scalar list element".into(),
                        ));
                    }
                }
            }
            (ResolvedParent::List(_), PathSeg::Key(_)) => {
                return Err(PatchError::Invalid(
                    "cannot index into a list with a string key".into(),
                ));
            }
        };
    }
    Ok(cur)
}

fn resolve_or_create_map(
    doc: &LoroDoc,
    plugin: &str,
    path: &[PathSeg],
) -> Result<LoroMap, PatchError> {
    match resolve_parent_for_write(doc, plugin, path)? {
        ResolvedParent::Map(m) => Ok(m),
        ResolvedParent::List(_) => Err(PatchError::Invalid(
            "target path resolves to a list, expected object".into(),
        )),
    }
}

fn resolve_or_create_list(
    doc: &LoroDoc,
    plugin: &str,
    path: &[PathSeg],
) -> Result<LoroMovableList, PatchError> {
    let Some((last, parent_path)) = path.split_last() else {
        return Err(PatchError::Invalid(
            "list operation requires a non-empty path".into(),
        ));
    };
    let parent = resolve_parent_for_write(doc, plugin, parent_path)?;
    match (parent, last) {
        (ResolvedParent::Map(m), PathSeg::Key(k)) => ensure_child_movable_list(&m, k),
        (ResolvedParent::List(l), PathSeg::Index(idx)) => match l.get(*idx) {
            Some(ValueOrContainer::Container(Container::MovableList(sub))) => Ok(sub),
            Some(_) => l
                .set_container(*idx, LoroMovableList::new())
                .map_err(|_| PatchError::Internal("set child list")),
            None => Err(PatchError::Invalid("list index out of bounds".into())),
        },
        _ => Err(PatchError::Invalid(
            "mismatched path segment for list".into(),
        )),
    }
}

fn resolve_existing_list(
    doc: &LoroDoc,
    plugin: &str,
    path: &[PathSeg],
) -> Result<Option<LoroMovableList>, PatchError> {
    let Some((last, parent_path)) = path.split_last() else {
        return Err(PatchError::Invalid(
            "list operation requires a non-empty path".into(),
        ));
    };
    let Some(parent) = resolve_existing_parent(doc, plugin, parent_path)? else {
        return Ok(None);
    };
    match (parent, last) {
        (ResolvedParent::Map(m), PathSeg::Key(k)) => match m.get(k) {
            Some(ValueOrContainer::Container(Container::MovableList(l))) => Ok(Some(l)),
            None => Ok(None),
            Some(_) => Err(PatchError::Invalid(
                "target path exists but is not a list".into(),
            )),
        },
        (ResolvedParent::List(l), PathSeg::Index(idx)) => match l.get(*idx) {
            Some(ValueOrContainer::Container(Container::MovableList(sub))) => Ok(Some(sub)),
            None => Err(PatchError::Invalid("list index out of bounds".into())),
            Some(_) => Err(PatchError::Invalid(
                "target path exists but is not a list".into(),
            )),
        },
        _ => Err(PatchError::Invalid(
            "mismatched path segment for list".into(),
        )),
    }
}

fn resolve_existing_parent(
    doc: &LoroDoc,
    plugin: &str,
    parent_path: &[PathSeg],
) -> Result<Option<ResolvedParent>, PatchError> {
    let plugins = doc.get_map(PLUGINS);
    let mut cur = match plugins.get(plugin) {
        Some(ValueOrContainer::Container(Container::Map(m))) => ResolvedParent::Map(m),
        Some(ValueOrContainer::Value(LoroValue::String(_))) => {
            // Upgrade existing JSON Object string lazily when touched by patch.
            ResolvedParent::Map(ensure_root_plugin_map(&plugins, plugin)?)
        }
        _ => return Ok(None),
    };
    for seg in parent_path {
        cur = match (cur, seg) {
            (ResolvedParent::Map(m), PathSeg::Key(k)) => match m.get(k) {
                Some(ValueOrContainer::Container(Container::Map(sub))) => ResolvedParent::Map(sub),
                Some(ValueOrContainer::Container(Container::MovableList(sub))) => {
                    ResolvedParent::List(sub)
                }
                None => return Ok(None),
                Some(_) => {
                    return Err(PatchError::Invalid(
                        "cannot traverse through scalar value".into(),
                    ));
                }
            },
            (ResolvedParent::List(l), PathSeg::Index(idx)) => match l.get(*idx) {
                Some(ValueOrContainer::Container(Container::Map(sub))) => ResolvedParent::Map(sub),
                Some(ValueOrContainer::Container(Container::MovableList(sub))) => {
                    ResolvedParent::List(sub)
                }
                None => return Err(PatchError::Invalid("list index out of bounds".into())),
                Some(_) => {
                    return Err(PatchError::Invalid(
                        "cannot traverse through scalar list item".into(),
                    ));
                }
            },
            _ => return Err(PatchError::Invalid("mismatched path segment type".into())),
        };
    }
    Ok(Some(cur))
}

fn resolve_or_create_text(
    doc: &LoroDoc,
    plugin: &str,
    path: &[PathSeg],
) -> Result<LoroText, PatchError> {
    let Some((last, parent_path)) = path.split_last() else {
        return Err(PatchError::Invalid(
            "text_splice requires a non-empty path".into(),
        ));
    };
    let parent = resolve_parent_for_write(doc, plugin, parent_path)?;
    match (parent, last) {
        (ResolvedParent::Map(m), PathSeg::Key(k)) => ensure_child_text(&m, k),
        _ => Err(PatchError::Invalid(
            "text_splice target must be a map key".into(),
        )),
    }
}

fn apply_set(
    doc: &LoroDoc,
    plugin: &str,
    path: &[PathSeg],
    value: &Value,
) -> Result<(), PatchError> {
    let Some((last, parent_path)) = path.split_last() else {
        let plugins = doc.get_map(PLUGINS);
        return match value {
            Value::Null => {
                plugins
                    .delete(plugin)
                    .map_err(|_| PatchError::Internal("delete plugin root"))?;
                Ok(())
            }
            Value::Object(obj) => {
                let root = ensure_root_plugin_map(&plugins, plugin)?;
                sync_loro_map(&root, obj, 1)
            }
            _ => Err(PatchError::Invalid(
                "root data.patch \"set\" value must be an object or null".into(),
            )),
        };
    };
    let parent = resolve_parent_for_write(doc, plugin, parent_path)?;
    match (parent, last) {
        (ResolvedParent::Map(m), PathSeg::Key(k)) => set_map_value(&m, k, value, path.len()),
        (ResolvedParent::List(l), PathSeg::Index(idx)) => {
            if *idx >= l.len() {
                return Err(PatchError::Invalid("list set index out of bounds".into()));
            }
            set_movable_list_value(&l, *idx, value, path.len())
        }
        _ => Err(PatchError::Invalid(
            "path segment does not match container kind".into(),
        )),
    }
}

fn apply_delete(doc: &LoroDoc, plugin: &str, path: &[PathSeg]) -> Result<(), PatchError> {
    let Some((last, parent_path)) = path.split_last() else {
        doc.get_map(PLUGINS)
            .delete(plugin)
            .map_err(|_| PatchError::Internal("delete plugin root"))?;
        return Ok(());
    };
    let Some(parent) = resolve_existing_parent(doc, plugin, parent_path)? else {
        return Ok(());
    };
    match (parent, last) {
        (ResolvedParent::Map(m), PathSeg::Key(k)) => {
            m.delete(k)
                .map_err(|_| PatchError::Internal("delete map key"))?;
            Ok(())
        }
        (ResolvedParent::List(l), PathSeg::Index(idx)) => {
            if *idx >= l.len() {
                return Err(PatchError::Invalid(
                    "delete list index out of bounds".into(),
                ));
            }
            l.delete(*idx, 1)
                .map_err(|_| PatchError::Internal("delete list index"))?;
            Ok(())
        }
        _ => Err(PatchError::Invalid(
            "path segment does not match container kind".into(),
        )),
    }
}

fn apply_merge_object(
    target: &LoroMap,
    patch: &Map<String, Value>,
    depth: usize,
) -> Result<(), PatchError> {
    if depth > MAX_DATA_DEPTH {
        return Err(PatchError::Limit("merge exceeds maximum depth".into()));
    }
    for (key, val) in patch {
        match val {
            Value::Null => {
                target
                    .delete(key)
                    .map_err(|_| PatchError::Internal("merge delete"))?;
            }
            Value::Object(sub_patch) => {
                let child = ensure_child_map(target, key)?;
                apply_merge_object(&child, sub_patch, depth + 1)?;
            }
            other => {
                set_map_value(target, key, other, depth + 1)?;
            }
        }
    }
    Ok(())
}

fn sync_loro_map(
    target: &LoroMap,
    desired: &Map<String, Value>,
    depth: usize,
) -> Result<(), PatchError> {
    if depth > MAX_DATA_DEPTH {
        return Err(PatchError::Limit("exceeds maximum nesting depth".into()));
    }
    let existing_keys: Vec<String> = target.keys().map(|k| k.to_string()).collect();
    for key in &existing_keys {
        if !desired.contains_key(key) {
            target
                .delete(key)
                .map_err(|_| PatchError::Internal("delete stale map key"))?;
        }
    }
    for (key, val) in desired {
        set_map_value(target, key, val, depth + 1)?;
    }
    Ok(())
}

fn set_map_value(
    target: &LoroMap,
    key: &str,
    value: &Value,
    depth: usize,
) -> Result<(), PatchError> {
    if depth > MAX_DATA_DEPTH + 1 {
        return Err(PatchError::Limit("exceeds maximum nesting depth".into()));
    }
    match value {
        Value::Object(obj) => {
            let child = ensure_child_map(target, key)?;
            sync_loro_map(&child, obj, depth)
        }
        Value::Array(items) => {
            let list = ensure_child_movable_list(target, key)?;
            sync_movable_list(&list, items, depth)
        }
        Value::String(s) => {
            match target.get(key) {
                Some(ValueOrContainer::Container(Container::Text(txt))) => {
                    splice_loro_text(&txt, s)?;
                    return Ok(());
                }
                Some(ValueOrContainer::Value(LoroValue::String(cur)))
                    if cur.as_str() == s.as_str() =>
                {
                    return Ok(());
                }
                _ => {}
            }
            target
                .insert(key, s.as_str())
                .map_err(|_| PatchError::Internal("insert map string"))
        }
        scalar => {
            let lv = json_scalar_to_loro(scalar);
            if matches!(target.get(key), Some(ValueOrContainer::Value(cur)) if cur == lv) {
                return Ok(());
            }
            target
                .insert(key, lv)
                .map_err(|_| PatchError::Internal("insert map scalar"))
        }
    }
}

fn splice_loro_text(txt: &LoroText, next: &str) -> Result<(), PatchError> {
    let current = txt.to_string();
    if let Some((start, removed, inserted)) = splice(&current, next) {
        if removed > 0 {
            txt.delete(start, removed)
                .map_err(|_| PatchError::Internal("splice text delete"))?;
        }
        if !inserted.is_empty() {
            txt.insert(start, inserted)
                .map_err(|_| PatchError::Internal("splice text insert"))?;
        }
    }
    Ok(())
}

fn sync_movable_list(
    list: &LoroMovableList,
    desired: &[Value],
    depth: usize,
) -> Result<(), PatchError> {
    if depth > MAX_DATA_DEPTH + 1 {
        return Err(PatchError::Limit("exceeds maximum nesting depth".into()));
    }
    // Fast path for unique primitive lists (such as `card_order` / `view_order`):
    // delete removed scalars, push/insert added scalars, and reorder via `mov`
    // so item identities survive in `LoroMovableList`.
    if desired.iter().all(is_scalar_non_null) && all_unique_scalars(desired) {
        let mut current: Vec<Value> = (0..list.len())
            .map(|i| list_item_to_json(list.get(i), depth))
            .collect();
        if current.iter().all(is_scalar_non_null) && all_unique_scalars(&current) {
            let mut i = 0;
            while i < current.len() {
                if !desired.contains(&current[i]) {
                    list.delete(i, 1)
                        .map_err(|_| PatchError::Internal("list delete"))?;
                    current.remove(i);
                } else {
                    i += 1;
                }
            }
            for (target_idx, item) in desired.iter().enumerate() {
                if let Some(existing_pos) = current.iter().position(|c| c == item) {
                    if existing_pos != target_idx {
                        list.mov(existing_pos, target_idx)
                            .map_err(|_| PatchError::Internal("list mov"))?;
                        let val = current.remove(existing_pos);
                        current.insert(target_idx, val);
                    }
                } else {
                    insert_into_movable_list(list, target_idx, item, depth + 1)?;
                    current.insert(target_idx, item.clone());
                }
            }
            return Ok(());
        }
    }

    let old_len = list.len();
    let new_len = desired.len();
    let common = old_len.min(new_len);
    for (idx, item) in desired.iter().enumerate().take(common) {
        if &list_item_to_json(list.get(idx), depth) != item {
            set_movable_list_value(list, idx, item, depth + 1)?;
        }
    }
    if old_len > new_len {
        list.delete(new_len, old_len - new_len)
            .map_err(|_| PatchError::Internal("list shrink"))?;
    } else {
        for (idx, item) in desired.iter().enumerate().skip(old_len) {
            insert_into_movable_list(list, idx, item, depth + 1)?;
        }
    }
    Ok(())
}

fn is_scalar_non_null(v: &Value) -> bool {
    matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

fn all_unique_scalars(items: &[Value]) -> bool {
    let mut seen = BTreeSet::new();
    for item in items {
        let key = item.to_string();
        if !seen.insert(key) {
            return false;
        }
    }
    true
}

fn insert_into_movable_list(
    list: &LoroMovableList,
    index: usize,
    value: &Value,
    depth: usize,
) -> Result<(), PatchError> {
    if depth > MAX_DATA_DEPTH + 1 {
        return Err(PatchError::Limit("exceeds maximum nesting depth".into()));
    }
    match value {
        Value::Object(obj) => {
            let child = list
                .insert_container(index, LoroMap::new())
                .map_err(|_| PatchError::Internal("insert list map"))?;
            sync_loro_map(&child, obj, depth)
        }
        Value::Array(arr) => {
            let child = list
                .insert_container(index, LoroMovableList::new())
                .map_err(|_| PatchError::Internal("insert nested list"))?;
            sync_movable_list(&child, arr, depth)
        }
        scalar => list
            .insert(index, json_scalar_to_loro(scalar))
            .map_err(|_| PatchError::Internal("insert list scalar")),
    }
}

fn set_movable_list_value(
    list: &LoroMovableList,
    index: usize,
    value: &Value,
    depth: usize,
) -> Result<(), PatchError> {
    if depth > MAX_DATA_DEPTH + 1 {
        return Err(PatchError::Limit("exceeds maximum nesting depth".into()));
    }
    match value {
        Value::Object(obj) => {
            if let Some(ValueOrContainer::Container(Container::Map(existing))) = list.get(index) {
                return sync_loro_map(&existing, obj, depth);
            }
            let child = list
                .set_container(index, LoroMap::new())
                .map_err(|_| PatchError::Internal("set list map"))?;
            sync_loro_map(&child, obj, depth)
        }
        Value::Array(arr) => {
            if let Some(ValueOrContainer::Container(Container::MovableList(existing))) =
                list.get(index)
            {
                return sync_movable_list(&existing, arr, depth);
            }
            let child = list
                .set_container(index, LoroMovableList::new())
                .map_err(|_| PatchError::Internal("set nested list"))?;
            sync_movable_list(&child, arr, depth)
        }
        scalar => {
            let lv = json_scalar_to_loro(scalar);
            if matches!(list.get(index), Some(ValueOrContainer::Value(cur)) if cur == lv) {
                return Ok(());
            }
            list.set(index, lv)
                .map_err(|_| PatchError::Internal("set list scalar"))
        }
    }
}

fn movable_list_contains_scalar(list: &LoroMovableList, target: &Value) -> bool {
    find_scalar_in_movable_list(list, target).is_some()
}

fn find_scalar_in_movable_list(list: &LoroMovableList, target: &Value) -> Option<usize> {
    (0..list.len()).find(|&idx| &list_item_to_json(list.get(idx), 0) == target)
}

fn remove_matching_from_movable_list(
    list: &LoroMovableList,
    target: &Value,
) -> Result<(), PatchError> {
    let mut idx = list.len();
    while idx > 0 {
        idx -= 1;
        if &list_item_to_json(list.get(idx), 0) == target {
            list.delete(idx, 1)
                .map_err(|_| PatchError::Internal("list_remove value"))?;
        }
    }
    Ok(())
}

fn list_item_to_json(item: Option<ValueOrContainer>, depth: usize) -> Value {
    match item {
        Some(ValueOrContainer::Value(v)) => loro_to_json(&v, depth).unwrap_or(Value::Null),
        Some(ValueOrContainer::Container(c)) => {
            let deep = match c {
                Container::Map(m) => m.get_deep_value(),
                Container::MovableList(l) => l.get_deep_value(),
                Container::List(l) => l.get_deep_value(),
                Container::Text(t) => LoroValue::from(t.to_string()),
                _ => LoroValue::Null,
            };
            loro_to_json(&deep, depth).unwrap_or(Value::Null)
        }
        None => Value::Null,
    }
}

fn json_scalar_to_loro(value: &Value) -> LoroValue {
    match value {
        Value::Null => LoroValue::Null,
        Value::Bool(b) => LoroValue::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                LoroValue::I64(i)
            } else if let Some(u) = n.as_u64() {
                if let Ok(i) = i64::try_from(u) {
                    LoroValue::I64(i)
                } else {
                    LoroValue::Double(u as f64)
                }
            } else {
                LoroValue::Double(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => LoroValue::from(s.as_str()),
        _ => LoroValue::Null,
    }
}

/// Converts a `LoroValue` tree to `serde_json::Value` with deterministic sorted
/// map keys and bounded recursion depth (`MAX_DATA_DEPTH + 2`) so adversarial
/// peer trees cannot overflow the stack.
fn loro_to_json(value: &LoroValue, depth: usize) -> Option<Value> {
    if depth > MAX_DATA_DEPTH + 2 {
        return None;
    }
    Some(match value {
        LoroValue::Null => Value::Null,
        LoroValue::Bool(b) => Value::Bool(*b),
        LoroValue::I64(i) => Value::Number(Number::from(*i)),
        LoroValue::Double(f) => Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        LoroValue::String(s) => Value::String(s.to_string()),
        LoroValue::Binary(_) | LoroValue::Container(_) => Value::Null,
        LoroValue::List(items) => {
            let mut arr = Vec::with_capacity(items.len());
            for item in items.iter() {
                arr.push(loro_to_json(item, depth + 1)?);
            }
            Value::Array(arr)
        }
        LoroValue::Map(entries) => {
            let mut sorted: Vec<(&str, &LoroValue)> =
                entries.iter().map(|(k, v)| (k.as_str(), v)).collect();
            sorted.sort_by_key(|(a, _)| *a);
            let mut map = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                map.insert(k.to_owned(), loro_to_json(v, depth + 1)?);
            }
            Value::Object(map)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;
    use serde_json::json;

    #[test]
    fn concurrent_patches_and_object_sets_merge_across_offline_peers_without_conflict() {
        let mut alice = Document::new(101).unwrap();
        let mut bob = Document::new(202).unwrap();
        let plugin = "org.refmd.canvas";

        // Both peers start offline and independently initialize the same nested
        // map hierarchy (`cards.c1`, `cards.c2`, `order`) without prior sync!
        alice
            .patch_plugin_data(
                plugin,
                &[
                    json!({ "op": "set", "path": ["cards", "c1"], "value": { "x": 10, "y": 20, "text": "Hello world" } }),
                    json!({ "op": "list_push", "path": ["order"], "value": "c1", "unique": true }),
                ],
                MAX_STRUCTURED_PATCH_BYTES,
            )
            .unwrap();
        let u_a1 = alice.take_update().unwrap().unwrap();

        bob.patch_plugin_data(
            plugin,
            &[
                json!({ "op": "set", "path": ["cards", "c2"], "value": { "x": 300, "y": 400, "text": "Second" } }),
                json!({ "op": "list_push", "path": ["order"], "value": "c2", "unique": true }),
            ],
            MAX_STRUCTURED_PATCH_BYTES,
        )
        .unwrap();
        let u_b1 = bob.take_update().unwrap().unwrap();

        alice.import_from(&u_b1, 202).unwrap();
        bob.import_from(&u_a1, 101).unwrap();

        let va1: Value = serde_json::from_str(&alice.plugin_data(plugin).unwrap()).unwrap();
        let vb1: Value = serde_json::from_str(&bob.plugin_data(plugin).unwrap()).unwrap();
        assert_eq!(va1, vb1);
        assert_eq!(va1["cards"]["c1"]["x"], 10);
        assert_eq!(va1["cards"]["c2"]["x"], 300);
        assert_eq!(va1["order"].as_array().unwrap().len(), 2);

        // Now Alice drags c1 (`merge` x/y) and splices the prefix of c1's text,
        // while Bob concurrently edits the suffix of c1's text and moves c2 to index 0!
        // First promote `c1.text` to mergeable LoroText and sync so both share it.
        alice
            .patch_plugin_data(
                plugin,
                &[json!({
                    "op": "text_splice",
                    "path": ["cards", "c1", "text"],
                    "start": 0,
                    "delete": 0,
                    "insert": "",
                })],
                MAX_STRUCTURED_PATCH_BYTES,
            )
            .unwrap();
        if let Some(u_promote) = alice.take_update().unwrap() {
            bob.import_from(&u_promote, 101).unwrap();
        }

        alice
            .patch_plugin_data(
                plugin,
                &[
                    json!({ "op": "merge", "path": ["cards", "c1"], "value": { "x": 99 } }),
                    json!({
                        "op": "text_splice",
                        "path": ["cards", "c1", "text"],
                        "start": 0,
                        "delete": 5,
                        "insert": "Hi",
                    }),
                ],
                MAX_STRUCTURED_PATCH_BYTES,
            )
            .unwrap();
        bob.patch_plugin_data(
            plugin,
            &[
                json!({
                    "op": "text_splice",
                    "path": ["cards", "c1", "text"],
                    "start": 6,
                    "delete": 5,
                    "insert": "RefMD!",
                }),
                json!({ "op": "list_move", "path": ["order"], "value": "c2", "to": 0 }),
            ],
            MAX_STRUCTURED_PATCH_BYTES,
        )
        .unwrap();

        let u_a2 = alice.take_update().unwrap().unwrap();
        let u_b2 = bob.take_update().unwrap().unwrap();
        alice.import_from(&u_b2, 202).unwrap();
        bob.import_from(&u_a2, 101).unwrap();

        let va2: Value = serde_json::from_str(&alice.plugin_data(plugin).unwrap()).unwrap();
        let vb2: Value = serde_json::from_str(&bob.plugin_data(plugin).unwrap()).unwrap();
        assert_eq!(va2, vb2);
        assert_eq!(va2["cards"]["c1"]["x"], 99);
        assert_eq!(va2["cards"]["c1"]["y"], 20);
        assert_eq!(va2["cards"]["c1"]["text"], "Hi RefMD!");
        assert_eq!(va2["order"][0], "c2");

        // Concurrent `set_plugin_data` (`data.set`) modifying different keys of
        // a shared object only emits Loro ops for changed leaves, so unchanged
        // sibling keys never clobber concurrent peer edits.
        alice
            .set_plugin_data(
                plugin,
                Some(
                    &json!({
                        "order": va2["order"],
                        "cards": {
                            "c1": { "x": 420, "y": 20, "text": "Hi RefMD!" },
                            "c2": va2["cards"]["c2"]
                        }
                    })
                    .to_string(),
                ),
            )
            .unwrap();
        bob.set_plugin_data(
            plugin,
            Some(
                &json!({
                    "order": vb2["order"],
                    "cards": {
                        "c1": { "x": 99, "y": 888, "text": "Hi RefMD!" },
                        "c2": vb2["cards"]["c2"]
                    }
                })
                .to_string(),
            ),
        )
        .unwrap();
        let u_a3 = alice.take_update().unwrap().unwrap();
        let u_b3 = bob.take_update().unwrap().unwrap();
        alice.import_from(&u_b3, 202).unwrap();
        bob.import_from(&u_a3, 101).unwrap();

        let va3: Value = serde_json::from_str(&alice.plugin_data(plugin).unwrap()).unwrap();
        let vb3: Value = serde_json::from_str(&bob.plugin_data(plugin).unwrap()).unwrap();
        assert_eq!(va3, vb3);
        assert_eq!(va3["cards"]["c1"]["x"], 420);
        assert_eq!(va3["cards"]["c1"]["y"], 888);
    }

    #[test]
    fn patch_rolls_back_atomically_on_invalid_op_or_size_limit_exceeded() {
        let doc = Document::new(7).unwrap();
        let plugin = "org.example.notes";
        doc.set_plugin_data(plugin, Some(r#"{"count":1,"note":"ok"}"#))
            .unwrap();

        // Batch whose 2nd operation has an invalid UTF-8 char boundary leaves `count` at 1.
        let err = doc
            .patch_plugin_data(
                plugin,
                &[
                    json!({ "op": "set", "path": ["count"], "value": 2 }),
                    json!({ "op": "set", "path": ["note"], "value": "あ" }),
                    json!({ "op": "text_splice", "path": ["note"], "start": 1, "delete": 1, "insert": "x" }),
                ],
                MAX_DOCUMENT_PATCH_BYTES,
            )
            .unwrap_err();
        assert!(matches!(err, PatchError::Invalid(_)));
        let after_invalid: Value = serde_json::from_str(&doc.plugin_data(plugin).unwrap()).unwrap();
        assert_eq!(after_invalid, json!({ "count": 1, "note": "ok" }));

        // Exceeding the 64 KiB per-document byte cap leaves `doc` untouched.
        let huge = "x".repeat(MAX_DOCUMENT_PATCH_BYTES + 128);
        let limit_err = doc
            .patch_plugin_data(
                plugin,
                &[json!({ "op": "set", "path": ["blob"], "value": huge })],
                MAX_DOCUMENT_PATCH_BYTES,
            )
            .unwrap_err();
        assert!(matches!(limit_err, PatchError::Limit(_)));
        let after_limit: Value = serde_json::from_str(&doc.plugin_data(plugin).unwrap()).unwrap();
        assert_eq!(after_limit, json!({ "count": 1, "note": "ok" }));
    }
}
