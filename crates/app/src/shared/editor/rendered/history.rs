//! Document-level undo/redo history for [`RenderedEditor`].

use gpui_kit::*;

use super::helpers::boundary;
use super::{RenderedEditor, UndoTypingState};
use crate::shared::rendered_markdown::LiveUnitKind;
use crate::shared::workbench::Hooks;

/// Time window (ms) for coalescing consecutive single-character edits.
const UNDO_COALESCE_MS: u64 = 800;

/// Maximum number of document-level undo snapshots kept per open tab.
const MAX_UNDO: usize = 500;

impl<B: Hooks> RenderedEditor<B> {
    /// Records the current document text and caret position before a discrete
    /// local mutation so Ctrl/Cmd+Z can undo across line boundaries.
    pub(super) fn record_undo(&mut self, caret_doc: usize) {
        self.last_undo_typing = None;
        self.push_undo_snapshot(caret_doc);
    }

    /// Like [`Self::record_undo_typing`], borrowing `self.text[old_range]` so
    /// callers do not allocate a temporary copy of the old slice.
    pub(super) fn record_undo_typing_at(
        &mut self,
        prev_caret_doc: usize,
        next_caret_doc: usize,
        old_range: std::ops::Range<usize>,
        new_slice: &str,
    ) {
        let now = crate::shared::text::now_millis();
        let old_slice = self.text.get(old_range).unwrap_or("");
        let old_chars = old_slice.chars().count();
        let new_chars = new_slice.chars().count();
        let char_delta = new_chars.abs_diff(old_chars);
        let is_insert = new_chars > old_chars;
        let has_newline_change = old_slice.matches('\n').count() != new_slice.matches('\n').count();
        let inserted_whitespace = is_insert
            && char_delta == 1
            && new_slice
                .as_bytes()
                .iter()
                .filter(|b| b.is_ascii_whitespace())
                .count()
                > old_slice
                    .as_bytes()
                    .iter()
                    .filter(|b| b.is_ascii_whitespace())
                    .count();
        let single_char_edit = !has_newline_change && !inserted_whitespace && char_delta == 1;
        let can_coalesce = single_char_edit
            && !self.undo_stack.is_empty()
            && self.last_undo_typing.is_some_and(|prev| {
                prev.was_insert == is_insert
                    && now.saturating_sub(prev.at_ms) <= UNDO_COALESCE_MS
                    && prev_caret_doc.abs_diff(prev.caret_doc) <= 4
            });
        if can_coalesce {
            self.last_undo_typing = Some(UndoTypingState {
                at_ms: now,
                caret_doc: next_caret_doc,
                was_insert: is_insert,
            });
            self.redo_stack.clear();
            return;
        }
        self.push_undo_snapshot(prev_caret_doc);
        if single_char_edit {
            self.last_undo_typing = Some(UndoTypingState {
                at_ms: now,
                caret_doc: next_caret_doc,
                was_insert: is_insert,
            });
        } else {
            self.last_undo_typing = None;
        }
    }

    /// Records an undo snapshot for incremental typing/backspacing, coalescing
    /// consecutive single-character edits in the same direction within
    /// [`UNDO_COALESCE_MS`] so long typing sessions don't exhaust undo history.
    pub(super) fn record_undo_typing(
        &mut self,
        prev_caret_doc: usize,
        next_caret_doc: usize,
        old_slice: &str,
        new_slice: &str,
    ) {
        let now = crate::shared::text::now_millis();
        let old_chars = old_slice.chars().count();
        let new_chars = new_slice.chars().count();
        let char_delta = new_chars.abs_diff(old_chars);
        let is_insert = new_chars > old_chars;
        let has_newline_change = old_slice.matches('\n').count() != new_slice.matches('\n').count();
        let inserted_whitespace = is_insert
            && char_delta == 1
            && new_slice
                .as_bytes()
                .iter()
                .filter(|b| b.is_ascii_whitespace())
                .count()
                > old_slice
                    .as_bytes()
                    .iter()
                    .filter(|b| b.is_ascii_whitespace())
                    .count();
        let single_char_edit = !has_newline_change && !inserted_whitespace && char_delta == 1;
        let can_coalesce = single_char_edit
            && !self.undo_stack.is_empty()
            && self.last_undo_typing.is_some_and(|prev| {
                prev.was_insert == is_insert
                    && now.saturating_sub(prev.at_ms) <= UNDO_COALESCE_MS
                    && prev_caret_doc.abs_diff(prev.caret_doc) <= 4
            });
        if can_coalesce {
            self.last_undo_typing = Some(UndoTypingState {
                at_ms: now,
                caret_doc: next_caret_doc,
                was_insert: is_insert,
            });
            self.redo_stack.clear();
            return;
        }
        self.push_undo_snapshot(prev_caret_doc);
        if single_char_edit {
            self.last_undo_typing = Some(UndoTypingState {
                at_ms: now,
                caret_doc: next_caret_doc,
                was_insert: is_insert,
            });
        } else {
            self.last_undo_typing = None;
        }
    }

    fn push_undo_snapshot(&mut self, caret_doc: usize) {
        let caret = caret_doc.min(self.text.len());
        if self
            .undo_stack
            .last()
            .is_some_and(|(prev, _)| prev == &self.text)
        {
            return;
        }
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push((self.text.clone(), caret));
        self.redo_stack.clear();
    }

    /// Undoes the last local document edit across lines in Rendered mode.
    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        let Some((prev_text, prev_caret)) = self.undo_stack.pop() else {
            return false;
        };
        self.last_undo_typing = None;
        let cur_caret = self
            .active
            .as_ref()
            .map(|r| r.start + self.input.read(cx).cursor().min(r.len()))
            .unwrap_or(0);
        self.redo_stack.push((self.text.clone(), cur_caret));
        self.apply_history_snapshot(prev_text, prev_caret, window, cx);
        true
    }

    /// Redoes the last undone document edit in Rendered mode.
    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        let Some((next_text, next_caret)) = self.redo_stack.pop() else {
            return false;
        };
        self.last_undo_typing = None;
        let cur_caret = self
            .active
            .as_ref()
            .map(|r| r.start + self.input.read(cx).cursor().min(r.len()))
            .unwrap_or(0);
        self.undo_stack.push((self.text.clone(), cur_caret));
        self.apply_history_snapshot(next_text, next_caret, window, cx);
        true
    }

    fn apply_history_snapshot(
        &mut self,
        text: String,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_table = None;
        self.table_menu = None;
        self.doc_selection = None;
        self.set_text_local(text);
        self.push_text_to_editor(None, window, cx);
        let caret = boundary(&self.text, caret);
        if let Some(unit) = self
            .units
            .iter()
            .find(|u| caret >= u.range.start && caret <= u.range.end)
            .cloned()
        {
            if unit.kind == LiveUnitKind::Table {
                self.edit_table_cell_in_range_at(unit.range, 0, 0, false, window, cx);
            } else {
                let local = caret.saturating_sub(unit.range.start);
                self.edit_range_at(unit.range, local, window, cx);
            }
        } else {
            self.active = None;
            cx.notify();
        }
    }
}
