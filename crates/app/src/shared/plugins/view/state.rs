//! State updates, field synchronization, event dispatch, and timers for [`PluginView`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::helpers::*;
use super::{
    ControlState, Field, FieldState, ListStore, MAX_ELEMENTS, MAX_VIEW_ACTION_LABEL_CHARS,
    MAX_VIEW_ACTIONS, MAX_VIEW_TITLE_CHARS, PluginView, PluginViewEvent, QueuedEvent, localized,
};
use crate::shared::plugins::PluginReply;
use crate::shared::plugins::icon::PluginIcon;
use crate::shared::plugins::markup::{self, Element, Node, Update};

/// Trailing debounce interval for `data-events="input"` fields.
const INPUT_DEBOUNCE: Duration = Duration::from_millis(100);

/// Maximum number of items a `<refmd-list>` may accumulate via `view.update`.
const MAX_LIST_ITEMS: usize = 50_000;

impl PluginView {
    /// Applies updates pushed by `view.update` (section 5.9).
    pub fn apply_updates(&mut self, updates: Value, cx: &mut Context<Self>) {
        self.answer(json!({ "updates": updates }), cx);
    }

    /// Sends `view.text` with the active document's text and selection, at
    /// most every 50 ms and only the latest while busy (sections 6.12, 6.13).
    pub fn send_text(&mut self, text: &str, selection: (usize, usize), cx: &mut Context<Self>) {
        let text_changed = self.last_text.as_deref() != Some(text);
        let selection_changed = self.last_selection != Some(selection);
        if !text_changed && !selection_changed {
            return;
        }
        let next_text = if text_changed {
            self.last_text = Some(text.to_owned());
            Some(text.to_owned())
        } else {
            None
        };
        self.last_selection = Some(selection);
        self.pending_text = match self.pending_text.take() {
            Some((Some(prev), _)) if next_text.is_none() => Some((Some(prev), selection)),
            _ => Some((next_text, selection)),
        };
        if self.sending_text {
            return;
        }
        self.sending_text = true;
        let delay = self.last_text_sent.and_then(|last| {
            let elapsed = Duration::from_millis((now_millis() - last).max(0) as u64);
            Duration::from_millis(50).checked_sub(elapsed)
        });
        cx.spawn(async move |this, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            loop {
                let request = this
                    .update(cx, |this, cx| {
                        let Some((text, (start, end))) = this.pending_text.take() else {
                            this.sending_text = false;
                            return None;
                        };
                        this.last_text_sent = Some(now_millis());
                        let mut params = json!({
                            "instance": this.instance,
                            "view": this.view,
                            "selection": { "start": start, "end": end },
                        });
                        if let Some(text) = text {
                            params["text"] = text.into();
                        }
                        this.give(&mut params);
                        let reply = this.host.request(
                            &this.plugin,
                            "view.text",
                            params,
                            this.context(),
                            cx,
                        );
                        Some((this.host.clone(), reply))
                    })
                    .ok()
                    .flatten();
                let Some((host, reply)) = request else {
                    return;
                };
                let result = reply.await;
                let wrote = host.take_wrote();
                let keep_going = this
                    .update(cx, |this, cx| {
                        if wrote {
                            cx.emit(PluginViewEvent::Wrote);
                        }
                        if let Ok(answer) = result {
                            this.answer(answer, cx);
                        }
                        let more = this.pending_text.is_some();
                        if !more {
                            this.sending_text = false;
                        }
                        more
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    /// Shows a view answer (section 5.1): a whole view, or updates.
    pub fn answer(&mut self, answer: Value, cx: &mut Context<Self>) {
        if let Some(template) = answer["template"].as_str() {
            let data = answer["data"].clone();
            if let Some(nodes) = self.fill(template, &data, cx) {
                if markup::count(&nodes) > MAX_ELEMENTS {
                    self.note(["the view has more than 50,000 elements".to_owned()]);
                    self.open_popover = None;
                    self.hovered_popover = None;
                    self.error = Some(crate::i18n::tr_with(
                        "plugins.view_failed",
                        &[("plugin", &self.plugin)],
                    ));
                } else {
                    self.markup = nodes;
                    self.markup_revision = self.markup_revision.wrapping_add(1);
                    self.data = data;
                    self.data_revision = self.data_revision.wrapping_add(1);
                    self.sync_list_stores();
                    self.vlists
                        .row_overlay
                        .retain_live(&self.vlists.stores.borrow());
                    self.prune_ephemeral_caches();
                    self.title = answer["title"]
                        .as_str()
                        .map(|raw| sanitize_chrome_text(raw, MAX_VIEW_TITLE_CHARS))
                        .filter(|s| !s.is_empty());
                    self.actions = answer["actions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(MAX_VIEW_ACTIONS)
                        .filter_map(|action| {
                            let id = action["id"].as_str()?;
                            if !valid_action_id(id) {
                                return None;
                            }
                            let label = sanitize_chrome_text(
                                &localized(&action["title"]),
                                MAX_VIEW_ACTION_LABEL_CHARS,
                            );
                            let icon = PluginIcon::parse_optional(&action["icon"]);
                            if label.is_empty() && icon.is_none() {
                                return None;
                            }
                            Some((id.to_owned(), label, icon))
                        })
                        .collect();
                    self.error = None;
                }
            } else {
                self.open_popover = None;
                self.hovered_popover = None;
            }
        }
        if let Some(updates) = answer["updates"].as_array() {
            let max_updates = refmd_plugins::dispatch::MAX_VIEW_UPDATES_PER_CALL;
            if updates.len() > max_updates {
                self.note([format!(
                    "truncated {} updates to the maximum of {max_updates}",
                    updates.len()
                )]);
            }
            for update in updates.iter().take(max_updates) {
                self.update_with(update, cx);
            }
        }
        cx.notify();
    }

    /// Applies one update (section 5.9).
    pub(super) fn update_with(&mut self, update: &Value, cx: &mut Context<Self>) {
        let target = update["target"].as_str().unwrap_or_default().to_owned();
        let action = update["action"].as_str().unwrap_or_default();
        // Item-level mutations on `<refmd-list>` update its data store; element-level
        // actions (`scroll`, `focus`, `attributes`, or `replace`/`remove` without `key`)
        // fall through to normal DOM handling.
        let is_list_item_op = matches!(action, "append" | "prepend")
            || (matches!(action, "replace" | "remove") && !update["key"].is_null());
        if is_list_item_op
            && let Some(list) = markup::element_by_id(&self.markup, &target)
                .filter(|element| element.tag == "refmd-list")
                .cloned()
        {
            self.update_list(&list, action, update);
            return;
        }
        let markup = |this: &mut Self| -> Option<Vec<Node>> {
            let template = update["template"].as_str()?;
            this.fill(template, &update["data"], cx)
        };
        let update = match action {
            "replace" => markup(self).map(|nodes| Update::Replace(target.clone(), nodes)),
            "update" => markup(self).map(|nodes| Update::Content(target.clone(), nodes)),
            "append" => markup(self).map(|nodes| Update::Append(target.clone(), nodes)),
            "prepend" => markup(self).map(|nodes| Update::Prepend(target.clone(), nodes)),
            "before" => markup(self).map(|nodes| Update::Before(target.clone(), nodes)),
            "after" => markup(self).map(|nodes| Update::After(target.clone(), nodes)),
            "remove" => Some(Update::Remove(target.clone())),
            "attributes" => Some(Update::Attributes(
                target.clone(),
                update["attributes"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, value)| {
                        let coerced = match value {
                            Value::String(text) => Some(text.clone()),
                            Value::Bool(true) => Some(String::new()),
                            Value::Bool(false) | Value::Null => None,
                            Value::Number(num) => Some(num.to_string()),
                            _ => None,
                        };
                        (name.clone(), coerced)
                    })
                    .collect(),
            )),
            "scroll" => {
                self.wanted_scroll = Some(target.clone());
                None
            }
            "focus" => {
                self.wanted_focus = Some(target.clone());
                None
            }
            other => {
                self.note([format!("left out an update of unknown action {other:?}")]);
                None
            }
        };
        if let Some(update) = update {
            match markup::apply_bounded(&mut self.markup, update, MAX_ELEMENTS) {
                Ok(true) => {
                    self.markup_revision = self.markup_revision.wrapping_add(1);
                    self.sync_list_stores();
                    self.vlists
                        .row_overlay
                        .retain_live(&self.vlists.stores.borrow());
                }
                Ok(false) => {
                    self.note([format!(
                        "left out an update whose target {target:?} is missing"
                    )]);
                }
                Err(limit_msg) => {
                    self.note([limit_msg.to_owned()]);
                }
            }
        }
    }

    /// Builds a bounded [`ListStore`] from `data` at `items_path` (shared by
    /// `sync_list_stores` and lazy initialization in `controls::list`).
    pub(super) fn build_list_store(items_path: &str, key_field: &str, data: &Value) -> ListStore {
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
    pub(super) fn sync_list_stores(&mut self) {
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

    fn is_field_owned_by_any_row(&self, id: &str) -> bool {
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
    pub(super) fn cleanup_row_owned(&mut self, row_key: &(String, String)) {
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
    pub(super) fn cleanup_evicted_list_row(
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
    pub(super) fn resolve_immediate_scroll(&mut self) {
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
    pub(super) fn update_list(&mut self, list: &Element, action: &str, update: &Value) {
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

    /// Drops cached `<refmd-markdown>`, `FocusHandle`, `ScrollHandle`, `ListState`,
    /// `PluginCanvas`, drop-bounds, and ephemeral control/guard entries whose
    /// identifiers are no longer present in `self.markup` (retaining live
    /// anonymous `<refmd-markdown>` entries via `StructuralIndex`).
    fn prune_ephemeral_caches(&mut self) {
        self.ensure_index();
        let live = &self.structural_index.live_ids;
        let live_md = &self.structural_index.live_markdown_keys;
        let live_details = &self.structural_index.live_details_keys;
        let row_md: HashSet<&String> = self
            .vlists
            .row_owned_markdowns
            .values()
            .flat_map(|set| set.iter())
            .collect();
        let row_det: HashSet<&String> = self
            .vlists
            .row_owned_details
            .values()
            .flat_map(|set| set.iter())
            .collect();
        let row_fields: HashSet<&String> = self
            .vlists
            .row_owned_fields
            .values()
            .flat_map(|set| set.iter())
            .collect();
        if self.focus.borrow().len() > 128 {
            self.focus
                .borrow_mut()
                .retain(|id, _| live.contains(id) || row_fields.contains(id));
        }
        if self.scrolls.borrow().len() > 64 {
            self.scrolls.borrow_mut().retain(|id, _| live.contains(id));
        }
        if self.vlists.stores.borrow().len() > 32 {
            self.vlists
                .stores
                .borrow_mut()
                .retain(|id, _| live.contains(id));
        }
        if self.trigger_bounds.borrow().len() > 128 {
            self.trigger_bounds
                .borrow_mut()
                .retain(|id, _| live.contains(id));
        }
        if self.drop_bounds.borrow().len() > 128 {
            self.drop_bounds
                .borrow_mut()
                .retain(|id, _| live.contains(id));
        }
        if self.drop_children.borrow().len() > 128 {
            self.drop_children
                .borrow_mut()
                .retain(|id, _| live.contains(id));
        }
        if self.markdowns.borrow().len() > 128 {
            self.markdowns
                .borrow_mut()
                .retain(|key, _| live_md.contains(key) || row_md.contains(key));
        }
        if self.details_open.len() > 128 {
            self.details_open
                .retain(|key, _| live_details.contains(key) || row_det.contains(key));
        }
        if self.fired_visible.len() > 128 {
            self.fired_visible.retain(|id| live.contains(id));
        }
        if self.fired_timers.len() > 128 {
            self.fired_timers.retain(|entry| {
                entry
                    .split_once(':')
                    .is_some_and(|(id, _)| live.contains(id))
            });
        }
    }

    /// Ensures a single text field exists in `self.fields` and reconciles its
    /// value with incoming markup while protecting dirty edits and IME state.
    fn upsert_field(&mut self, spec: FieldSpec, window: &mut Window, cx: &mut Context<Self>) {
        let FieldSpec {
            id,
            value,
            placeholder,
            secret,
            multiline,
            suggest_wikilinks,
        } = spec;
        match self.fields.get_mut(&id) {
            Some(field) => {
                field.suggest_wikilinks = suggest_wikilinks;
                let current = field.state.value(cx);
                if current == field.synced
                    && field.in_flight.is_none()
                    && current != value
                    && !field.state.is_composing(window, cx)
                {
                    field.state.set_value(value.clone(), window, cx);
                    field.synced = value.clone();
                }
                field.given = value;
            }
            None => {
                let field_id = id.clone();
                let changed = move |this: &mut Self,
                                    event: &InputEvent,
                                    window: &mut Window,
                                    cx: &mut Context<Self>| {
                    match event {
                        InputEvent::Blur => {
                            this.input_debounce.remove(&field_id);
                            this.field_changed(&field_id, cx);
                        }
                        InputEvent::PressEnter { shift, .. } => {
                            this.input_debounce.remove(&field_id);
                            this.field_changed(&field_id, cx);
                            if !multiline && !*shift {
                                this.submit_of(&field_id, cx);
                            }
                        }
                        InputEvent::Change => {
                            this.field_typed(&field_id, cx);
                            this.maybe_request_wikilink(&field_id, window, cx);
                        }
                        _ => {}
                    }
                };
                let (state, subscription) = if multiline {
                    let state = cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .placeholder(placeholder)
                            .default_value(value.clone())
                    });
                    let subscription =
                        cx.subscribe_in(&state, window, move |this, _, event, window, cx| {
                            changed(this, event, window, cx)
                        });
                    (FieldState::Area(state), subscription)
                } else {
                    let state = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(placeholder)
                            .masked(secret)
                            .default_value(value.clone())
                    });
                    let subscription =
                        cx.subscribe_in(&state, window, move |this, _, event, window, cx| {
                            changed(this, event, window, cx)
                        });
                    (FieldState::Line(state), subscription)
                };
                self.fields.insert(
                    id,
                    Field {
                        state,
                        in_flight: None,
                        synced: value.clone(),
                        given: value,
                        suggest_wikilinks,
                        last_wikilink_trigger: None,
                        _subscriptions: vec![subscription],
                    },
                );
            }
        }
    }

    /// Emits [`PluginViewEvent::WikilinkRequest`] when the user just typed
    /// `[[` inside a focused textarea carrying `data-suggest="wikilinks"` in
    /// an editable document view.
    fn maybe_request_wikilink(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_use_document_pickers() {
            return;
        }
        let (matched, key) = {
            let Some(field) = self.fields.get(id) else {
                return;
            };
            if !field.suggest_wikilinks {
                return;
            }
            let FieldState::Area(area) = &field.state else {
                return;
            };
            let state = area.read(cx);
            if !state.focus_handle(cx).is_focused(window) || state.is_composing() {
                return;
            }
            let value = state.value();
            let range = state.selected_range();
            let matched = crate::shared::doclinks::typed_wiki_open(&value, range.clone());
            (matched, (value.to_string(), range.end))
        };
        if matched {
            let should_emit = self.fields.get_mut(id).is_some_and(|field| {
                field.last_wikilink_trigger.replace(key.clone()).as_ref() != Some(&key)
            });
            if should_emit {
                cx.emit(PluginViewEvent::WikilinkRequest {
                    target: id.to_owned(),
                    replace_trigger: 2,
                });
            }
        } else if let Some(field) = self.fields.get_mut(id) {
            field.last_wikilink_trigger = None;
        }
    }

    /// Synchronizes fields, checkboxes/radios, selects, and `<details>` inside
    /// a rendered `<refmd-list>` row and cleans up controls that disappeared
    /// from that row (e.g. closing an inline edit or reply form).
    pub(super) fn sync_row_controls(
        &mut self,
        list_id: &str,
        item_key: &str,
        nodes: &[Node],
        row_index: &StructuralIndex,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut found = Vec::new();
        collect_fields(nodes, &mut found);
        let mut controls = CollectedControls::default();
        collect_controls(nodes, &mut controls);

        let mut next_owned = HashSet::new();
        for spec in found {
            next_owned.insert(spec.id.clone());
            self.upsert_field(spec, window, cx);
        }
        for (id, value) in controls.checked {
            next_owned.insert(id.clone());
            self.checked
                .entry(id)
                .and_modify(|state| state.reconcile_from_markup(value))
                .or_insert_with(|| ControlState::new(value));
        }
        for (id, value) in controls.selects {
            next_owned.insert(id.clone());
            self.selects
                .entry(id)
                .and_modify(|state| state.reconcile_from_markup(value.clone()))
                .or_insert_with(|| ControlState::new(value));
        }
        for (id, value) in controls.details {
            self.details_open
                .entry(id)
                .and_modify(|state| state.reconcile_from_markup(value))
                .or_insert_with(|| ControlState::new(value));
        }

        let owner_key = (list_id.to_owned(), item_key.to_owned());
        let prev_owned = self.vlists.row_owned_fields.remove(&owner_key);
        if !next_owned.is_empty() {
            self.vlists
                .row_owned_fields
                .insert(owner_key.clone(), next_owned.clone());
        }
        // Only drop vanished controls if neither root markup NOR any other
        // live list row owns the same identifier (e.g. Journal moving
        // `edit-text` / `reply-text` from row A to row B).
        if let Some(prev_owned) = prev_owned {
            let vanished: Vec<String> = prev_owned
                .difference(&next_owned)
                .filter(|id| {
                    !self.structural_index.live_ids.contains(*id)
                        && !self.is_field_owned_by_any_row(id)
                })
                .cloned()
                .collect();
            for id in vanished {
                self.fields.remove(&id);
                self.input_debounce.remove(&id);
                self.checked.remove(&id);
                self.selects.remove(&id);
            }
        }
        if row_index.live_markdown_keys.is_empty() {
            self.vlists.row_owned_markdowns.remove(&owner_key);
        } else {
            self.vlists
                .row_owned_markdowns
                .insert(owner_key.clone(), row_index.live_markdown_keys.clone());
        }
        if row_index.live_details_keys.is_empty() {
            self.vlists.row_owned_details.remove(&owner_key);
        } else {
            self.vlists
                .row_owned_details
                .insert(owner_key, row_index.live_details_keys.clone());
        }
        // Fulfill `wanted_focus` targeting a field inside this newly rendered row.
        if let Some(target) = self.wanted_focus.as_deref()
            && self.fields.contains_key(target)
        {
            let target = self.wanted_focus.take().unwrap();
            if let Some(field) = self.fields.get(&target) {
                field.state.clone().focus(window, cx);
            }
        }
    }

    /// Makes the state of new fields and reconciles optimistic controls
    /// (fields, checkboxes/radios, selects, details) with incoming markup,
    /// protecting active IME compositions and unsent user edits.
    pub(super) fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.synced_markup_revision != self.markup_revision {
            self.synced_markup_revision = self.markup_revision;
            let mut found = Vec::new();
            collect_fields(&self.markup, &mut found);
            let ids: HashSet<String> = found.iter().map(|spec| spec.id.clone()).collect();
            let row_ids: HashSet<String> = self
                .vlists
                .row_owned_fields
                .values()
                .flat_map(|set| set.iter().cloned())
                .collect();
            self.fields
                .retain(|id, _| ids.contains(id) || row_ids.contains(id));
            self.input_debounce
                .retain(|id, _| ids.contains(id) || row_ids.contains(id));
            for spec in found {
                self.upsert_field(spec, window, cx);
            }
            // Reconcile checkboxes/radios, selects, and `<details>` with markup.
            let mut controls = CollectedControls::default();
            collect_controls(&self.markup, &mut controls);
            let live_checked: HashSet<&str> =
                controls.checked.iter().map(|(id, _)| id.as_str()).collect();
            self.checked
                .retain(|id, _| live_checked.contains(id.as_str()) || row_ids.contains(id));
            for (id, value) in controls.checked {
                self.checked
                    .entry(id)
                    .and_modify(|state| state.reconcile_from_markup(value))
                    .or_insert_with(|| ControlState::new(value));
            }
            let live_selects: HashSet<&str> =
                controls.selects.iter().map(|(id, _)| id.as_str()).collect();
            self.selects
                .retain(|id, _| live_selects.contains(id.as_str()) || row_ids.contains(id));
            for (id, value) in controls.selects {
                self.selects
                    .entry(id)
                    .and_modify(|state| state.reconcile_from_markup(value.clone()))
                    .or_insert_with(|| ControlState::new(value));
            }
            for (id, value) in controls.details {
                self.details_open
                    .entry(id)
                    .and_modify(|state| state.reconcile_from_markup(value))
                    .or_insert_with(|| ControlState::new(value));
            }
        }
        // What an update asked to focus.
        if let Some(target) = self.wanted_focus.take() {
            if let Some(field) = self.fields.get(&target) {
                field.state.clone().focus(window, cx);
            } else if let Some(handle) = self.focus.borrow().get(&target) {
                window.focus(handle, cx);
            } else if self.structural_index.has_virtual_list {
                // Keep pending focus until a virtualized list row creates the field.
                self.wanted_focus = Some(target);
            }
        }
    }

    /// Snapshots dirty form controls (text fields, checkboxes/radios, selects)
    /// into `event.fields` at dispatch time and marks only transmitted controls
    /// as `in_flight` without advancing `synced` until the plugin answers `Ok`.
    pub(super) fn snapshot_in_flight_fields(
        &mut self,
        target: &str,
        kind: &str,
        cx: &App,
    ) -> serde_json::Map<String, Value> {
        let mut changed = serde_json::Map::new();
        for (id, field) in &mut self.fields {
            let value = field.state.value(cx);
            if value != field.synced {
                field.in_flight = Some(value.clone());
                changed.insert(id.clone(), value.into());
            }
        }
        for (id, state) in &mut self.checked {
            if state.local != state.synced {
                state.begin_in_flight();
                changed.insert(id.clone(), Value::Bool(state.local));
            }
        }
        for (id, state) in &mut self.selects {
            if state.local != state.synced {
                state.begin_in_flight();
                changed.insert(id.clone(), Value::String(state.local.clone()));
            }
        }
        if kind == "toggle"
            && let Some(state) = self.details_open.get_mut(target)
        {
            state.begin_in_flight();
        }
        changed
    }

    /// Commits all in-flight control states once `view.event` succeeds.
    fn commit_in_flight_controls(&mut self) {
        for field in self.fields.values_mut() {
            if let Some(sent) = field.in_flight.take() {
                field.synced = sent;
            }
        }
        for state in self.checked.values_mut() {
            state.commit_in_flight();
        }
        for state in self.selects.values_mut() {
            state.commit_in_flight();
        }
        for state in self.details_open.values_mut() {
            state.commit_in_flight();
        }
    }

    /// Rolls back in-flight control states when `view.event` fails or times out.
    /// Text fields keep the user's typed text in the editor while leaving
    /// `synced` untouched so the next event re-sends it.
    fn rollback_in_flight_controls(&mut self) {
        for field in self.fields.values_mut() {
            field.in_flight = None;
        }
        for state in self.checked.values_mut() {
            state.rollback_in_flight();
        }
        for state in self.selects.values_mut() {
            state.rollback_in_flight();
        }
        for state in self.details_open.values_mut() {
            state.rollback_in_flight();
        }
    }

    /// A field's value changed and the field was left: `change`.
    pub(super) fn field_changed(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get(id) else {
            return;
        };
        let value = field.state.value(cx);
        if value != field.synced && field.in_flight.as_deref() != Some(value.as_str()) {
            self.event(id, "change", value.into(), cx);
        }
    }

    /// A field's text changed as it was typed: trailing 100 ms debounced
    /// `input`, for fields that ask via `data-events="input"`.
    pub(super) fn field_typed(&mut self, id: &str, cx: &mut Context<Self>) {
        self.ensure_index();
        if !self.has_input_event(id) {
            return;
        }
        let Some(field) = self.fields.get(id) else {
            return;
        };
        let value = field.state.value(cx);
        let field_id = id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(INPUT_DEBOUNCE).await;
            this.update(cx, |this, cx| {
                let Some((pending, _)) = this.input_debounce.remove(&field_id) else {
                    return;
                };
                let latest = this
                    .fields
                    .get(&field_id)
                    .map(|field| field.state.value(cx))
                    .unwrap_or(pending);
                // At most one waiting: the latest text replaces any queued input.
                this.queue
                    .retain(|ev| !(ev.target == field_id && ev.kind == "input"));
                this.enqueue_event(field_id, "input".into(), latest.into(), Vec::new(), cx);
            })
            .ok();
        });
        self.input_debounce.insert(id.to_owned(), (value, task));
    }

    /// Enter in a single-line field of a form: `submit` of the form.
    pub(super) fn submit_of(&mut self, field: &str, cx: &mut Context<Self>) {
        self.ensure_index();
        if let Some(form) = self.form_for(field).map(str::to_owned) {
            self.event(&form, "submit", Value::Null, cx);
        }
    }

    /// Sends an event (section 5.4), with the fields changed since they
    /// were confirmed, after those already waiting.
    pub fn event(&mut self, target: &str, kind: &str, value: Value, cx: &mut Context<Self>) {
        self.event_with_modifiers(target, kind, value, Vec::new(), cx);
    }

    /// Sends an event with explicit keyboard/pointer modifier names
    /// (`["shift", "ctrl", "alt", "meta"]`, section 5.4).
    pub fn event_with_modifiers(
        &mut self,
        target: &str,
        kind: &str,
        value: Value,
        modifiers: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        // Cancel pending debounced `input` timers only on explicit user
        // commit/action events so late `input` events cannot fire after
        // `submit`/`click`, while background events (`visible`/`end`) never
        // drop live search typing.
        if matches!(kind, "click" | "dblclick" | "submit" | "key") {
            self.input_debounce.clear();
        } else if kind == "change" {
            self.input_debounce.remove(target);
        }
        self.enqueue_event(target.to_owned(), kind.to_owned(), value, modifiers, cx);
    }

    fn enqueue_event(
        &mut self,
        target: String,
        kind: String,
        value: Value,
        modifiers: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        // Coalesce high-frequency pointermove, resize, and wheel events so
        // interactive dragging/panning/zooming stays smooth without flooding
        // the plugin.
        if (kind == "pointermove" || kind == "resize")
            && let Some(prev) = self
                .queue
                .back_mut()
                .filter(|ev| ev.target == target && ev.kind == kind)
        {
            prev.value = value;
            prev.modifiers = modifiers;
            return;
        }
        if kind == "wheel"
            && let Some(prev) = self
                .queue
                .back_mut()
                .filter(|ev| ev.target == target && ev.kind == "wheel" && ev.modifiers == modifiers)
        {
            let dx = prev.value["dx"].as_f64().unwrap_or(0.0) + value["dx"].as_f64().unwrap_or(0.0);
            let dy = prev.value["dy"].as_f64().unwrap_or(0.0) + value["dy"].as_f64().unwrap_or(0.0);
            prev.value["x"] = value["x"].clone();
            prev.value["y"] = value["y"].clone();
            prev.value["dx"] = json!(dx);
            prev.value["dy"] = json!(dy);
            return;
        }
        self.queue.push_back(QueuedEvent {
            target,
            kind,
            value,
            modifiers,
        });
        self.busy = true;
        self.error = None;
        cx.notify();
        self.pump_session(cx);
    }

    /// A button or another element was activated: `click`.
    pub fn press(&mut self, target: &str, cx: &mut Context<Self>) {
        self.event(target, "click", Value::Null, cx);
    }

    /// A button or another element was activated with modifier keys held.
    pub fn press_with_modifiers(
        &mut self,
        target: &str,
        modifiers: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.event_with_modifiers(target, "click", Value::Null, modifiers, cx);
    }

    /// Runs queued `view.event`, coalesced `reopen()` (`view.open`), and
    /// coalesced `view.theme` requests strictly one at a time.
    pub(super) fn pump_session(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        self.sending = true;
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            loop {
                enum NextOp {
                    Event(u64, PluginReply),
                    Open(u64, PluginReply),
                    Theme(u64, u64, PluginReply),
                }
                let next = this
                    .update(cx, |this, cx| {
                        let session_gen = this.session_generation;
                        if let Some(queued) = this.queue.pop_front() {
                            let fields =
                                this.snapshot_in_flight_fields(&queued.target, &queued.kind, cx);
                            let event = json!({
                                "target": queued.target,
                                "type": queued.kind,
                                "value": queued.value,
                                "fields": fields,
                                "modifiers": queued.modifiers,
                            });
                            let mut params = json!({
                                "instance": this.instance,
                                "view": this.view,
                                "event": event,
                            });
                            this.give(&mut params);
                            let reply = this.host.request(
                                &this.plugin,
                                "view.event",
                                params,
                                this.context(),
                                cx,
                            );
                            return Some(NextOp::Event(session_gen, reply));
                        }
                        if this.pending_reopen {
                            this.pending_reopen = false;
                            let mut params = json!({
                                "instance": this.instance,
                                "view": this.view,
                                "place": this.place,
                                "theme": crate::shared::plugins::view_theme(cx),
                                "language": crate::i18n::current().tag(),
                            });
                            this.give(&mut params);
                            let reply = this.host.request(
                                &this.plugin,
                                "view.open",
                                params,
                                this.context(),
                                cx,
                            );
                            return Some(NextOp::Open(session_gen, reply));
                        }
                        if let Some((generation, theme)) = this.pending_theme.take() {
                            let mut params = json!({
                                "instance": this.instance,
                                "view": this.view,
                                "theme": theme,
                            });
                            this.give(&mut params);
                            let reply = this.host.request(
                                &this.plugin,
                                "view.theme",
                                params,
                                this.context(),
                                cx,
                            );
                            return Some(NextOp::Theme(session_gen, generation, reply));
                        }
                        this.sending = false;
                        this.busy = false;
                        cx.notify();
                        None
                    })
                    .ok()
                    .flatten();
                let Some(op) = next else {
                    return;
                };
                match op {
                    NextOp::Event(session_gen, reply) => {
                        let result = reply.await;
                        let wrote = host.take_wrote();
                        let alive = this
                            .update(cx, |this, cx| {
                                if wrote {
                                    cx.emit(PluginViewEvent::Wrote);
                                }
                                if this.session_generation != session_gen {
                                    // Context switched (document/workspace changed) while
                                    // this event was in flight; discard stale reply.
                                    this.rollback_in_flight_controls();
                                    return;
                                }
                                match result {
                                    Ok(answer) => {
                                        this.commit_in_flight_controls();
                                        this.answer(answer, cx);
                                    }
                                    Err(error) => {
                                        this.rollback_in_flight_controls();
                                        this.error = Some(error.message.into());
                                        this.queue.clear();
                                        cx.notify();
                                    }
                                }
                                cx.emit(PluginViewEvent::Answered);
                            })
                            .is_ok();
                        if !alive {
                            return;
                        }
                    }
                    NextOp::Open(session_gen, reply) => {
                        let result = reply.await;
                        let wrote = host.take_wrote();
                        let ok = this
                            .update(cx, |this, cx| {
                                if wrote {
                                    cx.emit(PluginViewEvent::Wrote);
                                }
                                if this.session_generation != session_gen {
                                    return;
                                }
                                match result {
                                    Ok(answer) => {
                                        this.error = None;
                                        this.answer(answer, cx);
                                        cx.emit(PluginViewEvent::Answered);
                                    }
                                    Err(error) => {
                                        this.error = Some(error.message.into());
                                    }
                                }
                                cx.notify();
                            })
                            .is_ok();
                        if !ok {
                            return;
                        }
                    }
                    NextOp::Theme(session_gen, generation, reply) => {
                        let result = reply.await;
                        let ok = this
                            .update(cx, |this, cx| {
                                if this.session_generation == session_gen
                                    && this.theme_generation == generation
                                    && let Ok(answer) = result
                                {
                                    this.answer(answer, cx);
                                    cx.emit(PluginViewEvent::Answered);
                                }
                            })
                            .is_ok();
                        if !ok {
                            return;
                        }
                    }
                }
            }
        })
        .detach();
    }

    /// `visible`, once for each element until the view changes.
    pub(super) fn became_visible(&mut self, target: &str, cx: &mut Context<Self>) {
        if self.fired_visible.insert(target.to_owned()) {
            let target = target.to_owned();
            cx.spawn(async move |this, cx| {
                this.update(cx, |this, cx| {
                    this.event(&target, "visible", Value::Null, cx)
                })
                .ok();
            })
            .detach();
        }
    }

    /// Where an element of `kind` can be moved: each drop target that takes
    /// it, at each position among its children.
    pub(super) fn destinations(&self, kind: &str, dragged: &str) -> Vec<(String, usize, String)> {
        let mut targets = Vec::new();
        collect_targets(&self.markup, kind, &mut targets);
        let mut out = Vec::new();
        for (id, label, children) in targets {
            let others: Vec<&String> = children.iter().filter(|child| *child != dragged).collect();
            for index in 0..=others.len() {
                let position = crate::i18n::tr_with(
                    "plugins.move_to",
                    &[("lane", &label), ("position", &(index + 1).to_string())],
                );
                out.push((id.clone(), index, position.to_string()));
            }
        }
        out
    }

    /// Keeps a second's tick going while the view has timers or clocks, and
    /// sends `end` when a countdown reaches zero, reading cached timer metadata
    /// from [`StructuralIndex`] without re-scanning the DOM on every frame.
    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        self.ensure_index();
        if self.structural_index.timers.is_empty() {
            self.ticking = None;
            return;
        }
        let now = now_millis();
        let ended: Vec<String> = self
            .structural_index
            .timers
            .iter()
            .filter_map(|(id, until)| {
                let (Some(id), Some(until)) = (id, until) else {
                    return None;
                };
                (*until <= now && self.fired_timers.insert(format!("{id}:{until}")))
                    .then(|| id.clone())
            })
            .collect();
        for id in ended {
            self.event(&id, "end", Value::Null, cx);
        }
        if self.ticking.is_none() {
            self.ticking = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
    }
}
