//! State updates, field synchronization, event dispatch, and timers for [`PluginView`].

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::helpers::*;
use super::{
    ControlState, Field, FieldState, MAX_ELEMENTS, PluginView, PluginViewEvent, QueuedEvent,
    localized,
};
use crate::shared::plugins::PluginReply;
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
                    self.error = Some(crate::i18n::tr_with(
                        "plugins.view_failed",
                        &[("plugin", &self.plugin)],
                    ));
                } else {
                    self.markup = nodes;
                    self.markup_revision = self.markup_revision.wrapping_add(1);
                    self.data = data;
                    self.data_revision = self.data_revision.wrapping_add(1);
                    self.list_item_cache.borrow_mut().clear();
                    self.prune_ephemeral_caches();
                    self.error = None;
                }
            }
            self.title = answer["title"].as_str().map(str::to_owned);
            self.actions = answer["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|action| {
                    Some((
                        action["id"].as_str()?.to_owned(),
                        localized(&action["title"]),
                        action["icon"].clone(),
                    ))
                })
                .collect();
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
        // Items of a long list change in its data.
        if let Some(list) = markup::element_by_id(&self.markup, &target)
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

    /// Adds, replaces, or removes items of a `refmd-list` in the data.
    pub(super) fn update_list(&mut self, list: &Element, action: &str, update: &Value) {
        let Some(path) = list.attribute("items") else {
            return;
        };
        let key = list.attribute("key").unwrap_or("id").to_owned();
        let Some(items) = self
            .data
            .pointer_mut(&format!("/{}", path.replace('.', "/")))
        else {
            return;
        };
        let Some(items) = items.as_array_mut() else {
            return;
        };
        let added: Vec<Value> = match &update["data"] {
            Value::Array(added) => added.clone(),
            Value::Null => Vec::new(),
            one => vec![one.clone()],
        };
        let wanted = update["key"].clone();
        match action {
            "append" => {
                if items.len().saturating_add(added.len()) > MAX_LIST_ITEMS {
                    self.note(["the list has more than 50,000 items".to_owned()]);
                    return;
                }
                items.extend(added);
            }
            "prepend" => {
                if items.len().saturating_add(added.len()) > MAX_LIST_ITEMS {
                    self.note(["the list has more than 50,000 items".to_owned()]);
                    return;
                }
                items.splice(0..0, added);
            }
            "replace" => {
                if let Some(index) = items.iter().position(|item| item[&key] == wanted)
                    && let Some(new) = added.into_iter().next()
                {
                    items[index] = new;
                }
            }
            "remove" => items.retain(|item| item[&key] != wanted),
            _ => {}
        }
        if let Some(id) = list.id()
            && let Some(state) = self.lists.borrow().get(id)
        {
            state.reset(items.len());
        }
        self.data_revision = self.data_revision.wrapping_add(1);
        self.list_item_cache.borrow_mut().clear();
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
        if self.focus.borrow().len() > 128 {
            self.focus.borrow_mut().retain(|id, _| live.contains(id));
        }
        if self.scrolls.borrow().len() > 64 {
            self.scrolls.borrow_mut().retain(|id, _| live.contains(id));
        }
        if self.lists.borrow().len() > 32 {
            self.lists.borrow_mut().retain(|id, _| live.contains(id));
        }
        if self.canvases.borrow().len() > 16 {
            self.canvases.borrow_mut().retain(|id, _| live.contains(id));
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
                .retain(|key, _| live_md.contains(key));
        }
        if self.details_open.len() > 128 {
            self.details_open
                .retain(|key, _| live_details.contains(key));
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

    /// Makes the state of new fields and reconciles optimistic controls
    /// (fields, checkboxes/radios, selects, details) with incoming markup,
    /// protecting active IME compositions and unsent user edits.
    pub(super) fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.synced_markup_revision != self.markup_revision {
            self.synced_markup_revision = self.markup_revision;
            let mut found = Vec::new();
            collect_fields(&self.markup, &mut found);
            let ids: HashSet<String> = found.iter().map(|(id, ..)| id.clone()).collect();
            self.fields.retain(|id, _| ids.contains(id));
            self.input_debounce.retain(|id, _| ids.contains(id));
            for (id, value, placeholder, secret, multiline) in found {
                match self.fields.get_mut(&id) {
                    // A field takes the plugin's value unless the user has
                    // changed it since it was last confirmed, an edit is in
                    // flight, or an IME composition is active (section 5.4).
                    Some(field) => {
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
                        let changed =
                            move |this: &mut Self, event: &InputEvent, cx: &mut Context<Self>| {
                                match event {
                                    // Leaving the field, or Enter in a single-line input.
                                    // In a multi-line textarea (e.g. journal composer),
                                    // Enter and Shift+Enter insert newlines; submission
                                    // happens only via the form's button or `data-keys`.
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
                                    InputEvent::Change => this.field_typed(&field_id, cx),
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
                                cx.subscribe_in(&state, window, move |this, _, event, _, cx| {
                                    changed(this, event, cx)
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
                                cx.subscribe_in(&state, window, move |this, _, event, _, cx| {
                                    changed(this, event, cx)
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
                                _subscriptions: vec![subscription],
                            },
                        );
                    }
                }
            }
            // Reconcile checkboxes/radios, selects, and `<details>` with markup.
            let mut controls = CollectedControls::default();
            collect_controls(&self.markup, &mut controls);
            let live_checked: HashSet<&str> =
                controls.checked.iter().map(|(id, _)| id.as_str()).collect();
            self.checked
                .retain(|id, _| live_checked.contains(id.as_str()));
            for (id, value) in controls.checked {
                self.checked
                    .entry(id)
                    .and_modify(|state| state.reconcile_from_markup(value))
                    .or_insert_with(|| ControlState::new(value));
            }
            let live_selects: HashSet<&str> =
                controls.selects.iter().map(|(id, _)| id.as_str()).collect();
            self.selects
                .retain(|id, _| live_selects.contains(id.as_str()));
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
        if !self.structural_index.input_event_ids.contains(id) {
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
                this.enqueue_event(field_id, "input".into(), latest.into(), cx);
            })
            .ok();
        });
        self.input_debounce.insert(id.to_owned(), (value, task));
    }

    /// Enter in a single-line field of a form: `submit` of the form.
    pub(super) fn submit_of(&mut self, field: &str, cx: &mut Context<Self>) {
        self.ensure_index();
        if let Some(form) = self.structural_index.forms.get(field).cloned() {
            self.event(&form, "submit", Value::Null, cx);
        }
    }

    /// Sends an event (section 5.4), with the fields changed since they
    /// were confirmed, after those already waiting.
    pub fn event(&mut self, target: &str, kind: &str, value: Value, cx: &mut Context<Self>) {
        // Cancel pending debounced `input` timers only on explicit user
        // commit/action events so late `input` events cannot fire after
        // `submit`/`click`, while background events (`visible`/`end`) never
        // drop live search typing.
        if matches!(kind, "click" | "dblclick" | "submit" | "key") {
            self.input_debounce.clear();
        } else if kind == "change" {
            self.input_debounce.remove(target);
        }
        self.enqueue_event(target.to_owned(), kind.to_owned(), value, cx);
    }

    fn enqueue_event(
        &mut self,
        target: String,
        kind: String,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        self.queue.push_back(QueuedEvent {
            target,
            kind,
            value,
            modifiers: Vec::new(),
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
                                cx.emit(PluginViewEvent::Answered);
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
