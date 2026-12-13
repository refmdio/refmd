//! State updates, field synchronization, event dispatch, and timers for [`PluginView`].

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::helpers::*;
use super::{Field, FieldState, MAX_ELEMENTS, PluginView, PluginViewEvent, localized};
use crate::shared::plugins::markup::{self, Element, Node, Update};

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
                    self.data = data;
                    self.data_revision = self.data_revision.wrapping_add(1);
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
            for update in updates.clone() {
                self.update_with(&update, cx);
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
                    .map(|(name, value)| (name.clone(), value.as_str().map(str::to_owned)))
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
        if let Some(update) = update
            && !markup::apply(&mut self.markup, update)
        {
            self.note([format!(
                "left out an update whose target {target:?} is missing"
            )]);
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
            "append" => items.extend(added),
            "prepend" => {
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
    }

    /// Makes the state of new fields, and shows values the plugin changed in
    /// fields the user is not editing, or has not changed since their value
    /// was sent; drops the fields that are gone.
    pub(super) fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut found = Vec::new();
        collect_fields(&self.markup, &mut found);
        let ids: HashSet<String> = found.iter().map(|(id, ..)| id.clone()).collect();
        self.fields.retain(|id, _| ids.contains(id));
        for (id, value, placeholder, secret, multiline) in found {
            match self.fields.get_mut(&id) {
                // A field takes the plugin's value unless the user has
                // changed it since it was last sent (section 5.4).
                Some(field) => {
                    let current = field.state.value(cx);
                    if current == field.sent && current != value {
                        field.state.set_value(value.clone(), window, cx);
                        field.sent = value.clone();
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
                                    this.field_changed(&field_id, cx);
                                }
                                InputEvent::PressEnter { shift, .. } => {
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
                            sent: value.clone(),
                            given: value,
                            _subscriptions: vec![subscription],
                        },
                    );
                }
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

    /// The values of fields that changed since they were sent, marked as
    /// sent.
    pub(super) fn changed_fields(&mut self, cx: &App) -> serde_json::Map<String, Value> {
        let mut changed = serde_json::Map::new();
        for (id, field) in &mut self.fields {
            let value = field.state.value(cx);
            if value != field.sent {
                field.sent = value.clone();
                changed.insert(id.clone(), value.into());
            }
        }
        changed
    }

    /// A field's value changed and the field was left: `change`.
    pub(super) fn field_changed(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get(id) else {
            return;
        };
        let value = field.state.value(cx);
        if value != field.sent {
            self.event(id, "change", value.into(), cx);
        }
    }

    /// A field's text changed as it was typed: `input`, for fields that ask.
    pub(super) fn field_typed(&mut self, id: &str, cx: &mut Context<Self>) {
        let asks = markup::element_by_id(&self.markup, id)
            .is_some_and(|element| element.words("data-events").any(|word| word == "input"));
        if asks && let Some(field) = self.fields.get(id) {
            let value = field.state.value(cx);
            // At most one waiting: the latest text replaces it.
            self.queue
                .retain(|event| !(event["target"] == id && event["type"] == "input"));
            self.event(id, "input", value.into(), cx);
        }
    }

    /// Enter in a single-line field of a form: `submit` of the form.
    pub(super) fn submit_of(&mut self, field: &str, cx: &mut Context<Self>) {
        if let Some(form) = form_of(&self.markup, field) {
            self.event(&form, "submit", Value::Null, cx);
        }
    }

    /// Sends an event (section 5.4), with the fields changed since they
    /// were sent, after those already waiting.
    pub fn event(&mut self, target: &str, kind: &str, value: Value, cx: &mut Context<Self>) {
        let fields = self.changed_fields(cx);
        self.queue.push_back(json!({
            "target": target, "type": kind, "value": value, "fields": fields,
            "modifiers": [],
        }));
        self.busy = true;
        self.error = None;
        cx.notify();
        self.send(cx);
    }

    /// A button or another element was activated: `click`.
    pub fn press(&mut self, target: &str, cx: &mut Context<Self>) {
        self.event(target, "click", Value::Null, cx);
    }

    pub(super) fn send(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        self.sending = true;
        let host = self.host.clone();
        let (plugin, view, instance, document, workspace) = (
            self.plugin.clone(),
            self.view.clone(),
            self.instance.clone(),
            self.document.clone(),
            self.workspace.clone(),
        );
        cx.spawn(async move |this, cx| {
            while let Some(event) = this
                .update(cx, |this, _| this.queue.pop_front())
                .ok()
                .flatten()
            {
                let mut params = json!({ "instance": instance, "view": view, "event": event });
                if let Some(document) = &document {
                    params["document"] = document.clone().into();
                }
                if let Some(workspace) = &workspace {
                    params["workspace"] = workspace.clone().into();
                }
                let context: Vec<String> =
                    document.iter().chain(workspace.iter()).cloned().collect();
                let reply =
                    cx.update(|cx| host.request(&plugin, "view.event", params, context, cx));
                let result = reply.await;
                let wrote = host.take_wrote();
                let stop = this
                    .update(cx, |this, cx| {
                        if wrote {
                            cx.emit(PluginViewEvent::Wrote);
                        }
                        cx.emit(PluginViewEvent::Answered);
                        match result {
                            Ok(answer) => {
                                this.answer(answer, cx);
                                false
                            }
                            Err(error) => {
                                this.error = Some(error.message.into());
                                this.queue.clear();
                                true
                            }
                        }
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
            this.update(cx, |this, cx| {
                this.sending = false;
                this.busy = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// `visible`, once for each element until the view changes.
    pub(super) fn became_visible(&mut self, target: &str, cx: &mut Context<Self>) {
        let key = format!("visible:{target}");
        if self.open.insert(key, true).is_none() {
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
    /// sends `end` when a countdown reaches zero.
    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        let mut timers = Vec::new();
        collect_timers(&self.markup, &mut timers);
        if timers.is_empty() {
            self.ticking = None;
            return;
        }
        let now = now_millis();
        for (id, until) in timers {
            if let (Some(id), Some(until)) = (id, until)
                && until <= now
                && self
                    .open
                    .insert(format!("ended:{id}:{until}"), true)
                    .is_none()
            {
                self.event(&id, "end", Value::Null, cx);
            }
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
