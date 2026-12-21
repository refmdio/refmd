//! Virtualized `<refmd-list>` store synchronization, incremental item updates,
//! row-owned state cleanup, and immediate list scroll resolution for [`PluginView`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use gpui_kit::*;
use serde_json::Value;

use super::super::helpers::*;
use super::super::{ListStore, PluginView};
use crate::shared::plugins::markup::Element;

/// Maximum number of items a `<refmd-list>` may accumulate via `view.update`.
const MAX_LIST_ITEMS: usize = 50_000;

impl PluginView {
    /// Builds a bounded [`ListStore`] from `data` at `items_path` (shared by
    /// `sync_list_stores` and lazy initialization in `controls::list`).
    pub(in super::super) fn build_list_store(
        items_path: &str,
        key_field: &str,
        data: &Value,
    ) -> ListStore {
        let mut items: Vec<Value> = json_dot_get(data, items_path)
            .and_then(Value::as_array)
            .map(|arr| arr.iter().take(MAX_LIST_ITEMS).cloned().collect())
            .unwrap_or_default();
        items.truncate(MAX_LIST_ITEMS);
        let (keys, item_hashes, key_to_index) = Self::index_list_items(&items, key_field);
        let state = ListState::new(items.len(), ListAlignment::Top, px(400.));
        ListStore {
            items: Rc::new(items),
            keys,
            item_hashes,
            key_to_index,
            state,
            row_cache: HashMap::new(),
            row_lru: VecDeque::new(),
        }
    }

    /// Builds unique keys, hashes, and key->index map for a list's items.
    fn index_list_items(
        items: &[Value],
        key_field: &str,
    ) -> (Vec<String>, Vec<u64>, HashMap<String, usize>) {
        let mut keys = Vec::with_capacity(items.len());
        let mut hashes = Vec::with_capacity(items.len());
        let mut key_to_index = HashMap::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let mut key = list_item_key(item, key_field, idx);
            if key_to_index.contains_key(&key) {
                key = format!("{key}#{idx}");
            }
            key_to_index.insert(key.clone(), idx);
            keys.push(key);
            hashes.push(hash_json_value(item));
        }
        (keys, hashes, key_to_index)
    }

    /// Synchronizes all `<refmd-list>` [`ListStore`]s against `self.data`
    /// using minimal `(key, item_hash)` prefix/suffix `ListState::splice`
    /// updates so scroll offsets and untouched row heights stay preserved.
    pub(in super::super) fn sync_list_stores(&mut self) {
        self.ensure_index();
        let specs = self.structural_index.list_specs.clone();
        let live_lists: HashSet<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        let mut removed_rows: Vec<(String, String)> = Vec::new();
        {
            let mut stores = self.vlists.stores.borrow_mut();
            stores.retain(|id, store| {
                if live_lists.contains(id.as_str()) {
                    true
                } else {
                    for key in &store.keys {
                        removed_rows.push((id.clone(), key.clone()));
                    }
                    false
                }
            });
            for spec in &specs {
                let new_items: Vec<Value> = json_dot_get(&self.data, &spec.items_path)
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().take(MAX_LIST_ITEMS).cloned().collect())
                    .unwrap_or_default();
                let (new_keys, new_hashes, new_key_to_index) =
                    Self::index_list_items(&new_items, &spec.key_field);
                if let Some(store) = stores.get_mut(&spec.id) {
                    let old_keys_snapshot = store.keys.clone();
                    for old_key in &old_keys_snapshot {
                        if !new_key_to_index.contains_key(old_key) {
                            store.remove_row_cache(old_key);
                            removed_rows.push((spec.id.clone(), old_key.clone()));
                        }
                    }
                    let old_len = store.keys.len();
                    let new_len = new_keys.len();
                    if store.keys == new_keys {
                        let mut i = 0;
                        while i < old_len {
                            if store.item_hashes[i] != new_hashes[i] {
                                let start = i;
                                while i < old_len && store.item_hashes[i] != new_hashes[i] {
                                    i += 1;
                                }
                                store.state.splice(start..i, i - start);
                            } else {
                                i += 1;
                            }
                        }
                    } else {
                        let mut prefix = 0;
                        while prefix < old_len
                            && prefix < new_len
                            && store.keys[prefix] == new_keys[prefix]
                            && store.item_hashes[prefix] == new_hashes[prefix]
                        {
                            prefix += 1;
                        }
                        let mut suffix = 0;
                        while suffix < (old_len - prefix)
                            && suffix < (new_len - prefix)
                            && store.keys[old_len - 1 - suffix] == new_keys[new_len - 1 - suffix]
                            && store.item_hashes[old_len - 1 - suffix]
                                == new_hashes[new_len - 1 - suffix]
                        {
                            suffix += 1;
                        }
                        let old_range = prefix..(old_len - suffix);
                        let replacement_count = new_len - prefix - suffix;
                        if !old_range.is_empty() || replacement_count > 0 {
                            store.state.splice(old_range, replacement_count);
                        }
                    }
                    store.items = Rc::new(new_items);
                    store.keys = new_keys;
                    store.item_hashes = new_hashes;
                    store.key_to_index = new_key_to_index;
                } else {
                    stores.insert(
                        spec.id.clone(),
                        Self::build_list_store(&spec.items_path, &spec.key_field, &self.data),
                    );
                }
            }
        }
        for row_key in removed_rows {
            self.cleanup_row_owned(&row_key);
        }
    }

    pub(super) fn is_field_owned_by_any_row(&self, id: &str) -> bool {
        self.vlists
            .row_owned_fields
            .values()
            .any(|set| set.contains(id))
    }

    fn is_markdown_owned_by_any_row(&self, key: &str) -> bool {
        self.vlists
            .row_owned_markdowns
            .values()
            .any(|set| set.contains(key))
    }

    fn is_details_owned_by_any_row(&self, key: &str) -> bool {
        self.vlists
            .row_owned_details
            .values()
            .any(|set| set.contains(key))
    }

    /// Drops overlay, fields, markdown views, and `<details>` state owned by a
    /// removed `<refmd-list>` row when those identifiers are neither in root
    /// markup nor owned by any other live row.
    pub(in super::super) fn cleanup_row_owned(&mut self, row_key: &(String, String)) {
        self.vlists.row_overlay.remove(row_key);
        if let Some(field_ids) = self.vlists.row_owned_fields.remove(row_key) {
            for id in field_ids {
                if !self.structural_index.live_ids.contains(&id)
                    && !self.is_field_owned_by_any_row(&id)
                {
                    self.fields.remove(&id);
                    self.input_debounce.remove(&id);
                    self.checked.remove(&id);
                    self.selects.remove(&id);
                }
            }
        }
        if let Some(md_keys) = self.vlists.row_owned_markdowns.remove(row_key) {
            let mut markdowns = self.markdowns.borrow_mut();
            for key in md_keys {
                if !self.structural_index.live_markdown_keys.contains(&key)
                    && !self.is_markdown_owned_by_any_row(&key)
                {
                    markdowns.remove(&key);
                }
            }
        }
        if let Some(det_keys) = self.vlists.row_owned_details.remove(row_key) {
            for key in det_keys {
                if !self.structural_index.live_details_keys.contains(&key)
                    && !self.is_details_owned_by_any_row(&key)
                {
                    self.details_open.remove(&key);
                }
            }
        }
    }

    /// Cleans up cached overlay, markdowns, details, and clean/unfocused
    /// fields for a row evicted from `ListStore`'s LRU row cache during scroll.
    pub(in super::super) fn cleanup_evicted_list_row(
        &mut self,
        row_key: &(String, String),
        window: &Window,
        cx: &App,
    ) {
        self.vlists.row_overlay.remove(row_key);
        if let Some(md_keys) = self.vlists.row_owned_markdowns.remove(row_key) {
            let mut markdowns = self.markdowns.borrow_mut();
            for key in md_keys {
                if !self.structural_index.live_markdown_keys.contains(&key)
                    && !self.is_markdown_owned_by_any_row(&key)
                {
                    markdowns.remove(&key);
                }
            }
        }
        if let Some(det_keys) = self.vlists.row_owned_details.remove(row_key) {
            for key in det_keys {
                if !self.structural_index.live_details_keys.contains(&key)
                    && !self.is_details_owned_by_any_row(&key)
                {
                    self.details_open.remove(&key);
                }
            }
        }
        if let Some(field_ids) = self.vlists.row_owned_fields.remove(row_key) {
            let mut keep = HashSet::new();
            for id in field_ids {
                if self.structural_index.live_ids.contains(&id)
                    || self.is_field_owned_by_any_row(&id)
                {
                    continue;
                }
                let preserve_field = self.fields.get(&id).is_some_and(|field| {
                    field.in_flight.is_some()
                        || field.state.value(cx) != field.synced
                        || field.state.focused(window, cx)
                });
                let preserve_checked = self
                    .checked
                    .get(&id)
                    .is_some_and(|s| s.in_flight.is_some() || s.local != s.synced);
                let preserve_select = self
                    .selects
                    .get(&id)
                    .is_some_and(|s| s.in_flight.is_some() || s.local != s.synced);
                if preserve_field || preserve_checked || preserve_select {
                    keep.insert(id);
                } else {
                    self.fields.remove(&id);
                    self.input_debounce.remove(&id);
                    self.checked.remove(&id);
                    self.selects.remove(&id);
                }
            }
            if !keep.is_empty() {
                self.vlists.row_owned_fields.insert(row_key.clone(), keep);
            }
        }
    }

    /// Resolves `wanted_scroll` immediately if it targets a `<refmd-list>` or
    /// one of its items, or drops it if the target does not exist anywhere.
    pub(in super::super) fn resolve_immediate_scroll(&mut self) {
        let Some(target) = self.wanted_scroll.clone() else {
            return;
        };
        let in_root_dom = self.structural_index.live_ids.contains(&target);
        {
            let stores = self.vlists.stores.borrow();
            // 1. Target is the `<refmd-list>` itself -> scroll to top.
            if let Some(store) = stores.get(&target) {
                store.state.scroll_to(ListOffset::default());
                self.wanted_scroll = None;
                return;
            }
            // 2. Target matches an item key directly in any `<refmd-list>`.
            for store in stores.values() {
                if let Some(&ix) = store.key_to_index.get(&target) {
                    store.state.scroll_to_reveal_item(ix);
                    self.wanted_scroll = None;
                    return;
                }
            }
            // 3. Target like `entry:<key>` matches a list item key when not in root DOM.
            if !in_root_dom && let Some((_, suffix)) = target.split_once(':') {
                for store in stores.values() {
                    if let Some(&ix) = store.key_to_index.get(suffix) {
                        store.state.scroll_to_reveal_item(ix);
                        self.wanted_scroll = None;
                        return;
                    }
                }
            }
        }
        if !in_root_dom {
            self.wanted_scroll = None;
        }
    }

    /// Adds, replaces, or removes items of a `refmd-list` incrementally via
    /// [`ListStore`] and `ListState::splice`, preserving scroll offset,
    /// untouched item hashes, and untouched row caches.
    pub(in super::super) fn update_list(&mut self, list: &Element, action: &str, update: &Value) {
        let Some(path) = list.attribute("items") else {
            return;
        };
        let Some(list_id) = list.id().map(str::to_owned) else {
            return;
        };
        let key_field = list.attribute("key").unwrap_or("id").to_owned();
        let added: Vec<Value> = match &update["data"] {
            Value::Array(added) => added.clone(),
            Value::Null => Vec::new(),
            one => vec![one.clone()],
        };
        let wanted_val = update["key"].clone();
        let wanted_key: Option<String> = match &wanted_val {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        };
        let matches_key = |item: &Value, idx: usize, store_key: Option<&str>| -> bool {
            if wanted_val.is_null() {
                return false;
            }
            item.get(&key_field) == Some(&wanted_val)
                || wanted_key.as_deref().is_some_and(|wk| {
                    store_key == Some(wk) || list_item_key(item, &key_field, idx) == wk
                })
        };
        // Ensure store exists before mutating so incremental updates can mutate
        // `store.items`, `store.keys`, `store.item_hashes`, and `store.key_to_index`
        // without O(N) full re-hashing on single-item `append`/`replace`.
        if !self.vlists.stores.borrow().contains_key(&list_id) {
            let store = Self::build_list_store(path, &key_field, &self.data);
            self.vlists
                .stores
                .borrow_mut()
                .insert(list_id.clone(), store);
        }
        let Some(items) = json_dot_get_mut(&mut self.data, path).and_then(Value::as_array_mut)
        else {
            return;
        };
        if matches!(action, "append" | "prepend")
            && items.len().saturating_add(added.len()) > MAX_LIST_ITEMS
        {
            self.note(["the list has more than 50,000 items".to_owned()]);
            return;
        }
        let mut removed_rows: Vec<(String, String)> = Vec::new();
        {
            let mut stores = self.vlists.stores.borrow_mut();
            let Some(store) = stores.get_mut(&list_id) else {
                return;
            };
            match action {
                "append" => {
                    if added.is_empty() {
                        return;
                    }
                    let start = items.len();
                    let count = added.len();
                    items.extend(added.iter().cloned());
                    let store_items = Rc::make_mut(&mut store.items);
                    for (offset, item) in added.into_iter().enumerate() {
                        let idx = start + offset;
                        let mut key = list_item_key(&item, &key_field, idx);
                        if store.key_to_index.contains_key(&key) {
                            key = format!("{key}#{idx}");
                        }
                        store.key_to_index.insert(key.clone(), idx);
                        store.keys.push(key);
                        store.item_hashes.push(hash_json_value(&item));
                        store_items.push(item);
                    }
                    store.state.splice(start..start, count);
                }
                "prepend" => {
                    if added.is_empty() {
                        return;
                    }
                    let count = added.len();
                    items.splice(0..0, added.iter().cloned());
                    let mut new_keys = Vec::with_capacity(count);
                    let mut new_hashes = Vec::with_capacity(count);
                    for (idx, item) in added.iter().enumerate() {
                        let mut key = list_item_key(item, &key_field, idx);
                        if store.key_to_index.contains_key(&key) || new_keys.contains(&key) {
                            key = format!("{key}#{idx}");
                        }
                        new_keys.push(key);
                        new_hashes.push(hash_json_value(item));
                    }
                    let store_items = Rc::make_mut(&mut store.items);
                    store_items.splice(0..0, added);
                    store.keys.splice(0..0, new_keys);
                    store.item_hashes.splice(0..0, new_hashes);
                    store.key_to_index.clear();
                    for (idx, k) in store.keys.iter().enumerate() {
                        store.key_to_index.insert(k.clone(), idx);
                    }
                    store.state.splice(0..0, count);
                }
                "replace" => {
                    let pos = items.iter().enumerate().position(|(idx, item)| {
                        let sk = store.keys.get(idx).map(String::as_str);
                        matches_key(item, idx, sk)
                    });
                    if let Some(index) = pos
                        && let Some(new_item) = added.into_iter().next()
                    {
                        let old_store_key = store
                            .keys
                            .get(index)
                            .cloned()
                            .unwrap_or_else(|| list_item_key(&items[index], &key_field, index));
                        let mut new_key = list_item_key(&new_item, &key_field, index);
                        if new_key != old_store_key && store.key_to_index.contains_key(&new_key) {
                            new_key = format!("{new_key}#{index}");
                        }
                        let new_hash = hash_json_value(&new_item);
                        items[index] = new_item.clone();
                        let store_items = Rc::make_mut(&mut store.items);
                        if index < store_items.len() {
                            store_items[index] = new_item;
                        }
                        store.remove_row_cache(&old_store_key);
                        if old_store_key != new_key {
                            store.key_to_index.remove(&old_store_key);
                            store.key_to_index.insert(new_key.clone(), index);
                            if index < store.keys.len() {
                                store.keys[index] = new_key;
                            }
                            removed_rows.push((list_id.clone(), old_store_key));
                        }
                        if index < store.item_hashes.len() {
                            store.item_hashes[index] = new_hash;
                        }
                        store.state.splice(index..index + 1, 1);
                    } else {
                        return;
                    }
                }
                "remove" => {
                    let mut indices = Vec::new();
                    for (idx, item) in items.iter().enumerate() {
                        let sk = store.keys.get(idx).map(String::as_str);
                        if matches_key(item, idx, sk) {
                            indices.push(idx);
                            let actual_key = store
                                .keys
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| list_item_key(item, &key_field, idx));
                            removed_rows.push((list_id.clone(), actual_key));
                        }
                    }
                    if indices.is_empty() {
                        return;
                    }
                    let store_items = Rc::make_mut(&mut store.items);
                    for &idx in indices.iter().rev() {
                        items.remove(idx);
                        if idx < store_items.len() {
                            store_items.remove(idx);
                        }
                        if idx < store.keys.len() {
                            store.keys.remove(idx);
                        }
                        if idx < store.item_hashes.len() {
                            store.item_hashes.remove(idx);
                        }
                        store.state.splice(idx..idx + 1, 0);
                    }
                    for (_, rk) in &removed_rows {
                        store.remove_row_cache(rk);
                    }
                    store.key_to_index.clear();
                    for (idx, k) in store.keys.iter().enumerate() {
                        store.key_to_index.insert(k.clone(), idx);
                    }
                }
                _ => return,
            }
        }
        for row_key in removed_rows {
            self.cleanup_row_owned(&row_key);
        }
        self.data_revision = self.data_revision.wrapping_add(1);
    }
}
