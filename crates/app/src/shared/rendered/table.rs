//! Inline GFM table editing operations for [`RenderedEditor`].

use std::ops::Range;

use gpui_kit::component::input::Position;
use gpui_kit::*;

use super::{ActiveTableCell, RenderedEditor, TableGrabMenu};
use crate::shared::rendered_markdown::{ParsedTable, TableAlign, parse_gfm_table};
use crate::shared::text::line_and_column;
use crate::shared::workbench::Hooks;

struct TableMutationOutcome {
    focus_cell: Option<(usize, usize)>,
    reload_input: bool,
    clear_menu: bool,
}

impl<B: Hooks> RenderedEditor<B> {
    /// Starts inline editing of one cell `(row, col)` in the table unit at
    /// `unit_index` (`row == 0` is the header row).
    pub fn edit_table_cell(
        &mut self,
        unit_index: usize,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drag_selected {
            self.drag_selected = false;
            return;
        }
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(unit) = self.units.get(unit_index) else {
            return;
        };
        let table_range = unit.range.clone();
        self.last_block = unit_index;
        self.edit_table_cell_in_range(table_range, row, col, window, cx);
    }

    pub(super) fn edit_table_cell_in_range(
        &mut self,
        table_range: Range<usize>,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_table_cell_in_range_at(table_range, row, col, true, window, cx);
    }

    pub(super) fn edit_table_cell_in_range_at(
        &mut self,
        table_range: Range<usize>,
        row: usize,
        col: usize,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() || table_range.end > self.text.len() {
            return;
        }
        let Some(table) = parse_gfm_table(&self.text[table_range.clone()]) else {
            return;
        };
        let row = row.min(table.row_count().saturating_sub(1));
        let col = col.min(table.col_count().saturating_sub(1));
        let cell_text = table.cell(row, col).to_owned();
        let caret = if at_end { cell_text.len() } else { 0 };
        self.active = None;
        self.doc_selection = None;
        self.preferred_col = None;
        self.table_menu = None;
        self.active_table = Some(ActiveTableCell {
            table_range,
            row,
            col,
        });
        self.scroll_to_caret.set(true);
        self.input.update(cx, |input, cx| {
            input.set_value(cell_text.clone(), window, cx);
            let (l, c) = line_and_column(&cell_text, caret);
            input.set_cursor_position(Position::new(l, c), window, cx);
            input.focus(window, cx);
        });
        self.decorate(cx);
        cx.notify();
    }

    pub(super) fn apply_table_edit(
        &mut self,
        table_range: Range<usize>,
        table: ParsedTable,
        focus_cell: Option<(usize, usize)>,
        reload_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if table_range.end > self.text.len() {
            return;
        }
        let new_md = table.to_markdown();
        if self.text[table_range.clone()] != new_md {
            if reload_input {
                self.record_undo(table_range.start);
            } else {
                let old_md = self.text[table_range.clone()].to_owned();
                let (old_cell, new_cell) = focus_cell
                    .and_then(|(row, col)| {
                        let old_table = crate::shared::rendered_markdown::parse_gfm_table(&old_md)?;
                        Some((
                            old_table.cell(row, col).to_owned(),
                            table.cell(row, col).to_owned(),
                        ))
                    })
                    .unwrap_or_else(|| (old_md.clone(), new_md.clone()));
                let local_cursor = self.input.read(cx).cursor();
                self.record_undo_typing(
                    table_range.start + local_cursor.min(old_cell.len()),
                    table_range.start + local_cursor.min(new_cell.len()),
                    &old_cell,
                    &new_cell,
                );
            }
        }
        let mut next = String::with_capacity(self.text.len() + new_md.len());
        next.push_str(&self.text[..table_range.start]);
        next.push_str(&new_md);
        next.push_str(&self.text[table_range.end..]);
        let new_range = table_range.start..table_range.start + new_md.len();
        self.set_text_local(next.clone());
        self.editor
            .update(cx, |editor, cx| editor.replace_text(next, window, cx));
        if let Some((row, col)) = focus_cell {
            let row = row.min(table.row_count().saturating_sub(1));
            let col = col.min(table.col_count().saturating_sub(1));
            self.active = None;
            self.active_table = Some(ActiveTableCell {
                table_range: new_range,
                row,
                col,
            });
            self.scroll_to_caret.set(true);
            if reload_input {
                let cell_text = table.cell(row, col).to_owned();
                self.input.update(cx, |input, cx| {
                    input.set_value(cell_text.clone(), window, cx);
                    let (l, c) = line_and_column(&cell_text, cell_text.len());
                    input.set_cursor_position(Position::new(l, c), window, cx);
                    input.focus(window, cx);
                });
            }
        }
        self.decorate(cx);
        cx.notify();
    }

    fn mutate_table(
        &mut self,
        unit_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        mutate: impl FnOnce(&mut ParsedTable, Option<&ActiveTableCell>) -> Option<TableMutationOutcome>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let Some(range) = self.units.get(unit_index).map(|u| u.range.clone()) else {
            return;
        };
        let Some(mut table) = parse_gfm_table(&self.text[range.clone()]) else {
            return;
        };
        let Some(outcome) = mutate(&mut table, self.active_table.as_ref()) else {
            return;
        };
        if outcome.clear_menu {
            self.table_menu = None;
        }
        self.apply_table_edit(
            range,
            table,
            outcome.focus_cell,
            outcome.reload_input,
            window,
            cx,
        );
    }

    /// Handles `Tab` / `Shift+Tab` inside an inline table cell: moves to the
    /// next/previous cell, auto-appending a new row when tabbing past the last
    /// cell.
    pub fn table_tab(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cell) = self.active_table.clone() else {
            return false;
        };
        if self.input.read(cx).is_composing() || cell.table_range.end > self.text.len() {
            return false;
        }
        let Some(mut table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
            return false;
        };
        let rows = table.row_count();
        let cols = table.col_count();
        if backward {
            if cell.col > 0 {
                self.edit_table_cell_in_range(cell.table_range, cell.row, cell.col - 1, window, cx);
            } else if cell.row > 0 {
                self.edit_table_cell_in_range(cell.table_range, cell.row - 1, cols - 1, window, cx);
            }
        } else if cell.col + 1 < cols {
            self.edit_table_cell_in_range(cell.table_range, cell.row, cell.col + 1, window, cx);
        } else if cell.row + 1 < rows {
            self.edit_table_cell_in_range(cell.table_range, cell.row + 1, 0, window, cx);
        } else {
            let new_row = table.add_row(None);
            self.apply_table_edit(
                cell.table_range,
                table,
                Some((new_row, 0)),
                true,
                window,
                cx,
            );
        }
        true
    }

    /// Handles `Enter` / `Shift+Enter` inside an inline table cell: `Enter`
    /// moves down to the same column (appending a row at the bottom), while
    /// `Shift+Enter` inserts `<br>` inside the cell.
    pub fn table_enter(
        &mut self,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cell) = self.active_table.clone() else {
            return false;
        };
        if self.input.read(cx).is_composing() || cell.table_range.end > self.text.len() {
            return false;
        }
        if shift {
            self.input.update(cx, |input, cx| {
                input.insert("<br>", window, cx);
            });
            self.input_changed(window, cx);
            return true;
        }
        let Some(mut table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
            return false;
        };
        if cell.row + 1 < table.row_count() {
            self.edit_table_cell_in_range(cell.table_range, cell.row + 1, cell.col, window, cx);
        } else {
            let new_row = table.add_row(None);
            self.apply_table_edit(
                cell.table_range,
                table,
                Some((new_row, cell.col)),
                true,
                window,
                cx,
            );
        }
        true
    }

    pub fn table_add_row(
        &mut self,
        unit_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, _| {
            let new_row = table.add_row(None);
            Some(TableMutationOutcome {
                focus_cell: Some((new_row, 0)),
                reload_input: true,
                clear_menu: false,
            })
        });
    }

    pub fn table_add_col(
        &mut self,
        unit_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, _| {
            let new_col = table.add_col();
            Some(TableMutationOutcome {
                focus_cell: Some((0, new_col)),
                reload_input: true,
                clear_menu: false,
            })
        });
    }

    pub fn table_delete_row(
        &mut self,
        unit_index: usize,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, active| {
            if !table.delete_row(row) {
                return None;
            }
            let next_row = row.min(table.row_count().saturating_sub(1));
            let col = active.map_or(0, |c| c.col);
            Some(TableMutationOutcome {
                focus_cell: Some((next_row, col)),
                reload_input: true,
                clear_menu: true,
            })
        });
    }

    pub fn table_delete_col(
        &mut self,
        unit_index: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, active| {
            if !table.delete_col(col) {
                return None;
            }
            let row = active.map_or(0, |c| c.row);
            let next_col = col.min(table.col_count().saturating_sub(1));
            Some(TableMutationOutcome {
                focus_cell: Some((row, next_col)),
                reload_input: true,
                clear_menu: true,
            })
        });
    }

    pub fn table_set_align(
        &mut self,
        unit_index: usize,
        col: usize,
        align: TableAlign,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, active| {
            table.set_align(col, align);
            Some(TableMutationOutcome {
                focus_cell: active.map(|c| (c.row, c.col)),
                reload_input: false,
                clear_menu: true,
            })
        });
    }

    pub fn table_insert_row_at(
        &mut self,
        unit_index: usize,
        body_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, _| {
            let new_row = table.insert_row(body_index);
            Some(TableMutationOutcome {
                focus_cell: Some((new_row, 0)),
                reload_input: true,
                clear_menu: true,
            })
        });
    }

    pub fn table_insert_col_at(
        &mut self,
        unit_index: usize,
        at_col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, _| {
            let new_col = table.insert_col(at_col);
            Some(TableMutationOutcome {
                focus_cell: Some((0, new_col)),
                reload_input: true,
                clear_menu: true,
            })
        });
    }

    pub fn table_move_row(
        &mut self,
        unit_index: usize,
        from_row: usize,
        to_row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, active| {
            if !table.move_row(from_row, to_row) {
                return None;
            }
            let col = active.map_or(0, |c| c.col);
            Some(TableMutationOutcome {
                focus_cell: Some((to_row, col)),
                reload_input: true,
                clear_menu: true,
            })
        });
    }

    pub fn table_move_col(
        &mut self,
        unit_index: usize,
        from_col: usize,
        to_col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mutate_table(unit_index, window, cx, |table, active| {
            if !table.move_col(from_col, to_col) {
                return None;
            }
            let row = active.map_or(0, |c| c.row);
            Some(TableMutationOutcome {
                focus_cell: Some((row, to_col)),
                reload_input: true,
                clear_menu: true,
            })
        });
    }

    pub(super) fn toggle_table_menu(&mut self, menu: TableGrabMenu, cx: &mut Context<Self>) {
        if self.table_menu.as_ref() == Some(&menu) {
            self.table_menu = None;
        } else {
            self.table_menu = Some(menu);
        }
        cx.notify();
    }
}
