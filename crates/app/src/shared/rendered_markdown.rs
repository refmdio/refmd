//! Live Preview styling and inline Markdown formatting helpers for
//! [`super::rendered::RenderedEditor`].
//!
//! Computes block-level typography (headings, fenced code, quotes, tables) and
//! byte-range [`TextDecoration`]s for inline Markdown syntax so that the active
//! block keeps its visual hierarchy while editing, with Markdown delimiters
//! dimmed like Obsidian's Live Preview.

use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::TextDecoration;
use gpui_kit::{App, FontStyle, FontWeight, HighlightStyle, StrikethroughStyle, UnderlineStyle, px};

/// The visual presentation of the block currently being edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveBlockStyle {
    Heading(u8),
    Code,
    Quote,
    Table,
    Body,
}

/// Classifies the block's live typography from its current Markdown source.
pub fn active_block_style(source: &str) -> ActiveBlockStyle {
    let first_line = source.lines().next().unwrap_or("");
    let trimmed = first_line.trim_start();
    let indent = first_line.len() - trimmed.len();

    if indent <= 3 {
        if let Some(level) = heading_level(trimmed) {
            return ActiveBlockStyle::Heading(level);
        }
        if is_fence_open(trimmed) {
            return ActiveBlockStyle::Code;
        }
        if trimmed.starts_with('>') {
            return ActiveBlockStyle::Quote;
        }
    }

    let mut lines = source.lines();
    if let (Some(l1), Some(l2)) = (lines.next(), lines.next())
        && l1.contains('|')
        && is_table_delimiter(l2)
    {
        return ActiveBlockStyle::Table;
    }

    ActiveBlockStyle::Body
}

fn heading_level(trimmed: &str) -> Option<u8> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && trimmed[hashes..]
            .bytes()
            .next()
            .is_none_or(|b| b == b' ' || b == b'\t')
    {
        Some(hashes as u8)
    } else {
        None
    }
}

fn is_fence_open(trimmed: &str) -> bool {
    let Some(first) = trimmed.bytes().next() else {
        return false;
    };
    if first != b'`' && first != b'~' {
        return false;
    }
    trimmed.bytes().take_while(|&b| b == first).count() >= 3
}

fn is_table_delimiter(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('-')
        && trimmed.contains('|')
        && trimmed
            .bytes()
            .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

/// Builds live Markdown syntax decorations for the active block.
pub fn inline_decorations(source: &str, cx: &App) -> Vec<TextDecoration> {
    let theme = cx.theme();
    let syntax = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.65)),
        ..Default::default()
    };
    let marker_style = HighlightStyle {
        color: Some(theme.muted_foreground),
        font_weight: Some(FontWeight::MEDIUM),
        ..Default::default()
    };
    let bold_style = HighlightStyle {
        font_weight: Some(FontWeight::BOLD),
        ..Default::default()
    };
    let italic_style = HighlightStyle {
        font_style: Some(FontStyle::Italic),
        ..Default::default()
    };
    let strike_style = HighlightStyle {
        color: Some(theme.muted_foreground),
        strikethrough: Some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(theme.muted_foreground),
        }),
        ..Default::default()
    };
    let code_style = HighlightStyle {
        color: Some(theme.accent_foreground),
        background_color: Some(theme.muted.opacity(0.85)),
        ..Default::default()
    };
    let link_style = HighlightStyle {
        color: Some(theme.link),
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(theme.link),
            wavy: false,
        }),
        ..Default::default()
    };
    let tag_style = HighlightStyle {
        color: Some(theme.primary),
        ..Default::default()
    };

    let mut out = Vec::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let mut line_start = 0;

    for raw_line in source.split_inclusive('\n') {
        let line = raw_line.trim_end_matches('\n').trim_end_matches('\r');
        let trimmed = line.trim_start();
        let leading = line.len() - trimmed.len();

        if let Some((fence_ch, fence_len)) = in_fence {
            let count = trimmed.bytes().take_while(|&b| b == fence_ch).count();
            if leading <= 3 && count >= fence_len && trimmed[count..].trim().is_empty() {
                out.push(TextDecoration::new(
                    line_start..line_start + line.len(),
                    syntax,
                ));
                in_fence = None;
            }
            line_start += raw_line.len();
            continue;
        }

        if leading <= 3 && is_fence_open(trimmed) {
            let fence_ch = trimmed.as_bytes()[0];
            let fence_len = trimmed.bytes().take_while(|&b| b == fence_ch).count();
            out.push(TextDecoration::new(
                line_start..line_start + line.len(),
                syntax,
            ));
            in_fence = Some((fence_ch, fence_len));
            line_start += raw_line.len();
            continue;
        }

        let mut content_start = line_start + leading;

        // Heading hashes (`# ` .. `###### `).
        if leading <= 3
            && let Some(level) = heading_level(trimmed)
        {
            let mut end = content_start + level as usize;
            if line.as_bytes().get(leading + level as usize) == Some(&b' ') {
                end += 1;
            }
            out.push(TextDecoration::new(content_start..end, syntax));
            content_start = end;
        } else if leading <= 3 && trimmed.starts_with('>') {
            // Blockquote marker (`>` or `> `).
            let mut end = content_start + 1;
            if line.as_bytes().get(leading + 1) == Some(&b' ') {
                end += 1;
            }
            out.push(TextDecoration::new(content_start..end, marker_style));
            content_start = end;
        } else if let Some((marker_len, checked)) = list_or_task_prefix(trimmed) {
            let end = content_start + marker_len;
            out.push(TextDecoration::new(content_start..end, marker_style));
            content_start = end;
            if checked == Some(true) && content_start < line_start + line.len() {
                out.push(TextDecoration::new(
                    content_start..line_start + line.len(),
                    strike_style,
                ));
            }
        }

        // Inline Markdown tokens within the rest of the line.
        let line_end = line_start + line.len();
        if content_start < line_end {
            scan_inline(
                source,
                content_start,
                line_end,
                &InlineStyles {
                    syntax,
                    bold: bold_style,
                    italic: italic_style,
                    strike: strike_style,
                    code: code_style,
                    link: link_style,
                    tag: tag_style,
                },
                &mut out,
            );
        }

        line_start += raw_line.len();
    }

    out
}

/// Returns `(prefix_byte_len, Option<task_checked>)` if `trimmed` begins with a
/// list item or task list marker.
fn list_or_task_prefix(trimmed: &str) -> Option<(usize, Option<bool>)> {
    let base = if trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
    {
        2
    } else {
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if (1..=9).contains(&digits)
            && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')'))
            && trimmed.as_bytes().get(digits + 1) == Some(&b' ')
        {
            digits + 2
        } else {
            return None;
        }
    };
    let rest = &trimmed[base..];
    if rest.starts_with("[ ] ") {
        Some((base + 4, Some(false)))
    } else if rest.starts_with("[x] ") || rest.starts_with("[X] ") {
        Some((base + 4, Some(true)))
    } else {
        Some((base, None))
    }
}

struct InlineStyles {
    syntax: HighlightStyle,
    bold: HighlightStyle,
    italic: HighlightStyle,
    strike: HighlightStyle,
    code: HighlightStyle,
    link: HighlightStyle,
    tag: HighlightStyle,
}

fn scan_inline(
    source: &str,
    from: usize,
    to: usize,
    styles: &InlineStyles,
    out: &mut Vec<TextDecoration>,
) {
    let bytes = source.as_bytes();
    let mut i = from;

    while i < to {
        match bytes[i] {
            b'\\' if i + 1 < to => {
                // Escaped character: dim backslash and skip next char.
                out.push(TextDecoration::new(i..i + 1, styles.syntax));
                let next_len = source[i + 1..to]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
                i += 1 + next_len;
            }
            b'`' => {
                let ticks = bytes[i..to].iter().take_while(|&&b| b == b'`').count();
                if let Some(close) = find_closing_ticks(bytes, i + ticks, to, ticks) {
                    out.push(TextDecoration::new(i..i + ticks, styles.syntax));
                    if i + ticks < close {
                        out.push(TextDecoration::new(i + ticks..close, styles.code));
                    }
                    out.push(TextDecoration::new(close..close + ticks, styles.syntax));
                    i = close + ticks;
                } else {
                    i += ticks;
                }
            }
            b'[' if i + 1 < to && bytes[i + 1] == b'[' => {
                // Wikilink `[[target]]` or `[[target|alias]]`.
                if let Some(rel_close) = source[i + 2..to].find("]]") {
                    let close = i + 2 + rel_close;
                    if close > i + 2 {
                        out.push(TextDecoration::new(i..i + 2, styles.syntax));
                        if let Some(pipe_rel) = source[i + 2..close].find('|') {
                            let pipe = i + 2 + pipe_rel;
                            out.push(TextDecoration::new(i + 2..pipe + 1, styles.syntax));
                            if pipe + 1 < close {
                                out.push(TextDecoration::new(pipe + 1..close, styles.link));
                            }
                        } else {
                            out.push(TextDecoration::new(i + 2..close, styles.link));
                        }
                        out.push(TextDecoration::new(close..close + 2, styles.syntax));
                        i = close + 2;
                        continue;
                    }
                }
                i += 2;
            }
            b'[' => {
                // Markdown link `[label](url)`.
                if let Some(label_end_rel) = source[i + 1..to].find("](") {
                    let label_end = i + 1 + label_end_rel;
                    if let Some(url_end_rel) = source[label_end + 2..to].find(')') {
                        let url_end = label_end + 2 + url_end_rel;
                        out.push(TextDecoration::new(i..i + 1, styles.syntax));
                        if i + 1 < label_end {
                            out.push(TextDecoration::new(i + 1..label_end, styles.link));
                        }
                        out.push(TextDecoration::new(label_end..url_end + 1, styles.syntax));
                        i = url_end + 1;
                        continue;
                    }
                }
                i += 1;
            }
            b'~' if i + 1 < to && bytes[i + 1] == b'~' => {
                if let Some(rel_close) = source[i + 2..to].find("~~") {
                    let close = i + 2 + rel_close;
                    if close > i + 2 {
                        out.push(TextDecoration::new(i..i + 2, styles.syntax));
                        out.push(TextDecoration::new(i + 2..close, styles.strike));
                        out.push(TextDecoration::new(close..close + 2, styles.syntax));
                        i = close + 2;
                        continue;
                    }
                }
                i += 2;
            }
            b'*' | b'_' => {
                let ch = bytes[i];
                let is_double = i + 1 < to && bytes[i + 1] == ch;
                if is_double {
                    let delim = if ch == b'*' { "**" } else { "__" };
                    if let Some(rel_close) = source[i + 2..to].find(delim) {
                        let close = i + 2 + rel_close;
                        if close > i + 2 && bytes[i + 2] != b' ' {
                            out.push(TextDecoration::new(i..i + 2, styles.syntax));
                            out.push(TextDecoration::new(i + 2..close, styles.bold));
                            out.push(TextDecoration::new(close..close + 2, styles.syntax));
                            i = close + 2;
                            continue;
                        }
                    }
                    i += 2;
                } else {
                    // Avoid matching underscores inside identifiers (`foo_bar_baz`).
                    let prev_word =
                        ch == b'_' && i > from && bytes[i - 1].is_ascii_alphanumeric();
                    if !prev_word
                        && let Some(close) = find_single_delim(bytes, i + 1, to, ch)
                        && close > i + 1
                        && bytes[i + 1] != b' '
                    {
                        out.push(TextDecoration::new(i..i + 1, styles.syntax));
                        out.push(TextDecoration::new(i + 1..close, styles.italic));
                        out.push(TextDecoration::new(close..close + 1, styles.syntax));
                        i = close + 1;
                        continue;
                    }
                    i += 1;
                }
            }
            b'#' => {
                let at_word_start =
                    i == from || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'(';
                if at_word_start && i + 1 < to && !bytes[i + 1].is_ascii_whitespace() && bytes[i + 1] != b'#' {
                    let mut end = i + 1;
                    while end < to {
                        let ch = source[end..to].chars().next().unwrap();
                        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/') {
                            end += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    if end > i + 1 {
                        out.push(TextDecoration::new(i..end, styles.tag));
                        i = end;
                        continue;
                    }
                }
                i += 1;
            }
            _ => {
                let step = source[i..to].chars().next().map_or(1, char::len_utf8);
                i += step;
            }
        }
    }
}

fn find_closing_ticks(bytes: &[u8], mut i: usize, to: usize, ticks: usize) -> Option<usize> {
    while i < to {
        if bytes[i] == b'`' {
            let count = bytes[i..to].iter().take_while(|&&b| b == b'`').count();
            if count == ticks {
                return Some(i);
            }
            i += count;
        } else {
            i += 1;
        }
    }
    None
}

fn find_single_delim(bytes: &[u8], mut i: usize, to: usize, delim: u8) -> Option<usize> {
    while i < to {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == delim {
            let doubled = i + 1 < to && bytes[i + 1] == delim;
            if !doubled && bytes[i - 1] != b' ' {
                return Some(i);
            }
            if doubled {
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Wraps or unwraps `selection` in `source` with `marker` (e.g. `"**"`, `"*"`,
/// `"~~"`, ``"`"``), returning the new text and the updated selection range.
pub fn toggle_inline_format(
    source: &str,
    selection: Range<usize>,
    marker: &str,
) -> (String, Range<usize>) {
    let start = selection.start.min(source.len());
    let end = selection.end.min(source.len()).max(start);
    let m = marker.len();

    // Case 1: marker sits immediately outside the selection.
    if start >= m
        && end + m <= source.len()
        && source.is_char_boundary(start - m)
        && source.is_char_boundary(end + m)
        && &source[start - m..start] == marker
        && &source[end..end + m] == marker
    {
        let mut out = String::with_capacity(source.len() - 2 * m);
        out.push_str(&source[..start - m]);
        out.push_str(&source[start..end]);
        out.push_str(&source[end + m..]);
        return (out, (start - m)..(end - m));
    }

    // Case 2: selection itself starts and ends with marker.
    if end - start >= 2 * m
        && &source[start..start + m] == marker
        && &source[end - m..end] == marker
    {
        let mut out = String::with_capacity(source.len() - 2 * m);
        out.push_str(&source[..start]);
        out.push_str(&source[start + m..end - m]);
        out.push_str(&source[end..]);
        return (out, start..(end - 2 * m));
    }

    // Case 3: wrap selection (or insert empty pair with caret inside).
    let mut out = String::with_capacity(source.len() + 2 * m);
    out.push_str(&source[..start]);
    out.push_str(marker);
    out.push_str(&source[start..end]);
    out.push_str(marker);
    out.push_str(&source[end..]);
    (out, (start + m)..(end + m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_active_block_styles() {
        assert_eq!(active_block_style("# Title"), ActiveBlockStyle::Heading(1));
        assert_eq!(
            active_block_style("### Subheading"),
            ActiveBlockStyle::Heading(3)
        );
        assert_eq!(active_block_style("#tag"), ActiveBlockStyle::Body);
        assert_eq!(
            active_block_style("```rust\nfn main() {}\n```"),
            ActiveBlockStyle::Code
        );
        assert_eq!(active_block_style("> quoted"), ActiveBlockStyle::Quote);
        assert_eq!(
            active_block_style("| a | b |\n|---|---|\n| 1 | 2 |"),
            ActiveBlockStyle::Table
        );
        assert_eq!(active_block_style("plain paragraph"), ActiveBlockStyle::Body);
    }

    #[test]
    fn toggles_inline_formatting_wrappers() {
        let (wrapped, sel) = toggle_inline_format("hello world", 6..11, "**");
        assert_eq!(wrapped, "hello **world**");
        assert_eq!(sel, 8..13);

        let (unwrapped, sel) = toggle_inline_format(&wrapped, sel, "**");
        assert_eq!(unwrapped, "hello world");
        assert_eq!(sel, 6..11);

        let (empty_pair, sel) = toggle_inline_format("hello ", 6..6, "`");
        assert_eq!(empty_pair, "hello ``");
        assert_eq!(sel, 7..7);
    }
}
