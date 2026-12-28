//! Form field and optimistic control synchronization, wikilink suggestion
//! triggers, and debounced input/change/submit dispatch for [`PluginView`].

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use serde_json::Value;

use super::super::helpers::*;
use super::super::{ControlState, Field, FieldState, PluginView, PluginViewEvent};
use crate::shared::plugins::markup::Node;

/// Trailing debounce interval for `data-events="input"` fields.
const INPUT_DEBOUNCE: Duration = Duration::from_millis(100);

impl PluginView {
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
                    field.given = value;
                    if multiline {
                        self.on_textarea_external_change(&id, cx);
                    }
                } else {
                    field.given = value;
                }
            }
            None => {
                let field_id = id.clone();
                let changed = move |this: &mut Self,
                                    event: &InputEvent,
                                    window: &mut Window,
                                    cx: &mut Context<Self>| {
                    match event {
                        InputEvent::Focus if multiline => {
                            this.on_textarea_focused(&field_id, window, cx);
                        }
                        InputEvent::Blur => {
                            this.input_debounce.remove(&field_id);
                            this.field_changed(&field_id, cx);
                            if multiline {
                                this.on_textarea_blurred(&field_id, window, cx);
                            }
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
    pub(in super::super) fn sync_row_controls(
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
    pub(in super::super) fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(in super::super) fn snapshot_in_flight_fields(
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
    pub(super) fn commit_in_flight_controls(&mut self) {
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
    pub(super) fn rollback_in_flight_controls(&mut self) {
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
    pub(in super::super) fn field_changed(&mut self, id: &str, cx: &mut Context<Self>) {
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
    pub(in super::super) fn field_typed(&mut self, id: &str, cx: &mut Context<Self>) {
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
    pub(in super::super) fn submit_of(&mut self, field: &str, cx: &mut Context<Self>) {
        self.ensure_index();
        if let Some(form) = self.form_for(field).map(str::to_owned) {
            self.event(&form, "submit", Value::Null, cx);
        }
    }
}
