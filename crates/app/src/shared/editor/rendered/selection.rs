//! Document-wide selection, pointer hit-testing, edge auto-scrolling, and
//! remote caret handling for [`RenderedEditor`].

use std::ops::Range;
use std::time::Duration;

use gpui_kit::*;

use super::helpers::*;
use super::{MouseDragSelection, RenderedEditor, TextHitSegment};
use crate::shared::presence::{self, Caret};
use crate::shared::rendered_markdown::{LiveUnit, map_display_byte_to_source_byte};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    /// Shows the carets of others.
    pub fn set_carets(&mut self, carets: Vec<Caret>, cx: &mut Context<Self>) {
        if carets != self.carets {
            self.carets = carets;
            self.bump_ui_revision();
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

    /// All currently active document byte ranges that should be painted as
    /// selected (either `doc_selection` or Neovim Visual selection).
    pub(super) fn active_selection_byte_ranges(&self, cx: &App) -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        if let Some(sel) = self.doc_selection_range()
            && !sel.is_empty()
        {
            ranges.push(sel);
        }
        let ed = self.editor.read(cx);
        if ed.nvim_ready()
            && let Some(sel) = ed.nvim_state().selection
        {
            ranges.extend(crate::shared::nvim::visual_byte_ranges(
                &self.text,
                ed.nvim_state().mode,
                sel,
            ));
        }
        ranges
    }

    /// Whether `unit` overlaps the current document or Neovim Visual selection
    /// (used for blank-line indicators and non-text block highlights).
    pub(super) fn unit_is_selected(&self, unit: &LiveUnit, cx: &App) -> bool {
        let doc_selected = self.doc_selection_range().is_some_and(|sel| {
            if unit.range.is_empty() {
                sel.start <= unit.range.start && sel.end > unit.range.start
            } else {
                sel.start < unit.range.end && sel.end > unit.range.start
            }
        });
        if doc_selected {
            return true;
        }
        let ed = self.editor.read(cx);
        if ed.nvim_ready()
            && let Some(sel) = ed.nvim_state().selection
        {
            if unit.range.is_empty() {
                let min_line = sel.anchor_line.min(sel.head_line);
                let max_line = sel.anchor_line.max(sel.head_line);
                let unit_line = self.text[..unit.range.start.min(self.text.len())]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count();
                unit_line >= min_line && unit_line <= max_line
            } else {
                crate::shared::nvim::visual_byte_ranges(&self.text, ed.nvim_state().mode, sel)
                    .into_iter()
                    .any(|r| r.start < unit.range.end && r.end > unit.range.start)
            }
        } else {
            false
        }
    }

    /// Selects the entire document (Ctrl/Cmd+A) in Rendered/Source/Preview mode.
    pub fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.text.is_empty() {
            return false;
        }
        self.doc_selection = Some((0, self.text.len()));
        self.active = None;
        self.active_table = None;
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
        } else if let Some(active) = self.active.clone() {
            let (value, range, cursor, composing, visual_row, visual_rows, caret_x) = {
                let input = self.input.read(cx);
                let value = input.value().to_string();
                let cursor = input.cursor().min(value.len());
                let (visual_row, visual_rows) = super::navigation::active_visual_row(input);
                let caret_x = input.cursor_layout().map(|(b, _)| b.left());
                (
                    value,
                    input.selected_range(),
                    cursor,
                    input.is_composing(),
                    visual_row,
                    visual_rows,
                    caret_x,
                )
            };
            if composing {
                return false;
            }
            let at_edge = if up {
                visual_row == 0
            } else {
                visual_row + 1 >= visual_rows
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
            self.preferred_x = self.preferred_x.or(caret_x);
            (active.start + local_anchor, active.start + cursor)
        } else if let Some(anchor) = self.last_click_offset {
            let clamped = boundary(&self.text, anchor);
            (clamped, clamped)
        } else {
            return false;
        };

        let head = boundary(&self.text, head);
        let line_start = self.text[..head].rfind('\n').map_or(0, |i| i + 1);
        let col_chars = self
            .preferred_col
            .unwrap_or_else(|| self.text[line_start..head].chars().count());

        // Prefer visual-row hit-testing via painted `unit_hits` so Shift+Up /
        // Shift+Down steps across soft-wrapped rows inside the current unit
        // first, then crosses into the adjacent painted unit preserving X.
        let visual_head = self.preferred_x.and_then(|target_x| {
            let hits = self.unit_hits.borrow();
            let cur_idx = hits
                .iter()
                .position(|h| head >= h.range.start && head <= h.range.end)?;
            let cur_hit = &hits[cur_idx];
            // 1. Try stepping one visual row within `cur_hit` when it spans
            //    multiple wrapped rows.
            let within_unit_probe_y = cur_hit.segments.iter().find_map(|seg| {
                let seg_end = seg.source_start + seg.raw.len();
                if head < seg.source_start || head > seg_end {
                    return None;
                }
                let disp = crate::shared::rendered_markdown::map_source_byte_to_display_byte(
                    &seg.raw,
                    &seg.display,
                    head - seg.source_start,
                );
                let pos = seg.layout.position_for_index(disp)?;
                let lh = seg.layout.line_height().max(px(12.));
                let next_y = if up {
                    pos.y - lh * 0.5
                } else {
                    pos.y + lh * 1.5
                };
                if next_y >= cur_hit.bounds.top() && next_y <= cur_hit.bounds.bottom() {
                    Some(next_y)
                } else {
                    None
                }
            });
            if let Some(probe_y) = within_unit_probe_y {
                let range = cur_hit.range.clone();
                drop(hits);
                if let Some(off) = self
                    .hit_test_document_point(point(target_x, probe_y), cx)
                    .filter(|&o| {
                        o >= range.start && o <= range.end && if up { o < head } else { o > head }
                    })
                {
                    return Some(off);
                }
                // Re-borrow to step to the adjacent painted unit if probing
                // within `cur_hit` did not advance past `head`.
                let hits = self.unit_hits.borrow();
                let target_hit = if up {
                    cur_idx.checked_sub(1).and_then(|i| hits.get(i))
                } else {
                    hits.get(cur_idx + 1)
                }?;
                let probe_y = if up {
                    (target_hit.bounds.bottom() - px(4.)).max(target_hit.bounds.top())
                } else {
                    (target_hit.bounds.top() + px(4.)).min(target_hit.bounds.bottom())
                };
                let range = target_hit.range.clone();
                drop(hits);
                return self
                    .hit_test_document_point(point(target_x, probe_y), cx)
                    .filter(|&off| off >= range.start && off <= range.end);
            }
            // 2. Step into the adjacent painted unit.
            let target_hit = if up {
                cur_idx.checked_sub(1).and_then(|i| hits.get(i))
            } else {
                hits.get(cur_idx + 1)
            }?;
            let probe_y = if up {
                (target_hit.bounds.bottom() - px(4.)).max(target_hit.bounds.top())
            } else {
                (target_hit.bounds.top() + px(4.)).min(target_hit.bounds.bottom())
            };
            let range = target_hit.range.clone();
            drop(hits);
            self.hit_test_document_point(point(target_x, probe_y), cx)
                .filter(|&off| off >= range.start && off <= range.end)
        });

        let new_head = visual_head.unwrap_or_else(|| {
            let raw_target = if up {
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
            if let Some(idx) = self
                .units
                .iter()
                .position(|u| raw_target >= u.range.start && raw_target <= u.range.end)
                && let Some(vis_idx) = self.skip_folded_unit(idx, up)
                && vis_idx != idx
            {
                let range = &self.units[vis_idx].range;
                range.start + char_col_to_byte(&self.text[range.clone()], col_chars)
            } else {
                raw_target
            }
        });

        self.preferred_col = Some(col_chars);
        self.apply_keyboard_selection(anchor, new_head, window, cx);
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
        } else if let Some(active) = self.active.clone() {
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
        } else if let Some(anchor) = self.last_click_offset {
            let clamped = boundary(&self.text, anchor);
            (clamped, clamped)
        } else {
            return false;
        };

        let head = boundary(&self.text, head);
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
        self.apply_keyboard_selection(anchor, new_head, window, cx);
        true
    }

    /// Extends an active cross-line selection to the start (`to_start == true`)
    /// or end of the head's current line (`Shift+Home` / `Shift+End`).
    pub fn extend_selection_line_edge(
        &mut self,
        to_start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((anchor, head)) = self.doc_selection else {
            return false;
        };
        let head = boundary(&self.text, head);
        let new_head = if to_start {
            self.text[..head].rfind('\n').map_or(0, |i| i + 1)
        } else {
            self.text[head..]
                .find('\n')
                .map_or(self.text.len(), |i| head + i)
        };
        self.preferred_col = None;
        self.apply_keyboard_selection(anchor, new_head, window, cx);
        true
    }

    pub(super) fn apply_keyboard_selection(
        &mut self,
        anchor: usize,
        new_head: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let anchor = boundary(&self.text, anchor);
        let new_head = boundary(&self.text, new_head);
        if anchor == new_head && !self.read_only && self.editor.read(cx).editable() {
            self.doc_selection = None;
            let target_range = self
                .units
                .iter()
                .find(|u| new_head >= u.range.start && new_head <= u.range.end)
                .map(|u| u.range.clone())
                .unwrap_or(new_head..new_head);
            let local_caret = new_head.saturating_sub(target_range.start);
            self.edit_range_at(target_range, local_caret, window, cx);
            return;
        }
        self.doc_selection = Some((anchor, new_head));
        self.active = None;
        self.active_table = None;
        self.scroll_to_selection_head.set(true);
        window.focus(&self.focus, cx);
        cx.notify();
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

    /// Pastes clipboard text over the active `doc_selection` (sync on desktop,
    /// async clipboard API fallback on Web).
    pub fn paste_over_doc_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only || !self.editor.read(cx).editable() || !self.has_doc_selection() {
            return false;
        }
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                return self.replace_doc_selection(&text, false, window, cx);
            }
            return false;
        }
        let read = cx.read_from_clipboard_async();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(item)) = read.await else {
                return;
            };
            let Some(text) = item.text() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.replace_doc_selection(&text, false, window, cx);
            });
        })
        .detach();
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
        if self.read_only || !self.editor.read(cx).editable() {
            cx.notify();
            return true;
        }
        self.record_undo(range.start);
        let mut next = String::with_capacity(self.text.len() - range.len() + replacement.len());
        next.push_str(&self.text[..range.start]);
        next.push_str(replacement);
        next.push_str(&self.text[range.end..]);
        let caret_doc = range.start + replacement.len();
        self.set_text_local(next);
        self.push_text_to_editor(Some((range, replacement)), window, cx);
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

    /// Resolves a window point to the nearest exact UTF-8 byte offset in
    /// `self.text` using the painted unit bounds and `TextLayout`s.
    pub(super) fn hit_test_document_point(&self, pos: Point<Pixels>, cx: &App) -> Option<usize> {
        let hits = self.unit_hits.borrow();
        if hits.is_empty() {
            return None;
        }
        let first = hits.first()?;
        let last = hits.last()?;
        if pos.y < first.bounds.top() {
            return Some(boundary(&self.text, first.range.start));
        }
        if pos.y > last.bounds.bottom() {
            return Some(boundary(&self.text, last.range.end));
        }
        let entry = hits
            .iter()
            .find(|entry| pos.y >= entry.bounds.top() && pos.y <= entry.bounds.bottom())
            .or_else(|| {
                hits.iter().min_by(|a, b| {
                    let da = f32::from(pos.y - a.bounds.center().y).abs();
                    let db = f32::from(pos.y - b.bounds.center().y).abs();
                    da.total_cmp(&db)
                })
            })?;

        if entry.is_active {
            let input = self.input.read(cx);
            let local = match input.hit_test(pos) {
                Some(gpui_kit::component::input::InputHit {
                    area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                    ..
                }) => offset,
                _ => {
                    if let Some(tb) = input.text_bounds() {
                        if pos.x <= tb.left() {
                            0
                        } else {
                            input.value().len()
                        }
                    } else if pos.x <= entry.bounds.center().x {
                        0
                    } else {
                        entry.range.len()
                    }
                }
            };
            return Some(boundary(
                &self.text,
                (entry.range.start + local).min(entry.range.end),
            ));
        }

        if let Some(offset) = hit_test_segments(&entry.segments, pos) {
            return Some(boundary(
                &self.text,
                offset.clamp(entry.range.start, entry.range.end),
            ));
        }

        if entry.range.is_empty() || pos.x <= entry.bounds.center().x {
            Some(boundary(&self.text, entry.range.start))
        } else {
            Some(boundary(&self.text, entry.range.end))
        }
    }

    /// Returns the fixed selection anchor in document UTF-8 bytes for
    /// `Shift+Click` (preserving any existing `doc_selection` anchor, active
    /// `Textarea` anchor, Neovim cursor, or last clicked position).
    pub(super) fn current_selection_anchor(&self, cx: &App) -> Option<usize> {
        if let Some((anchor, _)) = self.doc_selection {
            return Some(boundary(&self.text, anchor));
        }
        if let Some(active) = &self.active {
            let input = self.input.read(cx);
            let range = input.selected_range();
            let cursor = input.cursor().min(input.value().len());
            let local_anchor = if cursor == range.start {
                range.end
            } else {
                range.start
            };
            return Some(boundary(
                &self.text,
                active.start + local_anchor.min(active.len()),
            ));
        }
        let ed = self.editor.read(cx);
        if ed.nvim_ready() {
            let st = ed.nvim_state();
            let offset = crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, st.line, st.col);
            return Some(boundary(&self.text, offset));
        }
        self.last_click_offset.map(|o| boundary(&self.text, o))
    }

    /// Handles a left mouse press anywhere in the document body (`scroll_area`):
    /// supports Shift+Click selection extension, double-click word selection,
    /// triple-click line selection, and starting a single- or multi-line drag.
    pub(super) fn begin_pointer_selection(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.units.is_empty() {
            return;
        }
        if let Some(bottom) = self.header_bottom.get()
            && event.position.y < bottom
        {
            return;
        }
        // Ignore if `capture_any_mouse_down` on `render_input` already claimed
        // this press inside the active `Textarea`.
        if self
            .mouse_drag
            .is_some_and(|d| d.started_in_input && d.start_pos == event.position)
        {
            return;
        }
        let Some(hit) = self.hit_test_document_point(event.position, cx) else {
            return;
        };

        self.drag_selected = false;

        if event.modifiers.shift {
            let anchor = self.current_selection_anchor(cx).unwrap_or(hit);
            self.last_click_offset = Some(anchor);
            if anchor != hit {
                self.doc_selection = Some((anchor, hit));
            } else {
                self.doc_selection = None;
            }
            self.active = None;
            self.active_table = None;
            self.drag_selected = true;
            self.mouse_drag = Some(MouseDragSelection {
                anchor,
                start_pos: event.position,
                started_in_input: false,
                activated: true,
            });
            self.last_drag_pos = Some(event.position);
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }

        self.last_click_offset = Some(hit);

        if event.click_count >= 3 {
            if let Some(unit) = self
                .units
                .iter()
                .find(|u| hit >= u.range.start && hit <= u.range.end)
            {
                let (s, e) = (unit.range.start, unit.range.end);
                if s < e {
                    self.doc_selection = Some((s, e));
                    self.active = None;
                    self.active_table = None;
                    self.drag_selected = true;
                    self.mouse_drag = None;
                    window.focus(&self.focus, cx);
                    cx.notify();
                    return;
                }
            }
        } else if event.click_count == 2 {
            let word = word_range_at(&self.text, hit);
            if !word.is_empty() {
                self.doc_selection = Some((word.start, word.end));
                self.active = None;
                self.active_table = None;
                self.drag_selected = true;
                self.mouse_drag = None;
                window.focus(&self.focus, cx);
                cx.notify();
                return;
            }
        }

        if self.read_only && self.doc_selection.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
        self.mouse_drag = Some(MouseDragSelection {
            anchor: hit,
            start_pos: event.position,
            started_in_input: false,
            activated: false,
        });
        self.last_drag_pos = Some(event.position);
    }

    /// Captures a left mouse press that starts inside the active `Textarea`
    /// (`render_input`) so dragging vertically outside the active line promotes
    /// seamlessly into a cross-line `doc_selection`.
    pub(super) fn begin_input_pointer_selection(
        &mut self,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left
            || event.modifiers.control
            || event.modifiers.platform
            || event.modifiers.alt
        {
            return;
        }
        let Some(active) = &self.active else {
            return;
        };
        let anchor = if event.modifiers.shift {
            self.current_selection_anchor(cx)
                .unwrap_or(active.start + self.input.read(cx).cursor().min(active.len()))
        } else {
            let input = self.input.read(cx);
            let local = match input.hit_test(event.position) {
                Some(gpui_kit::component::input::InputHit {
                    area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                    ..
                }) => offset,
                _ => input.text_bounds().map_or_else(
                    || input.cursor().min(active.len()),
                    |tb| {
                        if event.position.x <= tb.left() {
                            0
                        } else {
                            input.value().len()
                        }
                    },
                ),
            };
            boundary(&self.text, active.start + local.min(active.len()))
        };
        self.last_click_offset = Some(anchor);
        self.drag_selected = false;
        self.mouse_drag = Some(MouseDragSelection {
            anchor,
            start_pos: event.position,
            started_in_input: true,
            activated: false,
        });
        self.last_drag_pos = Some(event.position);
    }

    /// Handles window-level mouse movement while dragging a selection,
    /// including cross-line promotion from `Textarea` and viewport edge
    /// auto-scrolling.
    pub(super) fn handle_window_drag_move(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.mouse_drag else {
            return;
        };
        self.last_drag_pos = Some(pos);

        if drag.started_in_input && !drag.activated {
            let active_bounds = self
                .unit_hits
                .borrow()
                .iter()
                .find(|entry| entry.is_active)
                .map(|entry| entry.bounds);
            if let Some(bounds) = active_bounds
                && pos.y >= bounds.top()
                && pos.y <= bounds.bottom()
            {
                // Still dragging inside the active `Textarea`: let it handle
                // intra-line selection natively.
                return;
            }
            // Crossed outside the active line vertically: promote to
            // document-wide selection using `Textarea`'s current anchor.
            if let Some(active) = &self.active {
                let input = self.input.read(cx);
                let range = input.selected_range();
                let cursor = input.cursor().min(input.value().len());
                let local_anchor = if cursor == range.start {
                    range.end
                } else {
                    range.start
                };
                drag.anchor = boundary(&self.text, active.start + local_anchor.min(active.len()));
            }
            drag.activated = true;
            self.mouse_drag = Some(drag);
        } else if !drag.activated {
            let dx = f32::from(pos.x - drag.start_pos.x).abs();
            let dy = f32::from(pos.y - drag.start_pos.y).abs();
            if dx < 4.0 && dy < 4.0 {
                return;
            }
            drag.activated = true;
            self.mouse_drag = Some(drag);
        }

        self.apply_drag_head_at(drag.anchor, pos, window, cx);

        let delta = compute_drag_scroll_delta(pos.y, self.list_state.viewport_bounds());
        self.update_drag_auto_scroll(delta, cx);
    }

    fn apply_drag_head_at(
        &mut self,
        anchor: usize,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(head) = self.hit_test_document_point(pos, cx) else {
            return;
        };
        let next = if anchor != head {
            Some((anchor, head))
        } else {
            None
        };
        if self.doc_selection != next
            || self.active.is_some()
            || self.active_table.is_some()
            || !self.drag_selected
        {
            self.doc_selection = next;
            self.active = None;
            self.active_table = None;
            self.drag_selected = true;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn update_drag_auto_scroll(&mut self, delta: Option<Pixels>, cx: &mut Context<Self>) {
        let was_idle = self._drag_scroll_task.is_none();
        if let Ok(mut guard) = self.drag_scroll_delta.lock() {
            *guard = delta;
        }
        if delta.is_none() {
            self._drag_scroll_task = None;
            return;
        }
        if !was_idle {
            return;
        }
        let shared = std::sync::Arc::clone(&self.drag_scroll_delta);
        self._drag_scroll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let delta = shared.lock().ok().and_then(|g| *g);
                let Some(delta) = delta else {
                    break;
                };
                let keep = this
                    .update(cx, |this, cx| {
                        let Some(drag) = this.mouse_drag else {
                            return false;
                        };
                        if !drag.activated {
                            return false;
                        }
                        let prev_y = this.list_state.scroll_px_offset_for_scrollbar().y;
                        this.pending_scroll_fraction.set(None);
                        this.list_state.scroll_by(delta);
                        let next_y = this.list_state.scroll_px_offset_for_scrollbar().y;
                        let scrolled = (f32::from(next_y) - f32::from(prev_y)).abs() > 0.25;
                        if scrolled {
                            // ListState anchor updated above.
                        }
                        if let Some(pos) = this.last_drag_pos {
                            let head = if !scrolled && delta < px(0.) {
                                Some(0)
                            } else if !scrolled && delta > px(0.) {
                                Some(this.text.len())
                            } else {
                                this.hit_test_document_point(pos, cx)
                            };
                            if let Some(head) = head {
                                let next = if drag.anchor != head {
                                    Some((drag.anchor, head))
                                } else {
                                    None
                                };
                                if this.doc_selection != next {
                                    this.doc_selection = next;
                                }
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    /// Ends an active pointer drag and stops edge auto-scrolling without
    /// clearing `doc_selection`.
    pub(super) fn finish_mouse_drag(&mut self, cx: &mut Context<Self>) {
        let was_activated = self.mouse_drag.is_some_and(|d| d.activated);
        self.mouse_drag = None;
        self.last_drag_pos = None;
        if let Ok(mut guard) = self.drag_scroll_delta.lock() {
            *guard = None;
        }
        self._drag_scroll_task = None;
        if was_activated {
            self.sync_live_tokens(cx);
            cx.notify();
        }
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
        self.last_click_offset = Some(caret_doc);
        if self.read_only || !self.editor.read(cx).editable() {
            cx.notify();
            return true;
        }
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

/// Resolves `pos` against a unit's recorded painted `TextHitSegment`s.
fn hit_test_segments(segments: &[TextHitSegment], pos: Point<Pixels>) -> Option<usize> {
    if segments.is_empty() {
        return None;
    }
    let chosen = segments
        .iter()
        .find(|seg| seg.layout.bounds().contains(&pos))
        .or_else(|| {
            segments.iter().min_by(|a, b| {
                let ab = a.layout.bounds();
                let bb = b.layout.bounds();
                let dx_a = if pos.x < ab.left() {
                    f32::from(ab.left() - pos.x)
                } else if pos.x > ab.right() {
                    f32::from(pos.x - ab.right())
                } else {
                    0.0
                };
                let dy_a = if pos.y < ab.top() {
                    f32::from(ab.top() - pos.y)
                } else if pos.y > ab.bottom() {
                    f32::from(pos.y - ab.bottom())
                } else {
                    0.0
                };
                let dx_b = if pos.x < bb.left() {
                    f32::from(bb.left() - pos.x)
                } else if pos.x > bb.right() {
                    f32::from(pos.x - bb.right())
                } else {
                    0.0
                };
                let dy_b = if pos.y < bb.top() {
                    f32::from(bb.top() - pos.y)
                } else if pos.y > bb.bottom() {
                    f32::from(pos.y - bb.bottom())
                } else {
                    0.0
                };
                (dy_a * 1000.0 + dx_a).total_cmp(&(dy_b * 1000.0 + dx_b))
            })
        })?;

    let display_byte = match chosen.layout.index_for_position(pos) {
        Ok(idx) | Err(idx) => idx,
    };
    let source_rel = map_display_byte_to_source_byte(&chosen.raw, &chosen.display, display_byte);
    Some(chosen.source_start + source_rel)
}
