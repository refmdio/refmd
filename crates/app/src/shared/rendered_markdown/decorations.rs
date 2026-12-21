//! Syntax decorations for active Live Preview blocks and Source Mode lines.

use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::TextDecoration;
use gpui_kit::{
    App, FontStyle, FontWeight, HighlightStyle, StrikethroughStyle, UnderlineStyle, px,
};

use super::inline_render::{merge_highlight, push_highlight};
use super::inline_tokens::{InlineToken, next_inline_token, split_trailing_block_id};
use super::units::{LiveUnitKind, heading_level, is_fence_open, is_table_delimiter};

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
        color: Some(theme.link),
        background_color: Some(theme.primary.opacity(0.14)),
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

        // Inline Markdown tokens within the rest of the line (with trailing
        // `^block-id` dimmed separately).
        let line_end = line_start + line.len();
        let (body_slice, trailing_id) = split_trailing_block_id(&source[content_start..line_end]);
        let scan_end = if trailing_id.is_some() {
            let id_start = content_start + body_slice.len();
            if id_start < line_end {
                out.push(TextDecoration::new(id_start..line_end, syntax));
            }
            id_start
        } else {
            line_end
        };
        if content_start < scan_end {
            let highlight_style = HighlightStyle {
                background_color: Some(theme.warning.opacity(0.28)),
                ..Default::default()
            };
            let comment_style = HighlightStyle {
                color: Some(theme.muted_foreground.opacity(0.55)),
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            };
            let bold_italic_style = HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                font_style: Some(FontStyle::Italic),
                ..Default::default()
            };
            scan_inline(
                source,
                content_start,
                scan_end,
                &InlineStyles {
                    syntax,
                    bold: bold_style,
                    italic: italic_style,
                    bold_italic: bold_italic_style,
                    strike: strike_style,
                    highlight: highlight_style,
                    comment: comment_style,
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

/// Syntax decorations for a single raw YAML frontmatter line in Source Mode.
pub fn frontmatter_line_decorations(
    line: &str,
    is_delimiter: bool,
    cx: &App,
) -> Vec<TextDecoration> {
    if line.is_empty() {
        return Vec::new();
    }
    let theme = cx.theme();
    let delim = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.55)),
        ..Default::default()
    };
    let comment = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.6)),
        font_style: Some(FontStyle::Italic),
        ..Default::default()
    };
    let key_style = HighlightStyle {
        color: Some(theme.accent_foreground),
        font_weight: Some(FontWeight::MEDIUM),
        ..Default::default()
    };
    let value_style = HighlightStyle {
        color: Some(theme.muted_foreground),
        ..Default::default()
    };

    if is_delimiter {
        return vec![TextDecoration::new(0..line.len(), delim)];
    }
    let trimmed = line.trim_start();
    let leading = line.len() - trimmed.len();
    if trimmed.starts_with('#') {
        return vec![TextDecoration::new(leading..line.len(), comment)];
    }
    if trimmed.starts_with("- ") || trimmed == "-" {
        let mut out = vec![TextDecoration::new(
            leading..(leading + 2).min(line.len()),
            delim,
        )];
        if leading + 2 < line.len() {
            out.push(TextDecoration::new(leading + 2..line.len(), value_style));
        }
        return out;
    }
    if leading == 0
        && let Some(colon) = line.find(':')
    {
        let mut out = vec![
            TextDecoration::new(0..colon, key_style),
            TextDecoration::new(colon..colon + 1, delim),
        ];
        if colon + 1 < line.len() {
            out.push(TextDecoration::new(colon + 1..line.len(), value_style));
        }
        return out;
    }
    vec![TextDecoration::new(0..line.len(), value_style)]
}

/// Syntax decorations for a single GFM pipe table row in Source Mode.
pub fn table_line_decorations(line: &str, cx: &App) -> Vec<TextDecoration> {
    let theme = cx.theme();
    let syntax = HighlightStyle {
        color: Some(theme.muted_foreground.opacity(0.6)),
        ..Default::default()
    };
    if is_table_delimiter(line) {
        return vec![TextDecoration::new(0..line.len(), syntax)];
    }
    let mut out = inline_decorations(line, cx);
    for (idx, b) in line.bytes().enumerate() {
        if b == b'|' {
            out.push(TextDecoration::new(idx..idx + 1, syntax));
        }
    }
    out
}

/// Computes `TextDecoration`s for a single Source Mode line, shared by both
/// inactive `StyledText` rows and the active `Textarea` so caret focus causes
/// zero visual jump.
pub fn source_line_decorations(line: &str, kind: &LiveUnitKind, cx: &App) -> Vec<TextDecoration> {
    match kind {
        LiveUnitKind::FrontMatterLine { is_delimiter } => {
            frontmatter_line_decorations(line, *is_delimiter, cx)
        }
        LiveUnitKind::TableLine => table_line_decorations(line, cx),
        LiveUnitKind::Rule => vec![TextDecoration::new(
            0..line.len(),
            HighlightStyle {
                color: Some(cx.theme().muted_foreground.opacity(0.6)),
                ..Default::default()
            },
        )],
        LiveUnitKind::CodeFenceOpen { .. } | LiveUnitKind::CodeFenceClose { .. } => {
            vec![TextDecoration::new(
                0..line.len(),
                HighlightStyle {
                    color: Some(cx.theme().muted_foreground.opacity(0.65)),
                    ..Default::default()
                },
            )]
        }
        _ => inline_decorations(line, cx),
    }
}

/// Flattens potentially overlapping [`TextDecoration`]s into sorted,
/// non-overlapping `(Range<usize>, HighlightStyle)` spans for `StyledText`.
pub fn decorations_to_highlights(
    len: usize,
    decorations: &[TextDecoration],
) -> Vec<(Range<usize>, HighlightStyle)> {
    if len == 0 || decorations.is_empty() {
        return Vec::new();
    }
    let mut boundaries: Vec<usize> = Vec::with_capacity(decorations.len() * 2);
    for d in decorations {
        let s = d.range.start.min(len);
        let e = d.range.end.min(len);
        if s < e {
            boundaries.push(s);
            boundaries.push(e);
        }
    }
    if boundaries.is_empty() {
        return Vec::new();
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut out = Vec::new();
    for pair in boundaries.windows(2) {
        let (s, e) = (pair[0], pair[1]);
        let mut combined = HighlightStyle::default();
        for d in decorations {
            if d.range.start <= s && d.range.end >= e {
                combined = merge_highlight(combined, d.style);
            }
        }
        push_highlight(&mut out, s..e, combined);
    }
    out
}

/// Returns `(prefix_byte_len, Option<task_checked>)` if `trimmed` begins with a
/// list item or task list marker.
fn list_or_task_prefix(trimmed: &str) -> Option<(usize, Option<bool>)> {
    let base =
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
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
    bold_italic: HighlightStyle,
    strike: HighlightStyle,
    highlight: HighlightStyle,
    comment: HighlightStyle,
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
    let mut i = from;
    while i < to {
        let (token, next) = next_inline_token(source, i, from, to);
        i = next;
        match token {
            InlineToken::Escaped { slash, .. } => {
                out.push(TextDecoration::new(slash, styles.syntax));
            }
            InlineToken::Comment(full) => {
                out.push(TextDecoration::new(full, styles.comment));
            }
            InlineToken::Math { open, body, close } | InlineToken::Code { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                if !body.is_empty() {
                    out.push(TextDecoration::new(body, styles.code));
                }
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::InlineFootnote { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.comment));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::FootnoteRef { open, id, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(id, styles.link));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Wikilink {
                open, pipe, close, ..
            } => {
                out.push(TextDecoration::new(open.clone(), styles.syntax));
                if let Some(pipe_pos) = pipe {
                    out.push(TextDecoration::new(open.end..pipe_pos + 1, styles.syntax));
                    if pipe_pos + 1 < close.start {
                        out.push(TextDecoration::new(pipe_pos + 1..close.start, styles.link));
                    }
                } else {
                    out.push(TextDecoration::new(open.end..close.start, styles.link));
                }
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Image { open, alt, tail } => {
                out.push(TextDecoration::new(open, styles.syntax));
                if !alt.is_empty() {
                    out.push(TextDecoration::new(alt, styles.link));
                }
                out.push(TextDecoration::new(tail, styles.syntax));
            }
            InlineToken::Link {
                open, label, tail, ..
            } => {
                out.push(TextDecoration::new(open, styles.syntax));
                if !label.is_empty() {
                    out.push(TextDecoration::new(label, styles.link));
                }
                out.push(TextDecoration::new(tail, styles.syntax));
            }
            InlineToken::Highlight { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.highlight));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Strike { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.strike));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::BoldItalic { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.bold_italic));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Bold { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.bold));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Italic { open, body, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(body, styles.italic));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::Autolink { open, url, close } => {
                out.push(TextDecoration::new(open, styles.syntax));
                out.push(TextDecoration::new(url, styles.link));
                out.push(TextDecoration::new(close, styles.syntax));
            }
            InlineToken::BareUrl(url) => {
                out.push(TextDecoration::new(url, styles.link));
            }
            InlineToken::Tag(range) => {
                out.push(TextDecoration::new(range, styles.tag));
            }
            InlineToken::Plain(_) => {}
        }
    }
}
