//! Block navigation, folding, jumps, merging, and block editing actions.

use std::ops::Range;

use gpui_kit::component::input::Position;
use gpui_kit::*;

use super::helpers::*;
use super::{EmbedCacheEntry, RenderedEditor};
use crate::shared::rendered_markdown::{LiveUnitKind, parse_gfm_table, toggle_inline_format};
use crate::shared::text::line_and_column;
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    /// Jumps to a heading (`# Heading`) within the current document.
    pub(super) fn jump_to_heading(
        &mut self,
        heading: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wanted = heading.trim().to_ascii_lowercase();
        if let Some(index) = self.units.iter().position(|u| {
            matches!(u.kind, LiveUnitKind::Heading(_))
                && self.text[u.range.clone()]
                    .trim_start()
                    .trim_start_matches('#')
                    .trim()
                    .to_ascii_lowercase()
                    == wanted
        }) {
            if self.read_only {
                self.reveal_readonly_unit(index, cx);
            } else {
                self.edit_unit(index, false, window, cx);
            }
        }
    }

    /// Jumps to a line carrying a trailing `^block-id` within the current document.
    pub(super) fn jump_to_block_id(
        &mut self,
        block_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.units.iter().position(|u| {
            crate::shared::rendered_markdown::split_trailing_block_id(&self.text[u.range.clone()]).1
                == Some(block_id)
        }) {
            if self.read_only {
                self.reveal_readonly_unit(index, cx);
            } else {
                self.edit_unit(index, false, window, cx);
            }
        }
    }

    /// Loads an embedded note (`![[target#heading]]` / `![[target#^block]]`)
    /// from the workspace backend once and caches its rendered excerpt.
    pub(super) fn ensure_embed_loaded(
        &mut self,
        cache_key: String,
        embed: &refmd_markdown::references::Embed,
        workspace: crate::shared::model::ItemId,
        cx: &mut Context<Self>,
    ) {
        if self.embed_cache.contains_key(&cache_key) {
            return;
        }
        self.embed_cache
            .insert(cache_key.clone(), EmbedCacheEntry::Loading);
        let backend = self.backend.clone();
        let self_doc = self.editor.read(cx).resource();
        let target_lower = embed.target.trim().to_ascii_lowercase();
        let heading_filter = embed.heading.clone();
        let block_filter = embed.block_id.clone();
        cx.spawn(async move |this, cx| {
            let docs = backend.documents(workspace).await.ok().unwrap_or_default();
            let matched = docs.into_iter().find(|doc| {
                doc.trashed.is_none()
                    && doc.resource != self_doc
                    && doc.title.trim().to_ascii_lowercase() == target_lower
            });
            let entry = match matched {
                Some(doc) => match backend.document_text(workspace, doc.resource).await {
                    Ok(body) => {
                        let lines = extract_embed_excerpt(
                            &body,
                            heading_filter.as_deref(),
                            block_filter.as_deref(),
                        );
                        EmbedCacheEntry::Ready { lines }
                    }
                    Err(_) => EmbedCacheEntry::Missing,
                },
                None => EmbedCacheEntry::Missing,
            };
            let _ = this.update(cx, |this, cx| {
                this.embed_cache.insert(cache_key, entry);
                this.bump_ui_revision();
                cx.notify();
            });
        })
        .detach();
    }

    /// Jumps to a footnote definition (`[^id]: ...`) within the current document.
    pub(super) fn jump_to_footnote(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.units.iter().position(
            |u| matches!(&u.kind, LiveUnitKind::FootnoteDef { id: def_id, .. } if def_id == id),
        ) {
            if self.read_only {
                self.reveal_readonly_unit(index, cx);
            } else {
                self.edit_unit(index, false, window, cx);
            }
        }
    }

    /// Jumps from a footnote definition back to its first `[^id]` reference
    /// in the document body.
    pub(super) fn jump_to_footnote_ref(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let needle = format!("[^{id}]");
        if let Some(index) = self.units.iter().position(|u| {
            !matches!(u.kind, LiveUnitKind::FootnoteDef { .. })
                && self
                    .text
                    .get(u.range.clone())
                    .is_some_and(|s| s.contains(&needle))
        }) {
            if self.read_only {
                self.reveal_readonly_unit(index, cx);
            } else {
                self.edit_unit(index, false, window, cx);
            }
        }
    }

    /// Returns the trimmed text of footnote definition `[^id]: ...` for hover
    /// previews on inline footnote references.
    pub(super) fn footnote_definition_preview(&self, id: &str) -> Option<String> {
        let unit = self.units.iter().find(
            |u| matches!(&u.kind, LiveUnitKind::FootnoteDef { id: def_id, .. } if def_id == id),
        )?;
        let LiveUnitKind::FootnoteDef { content_start, .. } = &unit.kind else {
            return None;
        };
        let raw = self.text.get(unit.range.clone())?;
        let mut lines = raw.lines();
        let first = lines.next().unwrap_or("");
        let mut out = first.get(*content_start..).unwrap_or("").trim().to_owned();
        for cont in lines {
            let trimmed = cont.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(trimmed);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn reveal_readonly_unit(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(ix) = self.list_ix_for_unit(index) {
            self.pending_scroll_fraction.set(None);
            self.list_state.scroll_to_reveal_item(ix);
            cx.notify();
        } else {
            let frac = index as f32 / self.units.len().max(1) as f32;
            self.set_scroll_fraction(frac, cx);
        }
    }

    pub(super) fn toggle_fold(&mut self, start: usize, cx: &mut Context<Self>) {
        if !self.folded_starts.remove(&start) {
            self.folded_starts.insert(start);
        }
        self.bump_ui_revision();
        cx.notify();
    }

    pub(super) fn toggle_callout_fold(
        &mut self,
        start: usize,
        default_collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .callout_collapsed
            .get(&start)
            .copied()
            .unwrap_or(default_collapsed);
        self.callout_collapsed.insert(start, !current);
        self.bump_ui_revision();
        cx.notify();
    }

    /// Edits a Live Preview unit as Markdown.
    pub fn edit_unit(
        &mut self,
        index: usize,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(unit) = self.units.get(index) else {
            return;
        };
        if self.is_structured_frontmatter_unit(index, cx) {
            return;
        }
        let range = unit.range.clone();
        self.last_block = index;
        self.edit_range(range, at_end, window, cx);
    }

    /// Edits a Live Preview unit as Markdown and places the caret near the
    /// window `point` where the user clicked.
    pub fn edit_unit_at_point(
        &mut self,
        index: usize,
        point: Point<Pixels>,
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
        let Some(unit) = self.units.get(index) else {
            return;
        };
        if self.is_structured_frontmatter_unit(index, cx) {
            return;
        }
        let range = unit.range.clone();
        let unit_start = range.start;
        let hit_offset = self
            .hit_test_document_point(point, cx)
            .filter(|&off| off >= range.start && off <= range.end);
        let mut initial_caret = hit_offset
            .map(|off| off - range.start)
            .unwrap_or(range.len());
        // In Live Preview, clicking an inactive list/quote/footnote row in its
        // indent margin, bullet area, or empty body must land at `content_start`
        // so the block prefix stays folded and nested indentation does not jump.
        if self.display_mode == super::DisplayMode::LivePreview
            && let Some(cs) = self
                .text
                .get(range.clone())
                .and_then(|s| live_block_prefix_end(&unit.kind, s))
            && initial_caret < cs
        {
            initial_caret = cs;
        }
        self.last_block = index;
        self.edit_range_at(range, initial_caret, window, cx);
        self.scroll_to_caret.set(false);
        // When `hit_test_document_point` already resolved the exact character
        // offset on a Live Preview row, skip `pending_click` so unfolding a
        // clicked inline token does not re-hit-test stale coordinates.
        if self.display_mode != super::DisplayMode::LivePreview || hit_offset.is_none() {
            self.pending_click.set(Some((unit_start, point)));
        }
        let nvim_non_insert =
            self.editor.read(cx).nvim_ready() && !self.editor.read(cx).nvim_is_insert();
        if nvim_non_insert {
            window.focus(&self.focus, cx);
        }
    }

    /// Toggles a task checkbox at an exact document byte range (`[ ]` <-> `[x]`)
    /// directly without entering raw Markdown edit mode.
    pub(super) fn toggle_task_range(
        &mut self,
        range: Range<usize>,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        if range.end > self.text.len()
            || !self.text.is_char_boundary(range.start)
            || !self.text.is_char_boundary(range.end)
        {
            return;
        }
        let replacement = if checked { "[x]" } else { "[ ]" };
        self.record_undo(range.start);
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..range.start]);
        next.push_str(replacement);
        next.push_str(&self.text[range.end..]);
        self.set_text_local(next);
        self.push_text_to_editor(Some((range, replacement)), window, cx);
        cx.notify();
    }

    /// Appends a new empty paragraph at the end of the document and starts
    /// editing it, as when clicking the empty canvas below the last block.
    pub fn append_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        if self.text.trim().is_empty() {
            let end = self.text.len();
            self.edit_range(0..end, true, window, cx);
            return;
        }
        let mut next = self.text.clone();
        if next.ends_with("\n\n") {
            // Already has a blank line separator at the end.
        } else if next.ends_with('\n') {
            next.push('\n');
        } else {
            next.push_str("\n\n");
        }
        if next != self.text {
            let old_len = self.text.len();
            let added = next[old_len..].to_owned();
            self.record_undo(old_len);
            self.set_text_local(next);
            self.push_text_to_editor(Some((old_len..old_len, &added)), window, cx);
        }
        let end = self.text.len();
        self.last_block = self.units.len().saturating_sub(1);
        self.preferred_col = None;
        self.edit_range(end..end, true, window, cx);
    }

    /// Wraps or unwraps the current selection in the active block with an
    /// inline Markdown delimiter (`**`, `*`, `~~`, `` ` ``).
    pub fn toggle_format(
        &mut self,
        marker: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if (self.active.is_none() && self.active_table.is_none())
            || self.read_only
            || !self.editor.read(cx).editable()
        {
            return false;
        }
        let (value, sel, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.selected_range(),
                input.is_composing(),
            )
        };
        if composing {
            return false;
        }
        let (next, next_sel) = toggle_inline_format(&value, sel, marker);
        self.input.update(cx, |input, cx| {
            input.set_value(next, window, cx);
            input.set_selected_range(next_sel, cx);
        });
        self.input_changed(window, cx);
        true
    }

    /// Places the caret where a document dragged over the editor was
    /// dropped, at `point`: in the edited block's text, or at the end of the
    /// block it was over, which is then edited; otherwise the caret stays.
    pub fn place_caret_for_drop(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edited = self.active.as_ref().and_then(|range| {
            self.units
                .iter()
                .position(|unit| range.start >= unit.range.start && range.start <= unit.range.end)
        });
        match self.drag_block.take() {
            // In the edited unit, where in its text.
            Some(index) if Some(index) == edited => {
                let offset = match self.input.read(cx).hit_test(point) {
                    Some(gpui_kit::component::input::InputHit {
                        area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                        ..
                    }) => Some(offset),
                    _ => self.input.read(cx).text_bounds().and_then(|bounds| {
                        if point.x <= bounds.left() {
                            Some(0)
                        } else {
                            None
                        }
                    }),
                };
                if let Some(offset) = offset {
                    self.clear_input_tokens(cx);
                    self.input
                        .update(cx, |input, cx| input.set_selected_range(offset..offset, cx));
                    self.sync_live_tokens(cx);
                }
            }
            Some(index) => self.edit_unit(index, true, window, cx),
            None => {
                if let Some(idx) = self
                    .units
                    .iter()
                    .enumerate()
                    .find(|(i, _)| !self.is_structured_frontmatter_unit(*i, cx))
                    .map(|(i, _)| i)
                {
                    let range = self.units[idx].range.clone();
                    self.last_block = idx;
                    self.edit_range(range, false, window, cx);
                }
            }
        }
    }

    /// Edits the unit edited last again, from the keyboard.
    pub fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.units.is_empty() {
            let end = self.text.len();
            self.edit_range(0..end, true, window, cx);
            return;
        }
        let mut idx = self.last_block.min(self.units.len().saturating_sub(1));
        if self.is_structured_frontmatter_unit(idx, cx) {
            if let Some(next_idx) = self
                .units
                .iter()
                .enumerate()
                .find(|(i, _)| !self.is_structured_frontmatter_unit(*i, cx))
                .map(|(i, _)| i)
            {
                idx = next_idx;
            } else {
                self.append_block(window, cx);
                return;
            }
        }
        if let Some(unit) = self.units.get(idx).cloned() {
            self.last_block = idx;
            if unit.kind == LiveUnitKind::Table {
                self.edit_table_cell_in_range_at(unit.range, 0, 0, false, window, cx);
            } else {
                self.edit_range(unit.range, true, window, cx);
            }
        }
    }

    /// Reveals and selects a character range (e.g. when clicking a comment
    /// thread's "Show in document" button in Rendered or Preview mode).
    pub fn reveal_chars(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bytes = crate::shared::comments::byte_range(&self.text, &range);
        let editable = !self.read_only && self.editor.read(cx).editable();
        if editable {
            let sync_range = range.clone();
            self.editor
                .update(cx, |editor, cx| editor.reveal(sync_range, window, cx));
        }
        if editable
            && let Some(unit) = self
                .units
                .iter()
                .find(|u| bytes.start >= u.range.start && bytes.end <= u.range.end)
                .cloned()
            && unit.kind != LiveUnitKind::Table
        {
            let local_start = bytes.start.saturating_sub(unit.range.start);
            let local_end = bytes.end.saturating_sub(unit.range.start);
            self.edit_range_at(unit.range, local_start, window, cx);
            self.clear_input_tokens(cx);
            self.input.update(cx, |input, cx| {
                input.set_selected_range(local_start..local_end, cx);
            });
            self.sync_live_tokens(cx);
            self.scroll_to_caret.set(true);
            cx.notify();
            return;
        }
        self.active = None;
        self.active_table = None;
        self.doc_selection = if bytes.start < bytes.end {
            Some((bytes.start, bytes.end))
        } else {
            None
        };
        if let Some(unit_idx) = self
            .units
            .iter()
            .position(|u| bytes.start >= u.range.start && bytes.start <= u.range.end)
        {
            self.reveal_readonly_unit(unit_idx, cx);
        }
        cx.notify();
    }

    pub(super) fn edit_range(
        &mut self,
        range: Range<usize>,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A document this device may not change is only read here.
        if self.read_only || !self.editor.read(cx).editable() {
            return;
        }
        let source = self.text[range.clone()].to_owned();
        self.preferred_col = None;
        self.preferred_x = None;
        self.doc_selection = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_edit = None;
        self.props_menu = None;
        let caret = if at_end { source.len() } else { 0 };
        let doc_cursor = range.start + caret;
        self.last_click_offset = Some(doc_cursor);
        self.active = Some(range);
        self.scroll_to_caret.set(true);
        self.input.update(cx, |input, cx| {
            input.set_value(source.clone(), window, cx);
            let (line, column) = line_and_column(&source, caret);
            input.set_cursor_position(Position::new(line, column), window, cx);
            input.focus(window, cx);
        });
        if self.editor.read(cx).nvim_is_insert() {
            self.editor.update(cx, |editor, cx| {
                editor.sync_body_cursor_offset(doc_cursor, window, cx);
            });
        }
        self.decorate(cx);
        cx.notify();
    }

    /// Shows every block rendered.
    pub fn stop_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.doc_selection = None;
        if self.text.trim().is_empty() {
            cx.notify();
            return;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_edit = None;
        self.props_menu = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Moves focus smoothly into the inline document title, placing the caret
    /// at the end (`at_end = true`) or at `col_chars` (preserving column).
    pub(super) fn focus_title(
        &mut self,
        col_chars: Option<usize>,
        at_end: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        self.active = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_edit = None;
        self.props_menu = None;
        self.doc_selection = None;
        let title = self.editor.read(cx).title_input().clone();
        title.update(cx, |input, cx| {
            let value = input.value().to_string();
            let caret = if at_end {
                value.len()
            } else if let Some(col) = col_chars {
                char_col_to_byte(&value, col)
            } else {
                0
            };
            input.set_selected_range(caret..caret, cx);
            input.focus(window, cx);
        });
        self.pending_scroll_fraction.set(None);
        self.list_state.scroll_to(ListOffset::default());
        cx.notify();
        true
    }

    /// Moves focus smoothly into the first editable body unit (skipping
    /// structured frontmatter in Live Preview), preserving optional `col_chars`.
    pub(super) fn focus_first_body_unit(
        &mut self,
        col_chars: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        self.props_edit = None;
        self.props_menu = None;
        let first_idx = self
            .units
            .iter()
            .enumerate()
            .find(|(idx, _)| !self.is_structured_frontmatter_unit(*idx, cx))
            .map(|(idx, _)| idx);
        let Some(idx) = first_idx else {
            self.append_block(window, cx);
            return true;
        };
        let first = self.units[idx].clone();
        self.last_block = idx;
        if first.kind == LiveUnitKind::Table {
            self.edit_table_cell_in_range_at(first.range, 0, 0, false, window, cx);
        } else {
            let range = first.range;
            let target = &self.text[range.clone()];
            let first_line_end = target.find('\n').unwrap_or(target.len());
            let caret = col_chars.map_or(0, |col| char_col_to_byte(&target[..first_line_end], col));
            self.edit_range_at(range, caret, window, cx);
            self.preferred_col = col_chars;
        }
        true
    }

    /// Handles Down / Right-at-end arrow transitions out of the inline document
    /// title into Properties (when expanded in Live Preview) or the first body
    /// unit.
    pub(super) fn handle_title_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only || !self.editor.read(cx).editable() {
            return false;
        }
        let title = self.editor.read(cx).title_input().clone();
        if !title.focus_handle(cx).is_focused(window) {
            return false;
        }
        if keystroke.modifiers != Modifiers::default() {
            return false;
        }
        let (value, cursor, has_selection, composing) = {
            let input = title.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection {
            return false;
        }
        let cursor = cursor.min(value.len());
        match keystroke.key.as_str() {
            "down" => {
                self.editor.update(cx, |editor, cx| editor.save_now(cx));
                let col_chars = value[..cursor].chars().count();
                if self.enter_properties_from_title(window, cx) {
                    return true;
                }
                self.focus_first_body_unit(Some(col_chars), window, cx)
            }
            "right" if cursor == value.len() => {
                self.editor.update(cx, |editor, cx| editor.save_now(cx));
                if self.enter_properties_from_title(window, cx) {
                    return true;
                }
                self.focus_first_body_unit(Some(0), window, cx)
            }
            _ => false,
        }
    }

    /// Moves to the block above or below when the caret leaves the edited
    /// block's first or last line, preserving the horizontal column; returns
    /// whether it moved.
    pub fn navigate(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(cell) = self.active_table.clone() {
            let (composing, visual_row, visual_rows, caret_x) = {
                let input = self.input.read(cx);
                let (vr, vrs) = active_visual_row(input);
                (
                    input.is_composing(),
                    vr,
                    vrs,
                    input.cursor_layout().map(|(b, _)| b.left()),
                )
            };
            if composing || cell.table_range.end > self.text.len() {
                return false;
            }
            let at_cell_edge = if up {
                visual_row == 0
            } else {
                visual_row + 1 >= visual_rows
            };
            if !at_cell_edge {
                return false;
            }
            let Some(table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
                return false;
            };
            if up && cell.row > 0 {
                self.edit_table_cell_in_range(cell.table_range, cell.row - 1, cell.col, window, cx);
                return true;
            }
            if !up && cell.row + 1 < table.row_count() {
                self.edit_table_cell_in_range(cell.table_range, cell.row + 1, cell.col, window, cx);
                return true;
            }
            // Leaving the top or bottom edge of the table into surrounding units.
            let next = if up {
                self.units
                    .iter()
                    .rposition(|unit| unit.range.end < cell.table_range.start)
            } else {
                self.units
                    .iter()
                    .position(|unit| unit.range.start > cell.table_range.end)
            };
            if let Some(index) = next {
                if up && self.is_structured_frontmatter_unit(index, cx) {
                    self.active_table = None;
                    if self.enter_properties_from_body(true, false, window, cx) {
                        return true;
                    }
                    return self.focus_title(Some(0), false, window, cx);
                }
                self.active_table = None;
                let range = self.units[index].range.clone();
                let target_kind = self.units[index].kind.clone();
                let target = &self.text[range.clone()];
                let mut caret = caret_x
                    .and_then(|x| {
                        let hit_bounds = self
                            .unit_hits
                            .borrow()
                            .iter()
                            .find(|h| !h.is_active && h.range == range)
                            .map(|h| h.bounds)?;
                        let probe_y = if up {
                            (hit_bounds.bottom() - px(4.)).max(hit_bounds.top())
                        } else {
                            (hit_bounds.top() + px(4.)).min(hit_bounds.bottom())
                        };
                        self.hit_test_document_point(point(x, probe_y), cx)
                            .filter(|&off| off >= range.start && off <= range.end)
                            .map(|off| off - range.start)
                    })
                    .unwrap_or_else(|| {
                        if up {
                            target.rfind('\n').map_or(0, |i| i + 1)
                        } else {
                            0
                        }
                    });
                if self.display_mode == super::DisplayMode::LivePreview
                    && caret == 0
                    && let Some(cs) = live_block_prefix_end(&target_kind, target)
                {
                    caret = cs;
                }
                self.last_block = index;
                self.edit_range_at(range, caret, window, cx);
                return true;
            }
            if up {
                self.active_table = None;
                return self.focus_title(Some(0), false, window, cx);
            }
            if !up && self.editor.read(cx).editable() {
                self.active_table = None;
                let mut next_text = self.text.clone();
                let mut appended = false;
                let old_len = self.text.len();
                if !next_text.ends_with('\n') {
                    self.record_undo(old_len);
                    next_text.push('\n');
                    appended = true;
                }
                let end = next_text.len();
                self.set_text_local(next_text);
                if appended {
                    self.push_text_to_editor(Some((old_len..old_len, "\n")), window, cx);
                }
                self.last_block = self.units.len().saturating_sub(1);
                self.edit_range_at(end..end, 0, window, cx);
                return true;
            }
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        let (value, sel, cursor, composing, visual_row, visual_rows, caret_x, src_text_left) = {
            let input = self.input.read(cx);
            let value = input.value().to_string();
            let sel = input.selected_range();
            let cursor = input.cursor().min(value.len());
            let (visual_row, visual_rows) = active_visual_row(input);
            let caret_x = input.cursor_layout().map(|(b, _)| b.left());
            let src_text_left = input.text_bounds().map(|b| b.left());
            (
                value,
                sel,
                cursor,
                input.is_composing(),
                visual_row,
                visual_rows,
                caret_x,
                src_text_left,
            )
        };
        if composing {
            return false;
        }
        // Pressing Up/Down with an active selection collapses to the selection's
        // start (Up) or end (Down) consistently across single- and multi-line
        // selections.
        if !sel.is_empty() {
            let target = if up { sel.start } else { sel.end }.min(value.len());
            self.preferred_x = None;
            self.preferred_col = None;
            self.clear_input_tokens(cx);
            self.input.update(cx, |input, cx| {
                input.set_selected_range(target..target, cx);
                input.focus(window, cx);
            });
            self.sync_live_tokens(cx);
            return true;
        }
        // Only cross into the adjacent unit when the caret is on the first
        // (for Up) or last (for Down) *visual* wrapped row of this block;
        // otherwise let `Textarea`'s native MoveUp / MoveDown step across
        // soft-wrapped rows inside the current block.
        let at_edge = if up {
            visual_row == 0
        } else {
            visual_row + 1 >= visual_rows
        };
        if !at_edge {
            self.preferred_x = self.preferred_x.or(caret_x);
            self.preferred_col = None;
            return false;
        }
        let target_x = self.preferred_x.or(caret_x);
        let col_chars = self.preferred_col.unwrap_or_else(|| {
            if up {
                value[..cursor].chars().count()
            } else {
                let line_start = value[..cursor].rfind('\n').map_or(0, |i| i + 1);
                value[line_start..cursor].chars().count()
            }
        });
        let mut next = if up {
            self.units
                .iter()
                .rposition(|unit| unit.range.end < active.start)
        } else {
            self.units
                .iter()
                .position(|unit| unit.range.start > active.end)
        };
        if let Some(idx) = next
            && let Some((fold_hdr, fold_end)) = self.folded_range_containing(idx)
        {
            next = if up {
                Some(fold_hdr)
            } else {
                (fold_end + 1 < self.units.len()).then_some(fold_end + 1)
            };
        }
        let Some(index) = next else {
            if up {
                return self.focus_title(Some(col_chars), false, window, cx);
            }
            // At the bottom of a closed multi-line block (Code / Table /
            // FrontMatter) at the end of the document, pressing Down creates a
            // new blank line below so the user can always exit the block.
            if !up
                && self.editor.read(cx).editable()
                && self.units.iter().any(|u| {
                    unit_overlaps_active(u, &active)
                        && (u.kind.is_multiline_block()
                            || matches!(u.kind, LiveUnitKind::CodeFenceClose { .. }))
                })
            {
                let mut next_text = self.text.clone();
                let mut appended = false;
                let old_len = self.text.len();
                if !next_text.ends_with('\n') {
                    self.record_undo(old_len);
                    next_text.push('\n');
                    appended = true;
                }
                let end = next_text.len();
                self.set_text_local(next_text);
                if appended {
                    self.push_text_to_editor(Some((old_len..old_len, "\n")), window, cx);
                }
                self.last_block = self.units.len().saturating_sub(1);
                self.edit_range_at(end..end, 0, window, cx);
                return true;
            }
            return false;
        };
        if self.is_structured_frontmatter_unit(index, cx) {
            if up {
                if self.enter_properties_from_body(col_chars == 0, false, window, cx) {
                    return true;
                }
                return self.focus_title(Some(col_chars), false, window, cx);
            }
            return false;
        }
        if self.units[index].kind == LiveUnitKind::Table {
            let table_range = self.units[index].range.clone();
            let row = if up {
                parse_gfm_table(&self.text[table_range.clone()])
                    .map_or(0, |t| t.row_count().saturating_sub(1))
            } else {
                0
            };
            self.last_block = index;
            self.edit_table_cell_in_range(table_range, row, 0, window, cx);
            return true;
        }
        let active_kind = self
            .units
            .iter()
            .find(|u| unit_overlaps_active(u, &active))
            .map(|u| u.kind.clone());
        let range = self.units[index].range.clone();
        let target_kind = self.units[index].kind.clone();
        let target = &self.text[range.clone()];
        let is_list_transition = self.display_mode == super::DisplayMode::LivePreview
            && (matches!(active_kind, Some(LiveUnitKind::ListItem { .. }))
                || matches!(target_kind, LiveUnitKind::ListItem { .. }));
        let src_content_x = if is_list_transition {
            let cs = active_kind
                .as_ref()
                .and_then(|k| live_block_prefix_end(k, &value));
            cs.and_then(|c| {
                self.input
                    .read(cx)
                    .range_to_bounds(&(c..c))
                    .map(|b| b.left())
            })
            .or(src_text_left)
        } else {
            None
        };
        let mut adjusted_target_x = target_x;
        let visual_caret = target_x.and_then(|x| {
            let (hit_bounds, dst_content_x) = {
                let hits = self.unit_hits.borrow();
                let h = hits.iter().find(|h| !h.is_active && h.range == range)?;
                let dst_x = h
                    .segments
                    .first()
                    .map(|s| s.layout.bounds().left())
                    .unwrap_or(h.bounds.left());
                (h.bounds, dst_x)
            };
            let probe_x = if is_list_transition && let Some(src_x) = src_content_x {
                let rel_x = x - src_x;
                let adj = dst_content_x + rel_x;
                adjusted_target_x = Some(adj);
                adj
            } else {
                x
            };
            let probe_y = if up {
                (hit_bounds.bottom() - px(4.)).max(hit_bounds.top())
            } else {
                (hit_bounds.top() + px(4.)).min(hit_bounds.bottom())
            };
            self.hit_test_document_point(point(probe_x, probe_y), cx)
                .filter(|&off| off >= range.start && off <= range.end)
                .map(|off| off - range.start)
        });
        let visual_caret = match (&target_kind, visual_caret) {
            // Inactive headings conceal `# `, so probing the visual left edge
            // returns `heading_prefix_len`. Active headings reveal `# `, so
            // when arriving from column 0, land at offset 0 (`|# Heading`).
            (LiveUnitKind::Heading(level), Some(off))
                if self.display_mode == super::DisplayMode::LivePreview && col_chars == 0 =>
            {
                let trimmed = target.trim_start();
                let leading = target.len() - trimmed.len();
                let mut prefix_end = (leading + *level as usize).min(target.len());
                if target.as_bytes().get(prefix_end) == Some(&b' ') {
                    prefix_end += 1;
                }
                if off == prefix_end {
                    Some(0)
                } else {
                    Some(off)
                }
            }
            _ => visual_caret,
        };
        let mut caret = visual_caret.unwrap_or_else(|| {
            if up {
                let last_line_start = target.rfind('\n').map_or(0, |i| i + 1);
                let line_text = &target[last_line_start..];
                last_line_start + char_col_to_byte(line_text, col_chars)
            } else {
                let first_line_end = target.find('\n').unwrap_or(target.len());
                let line_text = &target[..first_line_end];
                char_col_to_byte(line_text, col_chars)
            }
        });
        if self.display_mode == super::DisplayMode::LivePreview
            && caret == 0
            && let Some(cs) = live_block_prefix_end(&target_kind, target)
        {
            caret = cs;
        }
        self.last_block = index;
        self.edit_range_at(range, caret, window, cx);
        self.preferred_col = Some(col_chars);
        self.preferred_x = adjusted_target_x;
        true
    }

    /// Jumps to the start (`to_start == true`) or end of the document
    /// (`Ctrl+Home`/`Ctrl+End`, or `Cmd+Up`/`Cmd+Down` on macOS), optionally
    /// extending the selection when `extend_selection` is true.
    pub fn navigate_document_edge(
        &mut self,
        to_start: bool,
        extend_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.units.is_empty() {
            return false;
        }
        if self.input.read(cx).is_composing() {
            return false;
        }
        if extend_selection {
            let anchor = self.current_selection_anchor(cx).unwrap_or(0);
            let target = if to_start { 0 } else { self.text.len() };
            self.preferred_x = None;
            self.preferred_col = None;
            self.apply_keyboard_selection(anchor, target, window, cx);
            return true;
        }
        self.doc_selection = None;
        self.active_table = None;
        if to_start {
            let ok = self.focus_first_body_unit(Some(0), window, cx);
            if ok {
                self.pending_scroll_fraction.set(None);
                self.list_state.scroll_to(ListOffset::default());
            }
            return ok;
        }
        let last_idx = self
            .skip_folded_unit(self.units.len() - 1, true)
            .unwrap_or(self.units.len() - 1);
        let last = self.units[last_idx].clone();
        self.last_block = last_idx;
        if last.kind == LiveUnitKind::Table
            && let Some(table) = parse_gfm_table(&self.text[last.range.clone()])
        {
            self.edit_table_cell_in_range_at(
                last.range,
                table.row_count().saturating_sub(1),
                table.col_count().saturating_sub(1),
                true,
                window,
                cx,
            );
        } else {
            self.edit_range(last.range, true, window, cx);
        }
        true
    }

    /// Moves the caret (or extends selection) by roughly one viewport page
    /// (`PageUp` / `PageDown`).
    pub fn navigate_page(
        &mut self,
        up: bool,
        extend_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.units.is_empty() || self.input.read(cx).is_composing() {
            return false;
        }
        let current_idx = if let Some((_, head)) = self.doc_selection {
            self.units
                .iter()
                .position(|u| head >= u.range.start && head <= u.range.end)
                .unwrap_or(self.last_block.min(self.units.len() - 1))
        } else if let Some(cell) = &self.active_table {
            self.units
                .iter()
                .position(|u| u.range == cell.table_range)
                .unwrap_or(self.last_block.min(self.units.len() - 1))
        } else if let Some(active) = &self.active {
            self.units
                .iter()
                .position(|u| unit_overlaps_active(u, active))
                .unwrap_or(self.last_block.min(self.units.len() - 1))
        } else {
            self.last_block.min(self.units.len() - 1)
        };

        let vp_h = f32::from(self.list_state.viewport_bounds().size.height);
        let hits_count = self.unit_hits.borrow().len();
        let rows_per_page = if hits_count >= 3 {
            hits_count.saturating_sub(1).max(4)
        } else if vp_h > 40.0 {
            ((vp_h / 26.0).round() as usize).max(4)
        } else {
            15
        };

        let visible_units: Vec<usize> = (0..self.units.len())
            .filter(|&i| {
                self.folded_range_containing(i).is_none()
                    && !self.is_structured_frontmatter_unit(i, cx)
            })
            .collect();
        if visible_units.is_empty() {
            return false;
        }
        let cur_vis = visible_units
            .iter()
            .position(|&i| i >= current_idx)
            .unwrap_or(visible_units.len() - 1);
        let target_vis = if up {
            cur_vis.saturating_sub(rows_per_page)
        } else {
            (cur_vis + rows_per_page).min(visible_units.len() - 1)
        };
        let target_idx = visible_units[target_vis];

        let target_unit = self.units[target_idx].clone();
        if extend_selection {
            let anchor = self
                .current_selection_anchor(cx)
                .unwrap_or(self.units[current_idx].range.start);
            let new_head = if up {
                target_unit.range.start
            } else {
                target_unit.range.end
            };
            self.preferred_x = None;
            self.preferred_col = None;
            self.apply_keyboard_selection(anchor, new_head, window, cx);
            return true;
        }

        let caret_x = self
            .preferred_x
            .or_else(|| self.input.read(cx).cursor_layout().map(|(b, _)| b.left()));
        self.doc_selection = None;
        self.active_table = None;
        self.last_block = target_idx;
        if target_unit.kind == LiveUnitKind::Table {
            self.edit_table_cell_in_range(target_unit.range, 0, 0, window, cx);
            return true;
        }
        let range = target_unit.range.clone();
        let target = &self.text[range.clone()];
        let mut caret = caret_x
            .and_then(|x| {
                let hit_bounds = self
                    .unit_hits
                    .borrow()
                    .iter()
                    .find(|h| !h.is_active && h.range == range)
                    .map(|h| h.bounds)?;
                let probe_y = (hit_bounds.top() + px(4.)).min(hit_bounds.bottom());
                self.hit_test_document_point(point(x, probe_y), cx)
                    .filter(|&off| off >= range.start && off <= range.end)
                    .map(|off| off - range.start)
            })
            .unwrap_or(0);
        if self.display_mode == super::DisplayMode::LivePreview
            && caret == 0
            && let Some(cs) = live_block_prefix_end(&target_unit.kind, target)
        {
            caret = cs;
        }
        self.edit_range_at(range, caret, window, cx);
        self.preferred_x = caret_x;
        true
    }

    /// Moves or extends selection by one word across unit boundaries
    /// (`Ctrl+Left`/`Ctrl+Right`, or `Alt+Left`/`Alt+Right` on macOS).
    pub fn navigate_word(
        &mut self,
        left: bool,
        extend_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.input.read(cx).is_composing() {
            return false;
        }
        if extend_selection && let Some((anchor, head)) = self.doc_selection {
            let new_head = if left {
                prev_word_offset(&self.text, head)
            } else {
                next_word_offset(&self.text, head)
            };
            self.preferred_x = None;
            self.preferred_col = None;
            self.apply_keyboard_selection(anchor, new_head, window, cx);
            return true;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        let (len, cursor, sel, prefix_end) = {
            let input = self.input.read(cx);
            let pe = input.tokens().first().and_then(|span| {
                super::live_tokens::is_block_prefix_token_id(span.token().id())
                    .then_some(span.range().end)
            });
            (
                input.value().len(),
                input.cursor(),
                input.selected_range(),
                pe,
            )
        };
        if !extend_selection && !sel.is_empty() {
            return false;
        }
        let at_left_edge = left
            && (cursor == 0
                || (self.display_mode == super::DisplayMode::LivePreview
                    && prefix_end == Some(cursor)));
        let at_right_edge = !left && cursor == len;
        if !at_left_edge && !at_right_edge {
            return false;
        }
        if extend_selection {
            let local_anchor = if cursor == sel.start {
                sel.end
            } else {
                sel.start
            };
            let anchor = active.start + local_anchor;
            let cur_doc = active.start + cursor;
            let new_head = if left {
                prev_word_offset(&self.text, cur_doc)
            } else {
                next_word_offset(&self.text, cur_doc)
            };
            self.preferred_x = None;
            self.preferred_col = None;
            // Keep selection inside `self.input` when the word boundary stays
            // within the active unit (e.g. `Ctrl+Shift+Left` from `cs` into `-`).
            if new_head >= active.start && new_head <= active.end {
                let local_head = new_head - active.start;
                let (s, e) = if local_head <= local_anchor {
                    (local_head, local_anchor)
                } else {
                    (local_anchor, local_head)
                };
                self.clear_input_tokens(cx);
                self.input.update(cx, |input, cx| {
                    input.set_selected_range_with_direction(s..e, local_head < local_anchor, cx);
                    input.focus(window, cx);
                });
                self.sync_live_tokens(cx);
                return true;
            }
            self.apply_keyboard_selection(anchor, new_head, window, cx);
            return true;
        }
        if at_left_edge {
            if let Some(prev) = self
                .units
                .iter()
                .rposition(|u| u.range.end < active.start)
                .and_then(|idx| self.skip_folded_unit(idx, true))
            {
                if self.is_structured_frontmatter_unit(prev, cx) {
                    return self.focus_title(None, true, window, cx);
                }
                let range = self.units[prev].range.clone();
                self.last_block = prev;
                if self.units[prev].kind == LiveUnitKind::Table
                    && let Some(table) = parse_gfm_table(&self.text[range.clone()])
                {
                    self.edit_table_cell_in_range_at(
                        range,
                        table.row_count().saturating_sub(1),
                        table.col_count().saturating_sub(1),
                        true,
                        window,
                        cx,
                    );
                } else {
                    self.edit_range(range, true, window, cx);
                }
                return true;
            }
            return false;
        }
        if let Some(next) = self
            .units
            .iter()
            .position(|u| u.range.start > active.end)
            .and_then(|idx| self.skip_folded_unit(idx, false))
        {
            let range = self.units[next].range.clone();
            let next_kind = self.units[next].kind.clone();
            self.last_block = next;
            if next_kind == LiveUnitKind::Table {
                self.edit_table_cell_in_range_at(range, 0, 0, false, window, cx);
            } else if self.display_mode == super::DisplayMode::LivePreview
                && let Some(cs) = self
                    .text
                    .get(range.clone())
                    .and_then(|s| live_block_prefix_end(&next_kind, s))
            {
                self.edit_range_at(range, cs, window, cx);
            } else {
                self.edit_range(range, false, window, cx);
            }
            return true;
        }
        false
    }

    /// Merges with the adjacent unit when `Ctrl+Backspace`/`Ctrl+Delete` (or
    /// `Alt+Backspace`/`Alt+Delete` on macOS) is pressed at a unit edge.
    pub fn delete_word_at_boundary(
        &mut self,
        backward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active.is_none() || self.active_table.is_some() {
            return false;
        }
        let (len, cursor, has_sel, composing) = {
            let input = self.input.read(cx);
            (
                input.value().len(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_sel {
            return false;
        }
        if backward && cursor == 0 {
            self.merge_backward(window, cx)
        } else if !backward && cursor == len {
            self.merge_forward(window, cx)
        } else {
            false
        }
    }

    /// Moves to the previous unit when pressing Left at offset 0, or the next
    /// unit when pressing Right at the end of the active unit.
    pub fn navigate_horizontal(
        &mut self,
        left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (len, cursor, has_selection, composing) = {
            let input = self.input.read(cx);
            (
                input.value().len(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection {
            return false;
        }
        if let Some(cell) = self.active_table.clone() {
            if cell.table_range.end > self.text.len() {
                return false;
            }
            let Some(table) = parse_gfm_table(&self.text[cell.table_range.clone()]) else {
                return false;
            };
            let rows = table.row_count();
            let cols = table.col_count();
            if left && cursor == 0 {
                if cell.col > 0 {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row,
                        cell.col - 1,
                        true,
                        window,
                        cx,
                    );
                    return true;
                }
                if cell.row > 0 {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row - 1,
                        cols - 1,
                        true,
                        window,
                        cx,
                    );
                    return true;
                }
                if let Some(prev) = self
                    .units
                    .iter()
                    .rposition(|unit| unit.range.end < cell.table_range.start)
                {
                    if self.is_structured_frontmatter_unit(prev, cx) {
                        self.active_table = None;
                        if self.enter_properties_from_body(false, true, window, cx) {
                            return true;
                        }
                        return self.focus_title(None, true, window, cx);
                    }
                    self.active_table = None;
                    let range = self.units[prev].range.clone();
                    self.last_block = prev;
                    self.edit_range(range, true, window, cx);
                    return true;
                }
                self.active_table = None;
                return self.focus_title(None, true, window, cx);
            } else if !left && cursor == len {
                if cell.col + 1 < cols {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row,
                        cell.col + 1,
                        false,
                        window,
                        cx,
                    );
                    return true;
                }
                if cell.row + 1 < rows {
                    self.edit_table_cell_in_range_at(
                        cell.table_range,
                        cell.row + 1,
                        0,
                        false,
                        window,
                        cx,
                    );
                    return true;
                }
                if let Some(next) = self
                    .units
                    .iter()
                    .position(|unit| unit.range.start > cell.table_range.end)
                {
                    self.active_table = None;
                    let range = self.units[next].range.clone();
                    self.last_block = next;
                    self.edit_range(range, false, window, cx);
                    return true;
                }
            }
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        if left && cursor == 0 {
            if let Some(prev) = self
                .units
                .iter()
                .rposition(|unit| unit.range.end < active.start)
                .and_then(|idx| self.skip_folded_unit(idx, true))
            {
                if self.is_structured_frontmatter_unit(prev, cx) {
                    if self.enter_properties_from_body(false, true, window, cx) {
                        return true;
                    }
                    return self.focus_title(None, true, window, cx);
                }
                let range = self.units[prev].range.clone();
                self.last_block = prev;
                if self.units[prev].kind == LiveUnitKind::Table
                    && let Some(table) = parse_gfm_table(&self.text[range.clone()])
                {
                    self.edit_table_cell_in_range_at(
                        range,
                        table.row_count().saturating_sub(1),
                        table.col_count().saturating_sub(1),
                        true,
                        window,
                        cx,
                    );
                } else {
                    self.edit_range(range, true, window, cx);
                }
                return true;
            }
            return self.focus_title(None, true, window, cx);
        } else if !left
            && cursor == len
            && let Some(next) = self
                .units
                .iter()
                .position(|unit| unit.range.start > active.end)
                .and_then(|idx| self.skip_folded_unit(idx, false))
        {
            let range = self.units[next].range.clone();
            let next_kind = self.units[next].kind.clone();
            self.last_block = next;
            if next_kind == LiveUnitKind::Table {
                self.edit_table_cell_in_range_at(range, 0, 0, false, window, cx);
            } else if self.display_mode == super::DisplayMode::LivePreview
                && let Some(cs) = self
                    .text
                    .get(range.clone())
                    .and_then(|s| live_block_prefix_end(&next_kind, s))
            {
                self.edit_range_at(range, cs, window, cx);
            } else {
                self.edit_range(range, false, window, cx);
            }
            return true;
        }
        false
    }

    /// Merges the active line/unit with the previous unit when Backspace is
    /// pressed at offset 0 (removing the single newline separator between them).
    pub fn merge_backward(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.editor.read(cx).editable() {
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        let (value, cursor, has_selection, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection || cursor != 0 {
            return false;
        }
        let Some(prev_idx) = self
            .units
            .iter()
            .rposition(|unit| unit.range.end < active.start)
        else {
            return false;
        };
        let prev = self.units[prev_idx].clone();
        if matches!(prev.kind, LiveUnitKind::FrontMatter | LiveUnitKind::Table) {
            return false;
        }
        let join_caret = prev.range.len();
        self.record_undo(active.start);
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..prev.range.end]);
        next.push_str(&value);
        next.push_str(&self.text[active.end..]);
        let new_end = prev.range.end + value.len();
        self.set_text_local(next);
        self.push_text_to_editor(Some((prev.range.end..active.end, &value)), window, cx);
        self.last_block = prev_idx;
        self.edit_range_at(prev.range.start..new_end, join_caret, window, cx);
        true
    }

    /// Merges the active line/unit with the next unit when Delete is pressed
    /// at the end of the active unit.
    pub fn merge_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.editor.read(cx).editable() {
            return false;
        }
        let Some(active) = self.active.clone() else {
            return false;
        };
        let (value, cursor, has_selection, composing) = {
            let input = self.input.read(cx);
            (
                input.value().to_string(),
                input.cursor(),
                !input.selected_range().is_empty(),
                input.is_composing(),
            )
        };
        if composing || has_selection || cursor != value.len() {
            return false;
        }
        let Some(next_idx) = self
            .units
            .iter()
            .position(|unit| unit.range.start > active.end)
        else {
            return false;
        };
        let next_unit = self.units[next_idx].clone();
        if matches!(
            next_unit.kind,
            LiveUnitKind::FrontMatter | LiveUnitKind::Table
        ) {
            return false;
        }
        let join_caret = value.len();
        self.record_undo(active.end);
        let mut next = String::with_capacity(self.text.len());
        next.push_str(&self.text[..active.start]);
        next.push_str(&value);
        next.push_str(&self.text[next_unit.range.start..]);
        let new_end = active.start + value.len() + next_unit.range.len();
        self.set_text_local(next);
        self.push_text_to_editor(
            Some((active.start..next_unit.range.start, &value)),
            window,
            cx,
        );
        self.edit_range_at(active.start..new_end, join_caret, window, cx);
        true
    }

    /// If `unit_idx` is hidden inside a folded heading or parent list item,
    /// returns `Some((fold_header_idx, fold_end_idx))` where
    /// `(fold_header_idx + 1)..=fold_end_idx` are hidden.
    pub(super) fn folded_range_containing(&self, unit_idx: usize) -> Option<(usize, usize)> {
        if self.folded_starts.is_empty() || unit_idx >= self.units.len() {
            return None;
        }
        let mut hidden: Option<(usize, usize)> = None;
        for (idx, unit) in self.units.iter().enumerate() {
            if idx == unit_idx {
                return hidden;
            }
            if let Some((_, end_idx)) = hidden
                && idx <= end_idx
            {
                continue;
            }
            hidden = None;
            if self.folded_starts.contains(&unit.range.start)
                && let Some(end_idx) = fold_end_index(&self.units, idx)
            {
                hidden = Some((idx, end_idx));
            }
        }
        None
    }

    /// Returns `Some(visible_idx)` skipping past any folded section containing
    /// `idx` (to `fold_hdr` when moving upward, or `fold_end + 1` when moving
    /// downward).
    pub(super) fn skip_folded_unit(&self, idx: usize, up: bool) -> Option<usize> {
        if idx >= self.units.len() {
            return None;
        }
        if let Some((fold_hdr, fold_end)) = self.folded_range_containing(idx) {
            if up {
                Some(fold_hdr)
            } else {
                (fold_end + 1 < self.units.len()).then_some(fold_end + 1)
            }
        } else {
            Some(idx)
        }
    }

    pub(super) fn edit_range_at(
        &mut self,
        range: Range<usize>,
        caret: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor.read(cx).editable() {
            return;
        }
        let source = self.text[range.clone()].to_owned();
        let caret = boundary(&source, caret);
        self.preferred_col = None;
        self.preferred_x = None;
        self.doc_selection = None;
        self.active_table = None;
        self.table_menu = None;
        self.props_edit = None;
        self.props_menu = None;
        let doc_cursor = range.start + caret;
        self.last_click_offset = Some(doc_cursor);
        self.active = Some(range);
        self.scroll_to_caret.set(true);
        self.input.update(cx, |input, cx| {
            input.set_value(source.clone(), window, cx);
            let (line, column) = line_and_column(&source, caret);
            input.set_cursor_position(Position::new(line, column), window, cx);
            input.focus(window, cx);
        });
        if self.editor.read(cx).nvim_is_insert() {
            self.editor.update(cx, |editor, cx| {
                editor.sync_body_cursor_offset(doc_cursor, window, cx);
            });
        }
        self.decorate(cx);
        cx.notify();
    }
}

/// Returns `(visual_row, visual_rows)` for `input`'s current caret, using the
/// painted `cursor_layout()` vertical coordinate so soft-wrap `line_end_affinity`
/// (e.g. pressing `End` on visual row 0) reports the exact visual row.
pub(super) fn active_visual_row(
    input: &gpui_kit::component::input::TextareaState,
) -> (usize, usize) {
    let dm = input.display_map();
    let visual_rows = dm.display_row_count().max(1);
    if visual_rows == 1 {
        return (0, 1);
    }
    let cursor = input.cursor().min(input.value().len());
    let row_false = dm.offset_to_display_row(cursor, false).min(visual_rows - 1);
    let row_true = dm.offset_to_display_row(cursor, true).min(visual_rows - 1);
    if let (Some((caret, lh)), Some(tb)) = (input.cursor_layout(), input.text_bounds()) {
        let lh_f = f32::from(lh).max(1.0);
        let rel_y = f32::from(caret.top() - tb.top()).max(0.0);
        let row = ((rel_y / lh_f).round() as usize).min(visual_rows - 1);
        // Guard against stale pre-render `cursor_layout()` across back-to-back
        // keystrokes before a frame paints.
        if row == row_false || row == row_true {
            return (row, visual_rows);
        }
    }
    (row_false, visual_rows)
}

/// Returns the byte offset immediately after a completed Live Preview block
/// prefix (`- `, `1. `, `- [ ] `, `> `, `[^1]: `) so vertical/horizontal
/// navigation landing at the start of the line keeps the prefix rendered.
pub(super) fn live_block_prefix_end(kind: &LiveUnitKind, target: &str) -> Option<usize> {
    let cs = match kind {
        LiveUnitKind::ListItem { content_start, .. }
        | LiveUnitKind::Quote { content_start, .. }
        | LiveUnitKind::FootnoteDef { content_start, .. } => (*content_start).min(target.len()),
        _ => return None,
    };
    if cs > 0 && (target[..cs].ends_with(' ') || target[..cs].ends_with('\t')) {
        Some(cs)
    } else {
        None
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Steps backward from `offset` to the start of the previous word (crossing
/// newlines cleanly).
fn prev_word_offset(text: &str, offset: usize) -> usize {
    let mut i = boundary(text, offset.min(text.len()));
    if i == 0 {
        return 0;
    }
    let mut iter = text[..i].char_indices().rev().peekable();
    // Skip trailing whitespace / newlines first.
    while let Some(&(_, ch)) = iter.peek() {
        if ch.is_whitespace() {
            iter.next();
        } else {
            break;
        }
    }
    let Some((idx, first)) = iter.next() else {
        return 0;
    };
    i = idx;
    let want_word = is_word_char(first);
    while let Some(&(idx, ch)) = iter.peek() {
        if ch.is_whitespace() || is_word_char(ch) != want_word {
            break;
        }
        i = idx;
        iter.next();
    }
    i
}

/// Steps forward from `offset` to the end of the next word (crossing newlines
/// cleanly).
fn next_word_offset(text: &str, offset: usize) -> usize {
    let mut i = boundary(text, offset.min(text.len()));
    if i >= text.len() {
        return text.len();
    }
    let mut iter = text[i..].char_indices().peekable();
    while let Some(&(_, ch)) = iter.peek() {
        if ch.is_whitespace() {
            i += ch.len_utf8();
            iter.next();
        } else {
            break;
        }
    }
    let start_rem = boundary(text, i);
    let mut iter = text[start_rem..].char_indices().peekable();
    let Some(&(_, first)) = iter.peek() else {
        return text.len();
    };
    let want_word = is_word_char(first);
    let mut end = start_rem;
    while let Some(&(rel, ch)) = iter.peek() {
        if ch.is_whitespace() || is_word_char(ch) != want_word {
            break;
        }
        end = start_rem + rel + ch.len_utf8();
        iter.next();
    }
    end
}
