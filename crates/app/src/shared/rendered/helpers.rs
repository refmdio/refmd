//! Pure text, folding, gutter, and embed-excerpt helpers for [`RenderedEditor`].

use super::*;

/// Whether `source` embeds a non-image attachment (such as a PDF viewer or
/// file card) whose inner controls should receive clicks without switching the
/// block into Markdown source mode.
pub(super) fn is_interactive_attachment_embed(source: &str) -> bool {
    if !crate::shared::preview::embeds_attachment(source) {
        return false;
    }
    let mut rest = source;
    while let Some(pos) = rest.find("](") {
        let after = &rest[pos + 2..];
        if let Some(end) = after.find(')') {
            let url = &after[..end];
            if let Some(key) = crate::shared::preview::attachment_key(url) {
                let name = key.strip_prefix("attachments/").unwrap_or(key);
                if crate::shared::attachments::AttachmentKind::of(name, None)
                    != crate::shared::attachments::AttachmentKind::Image
                {
                    return true;
                }
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    false
}

/// Returns the 1-based line number of byte `offset` in `text`.
#[cfg(test)]
pub(super) fn line_number_at(text: &str, offset: usize) -> usize {
    let clamped = offset.min(text.len());
    text[..clamped].bytes().filter(|&b| b == b'\n').count() + 1
}

/// Computes the 1-based starting line number for every `LiveUnit` in a single
/// `O(N)` byte scan over `text`.
pub(super) fn unit_start_lines(text: &str, units: &[LiveUnit]) -> Vec<usize> {
    let mut out = Vec::with_capacity(units.len());
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut line = 1usize;
    for unit in units {
        let target = unit.range.start.min(bytes.len());
        if target >= pos {
            line += bytecount_newlines(&bytes[pos..target]);
        } else {
            line = bytecount_newlines(&bytes[..target]) + 1;
        }
        pos = target;
        out.push(line);
    }
    out
}

#[inline]
fn bytecount_newlines(slice: &[u8]) -> usize {
    slice.iter().filter(|&&b| b == b'\n').count()
}

/// Draws a zero-layout-impact floating overlay (`CodeFenceOpen` language/copy
/// badge, table grab menu, or property type menu) via `Window::defer_draw` so
/// it paints and hit-tests above subsequent virtualized `List` rows while
/// remaining clipped to the enclosing `List`'s `ContentMask`.
pub(super) fn masked_deferred(child: impl IntoElement) -> AnyElement {
    let mut child = Some(child.into_any_element());
    canvas(
        move |bounds, window, cx| {
            let Some(mut el) = child.take() else {
                return;
            };
            el.layout_as_root(
                size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(bounds.size.height),
                ),
                window,
                cx,
            );
            let mask = window.content_mask();
            window.defer_draw(el, bounds.origin, 1, Some(mask));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Fast 64-bit hash of `(language, code_body)` for per-block `syntect` caching.
pub(super) fn hash_code_block(language: &str, body: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    language.hash(&mut hasher);
    body.hash(&mut hasher);
    hasher.finish()
}

/// Whether replacing `old_slice` with `new_slice` inside `kind` at `range_start`
/// is guaranteed to preserve the exact `LiveUnit` sequence and `LiveUnitKind`
/// (merely shifting downstream byte ranges by `new_slice.len() - old_slice.len()`).
pub(super) fn can_fast_patch_single_line_unit(
    kind: &LiveUnitKind,
    old_slice: &str,
    new_slice: &str,
    renders_old_or_new: bool,
) -> bool {
    if renders_old_or_new
        || old_slice.contains('\n')
        || new_slice.contains('\n')
        || old_slice.contains('\r')
        || new_slice.contains('\r')
    {
        return false;
    }
    match kind {
        LiveUnitKind::Paragraph => {
            let old_trim = old_slice.trim_start();
            let new_trim = new_slice.trim_start();
            !new_trim.is_empty()
                && !new_slice.starts_with("  ")
                && !new_slice.starts_with('\t')
                && !old_slice.contains('|')
                && !new_slice.contains('|')
                && !is_block_starter_byte(old_trim.as_bytes().first().copied())
                && !is_block_starter_byte(new_trim.as_bytes().first().copied())
        }
        LiveUnitKind::CodeLine { .. } => {
            let new_trim = new_slice.trim_start();
            !new_trim.starts_with("```") && !new_trim.starts_with("~~~")
        }
        _ => false,
    }
}

#[inline]
fn is_block_starter_byte(b: Option<u8>) -> bool {
    matches!(
        b,
        Some(
            b'#' | b'-' | b'*' | b'+' | b'_' | b'>' | b'`' | b'~' | b'$' | b'!' | b'[' | b':' | b'0'
                ..=b'9'
        )
    )
}

/// Hybrid relative line number label: shows the absolute 1-based line number on
/// `active_line` and the relative distance on all other lines.
pub(super) fn relative_line_number_label(line: usize, active_line: usize) -> String {
    if line == active_line {
        line.to_string()
    } else {
        line.abs_diff(active_line).to_string()
    }
}

/// Wraps a rendered row with a subtle line-number gutter when Neovim relative
/// line numbers or Split View absolute line numbers are enabled.
pub(super) fn wrap_line_gutter(
    row: AnyElement,
    line: usize,
    active_line: usize,
    relative: bool,
    absolute: bool,
    cx: &App,
) -> AnyElement {
    if !relative && !absolute {
        return row;
    }
    let is_active = line == active_line;
    let color = if is_active && relative {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground.opacity(0.65)
    };
    let weight = if is_active && relative {
        FontWeight::MEDIUM
    } else {
        FontWeight::NORMAL
    };
    let label = if relative {
        relative_line_number_label(line, active_line)
    } else {
        line.to_string()
    };
    h_flex()
        .w_full()
        .items_start()
        .gap_1()
        .child(
            div()
                .id(ElementId::NamedInteger(
                    "source-line-gutter".into(),
                    line as u64,
                ))
                .test_support()
                .w(px(32.))
                .flex_shrink_0()
                .pt(px(3.))
                .pr_1()
                .text_right()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .font_weight(weight)
                .text_color(color)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(row))
        .into_any_element()
}

/// Applies the edit that turns `base` into `local` to `remote`, which
/// differs from `base` by others' edits.
pub(super) fn rebase(base: &str, local: &str, remote: &str) -> String {
    let Some((start, removed, inserted)) = crate::shared::text::splice(base, local) else {
        return remote.to_owned();
    };
    let from = boundary(remote, map_offset(base, remote, start));
    let to = boundary(remote, map_offset(base, remote, start + removed)).max(from);
    format!("{}{inserted}{}", &remote[..from], &remote[to..])
}

/// The nearest character boundary at or before `offset`.
pub(super) fn boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Converts a character column within a single line to its UTF-8 byte offset,
/// clamping to the end of `line`.
pub(super) fn char_col_to_byte(line: &str, col_chars: usize) -> usize {
    line.char_indices()
        .nth(col_chars)
        .map_or(line.len(), |(byte, _)| byte)
}

/// Whether `unit` overlaps the active editing byte range (handling zero-length
/// blank lines accurately).
pub(super) fn unit_overlaps_active(unit: &LiveUnit, active: &Range<usize>) -> bool {
    if unit.range.is_empty() && active.is_empty() {
        unit.range.start == active.start
    } else if unit.range.is_empty() {
        unit.range.start >= active.start && unit.range.start <= active.end
    } else if active.is_empty() {
        active.start >= unit.range.start && active.start <= unit.range.end
    } else {
        unit.range.start < active.end && unit.range.end > active.start
    }
}

/// Computes `(start_char, end_char)` for every Live Preview unit in a single
/// O(N) pass over `text`.
pub(super) fn unit_char_ranges(text: &str, units: &[LiveUnit]) -> Vec<(usize, usize)> {
    let mut out = Vec::with_capacity(units.len());
    let mut byte_pos = 0usize;
    let mut char_pos = 0usize;
    for unit in units {
        let s = unit.range.start.min(text.len());
        let e = unit.range.end.min(text.len());
        if s >= byte_pos {
            char_pos += text[byte_pos..s].chars().count();
            byte_pos = s;
        } else {
            char_pos = text[..s].chars().count();
            byte_pos = s;
        }
        let start_char = char_pos;
        if e >= byte_pos {
            char_pos += text[byte_pos..e].chars().count();
            byte_pos = e;
        }
        out.push((start_char, char_pos));
    }
    out
}

/// Returns the last unit index hidden when `units[index]` (a heading or parent
/// list item) is folded, or `None` if it has no foldable children.
pub(super) fn fold_end_index(units: &[LiveUnit], index: usize) -> Option<usize> {
    match units.get(index)?.kind {
        LiveUnitKind::Heading(level) => {
            let mut last = None;
            for (i, u) in units.iter().enumerate().skip(index + 1) {
                if let LiveUnitKind::Heading(other) = u.kind
                    && other <= level
                {
                    break;
                }
                last = Some(i);
            }
            last
        }
        LiveUnitKind::ListItem { indent, .. } => {
            let mut last_child = None;
            for (i, u) in units.iter().enumerate().skip(index + 1) {
                match u.kind {
                    LiveUnitKind::ListItem {
                        indent: child_indent,
                        ..
                    } if child_indent > indent => {
                        last_child = Some(i);
                    }
                    LiveUnitKind::Blank => {}
                    _ => break,
                }
            }
            last_child
        }
        _ => None,
    }
}

/// Extracts an excerpt of `body` for `![[Note]]`, `![[Note#Heading]]`, or
/// `![[Note#^block-id]]`.
pub(super) fn extract_embed_excerpt(
    body: &str,
    heading: Option<&str>,
    block_id: Option<&str>,
) -> Vec<String> {
    let body = refmd_markdown::front_matter::split(body).1;
    if let Some(wanted_id) = block_id {
        for line in body.lines() {
            let (text, id) = crate::shared::rendered_markdown::split_trailing_block_id(line);
            if id == Some(wanted_id) {
                return vec![text.to_owned()];
            }
        }
        return Vec::new();
    }
    if let Some(wanted_heading) = heading {
        let wanted = wanted_heading.trim().to_ascii_lowercase();
        let mut collecting = false;
        let mut level_limit = 0usize;
        let mut out = Vec::new();
        for line in body.lines() {
            let trimmed = line.trim_start();
            let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
            let is_heading = (1..=6).contains(&hashes)
                && trimmed.as_bytes().get(hashes).is_some_and(|&b| b == b' ');
            if is_heading {
                let text = trimmed[hashes..].trim().to_ascii_lowercase();
                if collecting && hashes <= level_limit {
                    break;
                }
                if !collecting && text == wanted {
                    collecting = true;
                    level_limit = hashes;
                    continue;
                }
            }
            if collecting {
                out.push(line.to_owned());
                if out.len() >= 12 {
                    break;
                }
            }
        }
        return out;
    }
    body.lines()
        .filter(|l| !l.trim().is_empty())
        .take(12)
        .map(str::to_owned)
        .collect()
}

/// Slices block-relative syntax highlight spans to a single line's local byte
/// range within the block.
pub(super) fn slice_code_highlights(
    spans: &[(Range<usize>, gpui_kit::HighlightStyle)],
    body_start: usize,
    line_range: &Range<usize>,
) -> Vec<(Range<usize>, gpui_kit::HighlightStyle)> {
    if line_range.is_empty() || line_range.start < body_start {
        return Vec::new();
    }
    let rel_start = line_range.start - body_start;
    let rel_end = line_range.end - body_start;
    spans
        .iter()
        .filter_map(|(r, style)| {
            let s = r.start.max(rel_start);
            let e = r.end.min(rel_end);
            (s < e).then(|| ((s - rel_start)..(e - rel_start), *style))
        })
        .collect()
}

/// Resolves a hovered inline link target (`refmd://items/...` or `[[Title]]` /
/// `[[Title#Heading]]`) to a canonical `refmd://items/{workspace}/{item}` URL
/// so `links::notify_document_hover` can open a page preview card.
pub(super) fn resolve_hover_document_url(
    url: &str,
    workspace: crate::shared::model::ItemId,
    docs: &HashMap<String, crate::shared::model::ItemId>,
) -> Option<String> {
    if matches!(
        crate::shared::links::classify(url),
        crate::shared::links::LinkTarget::Document { .. }
    ) {
        return Some(url.to_owned());
    }
    if url.starts_with('#') || url.contains(':') {
        return None;
    }
    let title = url.split_once('#').map_or(url, |(t, _)| t).trim();
    if title.is_empty() {
        return None;
    }
    docs.get(&title.to_lowercase())
        .map(|id| crate::shared::links::document_link(workspace, *id))
}

/// Overlays background highlight spans (such as character-accurate selection
/// ranges) on top of existing non-overlapping `StyledText` highlights without
/// violating GPUI's sorted, non-overlapping highlight invariant.
pub(super) fn overlay_background_highlights(
    text_len: usize,
    base: Vec<(Range<usize>, gpui_kit::HighlightStyle)>,
    overlays: &[(Range<usize>, gpui_kit::Hsla)],
) -> Vec<(Range<usize>, gpui_kit::HighlightStyle)> {
    if overlays.is_empty() || text_len == 0 {
        return base;
    }
    let mut cuts: Vec<usize> = vec![0, text_len];
    for (r, _) in &base {
        cuts.push(r.start.min(text_len));
        cuts.push(r.end.min(text_len));
    }
    for (r, _) in overlays {
        cuts.push(r.start.min(text_len));
        cuts.push(r.end.min(text_len));
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut out: Vec<(Range<usize>, gpui_kit::HighlightStyle)> = Vec::new();
    for pair in cuts.windows(2) {
        let (s, e) = (pair[0], pair[1]);
        if s >= e {
            continue;
        }
        let mut style = base
            .iter()
            .find(|(r, _)| r.start <= s && r.end >= e)
            .map(|(_, st)| *st)
            .unwrap_or_default();
        let mut touched = base.iter().any(|(r, _)| r.start <= s && r.end >= e);
        for (r, bg) in overlays {
            if r.start <= s && r.end >= e {
                style.background_color = Some(*bg);
                touched = true;
            }
        }
        if touched {
            if let Some((prev_r, prev_st)) = out.last_mut()
                && prev_r.end == s
                && *prev_st == style
            {
                prev_r.end = e;
            } else {
                out.push((s..e, style));
            }
        }
    }
    out
}

/// Computes the edge auto-scroll speed (pixels per ~16ms tick; positive scrolls
/// down, negative scrolls up) when a drag pointer enters the top or bottom edge
/// zone of `viewport`.
pub(super) fn compute_drag_scroll_delta(y: Pixels, viewport: Bounds<Pixels>) -> Option<Pixels> {
    if viewport.size.height <= px(1.) {
        return None;
    }
    const MIN_SPEED: f32 = 10.0;
    const MAX_SPEED: f32 = 52.0;
    const INNER_ZONE: f32 = 24.0;
    const OUTER_RAMP: f32 = 80.0;

    let bottom_trigger = viewport.bottom() - px(INNER_ZONE);
    let top_trigger = viewport.top() + px(INNER_ZONE);

    if y > bottom_trigger {
        let t = ((y - bottom_trigger) / px(INNER_ZONE + OUTER_RAMP)).min(1.0);
        Some(px(MIN_SPEED + t * (MAX_SPEED - MIN_SPEED)))
    } else if y < top_trigger {
        let t = ((top_trigger - y) / px(INNER_ZONE + OUTER_RAMP)).min(1.0);
        Some(px(-(MIN_SPEED + t * (MAX_SPEED - MIN_SPEED))))
    } else {
        None
    }
}

/// Finds the UTF-8 byte bounds `(start, end)` of the word at byte `offset` in
/// `text` (used for double-click word selection).
pub(super) fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    let offset = boundary(text, offset);
    if text.is_empty() {
        return 0..0;
    }
    let class = |ch: char| -> u8 {
        if ch.is_whitespace() {
            0
        } else if ch.is_alphanumeric() || ch == '_' {
            1
        } else {
            2
        }
    };
    let (pivot_start, pivot_ch) = if let Some(ch) = text[offset..].chars().next() {
        (offset, ch)
    } else if let Some((idx, ch)) = text[..offset].char_indices().next_back() {
        (idx, ch)
    } else {
        return offset..offset;
    };
    let target = class(pivot_ch);
    let mut start = pivot_start;
    for (idx, ch) in text[..pivot_start].char_indices().rev() {
        if ch == '\n' || class(ch) != target {
            break;
        }
        start = idx;
    }
    let mut end = pivot_start + pivot_ch.len_utf8();
    for (rel, ch) in text[end..].char_indices() {
        if ch == '\n' || class(ch) != target {
            break;
        }
        end = pivot_start + pivot_ch.len_utf8() + rel + ch.len_utf8();
    }
    start..end
}
