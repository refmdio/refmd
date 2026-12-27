use futures::FutureExt as _;
use gpui_kit::*;

use super::{DocumentEditor, EditorEvent, SAVE_DELAY, position};
use crate::shared::backend::{Backend, Reply, settle, settle_in};
use crate::shared::text::{map_offset, splice};

fn char_boundary_at_or_before(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn rebase_text(base: &str, local: &str, remote: &str) -> String {
    let Some((start, removed, inserted)) = splice(base, local) else {
        return remote.to_owned();
    };
    let from = char_boundary_at_or_before(remote, map_offset(base, remote, start));
    let to =
        char_boundary_at_or_before(remote, map_offset(base, remote, start + removed)).max(from);
    format!("{}{inserted}{}", &remote[..from], &remote[to..])
}

/// Settles a backend `set_text` reply while retaining a `BackgroundExecutor`
/// handle across `reply.await`. Because `App` drops `foreground_executor` and
/// `background_executor` before `entities` (`Backend` / `SetTextWorker`),
/// retaining `BackgroundExecutor` (`Arc<dyn Scheduler>`) until `reply.await`
/// completes guarantees `PlatformScheduler` outlives `SetTextWorker::drop`'s
/// `handle.join()`, so the `"refmd-set-text"` thread can never drop a `!Send`
/// `Checked<F>` task on a foreign thread during shutdown.
fn settle_set_text<V: 'static>(
    view: &mut V,
    cx: &mut Context<V>,
    mut reply: Reply<()>,
    apply: impl FnOnce(&mut V, Result<(), String>, &mut Context<V>) + 'static,
) {
    match (&mut reply).now_or_never() {
        Some(result) => apply(view, result, cx),
        None => {
            let scheduler_keepalive = cx.background_executor().clone();
            #[cfg(feature = "perf-harness")]
            let guard = crate::perf::track::begin_async();
            cx.spawn(async move |this, cx| {
                #[cfg(feature = "perf-harness")]
                let _guard = guard;
                let result = reply.await;
                drop(scheduler_keepalive);
                this.update(cx, |view, cx| apply(view, result, cx)).ok();
            })
            .detach();
        }
    }
}

impl<B: Backend> DocumentEditor<B> {
    fn has_unsynced_changes(&self, cx: &App) -> bool {
        let title = self.title.read(cx).value();
        if title.trim() != self.synced_title {
            return true;
        }
        if self.scratch {
            return !self.body_matches(&self.synced_text, cx);
        }
        let already_synced =
            self.in_flight_text.is_none() && self.body_matches(&self.synced_text, cx);
        let already_in_flight = self
            .in_flight_text
            .as_deref()
            .is_some_and(|pending| self.body_matches(pending, cx));
        !already_synced && !already_in_flight
    }

    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        // Leading + trailing throttle with in-flight backpressure:
        // - Ignore duplicate notifications when `body` and `title` already
        //   match `synced_text` or `in_flight_text`.
        // - Idle -> first edit syncs immediately (0ms) and starts an 80ms cooldown.
        // - During cooldown, in-flight `set_text`, or while a remote merge is
        //   waiting -> coalesce into `save_dirty` so unmerged local text never
        //   overwrites waiting remote edits before `refresh_body` rebases them.
        if !self.editable || !self.has_unsynced_changes(cx) {
            return;
        }
        if self.save_in_flight_count > 0 || self.save.is_some() || self.remote_waiting {
            self.save_dirty = true;
            return;
        }
        if self.save_now_inner(cx) {
            self.start_save_cooldown(cx);
        }
    }

    fn start_save_cooldown(&mut self, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| {
                this.save = None;
                if this.remote_waiting && this.save_in_flight_count == 0 {
                    this.drain_remote_waiting(cx);
                } else if this.save_dirty && this.save_in_flight_count == 0 {
                    this.save_dirty = false;
                    if this.save_now_inner(cx) {
                        this.start_save_cooldown(cx);
                    }
                }
            })
            .ok();
        }));
    }

    pub(super) fn drain_remote_waiting(&mut self, cx: &mut Context<Self>) {
        if self.scratch
            || !self.remote_waiting
            || self.remote_drain_scheduled
            || self.save_in_flight_count > 0
            || self.body.read(cx).is_composing()
        {
            return;
        }
        self.remote_drain_scheduled = true;
        let window_handle = self.window_handle;
        #[cfg(feature = "perf-harness")]
        let perf_guard = crate::perf::track::begin_async();
        cx.spawn(async move |this, cx| {
            #[cfg(feature = "perf-harness")]
            let _perf_guard = perf_guard;
            let updated = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.remote_drain_scheduled = false;
                    if this.remote_waiting
                        && this.save_in_flight_count == 0
                        && !this.body.read(cx).is_composing()
                    {
                        this.refresh(window, cx);
                    }
                });
            });
            if updated.is_err() {
                let _ = this.update(cx, |this, _| {
                    this.remote_drain_scheduled = false;
                });
            }
        })
        .detach();
    }

    /// Saves the title and text now if they changed.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save_now_inner(cx);
    }

    fn save_now_inner(&mut self, cx: &mut Context<Self>) -> bool {
        self.save = None;
        self.save_dirty = false;
        if !self.editable {
            return false;
        }
        let title = self.title.read(cx).value().trim().to_owned();
        if self.scratch {
            let text_changed = !self.body_matches(&self.synced_text, cx);
            let title_changed = title != self.synced_title;
            if text_changed {
                self.synced_text = self.body.read(cx).value().to_string();
            }
            if title_changed {
                self.synced_title = title;
            }
            if text_changed || title_changed {
                cx.emit(EditorEvent::Saved { title_changed });
            }
            return text_changed || title_changed;
        }
        let mut dispatched = false;
        let already_synced =
            self.in_flight_text.is_none() && self.body_matches(&self.synced_text, cx);
        let already_in_flight = self
            .in_flight_text
            .as_deref()
            .is_some_and(|pending| self.body_matches(pending, cx));
        if !already_synced && !already_in_flight {
            dispatched = true;
            let text = self.body.read(cx).value().to_string();
            self.save_seq = self.save_seq.wrapping_add(1);
            let seq = self.save_seq;
            self.save_in_flight_count += 1;
            self.in_flight_text = Some(text.clone());
            let reply = self
                .backend
                .set_text(self.workspace, self.resource, text.clone());
            settle_set_text(self, cx, reply, move |this, result, cx| {
                this.save_in_flight_count = this.save_in_flight_count.saturating_sub(1);
                if this.save_in_flight_count == 0 {
                    this.in_flight_text = None;
                }
                match result {
                    Ok(()) => {
                        if seq >= this.applied_save_seq {
                            this.applied_save_seq = seq;
                            this.synced_text = text;
                        }
                        cx.emit(EditorEvent::Saved {
                            title_changed: false,
                        });
                    }
                    Err(error) => cx.emit(EditorEvent::Failed(error.into())),
                }
                if this.remote_waiting && this.save_in_flight_count == 0 {
                    this.drain_remote_waiting(cx);
                } else if this.save_dirty && this.save.is_none() && this.save_in_flight_count == 0 {
                    this.save_dirty = false;
                    if this.save_now_inner(cx) {
                        this.start_save_cooldown(cx);
                    }
                }
            });
        }
        if title != self.synced_title {
            dispatched = true;
            self.title_gen = self.title_gen.wrapping_add(1);
            let title_gen = self.title_gen;
            let reply = self
                .backend
                .rename(self.workspace, self.resource, title.clone());
            settle(self, cx, reply, move |this, result, cx| match result {
                Ok(()) => {
                    if this.title_gen == title_gen {
                        this.synced_title = title;
                    }
                    cx.emit(EditorEvent::Saved {
                        title_changed: true,
                    });
                }
                Err(error) => cx.emit(EditorEvent::Failed(error.into())),
            });
        }
        dispatched
    }

    /// Applies body text just saved in another pane of the same document
    /// directly in memory, avoiding redundant backend queries on every save.
    pub fn sync_saved_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.merge_text(text, window, cx);
    }

    /// Merges the document's current body text only (without re-querying the
    /// workspace document list for title changes), used on high-frequency live
    /// remote edits so the receiving worker isn't flooded with list queries.
    pub fn refresh_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scratch {
            return;
        }
        if self.body.read(cx).is_composing() || self.save_in_flight_count > 0 {
            // Wait until IME composition or in-flight async `set_text` settles
            // so `synced_text` accurately reflects committed writes.
            self.remote_waiting = true;
            return;
        }
        self.remote_waiting = false;
        let reply = self.backend.document_text(self.workspace, self.resource);
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if let Ok(remote_text) = result {
                if this.body.read(cx).is_composing() || this.save_in_flight_count > 0 {
                    this.remote_waiting = true;
                    return;
                }
                let has_unsaved_local =
                    this.caret_after_merge.is_none() && !this.body_matches(&this.synced_text, cx);
                if has_unsaved_local {
                    // Rebase unsaved local keystrokes onto `remote_text` before
                    // saving so remote collaborator edits are never overwritten.
                    let local_text = this.body.read(cx).value().to_string();
                    if remote_text != this.synced_text {
                        let rebased = rebase_text(&this.synced_text, &local_text, &remote_text);
                        this.merge_text_with_synced_base(rebased, remote_text, window, cx);
                    }
                    if this.save_now_inner(cx) {
                        this.start_save_cooldown(cx);
                    }
                    return;
                }
                this.save = None;
                this.save_dirty = false;
                this.merge_text(remote_text, window, cx);
            }
        });
    }

    /// Merges the document's current state, after changes from others,
    /// keeping the caret where it was in the text around it.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_body(window, cx);
        if !self.remote_waiting {
            self.sync_title(window, cx);
        }
    }

    /// Shows the document's current title, unless the user is editing it.
    pub(super) fn sync_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scratch {
            return;
        }
        let title_version = self.title_gen;
        let reply = self.backend.documents(self.workspace);
        settle_in(self, window, cx, reply, move |this, result, window, cx| {
            if this.title_gen != title_version {
                return;
            }
            let title = result.ok().and_then(|documents| {
                documents
                    .into_iter()
                    .find(|document| document.resource == this.resource)
                    .map(|document| document.title)
            });
            if let Some(title) = title
                && title != this.synced_title
                && !this.title.focus_handle(cx).is_focused(window)
            {
                this.title
                    .update(cx, |input, cx| input.set_value(title.clone(), window, cx));
                this.synced_title = title;
                cx.notify();
            }
        });
    }

    /// Shows the document as it is now, with the caret at `offset` of its
    /// text, as after text a plugin inserted at the caret.
    pub fn place_caret_after_refresh(
        &mut self,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.caret_after_merge = Some(offset);
        self.refresh(window, cx);
    }

    fn merge_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let synced = text.clone();
        self.merge_text_with_synced_base(text, synced, window, cx);
    }

    fn merge_text_with_synced_base(
        &mut self,
        text: String,
        synced_base: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending =
            !self.scratch && self.backend.document_pending(self.workspace, self.resource);
        if self.body.read(cx).is_composing() {
            self.remote_waiting = true;
            return;
        }
        let current = self.body.read(cx).value().to_string();
        let text_changed = text != current;
        self.synced_text = synced_base;
        if text_changed {
            let focused = self.body.focus_handle(cx).is_focused(window);
            let cursor = map_offset(&current, &text, self.body.read(cx).cursor());
            let value = text.clone();
            self.last_body_len = value.len();
            self.body.update(cx, |body, cx| {
                body.set_value(value.clone(), window, cx);
                if focused {
                    body.set_cursor_position(position(&value, cursor), window, cx);
                }
            });
        }
        if let Some(caret) = self.caret_after_merge.take() {
            let caret = char_boundary_at_or_before(&text, caret);
            self.body.update(cx, |body, cx| {
                body.set_cursor_position(position(&text, caret), window, cx)
            });
        }
        let in_nvim_insert = self.nvim.runtime.is_some()
            && self.nvim.ready
            && matches!(self.nvim.state.mode, crate::shared::nvim::NvimMode::Insert);
        // Never let unfocused panes push to the shared NvimRuntime, and never
        // push the user's own auto-save echo mid-Insert (`flush_insert_to_nvim`
        // owns syncing Insert-mode edits so `nvim.insert_base` stays accurate).
        if self.nvim.was_focused {
            if !in_nvim_insert {
                self.sync_nvim_buffer(cx);
            } else if text_changed {
                let new_cursor = self.body.read(cx).cursor();
                let new_val = self.body.read(cx).value().to_string();
                self.sync_nvim_buffer(cx);
                self.nvim.insert_base = Some((new_val, new_cursor));
            }
        }
        if text_changed && !self.remote_carets.is_empty() {
            self.refresh_presence_marks(cx);
        }
        self.update_nvim_marks(cx);
        cx.notify();
    }
}
