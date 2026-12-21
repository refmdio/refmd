use gpui_kit::*;

use super::{DocumentEditor, EditorEvent, SAVE_DELAY, position};
use crate::shared::backend::{Backend, settle, settle_in};
use crate::shared::text::map_offset;

impl<B: Backend> DocumentEditor<B> {
    pub(super) fn schedule_save(&mut self, cx: &mut Context<Self>) {
        // Leading + trailing throttle with in-flight backpressure:
        // - Idle -> first edit syncs immediately (0ms) and starts an 80ms cooldown.
        // - During cooldown or in-flight `set_text` -> coalesce into `save_dirty`.
        if self.save_in_flight || self.save.is_some() {
            self.save_dirty = true;
            return;
        }
        self.save_now(cx);
        self.start_save_cooldown(cx);
    }

    fn start_save_cooldown(&mut self, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| {
                this.save = None;
                if this.save_dirty && !this.save_in_flight {
                    this.save_dirty = false;
                    this.save_now(cx);
                    this.start_save_cooldown(cx);
                }
            })
            .ok();
        }));
    }

    /// Saves the title and text now if they changed.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.save = None;
        self.save_dirty = false;
        if !self.editable {
            return;
        }
        let text = self.body.read(cx).value().to_string();
        let title = self.title.read(cx).value().trim().to_owned();
        if self.scratch {
            let text_changed = text != self.synced_text;
            let title_changed = title != self.synced_title;
            if text_changed {
                self.synced_text = text;
            }
            if title_changed {
                self.synced_title = title;
            }
            if text_changed || title_changed {
                cx.emit(EditorEvent::Saved { title_changed });
            }
            return;
        }
        if text != self.synced_text {
            if self.save_in_flight {
                self.save_dirty = true;
            } else {
                self.save_in_flight = true;
                let reply = self
                    .backend
                    .set_text(self.workspace, self.resource, text.clone());
                settle(self, cx, reply, move |this, result, cx| {
                    this.save_in_flight = false;
                    match result {
                        Ok(()) => {
                            this.synced_text = text;
                            cx.emit(EditorEvent::Saved {
                                title_changed: false,
                            });
                        }
                        Err(error) => cx.emit(EditorEvent::Failed(error.into())),
                    }
                    if this.save_dirty && this.save.is_none() {
                        this.save_dirty = false;
                        this.save_now(cx);
                        this.start_save_cooldown(cx);
                    }
                });
            }
        }
        if title != self.synced_title {
            self.title_gen = self.title_gen.wrapping_add(1);
            let reply = self
                .backend
                .rename(self.workspace, self.resource, title.clone());
            settle(self, cx, reply, move |this, result, cx| match result {
                Ok(()) => {
                    this.synced_title = title;
                    cx.emit(EditorEvent::Saved {
                        title_changed: true,
                    });
                }
                Err(error) => cx.emit(EditorEvent::Failed(error.into())),
            });
        }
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
        if self.body.read(cx).is_composing() {
            // Replacing the text would end the composition; wait for it.
            self.remote_waiting = true;
            return;
        }
        self.remote_waiting = false;
        if self.save.is_some() || self.save_dirty {
            self.save_now(cx);
        }
        let reply = self.backend.document_text(self.workspace, self.resource);
        settle_in(self, window, cx, reply, |this, result, window, cx| {
            if let Ok(text) = result {
                // If the user typed locally while `document_text` was in flight,
                // do not overwrite those unsaved keystrokes with older backend text.
                let has_unsaved_local = this.caret_after_merge.is_none()
                    && (this.save.is_some()
                        || this.save_dirty
                        || this.save_in_flight
                        || this.body.read(cx).value().as_ref() != this.synced_text.as_str());
                if has_unsaved_local {
                    this.remote_waiting = true;
                    return;
                }
                this.merge_text(text, window, cx);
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
        self.pending =
            !self.scratch && self.backend.document_pending(self.workspace, self.resource);
        if self.body.read(cx).is_composing() {
            self.remote_waiting = true;
            return;
        }
        let current = self.body.read(cx).value().to_string();
        let text_changed = text != current;
        if text_changed {
            let focused = self.body.focus_handle(cx).is_focused(window);
            let cursor = map_offset(&current, &text, self.body.read(cx).cursor());
            let value = text.clone();
            self.body.update(cx, |body, cx| {
                body.set_value(value.clone(), window, cx);
                if focused {
                    body.set_cursor_position(position(&value, cursor), window, cx);
                }
            });
        }
        if let Some(caret) = self.caret_after_merge.take() {
            let mut caret = caret.min(text.len());
            while !text.is_char_boundary(caret) {
                caret -= 1;
            }
            self.body.update(cx, |body, cx| {
                body.set_cursor_position(position(&text, caret), window, cx)
            });
        }
        self.synced_text = text;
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
