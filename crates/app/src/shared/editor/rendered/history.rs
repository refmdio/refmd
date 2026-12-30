//! Document-level delta undo/redo history for [`RenderedEditor`].
//!
//! Stores minimal byte-range patches (`UndoEntry`) rather than full-document
//! snapshots so large documents (up to 1 MiB) stay within a bounded memory
//! budget, and rebases/invalidates entries against remote collaborator splices
//! so undo/redo never clobbers concurrent remote edits.

use std::ops::Range;

use gpui_kit::*;

use super::helpers::boundary;
use super::{RenderedEditor, UndoTypingState};
use crate::shared::rendered_markdown::LiveUnitKind;
use crate::shared::workbench::Hooks;

/// Time window (ms) for coalescing consecutive single-character edits.
const UNDO_COALESCE_MS: u64 = 800;

/// Maximum number of document-level undo entries kept per open tab.
const MAX_UNDO: usize = 500;

/// Maximum combined payload bytes kept in a tab's undo stack (4 MiB).
const MAX_UNDO_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UndoEntry {
    pub(super) start: usize,
    pub(super) deleted: String,
    pub(super) inserted: String,
    pub(super) caret_before: usize,
    pub(super) caret_after: usize,
}

impl UndoEntry {
    fn byte_len(&self) -> usize {
        self.deleted.len() + self.inserted.len()
    }
}

#[derive(Clone, Copy)]
pub(super) struct PendingUndo {
    caret_before: usize,
    caret_after: Option<usize>,
    coalesce: bool,
    typing_state: Option<UndoTypingState>,
}

fn build_pending_undo_typing(
    text_len: usize,
    has_undo: bool,
    last_undo_typing: Option<UndoTypingState>,
    prev_caret_doc: usize,
    next_caret_doc: usize,
    old_slice: &str,
    new_slice: &str,
) -> PendingUndo {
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
        && has_undo
        && last_undo_typing.is_some_and(|prev| {
            prev.was_insert == is_insert
                && now.saturating_sub(prev.at_ms) <= UNDO_COALESCE_MS
                && prev_caret_doc.abs_diff(prev.caret_doc) <= 4
        });
    let typing_state = if single_char_edit {
        Some(UndoTypingState {
            at_ms: now,
            caret_doc: next_caret_doc,
            was_insert: is_insert,
        })
    } else {
        None
    };
    PendingUndo {
        caret_before: prev_caret_doc.min(text_len),
        caret_after: Some(next_caret_doc),
        coalesce: can_coalesce,
        typing_state,
    }
}

fn shift_offset(offset: usize, delta: isize) -> usize {
    if delta >= 0 {
        offset.saturating_add(delta as usize)
    } else {
        offset.saturating_sub(delta.unsigned_abs())
    }
}

/// Rebases a delta history stack against a remote splice at
/// `remote_start..(remote_start + remote_removed)` replaced by `remote_inserted`
/// bytes. Entries strictly after the remote edit shift by the byte delta;
/// entries whose live span overlaps the remote edit are dropped so undoing
/// never clobbers a collaborator's edit.
fn rebase_stack(
    stack: &mut Vec<UndoEntry>,
    remote_start: usize,
    remote_removed: usize,
    remote_inserted: usize,
    is_redo: bool,
) {
    let remote_end = remote_start.saturating_add(remote_removed);
    let delta = remote_inserted as isize - remote_removed as isize;
    stack.retain_mut(|entry| {
        let live_len = if is_redo {
            entry.deleted.len()
        } else {
            entry.inserted.len()
        };
        let entry_start = entry.start;
        let entry_end = entry.start.saturating_add(live_len);
        if remote_end <= entry_start {
            entry.start = shift_offset(entry.start, delta);
            entry.caret_before = shift_offset(entry.caret_before, delta);
            entry.caret_after = shift_offset(entry.caret_after, delta);
            true
        } else {
            remote_start >= entry_end
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn push_delta_entry(
    undo_stack: &mut Vec<UndoEntry>,
    start: usize,
    deleted: &str,
    inserted: &str,
    caret_before: usize,
    caret_after: usize,
    coalesce: bool,
    max_entries: usize,
    max_bytes: usize,
) {
    if deleted == inserted {
        return;
    }
    if coalesce && let Some(last) = undo_stack.last_mut() {
        // Consecutive typing right at the end of the previous insertion.
        if deleted.is_empty() && !inserted.is_empty() && start == last.start + last.inserted.len() {
            last.inserted.push_str(inserted);
            last.caret_after = caret_after;
            trim_undo_stack(undo_stack, max_entries, max_bytes);
            return;
        }
        // Consecutive backspacing immediately before the previous deletion.
        if inserted.is_empty()
            && !deleted.is_empty()
            && last.inserted.is_empty()
            && start + deleted.len() == last.start
        {
            let mut merged = String::with_capacity(deleted.len() + last.deleted.len());
            merged.push_str(deleted);
            merged.push_str(&last.deleted);
            last.deleted = merged;
            last.start = start;
            last.caret_after = caret_after;
            trim_undo_stack(undo_stack, max_entries, max_bytes);
            return;
        }
    }
    undo_stack.push(UndoEntry {
        start,
        deleted: deleted.to_owned(),
        inserted: inserted.to_owned(),
        caret_before,
        caret_after,
    });
    trim_undo_stack(undo_stack, max_entries, max_bytes);
}

fn trim_undo_stack(undo_stack: &mut Vec<UndoEntry>, max_entries: usize, max_bytes: usize) {
    let mut total_bytes: usize = undo_stack.iter().map(UndoEntry::byte_len).sum();
    while undo_stack.len() > max_entries || (undo_stack.len() > 1 && total_bytes > max_bytes) {
        let removed = undo_stack.remove(0);
        total_bytes = total_bytes.saturating_sub(removed.byte_len());
    }
}

impl<B: Hooks> RenderedEditor<B> {
    /// Marks the current caret position before a discrete local mutation so
    /// Ctrl/Cmd+Z can undo across line boundaries.
    pub(super) fn record_undo(&mut self, caret_doc: usize) {
        self.last_undo_typing = None;
        self.pending_undo = Some(PendingUndo {
            caret_before: caret_doc.min(self.text.len()),
            caret_after: None,
            coalesce: false,
            typing_state: None,
        });
    }

    /// Like [`Self::record_undo_typing`], borrowing `self.text[old_range]` so
    /// callers do not allocate a temporary copy of the old slice.
    pub(super) fn record_undo_typing_at(
        &mut self,
        prev_caret_doc: usize,
        next_caret_doc: usize,
        old_range: Range<usize>,
        new_slice: &str,
    ) {
        let old_slice = self.text.get(old_range).unwrap_or("");
        self.pending_undo = Some(build_pending_undo_typing(
            self.text.len(),
            !self.undo_stack.is_empty(),
            self.last_undo_typing,
            prev_caret_doc,
            next_caret_doc,
            old_slice,
            new_slice,
        ));
    }

    /// Prepares an undo delta for incremental typing/backspacing, coalescing
    /// consecutive single-character edits in the same direction within
    /// [`UNDO_COALESCE_MS`] so long typing sessions don't exhaust undo history.
    pub(super) fn record_undo_typing(
        &mut self,
        prev_caret_doc: usize,
        next_caret_doc: usize,
        old_slice: &str,
        new_slice: &str,
    ) {
        self.pending_undo = Some(build_pending_undo_typing(
            self.text.len(),
            !self.undo_stack.is_empty(),
            self.last_undo_typing,
            prev_caret_doc,
            next_caret_doc,
            old_slice,
            new_slice,
        ));
    }

    /// Commits any pending local undo delta right before `self.text` is mutated.
    pub(super) fn commit_pending_undo(&mut self, start: usize, deleted: &str, inserted: &str) {
        let Some(pending) = self.pending_undo.take() else {
            return;
        };
        if deleted == inserted {
            return;
        }
        let caret_after = pending
            .caret_after
            .unwrap_or_else(|| start.saturating_add(inserted.len()));
        push_delta_entry(
            &mut self.undo_stack,
            start,
            deleted,
            inserted,
            pending.caret_before,
            caret_after,
            pending.coalesce,
            MAX_UNDO,
            MAX_UNDO_BYTES,
        );
        self.redo_stack.clear();
        self.last_undo_typing = pending.typing_state;
    }

    /// Rebases local undo/redo entries against a remote collaborator splice so
    /// undo/redo shifts cleanly around non-overlapping remote edits and never
    /// overwrites overlapping remote edits.
    pub(super) fn rebase_history_for_remote_splice(
        &mut self,
        remote_start: usize,
        remote_removed: usize,
        remote_inserted: usize,
    ) {
        self.last_undo_typing = None;
        rebase_stack(
            &mut self.undo_stack,
            remote_start,
            remote_removed,
            remote_inserted,
            false,
        );
        rebase_stack(
            &mut self.redo_stack,
            remote_start,
            remote_removed,
            remote_inserted,
            true,
        );
    }

    /// Undoes the last local document edit across lines in Rendered mode.
    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        self.pending_undo = None;
        self.last_undo_typing = None;
        while let Some(entry) = self.undo_stack.pop() {
            let end = entry.start.saturating_add(entry.inserted.len());
            if self.text.get(entry.start..end) != Some(entry.inserted.as_str()) {
                continue;
            }
            let range = entry.start..end;
            let replacement = entry.deleted.clone();
            let caret = entry.caret_before;
            self.redo_stack.push(entry);
            self.apply_history_splice(range, &replacement, caret, window, cx);
            return true;
        }
        false
    }

    /// Redoes the last undone document edit in Rendered mode.
    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        self.pending_undo = None;
        self.last_undo_typing = None;
        while let Some(entry) = self.redo_stack.pop() {
            let end = entry.start.saturating_add(entry.deleted.len());
            if self.text.get(entry.start..end) != Some(entry.deleted.as_str()) {
                continue;
            }
            let range = entry.start..end;
            let replacement = entry.inserted.clone();
            let caret = entry.caret_after;
            self.undo_stack.push(entry);
            self.apply_history_splice(range, &replacement, caret, window, cx);
            return true;
        }
        false
    }

    fn apply_history_splice(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_table = None;
        self.table_menu = None;
        self.doc_selection = None;
        self.pending_undo = None;
        if !self.folded_starts.is_empty() || !self.callout_collapsed.is_empty() {
            self.shift_fold_offsets(range.clone(), replacement);
        }
        self.text.replace_range(range.clone(), replacement);
        self.resplit_units_in_place();
        self.push_text_to_editor(Some((range, replacement)), window, cx);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn coalesces_typing_and_enforces_byte_budget() {
        let mut stack = Vec::new();
        push_delta_entry(&mut stack, 0, "", "a", 0, 1, false, 500, 16);
        push_delta_entry(&mut stack, 1, "", "b", 1, 2, true, 500, 16);
        push_delta_entry(&mut stack, 2, "", "c", 2, 3, true, 500, 16);
        assert_eq!(stack.len(), 1);
        assert_eq!(stack[0].inserted, "abc");
        assert_eq!(stack[0].caret_before, 0);
        assert_eq!(stack[0].caret_after, 3);

        // Exceeding byte budget evicts oldest entries.
        push_delta_entry(&mut stack, 3, "", "0123456789", 3, 13, false, 500, 16);
        push_delta_entry(&mut stack, 13, "", "abcdefghij", 13, 23, false, 500, 16);
        let total: usize = stack.iter().map(UndoEntry::byte_len).sum();
        assert!(total <= 16);
        assert_eq!(stack.last().unwrap().inserted, "abcdefghij");
    }

    #[::core::prelude::v1::test]
    fn rebase_shifts_non_overlapping_entries_and_drops_conflicting_ones() {
        let mut undo = vec![
            UndoEntry {
                start: 0,
                deleted: String::new(),
                inserted: "hello".into(),
                caret_before: 0,
                caret_after: 5,
            },
            UndoEntry {
                start: 10,
                deleted: "old".into(),
                inserted: "new".into(),
                caret_before: 10,
                caret_after: 13,
            },
            UndoEntry {
                start: 20,
                deleted: String::new(),
                inserted: "tail".into(),
                caret_before: 20,
                caret_after: 24,
            },
        ];

        // Remote edit at 11..12 ("e" -> "EEEEE", delta = +4) overlaps entry 1 (10..13),
        // is after entry 0 (0..5), and is before entry 2 (20..24).
        rebase_stack(&mut undo, 11, 1, 5, false);
        assert_eq!(undo.len(), 2);
        assert_eq!(undo[0].start, 0);
        assert_eq!(undo[1].start, 24);
        assert_eq!(undo[1].caret_before, 24);
        assert_eq!(undo[1].caret_after, 28);
    }
}
