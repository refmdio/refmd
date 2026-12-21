//! Inline formatting toggles and raw-to-display offset mapping helpers.

use std::ops::Range;

/// Wraps or unwraps `selection` in `source` with `prefix` and `suffix` (e.g.
/// `("**", "**")` or `("[[", "]]")`), returning the new text and the updated
/// selection range.
///
/// Unwraps both when the delimiters sit immediately outside the selection
/// (`**` + `[word]` + `**`) and when the selection itself includes them
/// (`[**word**]`).
pub fn toggle_inline_wrap(
    source: &str,
    selection: Range<usize>,
    prefix: &str,
    suffix: &str,
) -> (String, Range<usize>) {
    let mut start = selection.start.min(source.len());
    while start > 0 && !source.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = selection.end.min(source.len()).max(start);
    while end < source.len() && !source.is_char_boundary(end) {
        end += 1;
    }
    let p = prefix.len();
    let s = suffix.len();

    // Case 1: delimiters sit immediately outside the selection.
    if start >= p
        && end + s <= source.len()
        && source.is_char_boundary(start - p)
        && source.is_char_boundary(end + s)
        && &source[start - p..start] == prefix
        && &source[end..end + s] == suffix
    {
        let mut out = String::with_capacity(source.len() - p - s);
        out.push_str(&source[..start - p]);
        out.push_str(&source[start..end]);
        out.push_str(&source[end + s..]);
        return (out, (start - p)..(end - p));
    }

    // Case 2: selection itself starts with prefix and ends with suffix.
    if end - start >= p + s
        && source.is_char_boundary(start + p)
        && source.is_char_boundary(end - s)
        && &source[start..start + p] == prefix
        && &source[end - s..end] == suffix
    {
        let mut out = String::with_capacity(source.len() - p - s);
        out.push_str(&source[..start]);
        out.push_str(&source[start + p..end - s]);
        out.push_str(&source[end..]);
        return (out, start..(end - p - s));
    }

    // Case 3: wrap selection (or insert empty pair with caret inside).
    let mut out = String::with_capacity(source.len() + p + s);
    out.push_str(&source[..start]);
    out.push_str(prefix);
    out.push_str(&source[start..end]);
    out.push_str(suffix);
    out.push_str(&source[end..]);
    (out, (start + p)..(end + p))
}

/// Wraps or unwraps `selection` in `source` with symmetric `marker` (e.g.
/// `"**"`, `"*"`, `"~~"`, ``"`"``), returning the new text and the updated
/// selection range.
pub fn toggle_inline_format(
    source: &str,
    selection: Range<usize>,
    marker: &str,
) -> (String, Range<usize>) {
    toggle_inline_wrap(source, selection, marker, marker)
}

/// Maps a character offset in raw inline Markdown `raw` to the corresponding
/// byte offset in its syntax-stripped `display` text.
pub fn map_source_char_to_display_byte(raw: &str, display: &str, source_char: usize) -> usize {
    if raw == display {
        return display
            .char_indices()
            .nth(source_char)
            .map_or(display.len(), |(b, _)| b);
    }
    let mut raw_chars = raw.chars();
    let mut disp_indices = display.char_indices().peekable();
    let mut consumed = 0usize;
    while consumed < source_char {
        let Some(rc) = raw_chars.next() else {
            return display.len();
        };
        consumed += 1;
        if let Some(&(_, dc)) = disp_indices.peek()
            && rc == dc
        {
            disp_indices.next();
        }
    }
    disp_indices.peek().map_or(display.len(), |&(b, _)| b)
}

/// Maps a UTF-8 byte offset in raw inline Markdown `raw` to the corresponding
/// byte offset in its syntax-stripped `display` text.
pub fn map_source_byte_to_display_byte(raw: &str, display: &str, source_byte: usize) -> usize {
    let clamped = source_byte.min(raw.len());
    let mut boundary = clamped;
    while boundary > 0 && !raw.is_char_boundary(boundary) {
        boundary -= 1;
    }
    if raw == display {
        return boundary;
    }
    let source_char = raw[..boundary].chars().count();
    map_source_char_to_display_byte(raw, display, source_char)
}

/// Maps a UTF-8 byte offset in syntax-stripped `display` text back to the
/// corresponding byte offset in the raw inline Markdown `raw`.
pub fn map_display_byte_to_source_byte(raw: &str, display: &str, display_byte: usize) -> usize {
    if display_byte == 0 {
        return 0;
    }
    let clamped = display_byte.min(display.len());
    let mut boundary = clamped;
    while boundary > 0 && !display.is_char_boundary(boundary) {
        boundary -= 1;
    }
    if raw == display {
        return boundary;
    }
    if boundary >= display.len() {
        return raw.len();
    }
    let target_chars = display[..boundary].chars().count();
    let mut disp_chars = display.chars().take(target_chars).peekable();
    let mut last_matched_end = 0usize;
    for (idx, rc) in raw.char_indices() {
        let Some(&dc) = disp_chars.peek() else {
            break;
        };
        if rc == dc {
            disp_chars.next();
            last_matched_end = idx + rc.len_utf8();
        }
    }
    if disp_chars.peek().is_none() {
        last_matched_end
    } else {
        raw.len()
    }
}
