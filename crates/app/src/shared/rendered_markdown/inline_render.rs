//! Concealed/rendered inline Markdown formatting for non-active Live Preview
//! lines.

use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    App, FontStyle, FontWeight, HighlightStyle, StrikethroughStyle, UnderlineStyle, px,
};

use super::inline_tokens::{InlineToken, next_inline_token, split_trailing_block_id};

/// Concealed/rendered inline representation of a single non-active Markdown
/// line, ready for `gpui_kit::StyledText::new(text).with_highlights(highlights)`.
pub struct RenderedInline {
    pub text: String,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
    pub links: Vec<(Range<usize>, String)>,
    pub math_spans: Vec<(Range<usize>, String)>,
}

/// Strips inline Markdown syntax delimiters (`**`, `*`, `***`, `~~`, `==`,
/// `` ` ``, `%%...%%`, `[label](url)`, `[[target|alias]]`, `[^1]`, `^[note]`,
/// trailing `^block-id`) recursively so nested emphasis, inline code inside
/// bold, highlights, hidden comments, and footnote references all render cleanly.
pub fn render_inline_styled(source: &str, cx: &App) -> RenderedInline {
    let theme = cx.theme();
    let palette = RenderInlinePalette {
        bold: HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        italic: HighlightStyle {
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        strike: HighlightStyle {
            color: Some(theme.muted_foreground),
            strikethrough: Some(StrikethroughStyle {
                thickness: px(1.),
                color: Some(theme.muted_foreground),
            }),
            ..Default::default()
        },
        highlight: HighlightStyle {
            background_color: Some(theme.warning.opacity(0.28)),
            ..Default::default()
        },
        code: HighlightStyle {
            color: Some(theme.accent_foreground),
            background_color: Some(theme.muted.opacity(0.85)),
            ..Default::default()
        },
        link: HighlightStyle {
            color: Some(theme.link),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(theme.link),
                wavy: false,
            }),
            ..Default::default()
        },
        tag: HighlightStyle {
            color: Some(theme.link),
            background_color: Some(theme.primary.opacity(0.14)),
            ..Default::default()
        },
        footnote: HighlightStyle {
            color: Some(theme.link),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        },
        block_id: HighlightStyle {
            color: Some(theme.muted_foreground.opacity(0.55)),
            ..Default::default()
        },
    };

    let (body, trailing_block_id) = split_trailing_block_id(source);
    let mut out = String::with_capacity(source.len());
    let mut highlights = Vec::new();
    let mut links = Vec::new();
    let mut math_spans = Vec::new();

    render_inline_span(
        body,
        HighlightStyle::default(),
        &palette,
        0,
        &mut out,
        &mut highlights,
        &mut links,
        &mut math_spans,
    );

    if let Some(block_id) = trailing_block_id {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        let s = out.len();
        out.push('^');
        out.push_str(block_id);
        let e = out.len();
        push_highlight(&mut highlights, s..e, palette.block_id);
    }

    RenderedInline {
        text: out,
        highlights,
        links,
        math_spans,
    }
}

struct RenderInlinePalette {
    bold: HighlightStyle,
    italic: HighlightStyle,
    strike: HighlightStyle,
    highlight: HighlightStyle,
    code: HighlightStyle,
    link: HighlightStyle,
    tag: HighlightStyle,
    footnote: HighlightStyle,
    block_id: HighlightStyle,
}

pub(super) fn merge_highlight(base: HighlightStyle, overlay: HighlightStyle) -> HighlightStyle {
    HighlightStyle {
        color: overlay.color.or(base.color),
        font_weight: overlay.font_weight.or(base.font_weight),
        font_style: overlay.font_style.or(base.font_style),
        background_color: overlay.background_color.or(base.background_color),
        underline: overlay.underline.or(base.underline),
        strikethrough: overlay.strikethrough.or(base.strikethrough),
        fade_out: overlay.fade_out.or(base.fade_out),
    }
}

pub(super) fn push_highlight(
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
    range: Range<usize>,
    style: HighlightStyle,
) {
    if range.is_empty() || style == HighlightStyle::default() {
        return;
    }
    if let Some((last_range, last_style)) = highlights.last_mut()
        && last_range.end == range.start
        && *last_style == style
    {
        last_range.end = range.end;
        return;
    }
    highlights.push((range, style));
}

#[allow(clippy::too_many_arguments)]
fn render_inline_span(
    source: &str,
    base: HighlightStyle,
    palette: &RenderInlinePalette,
    depth: u8,
    out: &mut String,
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
    links: &mut Vec<(Range<usize>, String)>,
    math_spans: &mut Vec<(Range<usize>, String)>,
) {
    if depth > 8 {
        let s = out.len();
        out.push_str(source);
        push_highlight(highlights, s..out.len(), base);
        return;
    }
    let to = source.len();
    let mut i = 0;

    while i < to {
        let (token, next) = next_inline_token(source, i, 0, to);
        i = next;
        match token {
            InlineToken::Escaped { ch, .. } | InlineToken::Plain(ch) => {
                let s = out.len();
                out.push_str(&source[ch]);
                push_highlight(highlights, s..out.len(), base);
            }
            InlineToken::Comment(_) => {}
            InlineToken::Math { body, .. } => {
                let expr = &source[body];
                let s = out.len();
                out.push_str(expr);
                let e = out.len();
                let math_style = HighlightStyle {
                    color: Some(palette.code.color.unwrap_or_default()),
                    background_color: palette.code.background_color,
                    font_style: Some(FontStyle::Italic),
                    ..Default::default()
                };
                push_highlight(highlights, s..e, merge_highlight(base, math_style));
                if !expr.trim().is_empty() {
                    math_spans.push((s..e, expr.to_owned()));
                }
            }
            InlineToken::Code { body, .. } => {
                let s = out.len();
                out.push_str(&source[body]);
                push_highlight(
                    highlights,
                    s..out.len(),
                    merge_highlight(base, palette.code),
                );
            }
            InlineToken::InlineFootnote { body, .. } => {
                let s = out.len();
                out.push('(');
                out.push_str(&source[body]);
                out.push(')');
                push_highlight(
                    highlights,
                    s..out.len(),
                    merge_highlight(base, palette.block_id),
                );
            }
            InlineToken::FootnoteRef { id, .. } => {
                let id_str = &source[id];
                let s = out.len();
                out.push('[');
                out.push_str(id_str);
                out.push(']');
                let e = out.len();
                push_highlight(highlights, s..e, merge_highlight(base, palette.footnote));
                links.push((s..e, format!("#fn:{id_str}")));
            }
            InlineToken::Wikilink {
                target, display, ..
            } => {
                let s = out.len();
                out.push_str(&source[display]);
                let e = out.len();
                if s < e {
                    push_highlight(highlights, s..e, merge_highlight(base, palette.link));
                    links.push((s..e, source[target].to_owned()));
                }
            }
            InlineToken::Image { alt, .. } => {
                let alt_str = &source[alt];
                let label = if alt_str.is_empty() { "image" } else { alt_str };
                let s = out.len();
                out.push_str(label);
                push_highlight(
                    highlights,
                    s..out.len(),
                    merge_highlight(base, palette.code),
                );
            }
            InlineToken::Link { label, url, .. } => {
                let s = out.len();
                render_inline_span(
                    &source[label],
                    merge_highlight(base, palette.link),
                    palette,
                    depth + 1,
                    out,
                    highlights,
                    links,
                    math_spans,
                );
                let e = out.len();
                if s < e {
                    links.push((s..e, source[url].to_owned()));
                }
            }
            InlineToken::Highlight { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.highlight),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::Strike { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.strike),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::BoldItalic { body, .. } => {
                let merged = merge_highlight(merge_highlight(base, palette.bold), palette.italic);
                render_inline_span(
                    &source[body],
                    merged,
                    palette,
                    depth + 1,
                    out,
                    highlights,
                    links,
                    math_spans,
                );
            }
            InlineToken::Bold { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.bold),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::Italic { body, .. } => render_inline_span(
                &source[body],
                merge_highlight(base, palette.italic),
                palette,
                depth + 1,
                out,
                highlights,
                links,
                math_spans,
            ),
            InlineToken::Autolink { url, .. } | InlineToken::BareUrl(url) => {
                let url_str = &source[url];
                let s = out.len();
                out.push_str(url_str);
                let e = out.len();
                push_highlight(highlights, s..e, merge_highlight(base, palette.link));
                links.push((s..e, url_str.to_owned()));
            }
            InlineToken::Tag(range) => {
                let raw = &source[range];
                let s = out.len();
                out.push_str(raw);
                let e = out.len();
                push_highlight(highlights, s..e, merge_highlight(base, palette.tag));
                if let Some(tag) = raw.strip_prefix('#') {
                    links.push((s..e, format!("#tag:{tag}")));
                }
            }
        }
    }
}
