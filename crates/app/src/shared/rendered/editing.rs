//! Active-block input edits, line-release snapping, and synchronization with
//! the backing source editor for [`RenderedEditor`].

use gpui_kit::component::input::Position;
use gpui_kit::*;

use super::RenderedEditor;
use super::helpers::{boundary, rebase, unit_overlaps_active};
use crate::shared::rendered_markdown::{LiveUnit, LiveUnitKind, parse_gfm_table};
use crate::shared::text::{line_and_column, map_offset};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    pub(crate) fn input_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cell) = self.active_table.clone() {
            if cell.table_range.end > self.text.len() {
                self.active_table = None;
                return;
            }
            let value = self.input.read(cx).value().to_string();
            let Some(mut table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
                return;
            };
            if table.cell(cell.row, cell.col) == value {
                return;
            }
            table.set_cell(cell.row, cell.col, value);
            self.apply_table_edit(
                cell.table_range,
                table,
                Some((cell.row, cell.col)),
                false,
                window,
                cx,
            );
            return;
        }
        let Some(range) = self.active.clone() else {
            return;
        };
        let mut value = self.input.read(cx).value().to_string();
        if self.text[range.clone()] == value {
            return;
        }
        let prev_caret = range.start + self.input.read(cx).cursor().min(range.len());
        let next_caret = range.start + self.input.read(cx).cursor().min(value.len());
        let old_slice = self.text[range.clone()].to_owned();
        self.record_undo_typing(prev_caret, next_caret, &old_slice, &value);
        // Auto-close `` ``` `` / `~~~` immediately on the 3rd delimiter char.
        if !self.input.read(cx).is_composing() {
            let mut candidate = String::with_capacity(self.text.len() + value.len());
            candidate.push_str(&self.text[..range.start]);
            candidate.push_str(&value);
            candidate.push_str(&self.text[range.end..]);
            let doc_cursor = range.start + self.input.read(cx).cursor().min(value.len());
            if let Some((closed_doc, new_doc_cursor)) =
                crate::shared::lists::auto_close_fence_on_type(
                    self.text.len(),
                    &candidate,
                    doc_cursor,
                )
            {
                let added = closed_doc.len() - candidate.len();
                let new_val = closed_doc[range.start..range.start + value.len() + added].to_owned();
                let local_caret = new_doc_cursor.saturating_sub(range.start);
                self.input.update(cx, |input, cx| {
                    input.set_value(new_val.clone(), window, cx);
                    let (l, c) = line_and_column(&new_val, local_caret);
                    input.set_cursor_position(Position::new(l, c), window, cx);
                });
                value = new_val;
            }
        }
        let mut local = String::with_capacity(self.text.len() + value.len());
        local.push_str(&self.text[..range.start]);
        local.push_str(&value);
        local.push_str(&self.text[range.end..]);
        // Others' changes that arrived while text was composed are kept.
        let current = self.editor.read(cx).body().read(cx).value().to_string();
        let (text, start) = if current == self.text {
            (local.clone(), range.start)
        } else {
            (
                rebase(&self.text, &local, &current),
                boundary(&current, map_offset(&self.text, &current, range.start)),
            )
        };
        self.remote_waiting = false;
        let end = boundary(&text, map_offset(&local, &text, range.start + value.len())).max(start);
        if text[start..end] != value {
            let source = text[start..end].to_owned();
            let caret = map_offset(&value, &source, self.input.read(cx).cursor());
            self.input.update(cx, |input, cx| {
                input.set_value(source.clone(), window, cx);
                let (line, column) = line_and_column(&source, caret);
                input.set_cursor_position(Position::new(line, column), window, cx);
            });
        }
        let was_input_focused = self.input.focus_handle(cx).is_focused(window);
        self.preferred_col = None;
        self.active = Some(start..end);
        self.scroll_to_caret.set(true);
        self.set_text_local(text.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(text, window, cx));
        let nvim_non_insert =
            self.editor.read(cx).nvim_ready() && !self.editor.read(cx).nvim_is_insert();
        if !nvim_non_insert {
            self.snap_active_to_cursor(window, cx);
        }
        if self.editor.read(cx).nvim_is_insert()
            && let Some(active) = &self.active
        {
            let doc_cursor = active.start + self.input.read(cx).cursor().min(active.len());
            self.editor.update(cx, |editor, cx| {
                editor.sync_body_cursor_offset(doc_cursor, window, cx);
            });
        }
        if was_input_focused && !self.input.focus_handle(cx).is_focused(window) {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.decorate(cx);
        cx.notify();
    }

    /// Releases completed lines back to rendered view as soon as the user
    /// presses Enter inside a single-line unit (Paragraph, Heading, ListItem,
    /// Quote, Blank). Multi-line blocks (`FrontMatter`, `Code`, `Table`) stay
    /// whole until the caret leaves them.
    fn snap_active_to_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        let (value, cursor, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                input.is_composing(),
            )
        };
        if composing || !value.contains('\n') {
            return;
        }
        let cursor = cursor.min(value.len());
        let doc_cursor = active.start + cursor;

        let overlapping: Vec<&LiveUnit> = self
            .units
            .iter()
            .filter(|u| unit_overlaps_active(u, &active))
            .collect();

        // Keep multi-line blocks (Code, Table, FrontMatter) whole while the
        // caret is still inside that block; once the caret moves onto a line
        // outside the block (e.g. pressing Enter after a closing ``` fence),
        // release the completed block and focus the new line.
        if overlapping.iter().any(|u| {
            u.kind.is_multiline_block() && doc_cursor >= u.range.start && doc_cursor <= u.range.end
        }) {
            return;
        }

        if overlapping.len() >= 2 {
            let target = overlapping
                .iter()
                .find(|u| doc_cursor >= u.range.start && doc_cursor <= u.range.end)
                .map(|u| u.range.clone())
                .unwrap_or(doc_cursor..doc_cursor);
            let caret = doc_cursor.saturating_sub(target.start);
            self.edit_range_at(target, caret, window, cx);
        }
    }

    /// Takes in the source editor's text after changes from others.
    pub(super) fn sync_from_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.editor.read(cx).body().read(cx).value().to_string();
        if current == self.last_source_text {
            return;
        }
        self.last_source_text = current.clone();
        if current == self.text {
            return;
        }
        if self.input.read(cx).is_composing() {
            // Replacing the edited block's text would end the composition.
            self.remote_waiting = true;
            return;
        }
        self.remote_waiting = false;
        // An empty document is edited at once; when its text arrives before
        // anything was typed, as for a document opened before its text was
        // read, the text is shown rendered instead.
        if self.text.trim().is_empty()
            && !current.trim().is_empty()
            && self.input.read(cx).value().is_empty()
        {
            self.active = None;
        }
        let prev_active = self.active.clone();
        let old_caret = self.input.read(cx).cursor();
        let mapped = prev_active.as_ref().map(|active| {
            let start = boundary(&current, map_offset(&self.text, &current, active.start));
            let caret = boundary(
                &current,
                map_offset(&self.text, &current, active.start + old_caret),
            );
            (start, caret)
        });
        let prev_table_start = self.active_table.as_ref().map(|cell| {
            boundary(
                &current,
                map_offset(&self.text, &current, cell.table_range.start),
            )
        });
        self.doc_selection = None;
        self.set_text_local(current);
        if let Some(mapped_table_start) = prev_table_start {
            let remapped = self.units.iter().find_map(|u| {
                if u.kind == LiveUnitKind::Table
                    && mapped_table_start >= u.range.start
                    && mapped_table_start <= u.range.end
                    && let Some(table) = parse_gfm_table(&self.text[u.range.clone()])
                {
                    Some((u.range.clone(), table.row_count(), table.col_count()))
                } else {
                    None
                }
            });
            match (self.active_table.as_mut(), remapped) {
                (Some(cell), Some((range, rows, cols))) if cell.row < rows && cell.col < cols => {
                    cell.table_range = range;
                }
                _ => {
                    self.active_table = None;
                    self.table_menu = None;
                }
            }
        }
        if self.text.contains("attachments/") {
            self.refresh_attachments(window, cx);
        }
        if let Some((mapped_start, mapped_caret)) = mapped {
            // Snap the active range to the full enclosing live unit so text
            // inserted at the start or end of the active line by a remote
            // collaborator is included in the active input instead of hidden
            // outside `start..end`.
            let new_range = self
                .units
                .iter()
                .find(|u| mapped_start >= u.range.start && mapped_start <= u.range.end)
                .or_else(|| {
                    self.units
                        .iter()
                        .find(|u| mapped_caret >= u.range.start && mapped_caret <= u.range.end)
                })
                .map(|u| u.range.clone())
                .unwrap_or(0..self.text.len());
            let source = self.text[new_range.clone()].to_owned();
            let local_caret = boundary(&source, mapped_caret.saturating_sub(new_range.start));
            self.preferred_col = None;
            self.active = Some(new_range);
            let value = self.input.read(cx).value().to_string();
            if source != value {
                let focused = self.input.focus_handle(cx).is_focused(window);
                self.input.update(cx, |input, cx| {
                    input.set_value(source.clone(), window, cx);
                    if focused {
                        let (line, column) = line_and_column(&source, local_caret);
                        input.set_cursor_position(Position::new(line, column), window, cx);
                    }
                });
            }
        }
        self.decorate(cx);
        cx.notify();
    }
}
