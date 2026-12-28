//! GPUI `Render` / `Focusable` implementation and block rendering for [`RenderedEditor`].

use std::borrow::Cow;
use std::hash::{Hash, Hasher as _};

use super::*;

#[derive(Clone, Copy)]
struct RowBuildCtx {
    is_source: bool,
    show_rel: bool,
    show_abs: bool,
    active_line: usize,
    active_code_block: Option<usize>,
}

#[derive(Clone, Copy, Default)]
struct PreSyncRevealBounds {
    active: Option<Bounds<Pixels>>,
    find_match: Option<Bounds<Pixels>>,
    selection_head: Option<Bounds<Pixels>>,
}

fn code_block_start_of(kind: &LiveUnitKind) -> Option<usize> {
    match kind {
        LiveUnitKind::CodeFenceOpen { block_start, .. }
        | LiveUnitKind::CodeLine { block_start, .. }
        | LiveUnitKind::CodeFenceClose { block_start } => Some(*block_start),
        _ => None,
    }
}

fn active_input_style(
    active_kind: &Option<LiveUnitKind>,
    value: &str,
    is_source: bool,
) -> ActiveBlockStyle {
    match active_kind {
        Some(
            LiveUnitKind::CodeFenceOpen { .. }
            | LiveUnitKind::CodeLine { .. }
            | LiveUnitKind::CodeFenceClose { .. },
        ) => ActiveBlockStyle::Code,
        Some(LiveUnitKind::FrontMatterLine { .. } | LiveUnitKind::FrontMatter) => {
            ActiveBlockStyle::FrontMatter
        }
        Some(LiveUnitKind::TableLine) => ActiveBlockStyle::Table,
        Some(LiveUnitKind::Rule) if is_source => ActiveBlockStyle::Code,
        _ => active_block_style(value),
    }
}

impl<B: Hooks> Focusable for RenderedEditor<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Hooks> EventEmitter<Scrolled> for RenderedEditor<B> {}

impl<B: Hooks> Render for RenderedEditor<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.editor.read(cx).is_pending() {
            return self.render_loading_state(cx);
        }

        let doc_editable = self.editor.read(cx).editable();
        let editable = !self.read_only && doc_editable;
        let is_source = self.display_mode.is_source();
        let chain_name = if is_source { "source" } else { "rendered" };

        self.sync_nvim_viewport(window, cx);
        let (row_ctx, pre_sync_reveal) = self.sync_display_items(doc_editable, editable, cx);
        self.resolve_pending_list_reveals(pre_sync_reveal);
        self.sync_post_render_state(window, cx);

        let empty = self.units.is_empty() && self.active.is_none();
        let drag_listener_canvas = self.render_drag_listener_canvas(cx);
        let scroll_sync_canvas = self.render_scroll_sync_canvas(cx);
        let viewport_narrow = window.viewport_size().width < px(640.);

        // Anchor the `"rendered-body"` / `"source-body"` accessibility container
        // on the first body row when near the top of the document, or on the top
        // visible body row when scrolled further down so `find_by_label` always
        // resolves to a mounted body row.
        let last_body_ix = self.display_rows.len().saturating_sub(2).max(1);
        let scroll_top_ix = self.list_state.logical_scroll_top().item_ix;
        let anchor_body_ix = if scroll_top_ix <= 1 {
            1
        } else {
            scroll_top_ix.min(last_body_ix)
        };

        let weak = cx.entity().downgrade();
        let list_element = list(self.list_state.clone(), move |ix, window, cx| {
            weak.update(cx, |this, cx| {
                this.render_virtual_row(ix, anchor_body_ix, row_ctx, window, cx)
            })
            .unwrap_or_else(|_| div().into_any_element())
        })
        .size_full()
        .when(viewport_narrow, |this| this.px_6())
        .when(!viewport_narrow, |this| this.px_8());

        let scroll_area = div()
            .id("rendered-editor")
            .test_support()
            .key_context("RenderedEditor")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !this.read_only && this.editor.read(cx).editable() {
                    this.handle_nvim_key(event, window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Undo, window, cx| {
                if !this.editor.read(cx).nvim_ready() && this.undo(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Redo, window, cx| {
                if !this.editor.read(cx).nvim_ready() && this.redo(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                if !this.list_state.viewport_bounds().contains(&event.position) {
                    let line_h = window.rem_size() * 1.5;
                    let dy = event.delta.pixel_delta(line_h).y;
                    if dy != px(0.) {
                        this.pending_scroll_fraction.set(None);
                        this.list_state.scroll_by(-dy);
                        cx.defer_in(window, |_, _, cx| cx.emit(Scrolled));
                        cx.notify();
                    }
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.begin_pointer_selection(event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_mouse_drag(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.finish_mouse_drag(cx);
                }),
            )
            .relative()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .themed(&editor_chain(chain_name), cx)
            .child(drag_listener_canvas)
            .child(
                v_flex()
                    .id(if self.read_only {
                        "preview-content"
                    } else if is_source {
                        "source-content"
                    } else {
                        "rendered-content"
                    })
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(rems(crate::shared::panes::READABLE_WITH_MARGINS))
                    .gap_0()
                    .themed(&content_chain(chain_name), cx)
                    .child(list_element),
            )
            .child(scroll_sync_canvas)
            .when(empty && editable, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        let end = this.text.len();
                        this.edit_range(0..end, true, window, cx)
                    }),
                )
            });

        div()
            .relative()
            .size_full()
            .child(scroll_area)
            .vertical_scrollbar(&self.list_state)
            .children(self.render_find_bar(cx))
            .children(self.editor.read(cx).render_nvim_cmdline(cx))
    }
}

impl<B: Hooks> RenderedEditor<B> {
    fn render_loading_state(&self, cx: &App) -> Div {
        div().relative().size_full().child(
            div()
                .id("rendered-editor")
                .test_support()
                .key_context("RenderedEditor")
                .track_focus(&self.focus)
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .themed(&editor_chain("rendered"), cx)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().color(cx.theme().muted_foreground))
                        .child(tr("editor.loading")),
                ),
        )
    }

    fn sync_nvim_viewport(&self, window: &mut Window, cx: &Context<Self>) {
        if self.editor.read(cx).nvim_ready() && self.is_focused(window, cx) {
            let input = self.input.read(cx);
            if let Some(row_bounds) = input.row_bounds(0) {
                let line_h = input
                    .range_to_bounds(&(0..0))
                    .map_or(px(22.), |b| b.size.height);
                let (cols, rows) = crate::shared::nvim::display_motion::estimate_viewport_cells(
                    row_bounds.size.width.max(px(120.)),
                    window.viewport_size().height,
                    line_h,
                );
                self.editor.read(cx).set_nvim_viewport(cols, rows);
            }
        }
    }

    /// Synchronizes `self.display_rows` and `self.list_state` with minimal
    /// incremental `splice_focusable` / `remeasure_items` operations so
    /// untouched row measurements and scroll anchors stay intact.
    fn sync_display_items(
        &mut self,
        doc_editable: bool,
        editable: bool,
        cx: &Context<Self>,
    ) -> (RowBuildCtx, PreSyncRevealBounds) {
        let is_source = self.display_mode.is_source();
        let show_abs = is_source && self.show_line_numbers;
        let (show_rel, active_line) = {
            let ed = self.editor.read(cx);
            (
                ed.nvim_ready() && ed.relative_line_numbers(),
                ed.nvim_state().line.max(1),
            )
        };
        let active_code_block = self.active_code_block_start();
        let row_ctx = RowBuildCtx {
            is_source,
            show_rel,
            show_abs,
            active_line,
            active_code_block,
        };
        let show_draft_props = !is_source
            && !self.read_only
            && self.props_edit == Some(super::ActivePropEdit::AddKey)
            && !self
                .units
                .first()
                .is_some_and(|u| u.kind == LiveUnitKind::FrontMatter);
        let find_match_unit = self
            .active_find_match()
            .and_then(|m| self.unit_index_for_byte(m.start));
        let selection_head_unit = self
            .doc_selection
            .and_then(|(_, h)| self.unit_index_for_byte(h));

        let meta = DisplaySyncMeta {
            text_version: self.text_version,
            ui_revision: self.ui_revision,
            doc_editable,
            editable,
            is_source,
            show_rel,
            show_abs,
            active_line: if show_rel { active_line } else { 0 },
            show_draft_props,
            active_range: self.active.clone(),
            active_table_range: self.active_table.as_ref().map(|c| c.table_range.clone()),
            props_editing: self.props_edit.is_some(),
            find_match_unit,
            selection_head_unit,
        };
        if self.last_display_meta.as_ref() == Some(&meta)
            && self.list_state.item_count() == self.display_rows.len()
        {
            return (row_ctx, PreSyncRevealBounds::default());
        }

        let cap = self.units.len() + 3;
        let mut new_rows = Vec::with_capacity(cap);
        let mut new_hashes = Vec::with_capacity(cap);
        let mut new_focus: Vec<Option<FocusHandle>> = Vec::with_capacity(cap);
        let mut new_active_ix = None;

        // 1. Header item (title + optional read-only notice + optional draft property row)
        let header_editing_draft_props = show_draft_props && self.props_edit.is_some();
        new_rows.push(DisplayRow::Header {
            doc_editable,
            editable,
            show_draft_props,
        });
        new_hashes.push(hash_row_tuple(&(
            0u8,
            doc_editable,
            editable,
            show_draft_props,
            header_editing_draft_props,
        )));
        new_focus.push(if header_editing_draft_props {
            Some(self.props_input.focus_handle(cx))
        } else {
            Some(self.editor.read(cx).title_input().focus_handle(cx))
        });

        // 2. Document body items
        let active = self.active.clone();
        let active_start_line = active
            .as_ref()
            .map(|r| self.start_line_at_byte(r.start))
            .unwrap_or(active_line);
        let input_focus = self.input.focus_handle(cx);
        let mut input_shown = false;
        let mut hidden_until: Option<usize> = None;

        if self.units.is_empty() && active.is_none() {
            new_rows.push(DisplayRow::EmptyBody);
            new_hashes.push(hash_row_tuple(&(3u8, is_source)));
            new_focus.push(None);
        } else {
            for (index, unit) in self.units.iter().enumerate() {
                let overlaps = active
                    .as_ref()
                    .is_some_and(|active_r| unit_overlaps_active(unit, active_r));
                if overlaps {
                    if !input_shown {
                        let active_range = active.clone().unwrap_or_else(|| unit.range.clone());
                        let active_embed_rev = if matches!(unit.kind, LiveUnitKind::Embed(_)) {
                            self.ui_revision
                        } else {
                            0
                        };
                        new_active_ix = Some(new_rows.len());
                        new_rows.push(DisplayRow::ActiveInput {
                            range: active_range.clone(),
                            start_line: active_start_line,
                        });
                        new_hashes.push(hash_row_tuple(&(
                            1u8,
                            self.text.get(active_range).unwrap_or(""),
                            is_source,
                            if show_rel || show_abs {
                                active_start_line
                            } else {
                                0
                            },
                            if show_rel { active_line } else { 0 },
                            active_embed_rev,
                        )));
                        new_focus.push(Some(input_focus.clone()));
                        input_shown = true;
                    }
                    continue;
                }
                if let Some(until) = hidden_until
                    && index <= until
                {
                    continue;
                }
                if let Some(active_range) = &active
                    && !input_shown
                    && unit.range.start >= active_range.end
                {
                    new_active_ix = Some(new_rows.len());
                    new_rows.push(DisplayRow::ActiveInput {
                        range: active_range.clone(),
                        start_line: active_start_line,
                    });
                    new_hashes.push(hash_row_tuple(&(
                        1u8,
                        self.text.get(active_range.clone()).unwrap_or(""),
                        is_source,
                        if show_rel || show_abs {
                            active_start_line
                        } else {
                            0
                        },
                        if show_rel { active_line } else { 0 },
                    )));
                    new_focus.push(Some(input_focus.clone()));
                    input_shown = true;
                }

                let is_folded = self.folded_starts.contains(&unit.range.start);
                let callout_collapsed = matches!(unit.kind, LiveUnitKind::Callout { .. })
                    .then(|| self.callout_collapsed.get(&unit.range.start).copied())
                    .flatten();
                let in_active_code_block =
                    code_block_start_of(&unit.kind).is_some_and(|bs| active_code_block == Some(bs));
                let is_active_table = self
                    .active_table
                    .as_ref()
                    .is_some_and(|c| c.table_range == unit.range);
                if is_active_table {
                    new_active_ix = Some(new_rows.len());
                }
                let unit_line = self.unit_start_lines.get(index).copied().unwrap_or(1);
                let gutter_key = if show_rel {
                    unit_line.abs_diff(active_line)
                } else if show_abs {
                    unit_line
                } else {
                    0
                };
                let extra_ui = match &unit.kind {
                    LiveUnitKind::FrontMatter => {
                        (self.props_collapsed as u64)
                            | ((self.props_menu.is_some() as u64) << 1)
                            | ((self.props_types.len() as u64) << 2)
                            | ((self.props_edit.is_some() as u64) << 3)
                    }
                    LiveUnitKind::Embed(_) => self.ui_revision,
                    LiveUnitKind::Table => {
                        (is_active_table as u64) | ((self.table_menu.is_some() as u64) << 1)
                    }
                    _ => 0,
                };
                new_rows.push(DisplayRow::Unit { unit_index: index });
                new_hashes.push(hash_row_tuple(&(
                    2u8,
                    self.text.get(unit.range.clone()).unwrap_or(""),
                    std::mem::discriminant(&unit.kind),
                    is_source,
                    is_folded,
                    callout_collapsed,
                    in_active_code_block,
                    find_match_unit == Some(index),
                    selection_head_unit == Some(index),
                    gutter_key,
                    extra_ui,
                )));
                let unit_focus = if is_active_table {
                    Some(input_focus.clone())
                } else if index == 0
                    && unit.kind == LiveUnitKind::FrontMatter
                    && self.props_edit.is_some()
                    && !show_draft_props
                {
                    Some(self.props_input.focus_handle(cx))
                } else {
                    None
                };
                new_focus.push(unit_focus);

                if is_folded && let Some(end_idx) = fold_end_index(&self.units, index) {
                    hidden_until = Some(hidden_until.map_or(end_idx, |cur| cur.max(end_idx)));
                }
            }

            if let Some(active_range) = &active
                && !input_shown
            {
                new_active_ix = Some(new_rows.len());
                new_rows.push(DisplayRow::ActiveInput {
                    range: active_range.clone(),
                    start_line: active_start_line,
                });
                new_hashes.push(hash_row_tuple(&(
                    1u8,
                    self.text.get(active_range.clone()).unwrap_or(""),
                    is_source,
                    if show_rel || show_abs {
                        active_start_line
                    } else {
                        0
                    },
                    if show_rel { active_line } else { 0 },
                )));
                new_focus.push(Some(input_focus));
            }
        }

        // 3. Tail item (bottom padding + clickable append-block canvas)
        new_rows.push(DisplayRow::Tail { editable });
        new_hashes.push(hash_row_tuple(&(4u8, editable)));
        new_focus.push(None);

        let old_len = self.display_row_hashes.len();
        let new_len = new_hashes.len();
        let pre_sync_reveal = if old_len == new_len && self.list_state.item_count() == old_len {
            PreSyncRevealBounds {
                active: new_active_ix.and_then(|ix| self.list_state.bounds_for_item(ix)),
                find_match: find_match_unit
                    .and_then(|u_ix| {
                        new_rows.iter().position(|row| match row {
                            DisplayRow::Unit { unit_index } => *unit_index == u_ix,
                            DisplayRow::ActiveInput { range, .. } => {
                                self.units.get(u_ix).is_some_and(|u| {
                                    unit_overlaps_active(u, range) || *range == u.range
                                })
                            }
                            _ => false,
                        })
                    })
                    .and_then(|ix| self.list_state.bounds_for_item(ix)),
                selection_head: selection_head_unit
                    .and_then(|u_ix| {
                        new_rows.iter().position(|row| match row {
                            DisplayRow::Unit { unit_index } => *unit_index == u_ix,
                            DisplayRow::ActiveInput { range, .. } => {
                                self.units.get(u_ix).is_some_and(|u| {
                                    unit_overlaps_active(u, range) || *range == u.range
                                })
                            }
                            _ => false,
                        })
                    })
                    .and_then(|ix| self.list_state.bounds_for_item(ix)),
            }
        } else {
            PreSyncRevealBounds::default()
        };

        if old_len == 0
            || self.list_state.item_count() != old_len
            || self.display_row_focus.len() != old_len
        {
            self.list_state
                .splice_focusable(0..self.list_state.item_count(), new_focus.iter().cloned());
        } else if old_len == new_len {
            let prev_scroll_top = self.list_state.logical_scroll_top();
            let mut i = 0;
            while i < old_len {
                if self.display_row_focus[i] != new_focus[i] {
                    let start = i;
                    i += 1;
                    while i < old_len && self.display_row_focus[i] != new_focus[i] {
                        i += 1;
                    }
                    self.list_state
                        .splice_focusable(start..i, new_focus[start..i].iter().cloned());
                    if (start..i).contains(&prev_scroll_top.item_ix)
                        && (prev_scroll_top.item_ix != 0 || prev_scroll_top.offset_in_item > px(0.))
                    {
                        self.restore_scroll_top(prev_scroll_top);
                    }
                } else if self.display_row_hashes[i] != new_hashes[i] {
                    let start = i;
                    i += 1;
                    while i < old_len
                        && self.display_row_focus[i] == new_focus[i]
                        && self.display_row_hashes[i] != new_hashes[i]
                    {
                        i += 1;
                    }
                    self.list_state.remeasure_items(start..i);
                } else {
                    i += 1;
                }
            }
        } else {
            let prev_scroll_top = self.list_state.logical_scroll_top();
            let mut prefix = 0;
            while prefix < old_len
                && prefix < new_len
                && self.display_row_hashes[prefix] == new_hashes[prefix]
                && self.display_row_focus[prefix] == new_focus[prefix]
            {
                prefix += 1;
            }
            let mut suffix = 0;
            while suffix < (old_len - prefix)
                && suffix < (new_len - prefix)
                && self.display_row_hashes[old_len - 1 - suffix] == new_hashes[new_len - 1 - suffix]
                && self.display_row_focus[old_len - 1 - suffix] == new_focus[new_len - 1 - suffix]
            {
                suffix += 1;
            }
            let old_range = prefix..(old_len - suffix);
            let repl_slice = &new_focus[prefix..(new_len - suffix)];
            if !old_range.is_empty() || !repl_slice.is_empty() {
                let anchor_clobbered = old_range.contains(&prev_scroll_top.item_ix)
                    && (prev_scroll_top.item_ix != 0 || prev_scroll_top.offset_in_item > px(0.));
                self.list_state
                    .splice_focusable(old_range.clone(), repl_slice.iter().cloned());
                if anchor_clobbered && new_len > 0 {
                    let same_unit_at_prev = matches!(
                        (
                            self.display_rows.get(prev_scroll_top.item_ix),
                            new_rows.get(prev_scroll_top.item_ix),
                        ),
                        (
                            Some(DisplayRow::Unit { unit_index: a }),
                            Some(DisplayRow::Unit { unit_index: b }),
                        ) if a == b
                    );
                    let target_ix =
                        if prev_scroll_top.item_ix == old_range.start || same_unit_at_prev {
                            prev_scroll_top.item_ix.min(new_len - 1)
                        } else {
                            let delta = new_len as isize - old_len as isize;
                            (prev_scroll_top.item_ix as isize + delta)
                                .clamp(old_range.start as isize, (new_len - 1) as isize)
                                as usize
                        };
                    let keep_offset = prev_scroll_top.item_ix == old_range.start
                        || same_unit_at_prev
                        || target_ix != old_range.start;
                    self.restore_scroll_top(ListOffset {
                        item_ix: target_ix,
                        offset_in_item: if keep_offset {
                            prev_scroll_top.offset_in_item
                        } else {
                            px(0.)
                        },
                    });
                }
            }
        }

        self.display_rows = new_rows;
        self.display_row_hashes = new_hashes;
        self.display_row_focus = new_focus;
        self.active_list_ix = new_active_ix;
        self.last_display_meta = Some(meta);
        (row_ctx, pre_sync_reveal)
    }

    fn restore_scroll_top(&self, target: ListOffset) {
        self.list_state.scroll_to(target);
        if target.offset_in_item > px(0.) && target.item_ix < self.list_state.item_count() {
            self.list_state
                .remeasure_items(target.item_ix..target.item_ix + 1);
        }
    }

    fn resolve_pending_list_reveals(&self, pre_sync: PreSyncRevealBounds) {
        if self.scroll_to_caret.get()
            && let Some(ix) = self.active_list_ix
        {
            self.reveal_list_item_if_needed(ix, pre_sync.active);
        }
        if self.scroll_to_find_match.get()
            && let Some(m) = self.active_find_match()
            && let Some(u_ix) = self.unit_index_for_byte(m.start)
            && let Some(ix) = self.list_ix_for_unit(u_ix)
        {
            self.reveal_list_item_if_needed(ix, pre_sync.find_match);
        }
        if self.scroll_to_selection_head.get()
            && let Some((_, head)) = self.doc_selection
            && let Some(u_ix) = self.unit_index_for_byte(head)
            && let Some(ix) = self.list_ix_for_unit(u_ix)
        {
            self.reveal_list_item_if_needed(ix, pre_sync.selection_head);
        }
    }

    fn char_range_for_unit(&mut self, unit_index: usize) -> (usize, usize) {
        if self.carets.is_empty() {
            return (0, 0);
        }
        let ranges = match &self.cached_char_ranges {
            Some((ver, rc)) if *ver == self.text_version && rc.len() == self.units.len() => {
                Rc::clone(rc)
            }
            _ => {
                let computed = Rc::new(unit_char_ranges(&self.text, &self.units));
                self.cached_char_ranges = Some((self.text_version, Rc::clone(&computed)));
                computed
            }
        };
        ranges.get(unit_index).copied().unwrap_or((0, 0))
    }

    fn wrap_body_aria_marker(&self, row: AnyElement, is_source: bool) -> AnyElement {
        div()
            .id(if is_source {
                "source-body"
            } else {
                "rendered-body"
            })
            .test_support()
            .aria_label(tr("editor.text"))
            .w_full()
            .child(row)
            .into_any_element()
    }

    fn render_virtual_row(
        &mut self,
        ix: usize,
        anchor_body_ix: usize,
        row_ctx: RowBuildCtx,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(item) = self.display_rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        match item {
            DisplayRow::Header {
                doc_editable,
                editable,
                show_draft_props,
            } => {
                let header_bottom_slot = self.header_bottom.clone();
                let list_for_header = self.list_state.clone();
                let header_recorder = canvas(
                    |_, _, _| {},
                    move |bounds, _, _, _| {
                        let vp = list_for_header.viewport_bounds();
                        if ix == 0
                            && list_for_header.logical_scroll_top().item_ix == 0
                            && bounds.top() < vp.bottom()
                            && bounds.bottom() > vp.top()
                        {
                            header_bottom_slot.set(Some(bounds.bottom()));
                        }
                    },
                )
                .absolute()
                .inset_0();
                v_flex()
                    .relative()
                    .w_full()
                    .when(window.viewport_size().width < px(640.), |this| this.pt_2())
                    .when(window.viewport_size().width >= px(640.), |this| this.pt_8())
                    .gap_0()
                    .when(!doc_editable, |this| {
                        this.child(crate::shared::editor::read_only_notice(cx))
                    })
                    .child(self.render_title_block(editable, cx))
                    .when(show_draft_props, |this| {
                        this.child(
                            v_flex()
                                .w_full()
                                .pb_3()
                                .mb_3()
                                .border_b_1()
                                .border_color(cx.theme().border)
                                .child(self.render_draft_property_row(cx)),
                        )
                    })
                    .child(header_recorder)
                    .into_any_element()
            }
            DisplayRow::ActiveInput { range, start_line } => {
                let el = self.render_active_input_row(ix, range, start_line, &row_ctx, window, cx);
                if ix == anchor_body_ix {
                    self.wrap_body_aria_marker(el, row_ctx.is_source)
                } else {
                    el
                }
            }
            DisplayRow::Unit { unit_index } => {
                let Some(unit) = self.units.get(unit_index).cloned() else {
                    return div().into_any_element();
                };
                let char_range = self.char_range_for_unit(unit_index);
                let unit_line = self.unit_start_lines.get(unit_index).copied().unwrap_or(1);
                self.current_unit_segments.borrow_mut().clear();
                let mut row = self.render_unit(
                    unit_index,
                    &unit,
                    char_range,
                    row_ctx.active_code_block,
                    window,
                    cx,
                );
                let segments = std::mem::take(&mut *self.current_unit_segments.borrow_mut());
                let has_selection_head = self.doc_selection.is_some_and(|(_, head)| {
                    head >= unit.range.start
                        && (head <= unit.range.end
                            || (unit.range.is_empty() && head == unit.range.start))
                });
                row = self.wrap_unit_hit_recorder(
                    ix,
                    row,
                    unit.range.clone(),
                    false,
                    segments,
                    has_selection_head,
                );
                if let Some(find_match) = self.active_find_match()
                    && unit.range.start <= find_match.start
                    && (find_match.start < unit.range.end
                        || (unit.range.is_empty() && find_match.start == unit.range.start))
                {
                    row = self.wrap_active_find_match(row, cx);
                }
                let el = wrap_line_gutter(
                    row,
                    unit_line,
                    row_ctx.active_line,
                    row_ctx.show_rel,
                    row_ctx.show_abs,
                    cx,
                );
                if ix == anchor_body_ix {
                    self.wrap_body_aria_marker(el, row_ctx.is_source)
                } else {
                    el
                }
            }
            DisplayRow::EmptyBody => self.wrap_body_aria_marker(
                div().w_full().h(px(1.)).into_any_element(),
                row_ctx.is_source,
            ),
            DisplayRow::Tail { editable } => div()
                .w_full()
                .pb_16()
                .when(editable, |this| {
                    this.child(
                        div()
                            .id("rendered-canvas-tail")
                            .h(rems(8.))
                            .w_full()
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.drag_selected {
                                    this.drag_selected = false;
                                    return;
                                }
                                this.append_block(window, cx);
                            })),
                    )
                })
                .into_any_element(),
        }
    }

    fn render_active_input_row(
        &mut self,
        ix: usize,
        active_range: Range<usize>,
        active_start_line: usize,
        row_ctx: &RowBuildCtx,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.current_unit_segments.borrow_mut().clear();
        let row = self.render_input(window, cx);
        let row = self.wrap_unit_hit_recorder(ix, row, active_range, true, Vec::new(), false);
        wrap_line_gutter(
            row,
            active_start_line,
            row_ctx.active_line,
            row_ctx.show_rel,
            row_ctx.show_abs,
            cx,
        )
    }

    /// Renders the deferred top-right language badge and lazy copy button for a
    /// fenced code block onto its `CodeFenceOpen` row, keeping every `CodeLine`
    /// independently virtualizable.
    pub(super) fn render_code_block_overlay(
        &self,
        block_start: usize,
        language: &str,
        show_language: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let copy_btn = div()
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                gpui_kit::component::clipboard::Clipboard::new(ElementId::NamedInteger(
                    "code-block-copy".into(),
                    block_start as u64,
                ))
                .value_fn(move |_, cx| {
                    weak.read_with(cx, |this, _| this.code_block_body(block_start).into())
                        .unwrap_or_default()
                })
                .accessibility_label(tr("common.copy")),
            );
        let lang_owned = show_language.then(|| language.to_owned());
        let overlay = div().relative().size_full().child(
            h_flex()
                .absolute()
                .top(px(4.))
                .right(px(6.))
                .items_center()
                .gap_1()
                .when_some(lang_owned, |this, lang| {
                    this.child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(lang),
                    )
                })
                .child(copy_btn),
        );
        masked_deferred(overlay)
    }

    fn wrap_active_find_match(&self, row: AnyElement, cx: &App) -> AnyElement {
        let scroll_flag = self.scroll_to_find_match.clone();
        let list_state = self.list_state.clone();
        let reveal_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if !scroll_flag.get() {
                    return;
                }
                let viewport = list_state.viewport_bounds();
                if viewport.size.height <= px(1.) {
                    window.refresh();
                    return;
                }
                scroll_flag.set(false);
                let margin = px(56.).min(viewport.size.height / 3.);
                let mut delta = px(0.);
                if bounds.bottom() + margin > viewport.bottom() {
                    delta = (bounds.bottom() + margin) - viewport.bottom();
                } else if bounds.top() - margin < viewport.top() {
                    delta = -((viewport.top()) - (bounds.top() - margin));
                }
                if f32::from(delta).abs() > 0.5 {
                    list_state.scroll_by(delta);
                    window.refresh();
                }
            },
        )
        .absolute()
        .inset_0();
        div()
            .relative()
            .w_full()
            .border_l_2()
            .border_color(cx.theme().warning)
            .child(row)
            .child(reveal_canvas)
            .into_any_element()
    }

    fn sync_post_render_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Views of blocks that are gone are dropped, skipping full-document
        // scanning whenever `self.views` is empty or `text_version` hasn't changed.
        if self.views.is_empty() {
            self.last_views_pruned_version = Some(self.text_version);
        } else if self.last_views_pruned_version != Some(self.text_version) {
            self.last_views_pruned_version = Some(self.text_version);
            let sources: std::collections::HashSet<Cow<'_, str>> = self
                .units
                .iter()
                .filter_map(|u| {
                    let slice = self.text.get(u.range.clone())?;
                    match u.kind {
                        LiveUnitKind::MathBlock => Some(Cow::Owned(format!(
                            "```math\n{}\n```",
                            math_block_body(slice)
                        ))),
                        LiveUnitKind::Code { .. } => Some(Cow::Borrowed(slice)),
                        LiveUnitKind::Paragraph if B::renders_block(slice) => {
                            Some(Cow::Borrowed(slice))
                        }
                        _ => None,
                    }
                })
                .collect();
            self.views
                .retain(|source, _| sources.contains(source.as_str()));
        }

        if self.inline_math_pending.replace(false)
            && self._inline_math_watch.is_none()
            && let Some(renderer) = B::block_renderer(&self.backend, cx)
        {
            let before = renderer.generation();
            self._inline_math_watch = Some(cx.spawn(async move |this, cx| {
                let mut attempts = 0u8;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(60))
                        .await;
                    attempts = attempts.saturating_add(1);
                    if renderer.generation() != before || !renderer.busy() || attempts >= 80 {
                        let _ = this.update(cx, |this, cx| {
                            this._inline_math_watch = None;
                            cx.notify();
                        });
                        return;
                    }
                }
            }));
        }

        // The placeholders follow the interface's language: this view's,
        // and those of the document's title and text it shows.
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.editor
                .update(cx, |editor, cx| editor.follow_language(window, cx));
        }
    }

    fn render_scroll_sync_canvas(&self, cx: &Context<Self>) -> AnyElement {
        let list_state = self.list_state.clone();
        let pending_fraction = self.pending_scroll_fraction.clone();
        let last_y = self.last_painted_scroll_y.clone();
        let weak = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                if let Some(frac) = pending_fraction.take() {
                    let range = list_state.max_offset_for_scrollbar().y;
                    if range > px(1.) {
                        let cur = -list_state.scroll_px_offset_for_scrollbar().y;
                        let actual = (cur / range).clamp(0., 1.);
                        if (actual - frac).abs() > 0.005 {
                            list_state.set_offset_from_scrollbar(point(px(0.), -range * frac));
                        }
                    }
                }
                let cur_y = list_state.scroll_px_offset_for_scrollbar().y;
                let prev_y = last_y.replace(cur_y);
                if list_state.is_scrollbar_dragging()
                    && (f32::from(cur_y) - f32::from(prev_y)).abs() > 0.5
                {
                    let weak = weak.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |_, cx| cx.emit(Scrolled));
                    });
                }
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    fn render_drag_listener_canvas(&self, cx: &Context<Self>) -> AnyElement {
        let unit_hits_clear = self.unit_hits.clone();
        let header_bottom_clear = self.header_bottom.clone();
        let entity_for_drag = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                unit_hits_clear.borrow_mut().clear();
                header_bottom_clear.set(None);
                let entity_move = entity_for_drag.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        if phase.bubble() {
                            let _ = entity_move.update(cx, |this, cx| {
                                this.handle_window_drag_move(event.position, window, cx);
                            });
                        }
                    } else if phase.capture() {
                        let _ = entity_move.update(cx, |this, cx| {
                            this.finish_mouse_drag(cx);
                        });
                    }
                });
                let entity_up = entity_for_drag.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase.bubble() {
                        let _ = entity_up.update(cx, |this, cx| {
                            this.finish_mouse_drag(cx);
                        });
                    }
                });
                let entity_exit = entity_for_drag.clone();
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase.capture() {
                        let _ = entity_exit.update(cx, |this, cx| {
                            this.finish_mouse_drag(cx);
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    /// The title above the text, as its first heading: Enter in it goes on to
    /// the text's first line.
    fn render_title_block(&self, editable: bool, cx: &Context<Self>) -> Div {
        let title = self.editor.read(cx).title_input().clone();
        let editor = self.editor.clone();
        div()
            .pb_3()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(move |this, action: &Enter, window, cx| {
                if action.secondary || title.read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                editor.update(cx, |editor, cx| editor.save_now(cx));
                let first_idx = this
                    .units
                    .iter()
                    .enumerate()
                    .find(|(idx, _)| !this.is_structured_frontmatter_unit(*idx, cx))
                    .map(|(idx, _)| idx);
                if let Some(idx) = first_idx {
                    let first = this.units[idx].clone();
                    if first.kind == LiveUnitKind::Table {
                        this.edit_table_cell_in_range_at(first.range, 0, 0, false, window, cx);
                    } else {
                        this.last_block = idx;
                        this.edit_range(first.range, false, window, cx);
                    }
                } else {
                    this.append_block(window, cx);
                }
            }))
            .child(crate::shared::editor::title_field(
                self.editor.read(cx).title_input(),
                editable,
            ))
    }

    /// Wraps a rendered row (or active input row) with a paint-phase geometry
    /// recorder for character-accurate mouse hit-testing and keyboard-selection
    /// auto-scrolling.
    fn wrap_unit_hit_recorder(
        &self,
        ix: usize,
        row: AnyElement,
        range: Range<usize>,
        is_active: bool,
        segments: Vec<TextHitSegment>,
        has_selection_head: bool,
    ) -> AnyElement {
        let unit_hits = self.unit_hits.clone();
        let list_for_hits = self.list_state.clone();
        let scroll_flag = has_selection_head.then(|| self.scroll_to_selection_head.clone());
        let recorder = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let vp = list_for_hits.viewport_bounds();
                let scroll_top_ix = list_for_hits.logical_scroll_top().item_ix;
                let in_viewport =
                    ix >= scroll_top_ix && bounds.top() < vp.bottom() && bounds.bottom() > vp.top();
                if in_viewport {
                    unit_hits.borrow_mut().push(UnitHitEntry {
                        range: range.clone(),
                        bounds,
                        is_active,
                        segments: segments.clone(),
                    });
                }
                if let Some(flag) = &scroll_flag
                    && flag.get()
                    && (vp.size.height <= px(1.) || ix >= scroll_top_ix)
                {
                    if vp.size.height <= px(1.) {
                        window.refresh();
                    } else {
                        flag.set(false);
                        let margin = px(48.).min(vp.size.height / 3.);
                        let mut delta = px(0.);
                        if bounds.bottom() + margin > vp.bottom() {
                            delta = (bounds.bottom() + margin) - vp.bottom();
                        } else if bounds.top() - margin < vp.top() {
                            delta = -((vp.top()) - (bounds.top() - margin));
                        }
                        if f32::from(delta).abs() > 0.5 {
                            list_for_hits.scroll_by(delta);
                            window.refresh();
                        }
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        div()
            .relative()
            .w_full()
            .child(row)
            .child(recorder)
            .into_any_element()
    }

    /// Resolves a `[[Title]]` or `[[Title#Heading]]` wikilink against the
    /// current workspace's documents and opens the matching document.
    pub(super) fn open_wikilink(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (doc_title, _heading) = match target.split_once('#') {
            Some((title, heading)) => (title.trim(), Some(heading.trim())),
            None => (target.trim(), None),
        };
        if doc_title.is_empty() {
            return;
        }
        let workspace = self.editor.read(cx).workspace();
        let reply = self.backend.documents(workspace);
        let title_owned = doc_title.to_owned();
        let fallback_url = target.to_owned();
        crate::shared::backend::settle_in(self, window, cx, reply, move |_, result, window, cx| {
            if let Ok(docs) = result
                && let Some(doc) = docs.iter().find(|doc| {
                    !doc.is_folder()
                        && doc.trashed.is_none()
                        && doc.title.trim().eq_ignore_ascii_case(&title_owned)
                })
            {
                let link = crate::shared::links::document_link(workspace, doc.resource);
                crate::shared::links::activate(&link, window, cx);
            } else {
                crate::shared::links::activate(&fallback_url, window, cx);
            }
        });
    }

    /// Paints `TextDecoration.background_color` quads behind `Textarea` when
    /// the active line has `InlineToken`s, working around `gpui-base 1.1.0`'s
    /// `layout_token_lines` omitting `LineLayout::with_background`.
    ///
    /// Covers Neovim Normal/Replace block cursors, Visual selection, `hlsearch`
    /// matches, comment marks, plugin marks, remote presence selections, and
    /// unfolded/long inline `==highlight==`, `` `code` ``, and `#tag` spans.
    pub(super) fn render_token_bg_layer(&self, cx: &App) -> Option<AnyElement> {
        let state = self.input.read(cx);
        if state.tokens().is_empty()
            || !state
                .decorations()
                .iter()
                .any(|d| d.style.background_color.is_some())
        {
            return None;
        }
        let input = self.input.clone();
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let state = input.read(cx);
                    if state.tokens().is_empty() {
                        return;
                    }
                    let Some(tb) = state.text_bounds() else {
                        return;
                    };
                    let tokens = state.tokens();
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        for deco in state.decorations() {
                            let Some(bg) = deco.style.background_color else {
                                continue;
                            };
                            if deco.range.is_empty() {
                                continue;
                            }
                            if tokens.iter().any(|t| {
                                let tr = t.range();
                                deco.range.start >= tr.start && deco.range.end <= tr.end
                            }) {
                                continue;
                            }
                            let Some(sb) =
                                state.range_to_bounds(&(deco.range.start..deco.range.start))
                            else {
                                continue;
                            };
                            let Some(eb) = state.range_to_bounds(&(deco.range.end..deco.range.end))
                            else {
                                continue;
                            };
                            let lh = sb.size.height.max(px(1.));
                            if (f32::from(sb.origin.y) - f32::from(eb.origin.y)).abs() <= 1.0 {
                                let w = (eb.origin.x - sb.origin.x).max(px(0.));
                                if w > px(0.) {
                                    window
                                        .paint_quad(fill(Bounds::new(sb.origin, size(w, lh)), bg));
                                }
                            } else {
                                let first_w = (tb.right() - sb.origin.x).max(px(0.));
                                if first_w > px(0.) {
                                    window.paint_quad(fill(
                                        Bounds::new(sb.origin, size(first_w, lh)),
                                        bg,
                                    ));
                                }
                                let mid_h = eb.origin.y - (sb.origin.y + lh);
                                if mid_h > px(1.) {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(tb.left(), sb.origin.y + lh),
                                            size(tb.size.width, mid_h),
                                        ),
                                        bg,
                                    ));
                                }
                                let last_w = (eb.origin.x - tb.left()).max(px(0.));
                                if last_w > px(0.) {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(tb.left(), eb.origin.y),
                                            size(last_w, lh),
                                        ),
                                        bg,
                                    ));
                                }
                            }
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    pub(super) fn render_empty_line_nvim_cursor(&self, cx: &App) -> Option<AnyElement> {
        let ed = self.editor.read(cx);
        if !ed.nvim_ready() || matches!(ed.nvim_state().mode, crate::shared::nvim::NvimMode::Insert)
        {
            return None;
        }
        let active = self.active.as_ref()?;
        let st = ed.nvim_state();
        if crate::shared::nvim::block_cursor_byte_range(&self.text, st.line, st.col).is_some() {
            return None;
        }
        let doc_offset = crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, st.line, st.col);
        if doc_offset < active.start || doc_offset > active.end {
            return None;
        }
        let local_offset = doc_offset - active.start;
        let input = self.input.clone();
        let color = cx.theme().primary;
        let is_replace = matches!(st.mode, crate::shared::nvim::NvimMode::Replace);
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let Some(at) = input
                        .read(cx)
                        .range_to_bounds(&(local_offset..local_offset))
                    else {
                        return;
                    };
                    let cursor_bounds = if is_replace {
                        Bounds::new(
                            point(at.origin.x, at.bottom() - px(2.)),
                            size(px(8.), px(2.)),
                        )
                    } else {
                        Bounds::new(at.origin, size(px(8.), at.size.height.max(px(14.))))
                    };
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        window.paint_quad(fill(cursor_bounds, color).corner_radii(px(1.)));
                    });
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    pub(super) fn render_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editable = !self.read_only && self.editor.read(cx).editable();
        if !editable {
            return div().into_any_element();
        }
        let value = self.input.read(cx).value();
        let is_source = self.display_mode.is_source();
        let active_kind = self.active_unit().map(|u| u.kind.clone());
        let style = active_input_style(&active_kind, value.as_ref(), is_source);

        self.input.update(cx, |input, _| {
            input.set_editor_paddings(Edges::default());
        });

        let field = self.build_active_input_field(style, cx);
        let container = div().id("rendered-source").test_support().w_full();
        let (container, child) =
            self.wrap_active_input_container(container, &active_kind, style, field, window, cx);
        let active_unit_idx = self
            .active
            .as_ref()
            .and_then(|range| self.unit_index_for_byte(range.start));

        container
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<crate::shared::dragging::DraggedItem>, _, _| {
                    if let Some(idx) = active_unit_idx
                        && event.bounds.contains(&event.event.position)
                    {
                        this.drag_block = Some(idx);
                    }
                },
            ))
            .child(child)
            // Before the text field takes them: Enter, Tab, and Shift+Tab in
            // Markdown lists and quotes, as in the source.
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert
                    && !action.secondary
                    && !action.shift
                    && this.list_key(ListKey::Enter, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert && this.list_key(ListKey::Indent, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert && this.list_key(ListKey::Outdent, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if nvim_non_insert || this.read_only {
                    return;
                }
                let at_offset = this
                    .active
                    .as_ref()
                    .map(|active| active.start + this.input.read(cx).cursor().min(active.len()));
                let handled = this.editor.update(cx, |editor, cx| {
                    editor.paste_clipboard_attachments(at_offset, window, cx)
                });
                if handled {
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    fn build_active_input_field(&self, style: ActiveBlockStyle, cx: &Context<Self>) -> Div {
        let (fs, lh, fw) = unit_typography(style);
        let mono = cx.theme().mono_font_family.clone();
        let text_color = match style {
            ActiveBlockStyle::FrontMatter | ActiveBlockStyle::Quote => cx.theme().muted_foreground,
            ActiveBlockStyle::Heading(6) => cx.theme().muted_foreground,
            _ => cx.theme().foreground,
        };
        let mut field = div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .text_color(text_color);
        if matches!(
            style,
            ActiveBlockStyle::Code | ActiveBlockStyle::Table | ActiveBlockStyle::FrontMatter
        ) {
            field = field.font_family(mono);
        }

        let input_for_tag = self.input.clone();
        let allow_active_tag_click = !matches!(
            style,
            ActiveBlockStyle::Code | ActiveBlockStyle::FrontMatter
        );
        let weak_for_token = cx.weak_entity();
        let textarea = gpui_kit::base::input::Textarea::new(&self.input)
            .token(super::live_tokens::render_live_token)
            .on_token_click(move |event, window, cx| {
                let _ = weak_for_token.update(cx, |this, cx| {
                    this.handle_live_token_click(event, window, cx);
                });
            });
        field
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.begin_input_pointer_selection(event, cx);
            }))
            .when(allow_active_tag_click, |this| {
                this.capture_any_mouse_down(move |event: &MouseDownEvent, window, cx| {
                    let accel = event.button == MouseButton::Left
                        && (event.modifiers.control || event.modifiers.platform)
                        && !event.modifiers.alt;
                    if !accel {
                        return;
                    }
                    let tag = {
                        let state = input_for_tag.read(cx);
                        match state.hit_test(event.position) {
                            Some(gpui_kit::component::input::InputHit {
                                area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                                ..
                            }) => {
                                let text = state.value().to_string();
                                refmd_markdown::references::tag_at(&text, offset)
                            }
                            _ => None,
                        }
                    };
                    if let Some(tag) = tag {
                        cx.stop_propagation();
                        crate::shared::links::activate_tag(&tag, window, cx);
                    }
                })
            })
            .children(self.render_token_bg_layer(cx))
            .child(textarea)
            .child(presence::caret_layer(&self.input, self.caret_marks.clone()))
            .children(self.render_empty_line_nvim_cursor(cx))
            .child(self.render_input_click_resolver(cx))
    }

    fn render_input_click_resolver(&self, cx: &Context<Self>) -> AnyElement {
        let pending_click = self.pending_click.clone();
        let scroll_to_caret = self.scroll_to_caret.clone();
        let list_for_caret = self.list_state.clone();
        let input_for_click = self.input.clone();
        let editor_for_click = self.editor.clone();
        let focus_for_click = self.focus.clone();
        let rendered_for_click = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if scroll_to_caret.get() {
                    let viewport = list_for_caret.viewport_bounds();
                    if viewport.size.height <= px(1.) {
                        window.refresh();
                    } else {
                        scroll_to_caret.set(false);
                        let target = input_for_click
                            .read(cx)
                            .cursor_layout()
                            .map(|(b, _)| b)
                            .unwrap_or(bounds);
                        let margin = px(48.).min(viewport.size.height / 3.);
                        let mut delta = px(0.);
                        if target.bottom() + margin > viewport.bottom() {
                            delta = (target.bottom() + margin) - viewport.bottom();
                        } else if target.top() - margin < viewport.top() {
                            delta = -((viewport.top()) - (target.top() - margin));
                        }
                        if f32::from(delta).abs() > 0.5 {
                            list_for_caret.scroll_by(delta);
                            window.refresh();
                        }
                    }
                }
                let Some((unit_start, pt)) = pending_click.get() else {
                    return;
                };
                let Some(text_bounds) = input_for_click.read(cx).text_bounds() else {
                    window.refresh();
                    return;
                };
                pending_click.set(None);
                let hit_pt = if input_for_click.read(cx).display_map().display_row_count() <= 1 {
                    point(pt.x, text_bounds.center().y)
                } else {
                    pt
                };
                let hit = input_for_click.read(cx).hit_test(hit_pt);
                let offset = match hit {
                    Some(gpui_kit::component::input::InputHit {
                        area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                        ..
                    }) => Some(offset),
                    _ => None,
                };
                let input = input_for_click.clone();
                let editor = editor_for_click.clone();
                let focus = focus_for_click.clone();
                let rendered = rendered_for_click.clone();
                window.defer(cx, move |window, cx| {
                    let doc_offset = if let Some(offset) = offset {
                        let _ = rendered.update(cx, |this, cx| {
                            this.clear_input_tokens(cx);
                        });
                        input.update(cx, |input, cx| {
                            input.set_selected_range(offset..offset, cx);
                        });
                        let _ = rendered.update(cx, |this, cx| {
                            this.sync_live_tokens(cx);
                        });
                        unit_start + offset
                    } else {
                        unit_start + input.read(cx).cursor()
                    };
                    let _ = rendered.update(cx, |this, _| {
                        this.last_click_offset = Some(doc_offset);
                    });
                    if editor.read(cx).nvim_ready() {
                        editor.update(cx, |ed, cx| {
                            ed.set_nvim_cursor_at_offset(doc_offset, cx);
                        });
                        if !editor.read(cx).nvim_is_insert() {
                            window.focus(&focus, cx);
                        }
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    fn wrap_active_input_container<E: Styled>(
        &mut self,
        container: E,
        active_kind: &Option<LiveUnitKind>,
        style: ActiveBlockStyle,
        field: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (E, AnyElement) {
        let value = self.input.read(cx).value();
        let is_source = self.display_mode.is_source();
        let content_parts = content_chain("rendered");
        let code_part = theme_parts::PartName::new("code-block");
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;

        match (active_kind, style) {
            (
                Some(LiveUnitKind::CodeFenceOpen {
                    block_start,
                    has_body,
                    has_close,
                    ..
                }),
                _,
            ) => (
                container
                    .mt(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .relative()
                    .w_full()
                    .pl_3()
                    .pr_9()
                    .pt(px(4.))
                    .rounded_t(cx.theme().radius)
                    .when(!has_body && !has_close, |this| {
                        this.pb(px(4.)).rounded_b(cx.theme().radius).border_b_1()
                    })
                    .bg(code_bg)
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .child(field)
                    .child(self.render_code_block_overlay(*block_start, "", false, cx))
                    .into_any_element(),
            ),
            (
                Some(LiveUnitKind::CodeLine {
                    is_last_unclosed, ..
                }),
                _,
            ) => (
                container
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .bg(code_bg)
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .when(*is_last_unclosed, |this| {
                        this.pb(px(10.))
                            .mb(px(4.))
                            .rounded_b(cx.theme().radius)
                            .border_b_1()
                    })
                    .child(field)
                    .into_any_element(),
            ),
            (Some(LiveUnitKind::CodeFenceClose { .. }), _) => (
                container
                    .mb(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .pb(px(4.))
                    .rounded_b(cx.theme().radius)
                    .bg(code_bg)
                    .border_b_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .child(field)
                    .into_any_element(),
            ),
            (_, ActiveBlockStyle::Code) => (
                container
                    .py(px(1.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(code_bg)
                    .border_1()
                    .border_color(code_border)
                    .themed(&within(&content_parts, code_part), cx)
                    .child(field)
                    .into_any_element(),
            ),
            (Some(LiveUnitKind::FrontMatterLine { .. }), _) => (
                container
                    .pl_2()
                    .border_l_2()
                    .border_color(cx.theme().border.opacity(0.6)),
                field.into_any_element(),
            ),
            (Some(LiveUnitKind::FrontMatter), _) => (
                container
                    .py(px(1.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                v_flex()
                    .w_full()
                    .children(self.invalid_frontmatter_banner(cx))
                    .child(
                        div()
                            .w_full()
                            .px_3()
                            .py_2()
                            .rounded(cx.theme().radius)
                            .bg(code_bg)
                            .border_1()
                            .border_color(code_border)
                            .child(field),
                    )
                    .into_any_element(),
            ),
            (
                Some(LiveUnitKind::ListItem {
                    indent,
                    ordered,
                    task,
                    ..
                }),
                _,
            ) if !is_source => {
                let has_folded_prefix =
                    self.input.read(cx).tokens().first().is_some_and(|s| {
                        super::live_tokens::is_block_prefix_token_id(s.token().id())
                    });
                let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
                let muted = cx.theme().muted_foreground;
                let starts_with_tab = value.starts_with('\t');
                let indent_rem = if has_folded_prefix {
                    if starts_with_tab {
                        rems(0.)
                    } else {
                        rems((*indent as f32) * 0.6)
                    }
                } else if starts_with_tab {
                    rems(0.)
                } else {
                    // When the prefix is unfolded, `Textarea` renders the
                    // leading ASCII spaces (~0.25rem each); keep the remaining
                    // indent so nested lists do not jump to the left edge.
                    rems((*indent as f32) * 0.35)
                };

                let row_child = if has_folded_prefix {
                    let prefix_el: AnyElement = if let Some((is_checked, marker_rel)) = task {
                        let primary = cx.theme().primary;
                        let checkbox_bg = if *is_checked {
                            primary
                        } else {
                            transparent_black()
                        };
                        let checkbox_border = if *is_checked { primary } else { muted };
                        let check_fg = cx.theme().primary_foreground;
                        let active_start = self.active.as_ref().map_or(0, |r| r.start);
                        let doc_range =
                            (active_start + marker_rel.start)..(active_start + marker_rel.end);
                        let next_checked = !*is_checked;
                        let after = self
                            .input
                            .read(cx)
                            .tokens()
                            .first()
                            .map_or(0, |s| s.range().end);
                        div()
                            .id("rendered-active-task")
                            .h(lh)
                            .mr_2()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.toggle_task_range(doc_range.clone(), next_checked, window, cx);
                                if let Some(active) = this.active.clone() {
                                    let val = this.text.get(active).unwrap_or("").to_owned();
                                    let caret = boundary(&val, after.min(val.len()));
                                    this.input.update(cx, |input, cx| {
                                        input.set_value(val, window, cx);
                                        input.set_selected_range(caret..caret, cx);
                                    });
                                    this.decorate(cx);
                                }
                            }))
                            .child(
                                div()
                                    .size(rems(0.9375))
                                    .rounded(px(3.5))
                                    .border(px(1.5))
                                    .border_color(checkbox_border)
                                    .bg(checkbox_bg)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .text_color(check_fg)
                                    .when(*is_checked, |this| {
                                        this.child(
                                            gpui_kit::component::Icon::new(
                                                gpui_kit::assets::IconName::Check,
                                            )
                                            .size(px(11.)),
                                        )
                                    }),
                            )
                            .into_any_element()
                    } else if let Some(num) = ordered {
                        div()
                            .id("rendered-active-ol")
                            .min_w(rems(1.4))
                            .pr_1()
                            .h(lh)
                            .text_size(fs)
                            .line_height(lh)
                            .text_color(muted)
                            .cursor_text()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.preferred_x = None;
                                this.preferred_col = None;
                                this.clear_input_tokens(cx);
                                this.input.update(cx, |input, cx| {
                                    input.set_selected_range(0..0, cx);
                                    input.focus(window, cx);
                                });
                                this.sync_live_tokens(cx);
                            }))
                            .child(num.clone())
                            .into_any_element()
                    } else {
                        div()
                            .id("rendered-active-bullet")
                            .min_w(rems(1.1))
                            .h(lh)
                            .text_size(fs)
                            .line_height(lh)
                            .text_color(muted)
                            .cursor_text()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.preferred_x = None;
                                this.preferred_col = None;
                                this.clear_input_tokens(cx);
                                this.input.update(cx, |input, cx| {
                                    input.set_selected_range(0..0, cx);
                                    input.focus(window, cx);
                                });
                                this.sync_live_tokens(cx);
                            }))
                            .child("•")
                            .into_any_element()
                    };
                    // Match `render_list_item_unit`'s hanging-indent flex layout
                    // so wrapped continuation lines (line 2+) align identically
                    // whether inactive or active. `-ml(px(1.))` offsets
                    // `gpui-base`'s 1px minimum width for the hidden prefix token.
                    h_flex()
                        .w_full()
                        .min_h(lh)
                        .pl(indent_rem)
                        .items_start()
                        .child(prefix_el)
                        .child(div().flex_1().min_w_0().ml(px(-1.)).child(field))
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .pl(indent_rem)
                        .child(field)
                        .into_any_element()
                };

                (
                    container
                        .py(px(1.))
                        .pl_2()
                        .border_l_2()
                        .border_color(transparent_black()),
                    row_child,
                )
            }
            (Some(LiveUnitKind::FootnoteDef { id, .. }), _) if !is_source => {
                let has_folded_prefix =
                    self.input.read(cx).tokens().first().is_some_and(|s| {
                        super::live_tokens::is_block_prefix_token_id(s.token().id())
                    });
                let (_, lh, _) = unit_typography(ActiveBlockStyle::Body);
                let row_child = if has_folded_prefix {
                    let badge = div()
                        .id("rendered-active-fndef")
                        .h(lh)
                        .mr_2()
                        .flex()
                        .items_center()
                        .cursor_text()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.preferred_x = None;
                            this.preferred_col = None;
                            this.clear_input_tokens(cx);
                            this.input.update(cx, |input, cx| {
                                input.set_selected_range(0..0, cx);
                                input.focus(window, cx);
                            });
                            this.sync_live_tokens(cx);
                        }))
                        .child(
                            div()
                                .px(px(4.))
                                .rounded(px(4.))
                                .bg(cx.theme().muted.opacity(0.6))
                                .text_xs()
                                .text_color(cx.theme().link)
                                .child(format!("[{id}]")),
                        );
                    h_flex()
                        .w_full()
                        .min_h(lh)
                        .items_start()
                        .child(badge)
                        .child(div().flex_1().min_w_0().ml(px(-1.)).child(field))
                        .into_any_element()
                } else {
                    field.into_any_element()
                };
                (
                    container
                        .py(px(1.))
                        .pl_2()
                        .border_l_2()
                        .border_color(transparent_black()),
                    row_child,
                )
            }
            (Some(LiveUnitKind::Quote { depth, .. }), _) if !is_source => {
                let has_folded_prefix =
                    self.input.read(cx).tokens().first().is_some_and(|s| {
                        super::live_tokens::is_block_prefix_token_id(s.token().id())
                    });
                let border_color = cx.theme().muted_foreground.opacity(0.5);
                let mut inner = div()
                    .w_full()
                    .when(has_folded_prefix, |this| this.ml(px(-1.)))
                    .child(field)
                    .into_any_element();
                for _ in 0..(*depth).max(1) {
                    inner = div()
                        .w_full()
                        .pl_3()
                        .border_l_2()
                        .border_color(border_color)
                        .child(inner)
                        .into_any_element();
                }
                (
                    container
                        .py(px(1.))
                        .pl_2()
                        .border_l_2()
                        .border_color(transparent_black()),
                    inner,
                )
            }
            (_, ActiveBlockStyle::Quote) => (
                container
                    .py(px(1.))
                    .pl_3()
                    .border_l_2()
                    .border_color(cx.theme().muted_foreground.opacity(0.5)),
                field.into_any_element(),
            ),
            _ => {
                let preview_below =
                    self.get_active_media_preview(active_kind, &value, is_source, window, cx);
                (
                    container
                        .py(px(1.))
                        .pl_2()
                        .border_l_2()
                        .border_color(transparent_black()),
                    match preview_below {
                        Some(preview) => v_flex()
                            .w_full()
                            .gap_1()
                            .child(field)
                            .child(preview)
                            .into_any_element(),
                        None => field.into_any_element(),
                    },
                )
            }
        }
    }

    /// Keeps rendered image / embed / attachment previews visible directly
    /// below the active raw Markdown line in Live Preview to avoid vertical
    /// layout collapse on click.
    fn get_active_media_preview(
        &mut self,
        active_kind: &Option<LiveUnitKind>,
        value: &SharedString,
        is_source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if is_source {
            return None;
        }
        match active_kind {
            Some(LiveUnitKind::Image(image)) => Some(self.render_image_preview(
                image,
                ElementId::Name("rendered-active-image-preview".into()),
                ElementId::Name("rendered-active-image-open".into()),
                cx,
            )),
            Some(LiveUnitKind::Embed(embed)) => {
                let workspace = self.editor.read(cx).workspace();
                Some(self.render_embed_card(
                    embed,
                    workspace,
                    ElementId::Name("rendered-active-embed-preview".into()),
                    u64::MAX >> 16,
                    cx,
                ))
            }
            _ => self.get_inline_attachment_preview(value, is_source, window, cx),
        }
    }

    fn get_inline_attachment_preview(
        &mut self,
        value: &SharedString,
        is_source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let source = value.as_ref();
        if is_source || !crate::shared::preview::embeds_attachment(source) {
            return None;
        }
        let view = match self.views.get(source) {
            Some(view) => Some(view.clone()),
            None => {
                let (workspace, document) = {
                    let ed = self.editor.read(cx);
                    (ed.workspace(), ed.resource())
                };
                let created = B::markdown_view(&self.backend, value.clone(), workspace, window, cx);
                if let Some(view) = &created {
                    B::set_markdown_document(view, document, cx);
                    B::set_markdown_attachments(view, self.attachments.clone(), cx);
                    if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>()
                    {
                        preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                    }
                    self.views.insert(source.to_owned(), view.clone());
                }
                created
            }
        };
        view.map(|view| view.into_any_element())
    }

    /// Continues, ends, indents, or outdents the Markdown list item or quote
    /// at the caret of the block being edited (`shared::lists`).
    pub(super) fn list_key(
        &mut self,
        key: ListKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editor.read(cx).editable() {
            return false;
        }
        // Clear atomic Live Preview prefix tokens before `lists::apply` edits
        // leading indentation/markers (e.g. Shift+Tab outdenting `  - ` to `- `),
        // otherwise `gpui-base` expands sub-token edits to the whole token.
        self.clear_input_tokens(cx);
        let handled = crate::shared::lists::apply(&self.input, key, window, cx);
        if handled {
            self.input_changed(window, cx);
        } else {
            self.sync_live_tokens(cx);
        }
        handled
    }
}

fn hash_row_tuple<T: Hash>(val: &T) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    val.hash(&mut hasher);
    hasher.finish()
}
