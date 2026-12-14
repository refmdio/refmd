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
pub(super) fn line_number_at(text: &str, offset: usize) -> usize {
    let clamped = offset.min(text.len());
    text[..clamped].bytes().filter(|&b| b == b'\n').count() + 1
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
