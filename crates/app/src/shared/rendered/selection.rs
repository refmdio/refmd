//! Document-wide selection and remote caret handling for [`RenderedEditor`].

use std::ops::Range;

use gpui_kit::*;

use super::RenderedEditor;
use super::helpers::*;
use crate::shared::presence::{self, Caret};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    /// Shows the carets of others.
    pub fn set_carets(&mut self, carets: Vec<Caret>, cx: &mut Context<Self>) {
        if carets != self.carets {
            self.carets = carets;
            self.decorate(cx);
            cx.notify();
        }
    }

    /// This device's selection as character offsets of the document, while a
    /// block is edited or a cross-line selection is active.
    pub fn selection(&self, cx: &App) -> Option<(usize, usize)> {
        if let Some((anchor, head)) = self.doc_selection {
            let a = anchor.min(self.text.len());
            let h = head.min(self.text.len());
            return Some((
                presence::char_offset(&self.text, a),
                presence::char_offset(&self.text, h),
            ));
        }
        let active = self.active.as_ref()?;
        let input = self.input.read(cx);
        let value = input.value();
        let range = input.selected_range();
        let cursor = input.cursor();
        let anchor = if cursor == range.start {
            range.end
        } else {
            range.start
        };
        let start = presence::char_offset(&self.text, active.start);
        Some((
            start + presence::char_offset(&value, anchor),
            start + presence::char_offset(&value, cursor),
        ))
    }

    pub fn has_doc_selection(&self) -> bool {
        self.doc_selection.is_some()
    }

    pub fn doc_selection_range(&self) -> Option<Range<usize>> {
        let (a, h) = self.doc_selection?;
        let start = a.min(h);
        let end = a.max(h);
        if end <= self.text.len()
            && self.text.is_char_boundary(start)
            && self.text.is_char_boundary(end)
        {
            Some(start..end)
        } else {
            None
        }
    }

    /// Selects the entire document (Ctrl/Cmd+A) in Rendered mode.
    pub fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.text.is_empty() {
            return false;
        }
        self.doc_selection = Some((0, self.text.len()));
        self.active = None;
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// Extends selection across lines with Shift+Up or Shift+Down.
    pub fn extend_selection_vertical(
        &mut self,
        up: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (anchor, head) = if let Some((a, h)) = self.doc_selection {
            (a, h)
        } else {
            let Some(active) = self.active.clone() else {
                return false;
            };
            let (value, range, cursor, composing) = {
                let input = self.input.read(cx);
                (
                    input.value().to_string(),
                    input.selected_range(),
                    input.cursor(),
                    input.is_composing(),
                )
            };
            if composing {
                return false;
            }
            let cursor = cursor.min(value.len());
            let at_edge = if up {
                !value[..cursor].contains('\n')
            } else {
                !value[cursor..].contains('\n')
            };
            if !at_edge {
                return false;
            }
            let local_anchor = if cursor == range.start {
                range.end
            } else {
                range.start
            };
            let col_chars = if up {
                value[..cursor].chars().count()
            } else {
                let line_start = value[..cursor].rfind('\n').map_or(0, |i| i + 1);
                value[line_start..cursor].chars().count()
            };
            self.preferred_col = Some(col_chars);
            (active.start + local_anchor, active.start + cursor)
        };

        let head = head.min(self.text.len());
        let line_start = self.text[..head].rfind('\n').map_or(0, |i| i + 1);
        let col_chars = self
            .preferred_col
            .unwrap_or_else(|| self.text[line_start..head].chars().count());
        let new_head = if up {
            if line_start == 0 {
                0
            } else {
                let prev_end = line_start - 1;
                let prev_start = self.text[..prev_end].rfind('\n').map_or(0, |i| i + 1);
                prev_start + char_col_to_byte(&self.text[prev_start..prev_end], col_chars)
            }
        } else {
            let line_end = self.text[head..]
                .find('\n')
                .map_or(self.text.len(), |i| head + i);
            if line_end >= self.text.len() {
                self.text.len()
            } else {
                let next_start = line_end + 1;
                let next_end = self.text[next_start..]
                    .find('\n')
                    .map_or(self.text.len(), |i| next_start + i);
                next_start + char_col_to_byte(&self.text[next_start..next_end], col_chars)
            }
        };

        self.preferred_col = Some(col_chars);
        self.doc_selection = Some((anchor, new_head));
        self.active = None;
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// Extends selection across line boundaries with Shift+Left or Shift+Right.
    pub fn extend_selection_horizontal(
        &mut self,
        left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (anchor, head) = if let Some((a, h)) = self.doc_selection {
            (a, h)
        } else {
            let Some(active) = self.active.clone() else {
                return false;
            };
            let (len, range, cursor, composing) = {
                let input = self.input.read(cx);
                (
                    input.value().len(),
                    input.selected_range(),
                    input.cursor(),
                    input.is_composing(),
                )
            };
            if composing {
                return false;
            }
            if (left && cursor != 0) || (!left && cursor != len) {
                return false;
            }
            let local_anchor = if cursor == range.start {
                range.end
            } else {
                range.start
            };
            (active.start + local_anchor, active.start + cursor)
        };

        let head = head.min(self.text.len());
        let new_head = if left {
            if head == 0 {
                0
            } else {
                self.text[..head]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(idx, _)| idx)
            }
        } else if head >= self.text.len() {
            self.text.len()
        } else {
            self.text[head..]
                .chars()
                .next()
                .map_or(self.text.len(), |ch| head + ch.len_utf8())
        };

        self.preferred_col = None;
        self.doc_selection = Some((anchor, new_head));
        self.active = None;
        window.focus(&self.focus, cx);
        cx.notify();
        true
    }

    /// Copies the active cross-line selection to the clipboard.
    pub fn copy_doc_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(range) = self.doc_selection_range() else {
            return false;
        };
        if range.is_empty() {
            return false;
        }
        let selected = self.text[range].to_owned();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(selected));
        true
    }

    /// Deletes (or replaces with `replacement`) the active cross-line
    /// selection, syncing the change through `DocumentEditor` (CRDT).
    pub fn replace_doc_selection(
        &mut self,
        replacement: &str,
        copy_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(range) = self.doc_selection_range() else {
            return false;
        };
        if copy_first && !range.is_empty() {
            let selected = self.text[range.clone()].to_owned();
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(selected));
        }
        self.doc_selection = None;
        if !self.editor.read(cx).editable() {
            cx.notify();
            return true;
        }
        self.record_undo(range.start);
        let mut next = String::with_capacity(self.text.len() - range.len() + replacement.len());
        next.push_str(&self.text[..range.start]);
        next.push_str(replacement);
        next.push_str(&self.text[range.end..]);
        let caret_doc = range.start + replacement.len();
        self.set_text_local(next.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        let target_range = self
            .units
            .iter()
            .find(|u| caret_doc >= u.range.start && caret_doc <= u.range.end)
            .map(|u| u.range.clone())
            .unwrap_or(caret_doc..caret_doc);
        let local_caret = caret_doc.saturating_sub(target_range.start);
        self.edit_range_at(target_range, local_caret, window, cx);
        true
    }

    /// Starts a potential mouse-drag multi-block selection (or extends an
    /// existing selection immediately on Shift+Click).
    pub(super) fn begin_unit_drag_select(
        &mut self,
        index: usize,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(unit) = self.units.get(index) else {
            return;
        };
        let (start, end) = (unit.range.start, unit.range.end);
        if shift {
            let anchor = if let Some((a, _)) = self.doc_selection {
                a
            } else if let Some(active) = &self.active {
                active.start
            } else {
                start
            };
            let head = if end >= anchor { end } else { start };
            self.doc_selection = Some((anchor, head));
            self.active = None;
            self.active_table = None;
            self.drag_selected = true;
            self.drag_select_anchor = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        self.drag_select_anchor = Some((index, start, end));
        self.drag_selected = false;
    }

    /// Updates a mouse-drag multi-block selection when the pointer crosses into
    /// another block while the primary mouse button is held.
    pub(super) fn update_unit_drag_select(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((anchor_idx, anchor_start, anchor_end)) = self.drag_select_anchor else {
            return;
        };
        if index == anchor_idx && !self.drag_selected {
            return;
        }
        let Some(unit) = self.units.get(index) else {
            return;
        };
        let next = if index >= anchor_idx {
            (anchor_start, unit.range.end)
        } else {
            (anchor_end, unit.range.start)
        };
        if self.doc_selection != Some(next) || self.active.is_some() || self.active_table.is_some()
        {
            self.doc_selection = Some(next);
            self.active = None;
            self.active_table = None;
            self.drag_selected = true;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Ends an active pointer drag without clearing `doc_selection`.
    pub(super) fn finish_unit_drag_select(&mut self) {
        self.drag_select_anchor = None;
    }

    /// Collapses a cross-line selection to its start (`to_start == true`) or
    /// end and resumes single-line editing at that offset.
    pub fn collapse_doc_selection(
        &mut self,
        to_start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(range) = self.doc_selection_range() else {
            return false;
        };
        self.doc_selection = None;
        let caret_doc = if to_start { range.start } else { range.end };
        let target_range = self
            .units
            .iter()
            .find(|u| caret_doc >= u.range.start && caret_doc <= u.range.end)
            .map(|u| u.range.clone())
            .unwrap_or(caret_doc..caret_doc);
        let local_caret = caret_doc.saturating_sub(target_range.start);
        self.edit_range_at(target_range, local_caret, window, cx);
        true
    }
}
