//! View answers, incremental DOM updates, document text streaming, and cache
//! pruning for [`PluginView`].

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::super::helpers::*;
use super::super::{
    MAX_ELEMENTS, MAX_VIEW_ACTION_LABEL_CHARS, MAX_VIEW_ACTIONS, MAX_VIEW_TITLE_CHARS, PluginView,
    PluginViewEvent, localized,
};
use crate::shared::plugins::icon::PluginIcon;
use crate::shared::plugins::markup::{self, Node, Update};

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
        #[cfg(feature = "perf-harness")]
        let perf_guard = crate::perf::track::begin_async();
        cx.spawn(async move |this, cx| {
            #[cfg(feature = "perf-harness")]
            let _perf_guard = perf_guard;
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
                    #[cfg(feature = "perf-harness")]
                    if !self.markup.is_empty() {
                        crate::perf::track::record_plugin_rendered(&self.plugin, &self.view);
                    }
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
    pub(in super::super) fn update_with(&mut self, update: &Value, cx: &mut Context<Self>) {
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

    /// Drops cached `<refmd-markdown>`, `FocusHandle`, `ScrollHandle`, `ListState`,
    /// `PluginCanvas`, drop-bounds, and ephemeral control/guard entries whose
    /// identifiers are no longer present in `self.markup` (retaining live
    /// anonymous `<refmd-markdown>` entries via `StructuralIndex`).
    fn prune_ephemeral_caches(&mut self) {
        self.ensure_index();
        let live = &self.structural_index.live_ids;
        let live_md = &self.structural_index.live_markdown_keys;
        let live_audio = &self.structural_index.live_audio_keys;
        let live_details = &self.structural_index.live_details_keys;
        // Always stop and release removed `<refmd-audio>` players immediately.
        self.audio_players
            .borrow_mut()
            .retain(|key, _| live_audio.contains(key));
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
}
