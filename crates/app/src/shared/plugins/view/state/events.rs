//! Event queueing, serialized session pumping (`view.event`, `view.open`,
//! `view.theme`), visibility/drag destinations, and countdown timers for [`PluginView`].

use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::super::helpers::*;
use super::super::{PluginView, PluginViewEvent, QueuedEvent};
use crate::shared::plugins::PluginReply;

impl PluginView {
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

    pub(super) fn enqueue_event(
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
    pub(in super::super) fn pump_session(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        self.sending = true;
        let host = self.host.clone();
        #[cfg(feature = "perf-harness")]
        let perf_guard = crate::perf::track::begin_async();
        cx.spawn(async move |this, cx| {
            #[cfg(feature = "perf-harness")]
            let _perf_guard = perf_guard;
            loop {
                enum NextOp {
                    Event(u64, PluginReply),
                    Open(u64, PluginReply),
                    Theme(u64, u64, PluginReply),
                    Presence(u64, PluginReply),
                }
                let next = this
                    .update(cx, |this, cx| {
                        let session_gen = this.session_generation;
                        if let Some(queued) = this.queue.pop_front() {
                            this.in_flight_timer =
                                (queued.kind == "timer").then(|| queued.target.clone());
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
                        if this.pending_presence_notify {
                            this.pending_presence_notify = false;
                            let now = now_millis();
                            this.peer_presence
                                .retain(|_, (_, _, ts)| now - *ts < VIEW_PRESENCE_TTL_MS);
                            let peers: Vec<Value> = this
                                .peer_presence
                                .iter()
                                .map(|(peer_id, (name, state, _))| {
                                    json!({
                                        "peer": peer_id,
                                        "name": name,
                                        "state": state,
                                    })
                                })
                                .collect();
                            let mut params = json!({
                                "instance": this.instance,
                                "view": this.view,
                                "peers": peers,
                            });
                            this.give(&mut params);
                            let reply = this.host.request(
                                &this.plugin,
                                "view.presence",
                                params,
                                this.context(),
                                cx,
                            );
                            return Some(NextOp::Presence(session_gen, reply));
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
                                this.in_flight_timer = None;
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
                    NextOp::Presence(session_gen, reply) => {
                        let result = reply.await;
                        let wrote = host.take_wrote();
                        let ok = this
                            .update(cx, |this, cx| {
                                if wrote {
                                    cx.emit(PluginViewEvent::Wrote);
                                }
                                if this.session_generation == session_gen
                                    && let Ok(answer) = result
                                    && answer.is_object()
                                    && (answer.get("template").is_some()
                                        || answer.get("updates").is_some())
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
    pub(in super::super) fn became_visible(&mut self, target: &str, cx: &mut Context<Self>) {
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
    pub(in super::super) fn destinations(
        &self,
        kind: &str,
        dragged: &str,
    ) -> Vec<(String, usize, String)> {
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
    pub(in super::super) fn tick(&mut self, cx: &mut Context<Self>) {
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

    /// Starts, replaces, or cancels (`spec == None`) a view-scoped timer
    /// created by `view.timer`. Periodic timers skip firing while a previous
    /// `"timer"` event with the same `id` is still queued or in flight.
    pub fn set_user_timer(
        &mut self,
        id: String,
        spec: Option<(u64, bool)>,
        cx: &mut Context<Self>,
    ) {
        self.user_timers.remove(&id);
        self.queue
            .retain(|ev| !(ev.kind == "timer" && ev.target == id));
        let Some((delay_ms, repeat)) = spec else {
            return;
        };
        let duration = Duration::from_millis(delay_ms);
        let timer_id = id.clone();
        let instance = self.instance.clone();
        let calls = self.host.client_calls();
        let task = cx.spawn(async move |this, cx| {
            if !repeat {
                cx.background_executor().timer(duration).await;
                if let Some(calls) = &calls {
                    calls.clear_view_timer(&instance, &timer_id);
                }
                let _ = this.update(cx, |this, cx| {
                    this.user_timers.remove(&timer_id);
                    this.event(&timer_id, "timer", Value::from(now_millis()), cx);
                });
                return;
            }
            loop {
                cx.background_executor().timer(duration).await;
                let alive = this
                    .update(cx, |this, cx| {
                        if !this.user_timers.contains_key(&timer_id) {
                            return false;
                        }
                        let busy_with_same = this.in_flight_timer.as_deref()
                            == Some(timer_id.as_str())
                            || this
                                .queue
                                .iter()
                                .any(|ev| ev.kind == "timer" && ev.target == timer_id);
                        if !busy_with_same {
                            this.event(&timer_id, "timer", Value::from(now_millis()), cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        });
        self.user_timers.insert(id, task);
    }

    /// Throttles outbound `view.presence` broadcasts to at most 10 Hz (100 ms)
    /// per view instance while delivering `None` departure frames immediately.
    pub fn schedule_outbound_presence(
        &mut self,
        state: Option<String>,
        send_fn: std::rc::Rc<dyn Fn(Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(state_json) = state else {
            self.presence_throttle_task = None;
            self.pending_outbound_presence = None;
            *self.presence_depart.borrow_mut() = None;
            self.last_presence_sent_ms = Some(now_millis());
            send_fn(None);
            return;
        };
        *self.presence_depart.borrow_mut() = Some({
            let send_fn = send_fn.clone();
            Box::new(move || send_fn(None))
        });
        let now = now_millis();
        let elapsed = self
            .last_presence_sent_ms
            .map(|last| now - last)
            .unwrap_or(VIEW_PRESENCE_THROTTLE_MS);
        if elapsed >= VIEW_PRESENCE_THROTTLE_MS {
            self.last_presence_sent_ms = Some(now);
            self.pending_outbound_presence = None;
            self.presence_throttle_task = None;
            send_fn(Some(state_json));
            return;
        }
        self.pending_outbound_presence = Some(Some(state_json));
        if self.presence_throttle_task.is_none() {
            let wait_ms = (VIEW_PRESENCE_THROTTLE_MS - elapsed).max(1) as u64;
            self.presence_throttle_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(wait_ms))
                    .await;
                let _ = this.update(cx, |this, _| {
                    this.presence_throttle_task = None;
                    if let Some(pending) = this.pending_outbound_presence.take() {
                        this.last_presence_sent_ms = Some(now_millis());
                        send_fn(pending);
                    }
                });
            }));
        }
    }

    /// Updates this view's active peer presence table and schedules a coalesced
    /// `"view.presence"` delivery to the plugin, expiring silent peers after 30 s.
    pub fn receive_peer_presence(
        &mut self,
        peer_id: String,
        peer_name: Option<String>,
        state_json: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let now = now_millis();
        let before_len = self.peer_presence.len();
        self.peer_presence
            .retain(|_, (_, _, ts)| now - *ts < VIEW_PRESENCE_TTL_MS);
        let expired_any = self.peer_presence.len() != before_len;

        let parsed = state_json
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(|v| !v.is_null());
        let changed = match parsed {
            Some(val) => {
                self.peer_presence.insert(peer_id, (peer_name, val, now));
                true
            }
            None => self.peer_presence.remove(&peer_id).is_some() || expired_any,
        };
        if self.peer_presence.is_empty() {
            self.presence_ttl_task = None;
        } else if self.presence_ttl_task.is_none() {
            self.presence_ttl_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    let keep_going = this
                        .update(cx, |this, cx| {
                            let now = now_millis();
                            let before = this.peer_presence.len();
                            this.peer_presence
                                .retain(|_, (_, _, ts)| now - *ts < VIEW_PRESENCE_TTL_MS);
                            if this.peer_presence.len() != before {
                                this.pending_presence_notify = true;
                                this.pump_session(cx);
                            }
                            if this.peer_presence.is_empty() {
                                this.presence_ttl_task = None;
                                false
                            } else {
                                true
                            }
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                }
            }));
        }
        if changed {
            self.pending_presence_notify = true;
            self.pump_session(cx);
        }
    }
}

const VIEW_PRESENCE_THROTTLE_MS: i64 = 100;
const VIEW_PRESENCE_TTL_MS: i64 = 30_000;
