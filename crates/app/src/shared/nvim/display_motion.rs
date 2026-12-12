//! Pixel-exact wrapped display-line motion resolution (`gj`, `gk`, `g0`, `g^`,
//! `g$`, `gm`) against GPUI's soft-wrapped text layout (`EditorState` for plain
//! Markdown and `TextareaState` for Rendered mode).

use std::ops::Range;

use gpui_kit::component::input::{EditorState, TextareaState};
use gpui_kit::{Bounds, Pixels, Point, point, px};

use super::{
    DisplayMotion, DisplayMotionRequest, NvimMode, byte_offset_to_nvim_pos, nvim_pos_to_byte_offset,
};

/// Persistent horizontal pixel column remembered across consecutive `gj` / `gk`
/// (and `g$`, which pins to the far right edge) motions:
/// `(last_line, last_col, preferred_x)`.
pub type DisplayColAnchor = (usize, usize, Pixels);

/// Far-right sentinel X coordinate used to probe visual line ends and to
/// preserve `$` / `g$` end-of-line affinity across consecutive `gj` / `gk`.
const FAR_RIGHT_X: f32 = 1_000_000.0;
const FAR_LEFT_X: f32 = -1_000_000.0;

/// Minimal geometry surface needed from GPUI's laid-out wrapped text input.
pub trait WrappedTextLayout {
    fn range_to_bounds(&self, range: &Range<usize>) -> Option<Bounds<Pixels>>;
    fn index_for_mouse_position(&self, position: Point<Pixels>) -> (usize, bool);
    /// Visible viewport bounds in window coordinates, if known (used by `H`/`M`/`L`).
    fn visible_viewport_bounds(&self) -> Option<Bounds<Pixels>> {
        None
    }
}

impl WrappedTextLayout for EditorState {
    fn range_to_bounds(&self, range: &Range<usize>) -> Option<Bounds<Pixels>> {
        EditorState::range_to_bounds(self, range)
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> (usize, bool) {
        EditorState::index_for_mouse_position(self, position)
    }

    fn visible_viewport_bounds(&self) -> Option<Bounds<Pixels>> {
        let top = self.row_bounds(0)?;
        Some(top)
    }
}

impl WrappedTextLayout for TextareaState {
    fn range_to_bounds(&self, range: &Range<usize>) -> Option<Bounds<Pixels>> {
        TextareaState::range_to_bounds(self, range)
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> (usize, bool) {
        TextareaState::index_for_mouse_position(self, position)
    }
}

/// Estimates Neovim UI `(cols, rows)` from an editor pane's pixel dimensions
/// so built-in Neovim viewport commands (`<C-d>`, `<C-u>`, `H`, `M`, `L`, and
/// `noremap` `j -> gj`) approximate the real pane size.
pub fn estimate_viewport_cells(width: Pixels, height: Pixels, line_height: Pixels) -> (u64, u64) {
    let lh = f32::from(line_height).max(14.0);
    let char_w = (lh * 0.52).max(7.0);
    let cols = (f32::from(width).max(0.0) / char_w).floor() as u64;
    let rows = (f32::from(height).max(0.0) / lh).floor() as u64;
    (cols.clamp(20, 400), rows.clamp(5, 200))
}

/// Resolves a Neovim display-line motion (`gj`, `gk`, `g0`, `g^`, `g$`, `gm`)
/// using `layout`'s real wrapped visual lines.
///
/// - `full_text`: full document UTF-8 text.
/// - `text_slice`: UTF-8 text inside `layout` (`full_text` for `DocumentEditor`,
///   or the active rendered block slice for `RenderedEditor`).
/// - `slice_start`: byte offset of `text_slice` within `full_text` (`0` for
///   `DocumentEditor`, `active.start` for `RenderedEditor`).
/// - `anchor`: mutable preferred-X anchor preserved across consecutive `gj`/`gk`.
///
/// Returns `Some((target_line, target_col))` (0-based line, 0-based UTF-8 byte
/// column) when `layout` has valid bounds for the current cursor, or `None` to
/// let Neovim fall back cleanly.
pub fn resolve_display_motion(
    layout: &impl WrappedTextLayout,
    full_text: &str,
    text_slice: &str,
    slice_start: usize,
    req: &DisplayMotionRequest,
    anchor: &mut Option<DisplayColAnchor>,
) -> Option<(usize, usize)> {
    let cur_doc_offset = nvim_pos_to_byte_offset(full_text, req.line, req.col);
    if cur_doc_offset < slice_start || cur_doc_offset > slice_start + text_slice.len() {
        return None;
    }
    let mut cur_local = text_slice.floor_char_boundary(cur_doc_offset - slice_start);
    let mut cur_bounds = layout.range_to_bounds(&(cur_local..cur_local))?;
    let allow_eol = matches!(req.mode, NvimMode::Insert | NvimMode::Replace);

    match req.motion {
        DisplayMotion::Home => {
            *anchor = None;
            let mid_y = cur_bounds.origin.y + cur_bounds.size.height.max(px(1.0)) * 0.5;
            let (vis_start, _, _) = visual_line_span(layout, text_slice, mid_y);
            let target_doc = slice_start + vis_start;
            Some(byte_offset_to_nvim_pos(full_text, target_doc))
        }
        DisplayMotion::FirstNonBlank => {
            *anchor = None;
            let mid_y = cur_bounds.origin.y + cur_bounds.size.height.max(px(1.0)) * 0.5;
            let (vis_start, vis_end, end_aff) = visual_line_span(layout, text_slice, mid_y);
            let local_target = text_slice[vis_start..vis_end]
                .char_indices()
                .find(|&(_, ch)| !ch.is_whitespace())
                .map(|(rel, _)| vis_start + rel)
                .unwrap_or_else(|| {
                    clamp_visual_char(text_slice, vis_end, end_aff, vis_start, allow_eol)
                });
            let target_doc = slice_start + local_target;
            Some(byte_offset_to_nvim_pos(full_text, target_doc))
        }
        DisplayMotion::Middle => {
            *anchor = None;
            let mid_y = cur_bounds.origin.y + cur_bounds.size.height.max(px(1.0)) * 0.5;
            let (vis_start, vis_end, end_aff) = visual_line_span(layout, text_slice, mid_y);
            let last_char = clamp_visual_char(text_slice, vis_end, end_aff, vis_start, allow_eol);
            let local_target = if let (Some(sb), Some(eb)) = (
                layout.range_to_bounds(&(vis_start..vis_start)),
                layout.range_to_bounds(&(last_char..last_char)),
            ) {
                let mid_x = (sb.origin.x + eb.origin.x) * 0.5;
                let (raw, aff) = layout.index_for_mouse_position(point(mid_x, mid_y));
                clamp_visual_char(
                    text_slice,
                    raw.clamp(vis_start, vis_end),
                    aff,
                    vis_start,
                    allow_eol,
                )
            } else {
                vis_start
            };
            let target_doc = slice_start + local_target;
            Some(byte_offset_to_nvim_pos(full_text, target_doc))
        }
        DisplayMotion::End => {
            let steps_down = req.count.saturating_sub(1);
            let mut crossed_out = None;
            if steps_down > 0 {
                for step in 0..steps_down {
                    let line_h = cur_bounds.size.height.max(px(1.0));
                    let cur_mid_y = cur_bounds.origin.y + line_h * 0.5;
                    let (cur_vs, cur_ve, _) = visual_line_span(layout, text_slice, cur_mid_y);
                    let next_y = cur_bounds.origin.y + line_h * 1.5;
                    let (next_vs, next_ve, next_aff) = visual_line_span(layout, text_slice, next_y);
                    let moved = next_vs > cur_vs || (next_vs == cur_vs && next_ve > cur_ve);
                    if moved {
                        cur_local =
                            clamp_visual_char(text_slice, next_ve, next_aff, next_vs, allow_eol);
                        if let Some(b) = layout.range_to_bounds(&(cur_local..cur_local)) {
                            cur_bounds = b;
                        } else {
                            let rem = steps_down - step - 1;
                            crossed_out = Some((cur_local, rem));
                            break;
                        }
                    } else {
                        let rem = steps_down - step;
                        crossed_out = Some((cur_local, rem));
                        break;
                    }
                }
            }
            let (target_line, target_col) = if let Some((local_at_edge, rem)) = crossed_out {
                let (edge_line, _) =
                    byte_offset_to_nvim_pos(full_text, slice_start + local_at_edge);
                move_logical_lines_end(full_text, edge_line, rem as isize, allow_eol)
            } else {
                let mid_y = cur_bounds.origin.y + cur_bounds.size.height.max(px(1.0)) * 0.5;
                let (vis_start, vis_end, end_aff) = visual_line_span(layout, text_slice, mid_y);
                let local_end =
                    clamp_visual_char(text_slice, vis_end, end_aff, vis_start, allow_eol);
                byte_offset_to_nvim_pos(full_text, slice_start + local_end)
            };
            *anchor = Some((target_line, target_col, px(FAR_RIGHT_X)));
            Some((target_line, target_col))
        }
        DisplayMotion::ViewportTop
        | DisplayMotion::ViewportMiddle
        | DisplayMotion::ViewportBottom => {
            *anchor = None;
            // Probe top/middle/bottom of the laid-out visible range in `layout`.
            // Note: `index_for_mouse_position` clamps y above/below the visible
            // rows to the first/last laid-out row cleanly!
            let (first_off, _) =
                layout.index_for_mouse_position(point(px(FAR_LEFT_X), px(-1_000_000.0)));
            let (last_off, _) =
                layout.index_for_mouse_position(point(px(FAR_LEFT_X), px(1_000_000.0)));
            let first_off = text_slice.floor_char_boundary(first_off.min(text_slice.len()));
            let last_off = text_slice.floor_char_boundary(last_off.min(text_slice.len()));
            let (top_y, bottom_y, line_h) = match (
                layout.range_to_bounds(&(first_off..first_off)),
                layout.range_to_bounds(&(last_off..last_off)),
            ) {
                (Some(tb), Some(bb)) => (tb.origin.y, bb.origin.y, tb.size.height.max(px(1.0))),
                _ => return None,
            };
            let count_offset = req.count.saturating_sub(1) as f32;
            let probe_y = match req.motion {
                DisplayMotion::ViewportTop => {
                    (top_y + line_h * (0.5 + count_offset)).min(bottom_y + line_h * 0.5)
                }
                DisplayMotion::ViewportMiddle => (top_y + bottom_y) * 0.5 + line_h * 0.5,
                DisplayMotion::ViewportBottom => {
                    (bottom_y + line_h * (0.5 - count_offset)).max(top_y + line_h * 0.5)
                }
                _ => unreachable!(),
            };
            let (vis_start, _, _) = visual_line_span(layout, text_slice, probe_y);
            let (l_start, l_end) = logical_line_bounds(text_slice, vis_start);
            let first_nb = text_slice[l_start..l_end]
                .char_indices()
                .find(|&(_, ch)| !ch.is_whitespace())
                .map(|(rel, _)| l_start + rel)
                .unwrap_or(l_start);
            Some(byte_offset_to_nvim_pos(full_text, slice_start + first_nb))
        }
        DisplayMotion::Down | DisplayMotion::Up => {
            let down = matches!(req.motion, DisplayMotion::Down);
            let probe_x = match *anchor {
                Some((al, ac, saved_x)) if al == req.line && ac == req.col => saved_x,
                _ => cur_bounds.origin.x,
            };
            // Approximate character column within the current visual line, used
            // only if stepping crosses past the laid-out region / active block.
            let cur_mid_y = cur_bounds.origin.y + cur_bounds.size.height.max(px(1.0)) * 0.5;
            let (init_vs, _, _) = visual_line_span(layout, text_slice, cur_mid_y);
            let fallback_chars = if f32::from(probe_x) >= FAR_RIGHT_X * 0.5 {
                usize::MAX
            } else {
                text_slice[init_vs..cur_local].chars().count()
            };

            let mut target_pos: Option<(usize, usize)> = None;
            for step in 0..req.count.max(1) {
                let line_h = cur_bounds.size.height.max(px(1.0));
                let cur_y = cur_bounds.origin.y;
                let cur_mid = cur_y + line_h * 0.5;
                let (cur_vs, cur_ve, _) = visual_line_span(layout, text_slice, cur_mid);

                let probe_y = if down {
                    cur_y + line_h * 1.5
                } else {
                    cur_y - line_h * 0.5
                };
                let (adj_vs, adj_ve, adj_end_aff) = visual_line_span(layout, text_slice, probe_y);
                let moved = if down {
                    adj_vs > cur_vs || (adj_vs == cur_vs && adj_ve > cur_ve)
                } else {
                    adj_vs < cur_vs
                };

                if moved {
                    let (raw_off, raw_aff) = if f32::from(probe_x) >= FAR_RIGHT_X * 0.5 {
                        (adj_ve, adj_end_aff)
                    } else {
                        let (off, aff) = layout.index_for_mouse_position(point(probe_x, probe_y));
                        (off.clamp(adj_vs, adj_ve), aff)
                    };
                    cur_local = clamp_visual_char(text_slice, raw_off, raw_aff, adj_vs, allow_eol);
                    if let Some(next_bounds) = layout.range_to_bounds(&(cur_local..cur_local)) {
                        cur_bounds = next_bounds;
                    } else {
                        let (edge_line, _) =
                            byte_offset_to_nvim_pos(full_text, slice_start + cur_local);
                        let rem = (req.count - step - 1) as isize;
                        let delta = if down { rem } else { -rem };
                        target_pos = Some(move_logical_lines_col(
                            full_text,
                            edge_line,
                            delta,
                            fallback_chars,
                            allow_eol,
                        ));
                        break;
                    }
                } else {
                    let (edge_line, _) =
                        byte_offset_to_nvim_pos(full_text, slice_start + cur_local);
                    let rem = (req.count - step) as isize;
                    let delta = if down { rem } else { -rem };
                    target_pos = Some(move_logical_lines_col(
                        full_text,
                        edge_line,
                        delta,
                        fallback_chars,
                        allow_eol,
                    ));
                    break;
                }
            }
            let (target_line, target_col) = target_pos
                .unwrap_or_else(|| byte_offset_to_nvim_pos(full_text, slice_start + cur_local));
            *anchor = Some((target_line, target_col, probe_x));
            Some((target_line, target_col))
        }
    }
}

fn visual_line_span(
    layout: &impl WrappedTextLayout,
    text: &str,
    mid_y: Pixels,
) -> (usize, usize, bool) {
    let (start_raw, _) = layout.index_for_mouse_position(point(px(FAR_LEFT_X), mid_y));
    let (end_raw, end_aff) = layout.index_for_mouse_position(point(px(FAR_RIGHT_X), mid_y));
    let start = text.floor_char_boundary(start_raw.min(text.len()));
    let end = text.floor_char_boundary(end_raw.min(text.len())).max(start);
    (start, end, end_aff)
}

fn prev_char_start(text: &str, offset: usize) -> usize {
    let offset = text.floor_char_boundary(offset.min(text.len()));
    text[..offset]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

fn logical_line_bounds(text: &str, offset: usize) -> (usize, usize) {
    let offset = text.floor_char_boundary(offset.min(text.len()));
    let start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let mut end = text[offset..].find('\n').map_or(text.len(), |i| offset + i);
    if end > start && text.as_bytes()[end - 1] == b'\r' {
        end -= 1;
    }
    (start, end)
}

fn clamp_visual_char(
    text: &str,
    offset: usize,
    line_end_affinity: bool,
    vis_start: usize,
    allow_eol: bool,
) -> usize {
    let mut off = text.floor_char_boundary(offset.min(text.len()));
    if line_end_affinity && off > vis_start {
        // At a soft-wrap boundary `off` belongs to the next visual line; step
        // back onto the last character of the current visual line.
        off = prev_char_start(text, off);
    } else if !allow_eol {
        let (l_start, l_end) = logical_line_bounds(text, off);
        if off >= l_end && l_end > l_start {
            off = prev_char_start(text, l_end);
        }
    }
    off.max(vis_start)
}

fn move_logical_lines_col(
    full_text: &str,
    from_line: usize,
    delta: isize,
    char_col: usize,
    allow_eol: bool,
) -> (usize, usize) {
    let lines: Vec<&str> = full_text.split('\n').collect();
    let max_line = lines.len().saturating_sub(1);
    let target_line = if delta >= 0 {
        from_line.saturating_add(delta as usize).min(max_line)
    } else {
        from_line.saturating_sub(delta.unsigned_abs())
    };
    let line_text = lines[target_line].trim_end_matches('\r');
    if line_text.is_empty() {
        return (target_line, 0);
    }
    let col = if char_col == usize::MAX {
        if allow_eol {
            line_text.len()
        } else {
            prev_char_start(line_text, line_text.len())
        }
    } else {
        let mut iter = line_text.char_indices();
        match iter.nth(char_col) {
            Some((idx, _)) => idx,
            None => {
                if allow_eol {
                    line_text.len()
                } else {
                    prev_char_start(line_text, line_text.len())
                }
            }
        }
    };
    (target_line, col)
}

fn move_logical_lines_end(
    full_text: &str,
    from_line: usize,
    delta: isize,
    allow_eol: bool,
) -> (usize, usize) {
    move_logical_lines_col(full_text, from_line, delta, usize::MAX, allow_eol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::size;

    /// Synthetic wrapped layout where each visual line is an explicit byte
    /// range of `text` with fixed 10px monospace characters and 20px rows.
    struct MockWrappedLayout {
        /// `(start_byte, end_byte, soft_wrapped_continuation)`
        rows: Vec<(usize, usize, bool)>,
        text: String,
    }

    impl MockWrappedLayout {
        fn new(text: &str, rows: Vec<(usize, usize, bool)>) -> Self {
            Self {
                rows,
                text: text.to_owned(),
            }
        }
    }

    impl WrappedTextLayout for MockWrappedLayout {
        fn range_to_bounds(&self, range: &Range<usize>) -> Option<Bounds<Pixels>> {
            let off = range.start;
            for (row_idx, &(start, end, soft)) in self.rows.iter().enumerate() {
                let in_row = if soft {
                    off >= start && off < end
                } else {
                    off >= start && off <= end
                };
                if in_row {
                    let chars = self.text[start..off].chars().count() as f32;
                    return Some(Bounds::new(
                        point(px(chars * 10.0), px(row_idx as f32 * 20.0)),
                        size(px(10.0), px(20.0)),
                    ));
                }
            }
            None
        }

        fn index_for_mouse_position(&self, position: Point<Pixels>) -> (usize, bool) {
            let row_idx = ((f32::from(position.y) / 20.0).floor() as isize)
                .clamp(0, (self.rows.len() as isize) - 1) as usize;
            let (start, end, soft) = self.rows[row_idx];
            let slice = &self.text[start..end];
            if f32::from(position.x) <= 0.0 {
                return (start, false);
            }
            let target_char = (f32::from(position.x) / 10.0).floor() as usize;
            let count = slice.chars().count();
            if target_char >= count {
                return (end, soft);
            }
            let rel = slice
                .char_indices()
                .nth(target_char)
                .map_or(slice.len(), |(i, _)| i);
            (start + rel, false)
        }
    }

    #[test]
    fn resolves_gj_gk_g0_gcaret_gdollar_gm_on_wrapped_lines() {
        // Logical line 0 wraps into 3 visual lines:
        // row 0: "alpha beta " (0..11, soft=true)
        // row 1: "  gamma "    (11..19, soft=true)
        // row 2: "delta"       (19..24, soft=false)
        // Logical line 1:
        // row 3: "next"        (25..29, soft=false)
        let text = "alpha beta   gamma delta\nnext";
        let layout = MockWrappedLayout::new(
            text,
            vec![
                (0, 11, true),
                (11, 19, true),
                (19, 24, false),
                (25, 29, false),
            ],
        );
        let mut anchor = None;

        // gj from (0, 3) ['h'] -> row 1 col 3 => byte 14 ['m']
        let req = |motion, count, line, col| DisplayMotionRequest {
            msgid: 1,
            motion,
            count,
            mode: NvimMode::Normal,
            line,
            col,
        };
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::Down, 1, 0, 3),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (0, 14));

        // g0 on row 1 -> byte 11 (' ')
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::Home, 1, 0, 14),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (0, 11));

        // g^ on row 1 ("  gamma ") -> skips two leading spaces to byte 13 ('g')
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::FirstNonBlank, 1, 0, 11),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (0, 13));

        // g$ on row 0 ("alpha beta ", soft=true) -> lands on byte 10 (' '), NOT byte 11!
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::End, 1, 0, 2),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (0, 10));

        // gj immediately after g$ keeps end-of-line affinity -> lands on byte 18 (' ', end of row 1)
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::Down, 1, 0, 10),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (0, 18));

        // 2gj from row 1 -> crosses into logical line 1 ("next") at end byte 3 ('t')
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::Down, 2, 0, 18),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (1, 3));

        // gk from logical line 1 -> lands on row 2 ("delta") last char byte 23 ('a')
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::Up, 1, 1, 3),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (0, 23));

        // gm on row 0 (0..10) -> midpoint around byte 5
        let (l, c) = resolve_display_motion(
            &layout,
            text,
            text,
            0,
            &req(DisplayMotion::Middle, 1, 0, 0),
            &mut anchor,
        )
        .unwrap();
        assert_eq!((l, c), (0, 5));
    }

    #[test]
    fn handles_japanese_multibyte_soft_wrap_boundaries() {
        // "あいうえおかきくけこ" (each char 3 bytes, total 30 bytes)
        // row 0: "あいうえお" (0..15, soft=true)
        // row 1: "かきくけこ" (15..30, soft=false)
        let text = "あいうえおかきくけこ";
        let layout = MockWrappedLayout::new(text, vec![(0, 15, true), (15, 30, false)]);
        let mut anchor = None;
        let req = |motion, line, col| DisplayMotionRequest {
            msgid: 1,
            motion,
            count: 1,
            mode: NvimMode::Normal,
            line,
            col,
        };

        // g$ on row 0 -> byte 12 ('お'), NOT byte 15 ('か')
        assert_eq!(
            resolve_display_motion(
                &layout,
                text,
                text,
                0,
                &req(DisplayMotion::End, 0, 0),
                &mut anchor
            ),
            Some((0, 12))
        );
        // gj from row 0 byte 6 ('う') -> row 1 byte 21 ('く')
        anchor = None;
        assert_eq!(
            resolve_display_motion(
                &layout,
                text,
                text,
                0,
                &req(DisplayMotion::Down, 0, 6),
                &mut anchor
            ),
            Some((0, 21))
        );
        // g0 on row 1 -> byte 15 ('か')
        assert_eq!(
            resolve_display_motion(
                &layout,
                text,
                text,
                0,
                &req(DisplayMotion::Home, 0, 21),
                &mut anchor
            ),
            Some((0, 15))
        );
    }
}
