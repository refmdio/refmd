//! Pure DOM, markup, style-resolution, and accessibility helpers for [`PluginView`].

use super::*;

/// The prefix of the links that marked text is drawn as.
pub(super) const MARK_LINK: &str = "refmd-mark:";
/// The prefix of links created from `[[Title]]` wikilinks.
pub(super) const WIKILINK_LINK: &str = "refmd-wikilink:";

/// Byte ranges in a single Markdown line that must not be rewritten by inline
/// mark or wikilink matchers: inline code spans, Markdown links/images,
/// autolinks (`<https://...>`), and bare `http(s)://` or `mailto:` URLs.
/// Operates strictly on raw UTF-8 bytes so multi-byte characters (CJK, emoji)
/// can never trigger a char-boundary slice panic.
fn protected_line_ranges(line: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    // 1. Inline code spans.
    while i < len {
        if bytes[i] == b'`' {
            let start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let ticks = i - start;
            let mut j = i;
            let mut found = None;
            while j + ticks <= len {
                if bytes[j..j + ticks].iter().all(|&b| b == b'`')
                    && (j == 0 || bytes[j - 1] != b'`')
                    && (j + ticks == len || bytes[j + ticks] != b'`')
                {
                    found = Some(j + ticks);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                ranges.push(start..end);
                i = end;
                continue;
            }
            ranges.push(start..len);
            break;
        }
        i += 1;
    }

    let in_code = |pos: usize, ranges: &[std::ops::Range<usize>]| {
        ranges.iter().any(|r| r.start <= pos && pos < r.end)
    };

    // 2. Markdown links/images `[...](...)`, autolinks `<scheme:...>`, and bare URLs.
    i = 0;
    while i < len {
        if in_code(i, &ranges) {
            i += 1;
            continue;
        }
        // Markdown link/image: `[label](target)`
        if bytes[i] == b'[' && (i == 0 || bytes[i - 1] != b'\\') {
            let start = if i > 0 && bytes[i - 1] == b'!' {
                i - 1
            } else {
                i
            };
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < len && depth > 0 {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(len);
                    continue;
                }
                if bytes[j] == b'[' {
                    depth += 1;
                } else if bytes[j] == b']' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 && j < len && bytes[j] == b'(' {
                let mut pdepth = 1usize;
                let mut k = j + 1;
                while k < len && pdepth > 0 {
                    if bytes[k] == b'\\' {
                        k = (k + 2).min(len);
                        continue;
                    }
                    if bytes[k] == b'(' {
                        pdepth += 1;
                    } else if bytes[k] == b')' {
                        pdepth -= 1;
                    }
                    k += 1;
                }
                if pdepth == 0 {
                    ranges.push(start..k);
                    i = k;
                    continue;
                }
            }
        }
        // Autolink: `<https://...>` / `<http://...>` / `<mailto:...>`
        if bytes[i] == b'<'
            && (bytes[i + 1..].starts_with(b"https://")
                || bytes[i + 1..].starts_with(b"http://")
                || bytes[i + 1..].starts_with(b"mailto:"))
            && let Some(close) = bytes[i + 1..].iter().position(|&b| b == b'>')
        {
            let end = i + 1 + close + 1;
            ranges.push(i..end);
            i = end;
            continue;
        }
        // Bare URL: `https://...`, `http://...`, `mailto:...`
        if bytes[i..].starts_with(b"https://")
            || bytes[i..].starts_with(b"http://")
            || bytes[i..].starts_with(b"mailto:")
        {
            let mut end = i;
            while end < len {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'"' | b'\'') {
                    break;
                }
                end += 1;
            }
            ranges.push(i..end);
            i = end;
            continue;
        }
        i += 1;
    }
    ranges
}

fn overlaps_any(range: &std::ops::Range<usize>, protected: &[std::ops::Range<usize>]) -> bool {
    protected
        .iter()
        .any(|p| p.start < range.end && range.start < p.end)
}

/// Returns the 0-based index of the GFM task list item (`- [ ] `, `- [x] `)
/// outside fenced code blocks whose `[ ]` / `[x]` marker falls on the line
/// containing `marker_start` in `source`.
pub(super) fn task_index_at(source: &str, marker_start: usize) -> Option<usize> {
    let mut in_fence = false;
    let mut offset = 0usize;
    let mut index = 0usize;
    for line in source.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let after_bullet = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "));
        if let Some(rest) = after_bullet
            && (rest.starts_with("[ ] ") || rest.starts_with("[x] ") || rest.starts_with("[X] "))
        {
            if marker_start >= line_start && marker_start < offset {
                return Some(index);
            }
            index += 1;
        }
    }
    None
}

/// Rewrites `[[Target]]` / `[[Target|Alias]]` wikilinks outside code blocks,
/// inline code, and existing links into clickable Markdown links handled by
/// `PluginView`.
pub(super) fn wikilink_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let protected = protected_line_ranges(line);
        let bytes = line.as_bytes();
        let mut last = 0;
        let mut i = 0;
        while i + 3 < bytes.len() {
            if bytes[i] == b'['
                && bytes[i + 1] == b'['
                && (i == 0 || bytes[i - 1] != b'!')
                && let Some(rel_end) = line[i + 2..].find("]]")
            {
                let end = i + 2 + rel_end + 2;
                let inner = &line[i + 2..i + 2 + rel_end];
                if !inner.trim().is_empty()
                    && !inner.contains('[')
                    && !inner.contains('\n')
                    && !overlaps_any(&(i..end), &protected)
                {
                    let (target, alias) = match inner.split_once('|') {
                        Some((t, a)) if !a.trim().is_empty() => (t.trim(), a.trim()),
                        _ => (inner.trim(), inner.trim()),
                    };
                    if !target.is_empty() {
                        out.push_str(&line[last..i]);
                        let escaped = alias.replace('[', "\\[").replace(']', "\\]");
                        out.push_str(&format!(
                            "[{escaped}]({WIKILINK_LINK}{})",
                            mark_encode(target)
                        ));
                        last = end;
                        i = end;
                        continue;
                    }
                }
            }
            i += 1;
        }
        out.push_str(&line[last..]);
    }
    out
}

/// Markdown with each match of `marks`, outside code and URLs/links, made a
/// link to itself, so that the Markdown view draws it as a link and reports
/// clicks.
pub(super) fn mark_links(text: &str, marks: &regex::Regex) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let protected = protected_line_ranges(line);
        let mut last = 0;
        for found in marks.find_iter(line) {
            if overlaps_any(&(found.start()..found.end()), &protected) {
                continue;
            }
            // Don't match a `#tag` immediately preceded by an alphanumeric or
            // URL path character (e.g., `foo#bar`).
            if found.start() > 0
                && let Some(prev) = line[..found.start()].chars().next_back()
                && (prev.is_alphanumeric() || matches!(prev, '/' | '_' | '-' | '.'))
            {
                continue;
            }
            out.push_str(&line[last..found.start()]);
            let matched = found.as_str();
            let escaped = matched.replace('[', "\\[").replace(']', "\\]");
            out.push_str(&format!("[{escaped}]({MARK_LINK}{})", mark_encode(matched)));
            last = found.end();
        }
        out.push_str(&line[last..]);
    }
    out
}

/// The ranges of the marked texts in Markdown that [`mark_links`] wrote: the
/// text inside each link's brackets.
pub(super) fn mark_ranges(source: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(at) = source[from..].find(&format!("]({MARK_LINK}")) {
        let end = from + at;
        // The opening bracket, skipping escaped ones.
        let mut start = end;
        let bytes = source.as_bytes();
        while start > 0 {
            start -= 1;
            if bytes[start] == b'[' && (start == 0 || bytes[start - 1] != b'\\') {
                break;
            }
        }
        if bytes.get(start) == Some(&b'[') {
            ranges.push(start + 1..end);
        }
        from = end + 2;
    }
    ranges
}

pub(super) fn mark_encode(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn unmark(encoded: &str) -> String {
    let bytes: Vec<u8> = encoded
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|&[hi, lo]| Some((hex_nibble(hi)? << 4) | hex_nibble(lo)?))
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(super) fn now_millis() -> i64 {
    crate::shared::text::now_millis() as i64
}

/// A duration in milliseconds, with `%H`, `%M`, and `%S` fields.
pub(super) fn elapsed(milliseconds: i64, format: &str) -> String {
    let seconds = milliseconds / 1000;
    format
        .replace("%H", &format!("{:02}", seconds / 3600))
        .replace("%M", &format!("{:02}", seconds % 3600 / 60))
        .replace("%S", &format!("{:02}", seconds % 60))
}

/// Lengths relative to the font size and the view, in pixels.
pub(super) fn resolve(style: &mut PartStyle, font: f32, view: (f32, f32)) {
    let one = |length: &mut Option<Length>| {
        if let Some(value) = length {
            *value = value.resolve(font, view);
        }
    };
    for side in style.padding.iter_mut() {
        one(side);
    }
    for side in style.margin.iter_mut() {
        one(side);
    }
    for side in style.inset.iter_mut() {
        one(side);
    }
    for length in [
        &mut style.row_gap,
        &mut style.column_gap,
        &mut style.width,
        &mut style.height,
        &mut style.min_width,
        &mut style.min_height,
        &mut style.max_width,
        &mut style.max_height,
        &mut style.flex_basis,
    ] {
        one(length);
    }
}

/// The text styles of an element, for a span of text.
pub(super) fn highlight(style: &PartStyle) -> HighlightStyle {
    use crate::shared::theme_values::TextDecoration;
    HighlightStyle {
        color: style.color,
        font_weight: style.font_weight.map(FontWeight),
        font_style: style.italic.map(|italic| {
            if italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            }
        }),
        background_color: match &style.background {
            Some(crate::shared::theme_values::Background::Color(color)) => Some(*color),
            _ => None,
        },
        underline: matches!(style.text_decoration, Some(TextDecoration::Underline)).then(|| {
            UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            }
        }),
        strikethrough: matches!(style.text_decoration, Some(TextDecoration::LineThrough)).then(
            || StrikethroughStyle {
                thickness: px(1.),
                ..Default::default()
            },
        ),
        ..Default::default()
    }
}

/// Collapses ASCII/Unicode runs of whitespace (except NBSP `\u{a0}`) into a
/// single space, trimming leading/trailing whitespace when `!pre`, and returns
/// `(collapsed, byte_map)` where `byte_map[raw_byte]` is the exact byte offset
/// in `collapsed` corresponding to `raw_byte` in `raw` (`byte_map.len() == raw.len() + 1`).
pub(super) fn collapse_with_map(raw: &str, pre: bool) -> (String, Vec<usize>) {
    if pre {
        let map: Vec<usize> = (0..=raw.len()).collect();
        return (raw.to_owned(), map);
    }
    let mut collapsed = String::with_capacity(raw.len());
    let mut raw_to_collapsed = vec![0usize; raw.len() + 1];
    let mut in_space = false;
    for (idx, ch) in raw.char_indices() {
        let out_pos = collapsed.len();
        let ch_len = ch.len_utf8();
        for slot in &mut raw_to_collapsed[idx..idx + ch_len] {
            *slot = out_pos;
        }
        if ch.is_whitespace() && ch != '\u{a0}' {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    raw_to_collapsed[raw.len()] = collapsed.len();

    let trim_start = collapsed.len() - collapsed.trim_start().len();
    let trimmed = collapsed.trim().to_owned();
    let trim_end = trim_start + trimmed.len();
    for pos in &mut raw_to_collapsed {
        *pos = (*pos).clamp(trim_start, trim_end) - trim_start;
    }
    (trimmed, raw_to_collapsed)
}

/// Maps raw byte-offset highlight spans into the collapsed/trimmed text using
/// `byte_map` produced by [`collapse_with_map`].
pub(super) fn remap_ranges(
    spans: &[(std::ops::Range<usize>, HighlightStyle)],
    byte_map: &[usize],
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let mut out = Vec::new();
    let max_idx = byte_map.len().saturating_sub(1);
    for (range, style) in spans {
        if *style == HighlightStyle::default() {
            continue;
        }
        let start = byte_map[range.start.min(max_idx)];
        let end = byte_map[range.end.min(max_idx)];
        if start < end {
            out.push((start..end, *style));
        }
    }
    out.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    out
}

/// Maps a raw byte range into the collapsed/trimmed text using `byte_map`.
pub(super) fn map_range(
    range: &std::ops::Range<usize>,
    byte_map: &[usize],
) -> Option<std::ops::Range<usize>> {
    let max_idx = byte_map.len().saturating_sub(1);
    let start = byte_map[range.start.min(max_idx)];
    let end = byte_map[range.end.min(max_idx)];
    (start < end).then_some(start..end)
}

/// Deterministic, allocation-free hash of a JSON value for `<refmd-list>` item
/// change detection and row caching.
pub(super) fn hash_json_value(value: &Value) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hash_json_into(value, &mut hasher);
    hasher.finish()
}

/// Allocation-free hash of a JSON object map (without cloning into `Value::Object`).
pub(super) fn hash_json_map(map: &serde_json::Map<String, Value>) -> u64 {
    use std::hash::Hash as _;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    5u8.hash(&mut hasher);
    map.len().hash(&mut hasher);
    for (k, v) in map {
        k.hash(&mut hasher);
        hash_json_into(v, &mut hasher);
    }
    hasher.finish()
}

/// Safely resolves a dot-separated object path (`a.b.c`) in `value` without
/// JSON Pointer (`~`/`/`) escaping quirks or path traversal.
pub(super) fn json_dot_get<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return None;
    }
    path.split('.').try_fold(
        value,
        |cur, seg| {
            if seg.is_empty() { None } else { cur.get(seg) }
        },
    )
}

/// Mutably resolves a dot-separated object path (`a.b.c`) in `value`.
pub(super) fn json_dot_get_mut<'a>(value: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    if path.is_empty() {
        return None;
    }
    path.split('.').try_fold(value, |cur, seg| {
        if seg.is_empty() {
            None
        } else {
            cur.get_mut(seg)
        }
    })
}

/// Removes a dot-separated leaf path from a cloned JSON object map (preserving
/// sibling keys on nested objects, e.g. stripping `section.entries` keeps `section.title`).
pub(super) fn remove_dot_path(map: &mut serde_json::Map<String, Value>, path: &str) {
    let mut parts = path.split('.').filter(|s| !s.is_empty());
    let Some(first) = parts.next() else {
        return;
    };
    let rest: Vec<&str> = parts.collect();
    if rest.is_empty() {
        map.remove(first);
        return;
    }
    let Some(mut cur) = map.get_mut(first) else {
        return;
    };
    for &seg in &rest[..rest.len() - 1] {
        match cur.as_object_mut().and_then(|obj| obj.get_mut(seg)) {
            Some(next) => cur = next,
            None => return,
        }
    }
    if let Some(obj) = cur.as_object_mut() {
        obj.remove(rest[rest.len() - 1]);
    }
}

/// Unicode bidi override/isolate and zero-width/invisible formatting characters
/// that can visually spoof or reorder host chrome labels (N20).
fn is_invisible_or_bidi(ch: char) -> bool {
    matches!(
        ch,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}'
    )
}

/// Collapses ASCII/Unicode whitespace, strips control/bidi/invisible formatting
/// characters, and truncates a plugin-supplied host chrome string (title,
/// attribution label, or action label) to `max_chars`.
pub(crate) fn sanitize_chrome_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    let mut count = 0usize;
    let mut truncated = false;
    for ch in raw.chars() {
        if is_invisible_or_bidi(ch) {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
        prev_space = false;
    }
    let trimmed = out.trim_end().to_owned();
    if truncated && !trimmed.is_empty() {
        format!("{trimmed}…")
    } else {
        trimmed
    }
}

/// Validates a plugin view header action identifier (non-empty, bounded, no
/// control or whitespace characters).
pub(super) fn valid_action_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| !c.is_control() && !c.is_whitespace())
}

/// Truncates a diagnostic report line to at most `max_bytes` UTF-8 bytes so
/// malicious oversized CSS/template errors cannot freeze the Plugins panel.
pub(super) fn truncate_report_line(line: String, max_bytes: usize) -> String {
    if line.len() <= max_bytes {
        return line;
    }
    let mut end = max_bytes.saturating_sub(3);
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = line[..end].to_owned();
    out.push('…');
    out
}

fn hash_json_into(value: &Value, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash as _;
    match value {
        Value::Null => 0u8.hash(hasher),
        Value::Bool(b) => {
            1u8.hash(hasher);
            b.hash(hasher);
        }
        Value::Number(n) => {
            2u8.hash(hasher);
            if let Some(u) = n.as_u64() {
                0u8.hash(hasher);
                u.hash(hasher);
            } else if let Some(i) = n.as_i64() {
                1u8.hash(hasher);
                i.hash(hasher);
            } else if let Some(f) = n.as_f64() {
                2u8.hash(hasher);
                f.to_bits().hash(hasher);
            }
        }
        Value::String(s) => {
            3u8.hash(hasher);
            s.hash(hasher);
        }
        Value::Array(arr) => {
            4u8.hash(hasher);
            arr.len().hash(hasher);
            for item in arr {
                hash_json_into(item, hasher);
            }
        }
        Value::Object(map) => {
            5u8.hash(hasher);
            map.len().hash(hasher);
            for (k, v) in map {
                k.hash(hasher);
                hash_json_into(v, hasher);
            }
        }
    }
}

/// Stable string key for a `<refmd-list>` item from `key_field`, falling back
/// to its positional index when missing.
pub(super) fn list_item_key(item: &Value, key_field: &str, index: usize) -> String {
    match item.get(key_field) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => format!("__idx:{index}"),
    }
}

/// Converts GPUI keyboard/mouse [`Modifiers`] to the canonical lowercase list
/// sent in `event.modifiers` (`docs/plugins.md`, section 5.4).
pub(super) fn modifiers_list(modifiers: &Modifiers) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    if modifiers.shift {
        out.push("shift".to_owned());
    }
    if modifiers.control {
        out.push("ctrl".to_owned());
    }
    if modifiers.alt {
        out.push("alt".to_owned());
    }
    if modifiers.platform {
        out.push("meta".to_owned());
    }
    out
}

/// Deterministic `ElementId` for an element: uses its explicit `id` if present,
/// or a structural tree-path hash (never `element.text().len()`).
pub(super) fn element_id_for(view_id: &str, element: &Element, path: &[usize]) -> ElementId {
    match element.id() {
        Some(id) => ElementId::Name(format!("plugin-{id}").into()),
        None => ElementId::Name(format!("{view_id}:p:{}:{}", hash_of(&path), element.tag).into()),
    }
}

/// Metadata of a `<refmd-list>` element discovered during structural indexing.
#[derive(Clone, Debug)]
pub(super) struct ListSpec {
    pub(super) id: String,
    pub(super) items_path: String,
    pub(super) key_field: String,
}

/// Structural index of a markup tree, built once per `markup_revision` so
/// per-frame rendering avoids O(N) tree walks for labels, forms, menus,
/// popovers, timers, radio groups, drop kinds, and `:focus-within` checks.
#[derive(Default)]
pub(super) struct StructuralIndex {
    pub(super) revision: u64,
    pub(super) id_paths: HashMap<String, Vec<usize>>,
    pub(super) labels: HashMap<String, String>,
    pub(super) forms: HashMap<String, String>,
    pub(super) radio_groups: HashMap<String, Vec<String>>,
    pub(super) menus: HashMap<String, Vec<Option<(String, String)>>>,
    pub(super) popovers: HashMap<String, Element>,
    pub(super) hover_triggers: Vec<(String, String)>,
    pub(super) list_specs: Vec<ListSpec>,
    pub(super) has_virtual_list: bool,
    pub(super) has_pointer_surface: bool,
    pub(super) timers: Vec<(Option<String>, Option<i64>)>,
    pub(super) input_event_ids: HashSet<String>,
    pub(super) drop_kinds: HashSet<String>,
    pub(super) live_ids: HashSet<String>,
    pub(super) live_markdown_keys: HashSet<String>,
    pub(super) live_audio_keys: HashSet<String>,
    pub(super) live_details_keys: HashSet<String>,
}

impl StructuralIndex {
    pub(super) fn build(nodes: &[Node], view_id: &str, revision: u64) -> Self {
        let mut index = Self {
            revision,
            ..Self::default()
        };
        let mut path = Vec::new();
        index.compile_fragment(nodes, view_id, None, &mut path);
        index
    }

    /// Compiles a markup slice into this index (shared by root markup and
    /// `<refmd-list>` row fragments).
    pub(super) fn compile_fragment(
        &mut self,
        nodes: &[Node],
        view_id: &str,
        enclosing_form: Option<&str>,
        path: &mut Vec<usize>,
    ) {
        for (child_idx, node) in nodes.iter().enumerate() {
            let Node::Element(element) = node else {
                continue;
            };
            path.push(child_idx);
            let id = element.id();
            if let Some(id) = id {
                let id_owned = id.to_owned();
                self.live_ids.insert(id_owned.clone());
                self.id_paths
                    .entry(id_owned.clone())
                    .or_insert_with(|| path.clone());
                if let Some(form_id) = enclosing_form {
                    self.forms.insert(id_owned.clone(), form_id.to_owned());
                }
                if element.words("data-events").any(|word| word == "input") {
                    self.input_event_ids.insert(id_owned.clone());
                }
                if element
                    .words("data-events")
                    .any(|word| word == "pointermove")
                {
                    self.has_pointer_surface = true;
                }
                if element.tag == "input"
                    && element.attribute("type") == Some("radio")
                    && let Some(group) = element.attribute("name")
                {
                    let members = self.radio_groups.entry(group.to_owned()).or_default();
                    if !members.contains(&id_owned) {
                        members.push(id_owned.clone());
                    }
                }
                if element.tag == "refmd-menu" {
                    self.menus.insert(id_owned.clone(), menu_items(element));
                }
                if element.has("popover") && element.tag != "refmd-menu" {
                    self.popovers.insert(id_owned.clone(), element.clone());
                }
                if let Some(hover_target) = element.attribute("data-hover")
                    && !hover_target.is_empty()
                {
                    self.hover_triggers
                        .push((id_owned.clone(), hover_target.to_owned()));
                }
                if element.tag == "refmd-list" {
                    self.has_virtual_list = true;
                    let items_path = element.attribute("items").unwrap_or_default().to_owned();
                    let key_field = element.attribute("key").unwrap_or("id").to_owned();
                    self.list_specs.push(ListSpec {
                        id: id_owned,
                        items_path,
                        key_field,
                    });
                }
            } else if element.tag == "refmd-list" {
                self.has_virtual_list = true;
            }
            if element.tag == "label"
                && let Some(target) = element.attribute("for")
            {
                self.labels
                    .entry(target.to_owned())
                    .or_insert_with(|| element.text().trim().to_owned());
            }
            if matches!(element.tag.as_str(), "refmd-timer" | "refmd-clock") {
                self.timers.push((
                    id.map(str::to_owned),
                    element
                        .attribute("until")
                        .and_then(|value| value.parse().ok()),
                ));
            }
            if element.id().is_some()
                && let Some(kinds) = element.attribute("data-drop")
            {
                for kind in kinds.split_ascii_whitespace() {
                    self.drop_kinds.insert(kind.to_owned());
                }
            }
            if element.tag == "refmd-markdown" {
                let eid = element_id_for(view_id, element, path);
                self.live_markdown_keys.insert(format!("{eid:?}"));
            }
            if element.tag == "refmd-audio" {
                let key = element
                    .id()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{:?}", element_id_for(view_id, element, path)));
                self.live_audio_keys.insert(key);
            }
            if element.tag == "details" {
                let key = element
                    .id()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{:?}", element_id_for(view_id, element, path)));
                self.live_details_keys.insert(key);
            }
            let next_form = if element.tag == "form" {
                id.or(enclosing_form)
            } else {
                enclosing_form
            };
            self.compile_fragment(&element.children, view_id, next_form, path);
            path.pop();
        }
    }
}

/// Runs of whitespace as one space, as HTML draws text.
pub(super) fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() && c != '\u{a0}' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

/// Whether an element is drawn as a block, by its tag, unless its style
/// says otherwise.
pub(super) fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "div"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "form"
            | "figure"
            | "figcaption"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "pre"
            | "hr"
            | "details"
            | "refmd-markdown"
            | "refmd-audio"
            | "refmd-list"
            | "textarea"
    )
}

pub(super) fn is_block(element: &Element, style: &PartStyle) -> bool {
    match style.display {
        Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid) => true,
        Some(CssDisplay::None) => true,
        None => is_block_tag(&element.tag),
    }
}

/// Collected non-text interactive controls from markup for reconciliation.
#[derive(Default)]
pub(super) struct CollectedControls {
    pub(super) checked: Vec<(String, bool)>,
    pub(super) selects: Vec<(String, String)>,
    pub(super) details: Vec<(String, bool)>,
}

pub(super) fn select_markup_value(element: &Element, options: &[(String, String)]) -> String {
    element
        .attribute("value")
        .map(str::to_owned)
        .or_else(|| {
            element.children.iter().find_map(|child| match child {
                Node::Element(option) if option.has("selected") => option
                    .attribute("value")
                    .map(str::to_owned)
                    .or_else(|| Some(option.text())),
                _ => None,
            })
        })
        .unwrap_or_else(|| {
            options
                .first()
                .map(|(value, _)| value.clone())
                .unwrap_or_default()
        })
}

pub(super) fn collect_controls(nodes: &[Node], out: &mut CollectedControls) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        if let Some(id) = element.id() {
            match element.tag.as_str() {
                "input" if matches!(element.attribute("type"), Some("checkbox" | "radio")) => {
                    out.checked.push((id.to_owned(), element.has("checked")));
                }
                "select" => {
                    let options: Vec<(String, String)> = element
                        .children
                        .iter()
                        .filter_map(|child| match child {
                            Node::Element(option) if option.tag == "option" => Some((
                                option
                                    .attribute("value")
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| option.text()),
                                option.text().trim().to_owned(),
                            )),
                            _ => None,
                        })
                        .collect();
                    out.selects
                        .push((id.to_owned(), select_markup_value(element, &options)));
                }
                "details" if element.words("data-events").any(|word| word == "toggle") => {
                    out.details.push((id.to_owned(), element.has("open")));
                }
                _ => {}
            }
        }
        collect_controls(&element.children, out);
    }
}

/// Parsed specification for a text `<input>` or `<textarea>` in plugin markup.
pub(super) struct FieldSpec {
    pub(super) id: String,
    pub(super) value: String,
    pub(super) placeholder: String,
    pub(super) secret: bool,
    pub(super) multiline: bool,
    pub(super) suggest_wikilinks: bool,
}

/// The fields of the markup: identifier, value, placeholder, whether
/// hidden as typed, whether of several lines, and opt-in host suggestions.
pub(super) fn collect_fields(nodes: &[Node], out: &mut Vec<FieldSpec>) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        let text_input = element.tag == "input"
            && !matches!(element.attribute("type"), Some("checkbox" | "radio"));
        if (text_input || element.tag == "textarea")
            && let Some(id) = element.id()
        {
            let value = element
                .attribute("value")
                .map(str::to_owned)
                .unwrap_or_else(|| element.text());
            let suggest_wikilinks = element.tag == "textarea"
                && element
                    .words("data-suggest")
                    .any(|word| word == "wikilinks");
            out.push(FieldSpec {
                id: id.to_owned(),
                value,
                placeholder: element
                    .attribute("placeholder")
                    .unwrap_or_default()
                    .to_owned(),
                secret: element.attribute("type") == Some("password"),
                multiline: element.tag == "textarea",
                suggest_wikilinks,
            });
        }
        collect_fields(&element.children, out);
    }
}

/// The drop targets that take `kind`: identifier, label, and the
/// identifiers of their children.
pub(super) fn collect_targets(
    nodes: &[Node],
    kind: &str,
    out: &mut Vec<(String, String, Vec<String>)>,
) {
    for node in nodes {
        let Node::Element(element) = node else {
            continue;
        };
        if let (Some(id), Some(kinds)) = (element.id(), element.attribute("data-drop"))
            && kinds.split_ascii_whitespace().any(|own| own == kind)
        {
            let label = element
                .attribute("aria-label")
                .map(str::to_owned)
                .or_else(|| {
                    element.children.iter().find_map(|child| match child {
                        Node::Element(heading) if heading.tag.starts_with('h') => {
                            Some(heading.text().trim().to_owned())
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| id.to_owned());
            let children = element
                .children
                .iter()
                .filter_map(|child| match child {
                    Node::Element(child) if child.has("data-drag") => child.id().map(str::to_owned),
                    _ => None,
                })
                .collect();
            out.push((id.to_owned(), label, children));
        }
        collect_targets(&element.children, kind, out);
    }
}

/// A control's name for screen readers using the prebuilt label index.
pub(super) fn accessible_name_indexed(
    element: &Element,
    labels: &HashMap<String, String>,
) -> String {
    if let Some(label) = element
        .attribute("aria-label")
        .or(element.attribute("title"))
    {
        return label.to_owned();
    }
    if let Some(id) = element.id()
        && let Some(label) = labels.get(id)
    {
        return label.clone();
    }
    element
        .attribute("placeholder")
        .map(str::to_owned)
        .unwrap_or_else(|| element.text().trim().to_owned())
}

/// The items of a `refmd-menu`: identifier and label, or `None` for a
/// separator.
pub(super) fn menu_items(menu: &Element) -> Vec<Option<(String, String)>> {
    menu.children
        .iter()
        .filter_map(|child| match child {
            Node::Element(item) if item.tag == "button" => Some(Some((
                item.id().unwrap_or_default().to_owned(),
                item.text().trim().to_owned(),
            ))),
            Node::Element(rule) if rule.tag == "hr" => Some(None),
            _ => None,
        })
        .collect()
}

pub(super) fn fill_menu(
    mut menu: PopupMenu,
    items: &[Option<(String, String)>],
    view: &WeakEntity<PluginView>,
) -> PopupMenu {
    for item in items {
        match item {
            Some((id, label)) => {
                let view = view.clone();
                let id = id.clone();
                menu = menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.press(&id, cx)).ok();
                }));
            }
            None => menu = menu.separator(),
        }
    }
    menu
}

/// The roles markup may give.
pub(super) fn role_of(role: &str) -> Option<Role> {
    Some(match role {
        "button" => Role::Button,
        "list" => Role::List,
        "listitem" => Role::ListItem,
        "heading" => Role::Heading,
        "group" => Role::Group,
        "region" => Role::Region,
        "img" => Role::Image,
        "link" => Role::Link,
        "alert" => Role::Alert,
        "status" => Role::Status,
        "tab" => Role::Tab,
        "tablist" => Role::TabList,
        "dialog" => Role::Dialog,
        "navigation" => Role::Navigation,
        _ => return None,
    })
}

/// A key's name as `data-keys` writes it: `Enter`, `ArrowDown`, `Ctrl+K`.
pub(super) fn key_name(keystroke: &Keystroke) -> String {
    let key = match keystroke.key.as_str() {
        "enter" => "Enter".to_owned(),
        "escape" => "Escape".to_owned(),
        "space" => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Delete".to_owned(),
        "up" => "ArrowUp".to_owned(),
        "down" => "ArrowDown".to_owned(),
        "left" => "ArrowLeft".to_owned(),
        "right" => "ArrowRight".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        other => other.to_uppercase(),
    };
    let mut name = String::new();
    if keystroke.modifiers.control {
        name.push_str("Ctrl+");
    }
    if keystroke.modifiers.alt {
        name.push_str("Alt+");
    }
    if keystroke.modifiers.shift {
        name.push_str("Shift+");
    }
    if keystroke.modifiers.platform {
        name.push_str("Meta+");
    }
    name.push_str(&key);
    name
}

#[cfg(test)]
mod tests {
    use super::{
        MARK_LINK, WIKILINK_LINK, mark_encode, mark_links, task_index_at, unmark, wikilink_links,
    };

    #[test]
    fn mark_links_preserves_url_fragments_and_markdown_links() {
        let re = regex::Regex::new(r"#[^\s#.,!?;:()\[\]{}]+").unwrap();
        let src = "See https://example.com/page#section and [Docs](https://example.com/a#b) #work";
        let out = mark_links(src, &re);
        assert!(
            out.contains("https://example.com/page#section"),
            "bare URL fragment corrupted: {out}"
        );
        assert!(
            out.contains("[Docs](https://example.com/a#b)"),
            "markdown link fragment corrupted: {out}"
        );
        assert!(
            out.contains(&format!("[#work]({MARK_LINK}{})", mark_encode("#work"))),
            "standalone tag should still be marked: {out}"
        );
    }

    #[test]
    fn wikilink_links_rewrites_targets_and_skips_code() {
        let src = "Open [[Daily Note]] or [[Spec|Design]] but not `[[code]]`";
        let out = wikilink_links(src);
        assert!(out.contains(&format!(
            "[Daily Note]({WIKILINK_LINK}{})",
            mark_encode("Daily Note")
        )));
        assert!(out.contains(&format!("[Design]({WIKILINK_LINK}{})", mark_encode("Spec"))));
        assert!(out.contains("`[[code]]`"));
    }

    #[test]
    fn task_index_at_maps_marker_offsets_outside_code_fences() {
        let src = "- [ ] First\n- [x] Second\n```\n- [ ] Code\n```\n* [X] Third";
        assert_eq!(task_index_at(src, src.find("[ ] First").unwrap()), Some(0));
        assert_eq!(task_index_at(src, src.find("[x] Second").unwrap()), Some(1));
        assert_eq!(task_index_at(src, src.find("[ ] Code").unwrap()), None);
        assert_eq!(task_index_at(src, src.find("[X] Third").unwrap()), Some(2));
    }

    #[test]
    fn utf8_multibyte_text_and_malformed_unmark_never_panic() {
        let re = regex::Regex::new(r"#[^\s#.,!?;:()\[\]{}]+").unwrap();
        let src = "日本語のメモ 🚀 https://example.com/a#見出し と [[設計書|仕様]] #仕事/設計";
        let wl = wikilink_links(src);
        assert!(wl.contains(&format!("[仕様]({WIKILINK_LINK}{})", mark_encode("設計書"))));
        let marked = mark_links(&wl, &re);
        assert!(marked.contains("https://example.com/a#見出し"));
        assert!(marked.contains(&format!(
            "[#仕事/設計]({MARK_LINK}{})",
            mark_encode("#仕事/設計")
        )));
        // Non-ASCII malformed input to `unmark` must not panic.
        assert_eq!(unmark("あいう"), "");
        assert_eq!(unmark(&mark_encode("日本語")), "日本語");
    }

    #[test]
    fn collapse_with_map_maps_duplicate_links_and_cjk_exact_offsets() {
        let raw = "  前の  Open   と   Open  後  ";
        let first_start = raw.find("Open").unwrap();
        let first_range = first_start..first_start + 4;
        let second_start = raw.rfind("Open").unwrap();
        let second_range = second_start..second_start + 4;
        let (collapsed, map) = super::collapse_with_map(raw, false);
        assert_eq!(collapsed, "前の Open と Open 後");
        let mapped_first = super::map_range(&first_range, &map).unwrap();
        let mapped_second = super::map_range(&second_range, &map).unwrap();
        assert_eq!(&collapsed[mapped_first.clone()], "Open");
        assert_eq!(&collapsed[mapped_second.clone()], "Open");
        assert!(mapped_first.end < mapped_second.start);
    }
}
