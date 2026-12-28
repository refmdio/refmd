//! Live Preview inline tokens for the active `Textarea` in
//! [`RenderedEditor`].
//!
//! Keeps block prefixes (unordered bullets `•`, task checkboxes, ordered list
//! numbers, blockquote markers, footnote definition badges) and inline
//! Markdown syntax (`**bold**`, `*italic*`, `` `code` ``, `[label](url)`,
//! `[[target|alias]]`, `$math$`, `[^1]`, `^[note]`, `<url>`, `#tag`,
//! `%%comment%%`, `\\escape`) rendered in place until the caret or selection
//! actually touches that specific token's byte range.

use std::ops::Range;

use gpui_kit::base::input::{InlineToken, InlineTokenClickEvent, InlineTokenContext, InputContent};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::RenderedEditor;
use super::helpers::boundary;
use crate::shared::rendered_markdown::{
    ActiveBlockStyle, LiveUnitKind, MarkdownInlineToken, next_inline_token,
    split_trailing_block_id, unit_typography,
};
use crate::shared::workbench::Hooks;

/// Maximum character length for rendering an inline emphasis/code/link span as
/// a single atomic `InlineToken`. Longer spans keep their inner text as normal
/// soft-wrappable `Textarea` text styled via `TextDecoration` and collapse
/// only their opening/closing syntax delimiters.
const MAX_ATOMIC_SPAN_CHARS: usize = 48;

const PREFIX_BULLET: &str = "lp:bullet:";
const PREFIX_OL: &str = "lp:ol:";
const PREFIX_TASK: &str = "lp:task:";
const PREFIX_QUOTE: &str = "lp:quote:";
const PREFIX_FNDEF: &str = "lp:fndef:";
const PREFIX_HIDE: &str = "lp:hide";
const PREFIX_CODE: &str = "lp:code";
const PREFIX_LINK: &str = "lp:link:";
const PREFIX_WIKI: &str = "lp:wiki:";
const PREFIX_IMAGE: &str = "lp:img";
const PREFIX_MATH: &str = "lp:math";
const PREFIX_FNREF: &str = "lp:fnref";
const PREFIX_INLINE_FN: &str = "lp:ifn";
const PREFIX_TAG: &str = "lp:tag";
const PREFIX_BOLD: &str = "lp:bold";
const PREFIX_ITALIC: &str = "lp:italic";
const PREFIX_BOLD_ITALIC: &str = "lp:bi";
const PREFIX_STRIKE: &str = "lp:strike";
const PREFIX_HIGHLIGHT: &str = "lp:hl";
const STRIKE_FLAG: &str = "lp:s:";

/// Returns whether a token ID belongs to a Live Preview block prefix (`- `,
/// `1. `, `- [ ] `, `> `, `[^1]: `).
pub(super) fn is_block_prefix_token_id(id: &str) -> bool {
    id.starts_with(PREFIX_BULLET)
        || id.starts_with(PREFIX_OL)
        || id.starts_with(PREFIX_TASK)
        || id.starts_with(PREFIX_QUOTE)
        || id.starts_with(PREFIX_FNDEF)
}

fn has_disallowed_token_chars(s: &str) -> bool {
    s.is_empty()
        || s.chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

fn with_strike_flag(id: &str, strike_all: bool) -> String {
    if strike_all {
        format!("{STRIKE_FLAG}{id}")
    } else {
        id.to_owned()
    }
}

fn push_token(
    content: InputContent,
    source: &str,
    range: Range<usize>,
    id: impl Into<SharedString>,
    label: &str,
) -> InputContent {
    let Some(raw) = source.get(range.clone()) else {
        return content;
    };
    if has_disallowed_token_chars(raw) || has_disallowed_token_chars(label) {
        return content;
    }
    let token = InlineToken::new(id, raw.to_owned()).with_label(label.to_owned());
    match content.clone().with_token(range, token) {
        Ok(updated) => updated,
        Err(_) => content,
    }
}

fn has_nested_inline_syntax(body: &str) -> bool {
    body.bytes().any(|b| {
        matches!(
            b,
            b'\\' | b'`' | b'[' | b']' | b'!' | b'*' | b'_' | b'~' | b'=' | b'$' | b'%' | b'<'
        )
    })
}

/// Builds the Live Preview [`InputContent`] token set for `source` given the
/// active unit kind, primary selection range, and any extra touched ranges
/// (such as Neovim Normal block cursor or Visual selection).
pub(super) fn build_live_preview_tokens(
    source: &str,
    active_kind: Option<&LiveUnitKind>,
    sel: Range<usize>,
    extra_touched: &[Range<usize>],
    allow_block_prefix: bool,
) -> InputContent {
    let mut content = InputContent::new(source.to_owned());
    if source.is_empty() || source.contains('\n') || source.contains('\r') {
        return content;
    }

    // Raw-syntax blocks never conceal syntax markers.
    if matches!(
        active_kind,
        Some(
            LiveUnitKind::CodeFenceOpen { .. }
                | LiveUnitKind::CodeLine { .. }
                | LiveUnitKind::CodeFenceClose { .. }
                | LiveUnitKind::Code { .. }
                | LiveUnitKind::FrontMatter
                | LiveUnitKind::FrontMatterLine { .. }
                | LiveUnitKind::TableLine
                | LiveUnitKind::Rule
                | LiveUnitKind::MathBlock
                | LiveUnitKind::Callout { .. }
                | LiveUnitKind::Image(_)
                | LiveUnitKind::Embed(_)
        )
    ) {
        return content;
    }

    let sel_start = sel.start.min(source.len());
    let sel_end = sel.end.min(source.len());
    let touches = |range: &Range<usize>| -> bool {
        (sel_start <= range.end && sel_end >= range.start)
            || extra_touched
                .iter()
                .any(|r| r.start <= range.end && r.end >= range.start)
    };
    let prefix_touched =
        |cs: usize| -> bool { sel_start < cs || extra_touched.iter().any(|r| r.start < cs) };

    // 1. Block prefix token (`0..content_start`), active only when the prefix
    //    is completed with trailing whitespace and no cursor/selection touches
    //    `0..cs`.
    let mut scan_start = 0usize;
    let mut strike_all = false;
    if allow_block_prefix {
        match active_kind {
            Some(LiveUnitKind::ListItem {
                indent,
                ordered,
                task,
                content_start,
            }) => {
                let cs = (*content_start).min(source.len());
                scan_start = cs;
                strike_all = task.as_ref().is_some_and(|(checked, _)| *checked);
                let has_trailing_space =
                    source[..cs].ends_with(' ') || source[..cs].ends_with('\t');
                if cs > 0 && has_trailing_space && !prefix_touched(cs) {
                    // Skip leading tabs (control chars cannot be inside an InlineToken).
                    let tok_start = source[..cs]
                        .bytes()
                        .rposition(|b| b == b'\t')
                        .map_or(0, |p| p + 1);
                    let visual_indent = if tok_start > 0 {
                        source[tok_start..cs]
                            .bytes()
                            .take_while(|&b| b == b' ')
                            .count()
                            / 2
                    } else {
                        *indent
                    };
                    if tok_start < cs {
                        if let Some((checked, marker_rel)) = task {
                            let id = format!(
                                "{PREFIX_TASK}{visual_indent}:{}:{}:{}",
                                usize::from(*checked),
                                marker_rel.start,
                                marker_rel.end
                            );
                            let label = if *checked { "[x]" } else { "[ ]" };
                            content = push_token(content, source, tok_start..cs, id, label);
                        } else if let Some(num) = ordered {
                            let id = format!("{PREFIX_OL}{visual_indent}:{num}");
                            content = push_token(content, source, tok_start..cs, id, num);
                        } else {
                            let id = format!("{PREFIX_BULLET}{visual_indent}");
                            content = push_token(content, source, tok_start..cs, id, "•");
                        }
                    }
                }
            }
            Some(LiveUnitKind::Quote {
                depth,
                content_start,
            }) => {
                let cs = (*content_start).min(source.len());
                scan_start = cs;
                let has_trailing_space =
                    source[..cs].ends_with(' ') || source[..cs].ends_with('\t');
                if cs > 0 && has_trailing_space && !prefix_touched(cs) {
                    let tok_start = source[..cs]
                        .bytes()
                        .rposition(|b| b == b'\t')
                        .map_or(0, |p| p + 1);
                    if tok_start < cs {
                        let id = format!("{PREFIX_QUOTE}{depth}");
                        content = push_token(content, source, tok_start..cs, id, ">");
                    }
                }
            }
            Some(LiveUnitKind::FootnoteDef { id, content_start }) => {
                let cs = (*content_start).min(source.len());
                scan_start = cs;
                let has_trailing_space =
                    source[..cs].ends_with(' ') || source[..cs].ends_with('\t');
                if cs > 0 && has_trailing_space && !prefix_touched(cs) {
                    let tok_id = format!("{PREFIX_FNDEF}{id}");
                    content = push_token(content, source, 0..cs, tok_id, id);
                }
            }
            Some(LiveUnitKind::Heading(level)) => {
                // Headings reveal `# ` on the active line,
                // so start inline token scanning after the `# ` prefix.
                let trimmed = source.trim_start();
                let leading = source.len() - trimmed.len();
                let mut end = (leading + *level as usize).min(source.len());
                if source.as_bytes().get(end) == Some(&b' ') {
                    end += 1;
                }
                scan_start = end;
            }
            _ => {}
        }
    }

    // 2. Per-token inline Live Preview within `scan_start..scan_end`.
    let (body_slice, _) = split_trailing_block_id(&source[scan_start..]);
    let scan_end = scan_start + body_slice.len();
    scan_inline_tokens(content, source, scan_start, scan_end, strike_all, &touches)
}

fn scan_inline_tokens(
    mut content: InputContent,
    source: &str,
    from: usize,
    to: usize,
    strike_all: bool,
    touches: &dyn Fn(&Range<usize>) -> bool,
) -> InputContent {
    let mut i = from;
    while i < to {
        let (tok, next_i) = next_inline_token(source, i, from, to);
        match tok {
            MarkdownInlineToken::Escaped { slash, ch } => {
                let full = slash.start..ch.end;
                if !touches(&full) {
                    content = push_token(content, source, slash, PREFIX_HIDE, "\\");
                }
            }
            MarkdownInlineToken::Comment(range) => {
                if !touches(&range) {
                    content = push_token(content, source, range, PREFIX_HIDE, "comment");
                }
            }
            MarkdownInlineToken::Math { open, body, close } => {
                let full = open.start..close.end;
                if !touches(&full) {
                    let body_str = &source[body];
                    if body_str.chars().count() <= MAX_ATOMIC_SPAN_CHARS {
                        content = push_token(
                            content,
                            source,
                            full,
                            with_strike_flag(PREFIX_MATH, strike_all),
                            body_str,
                        );
                    } else {
                        content = push_token(content, source, open, PREFIX_HIDE, "$");
                        content = push_token(content, source, close, PREFIX_HIDE, "$");
                    }
                }
            }
            MarkdownInlineToken::Code { open, body, close } => {
                let full = open.start..close.end;
                if !touches(&full) {
                    let body_str = &source[body];
                    if body_str.chars().count() <= MAX_ATOMIC_SPAN_CHARS {
                        content = push_token(
                            content,
                            source,
                            full,
                            with_strike_flag(PREFIX_CODE, strike_all),
                            body_str,
                        );
                    } else {
                        content = push_token(content, source, open, PREFIX_HIDE, "`");
                        content = push_token(content, source, close, PREFIX_HIDE, "`");
                    }
                }
            }
            MarkdownInlineToken::InlineFootnote { open, body, close } => {
                let full = open.start..close.end;
                if !touches(&full) {
                    let body_str = &source[body];
                    content = push_token(
                        content,
                        source,
                        full,
                        with_strike_flag(PREFIX_INLINE_FN, strike_all),
                        body_str,
                    );
                }
            }
            MarkdownInlineToken::FootnoteRef { open, id, close } => {
                let full = open.start..close.end;
                if !touches(&full) {
                    let id_str = &source[id];
                    content = push_token(
                        content,
                        source,
                        full,
                        with_strike_flag(PREFIX_FNREF, strike_all),
                        id_str,
                    );
                }
            }
            MarkdownInlineToken::Wikilink {
                open,
                target,
                display,
                close,
                ..
            } => {
                let full = open.start..close.end;
                if !touches(&full) {
                    let disp_str = &source[display.clone()];
                    let target_str = &source[target];
                    if disp_str.chars().count() <= MAX_ATOMIC_SPAN_CHARS {
                        let id =
                            with_strike_flag(&format!("{PREFIX_WIKI}{target_str}"), strike_all);
                        content = push_token(content, source, full, id, disp_str);
                    } else {
                        content = push_token(
                            content,
                            source,
                            open.start..display.start,
                            PREFIX_HIDE,
                            "[[",
                        );
                        content = push_token(content, source, close, PREFIX_HIDE, "]]");
                    }
                }
            }
            MarkdownInlineToken::Image { open, alt, tail } => {
                let full = open.start..tail.end;
                if !touches(&full) {
                    let alt_str = &source[alt];
                    let label = if alt_str.is_empty() { "image" } else { alt_str };
                    if label.chars().count() <= MAX_ATOMIC_SPAN_CHARS {
                        content = push_token(
                            content,
                            source,
                            full,
                            with_strike_flag(PREFIX_IMAGE, strike_all),
                            label,
                        );
                    } else {
                        content = push_token(content, source, open, PREFIX_HIDE, "![");
                        content = push_token(content, source, tail, PREFIX_HIDE, "]");
                    }
                }
            }
            MarkdownInlineToken::Link {
                open,
                label,
                url,
                tail,
            } => {
                let full = open.start..tail.end;
                if !touches(&full) {
                    let label_str = &source[label.clone()];
                    let url_str = &source[url];
                    if label_str.chars().count() <= MAX_ATOMIC_SPAN_CHARS
                        && !has_nested_inline_syntax(label_str)
                    {
                        let id = with_strike_flag(&format!("{PREFIX_LINK}{url_str}"), strike_all);
                        content = push_token(content, source, full, id, label_str);
                    } else {
                        content = push_token(content, source, open, PREFIX_HIDE, "[");
                        content = scan_inline_tokens(
                            content,
                            source,
                            label.start,
                            label.end,
                            strike_all,
                            touches,
                        );
                        content = push_token(content, source, tail, PREFIX_HIDE, "]");
                    }
                }
            }
            MarkdownInlineToken::Autolink { open, url, close } => {
                let full = open.start..close.end;
                if !touches(&full) {
                    let url_str = &source[url];
                    if url_str.chars().count() <= MAX_ATOMIC_SPAN_CHARS {
                        let id = with_strike_flag(&format!("{PREFIX_LINK}{url_str}"), strike_all);
                        content = push_token(content, source, full, id, url_str);
                    } else {
                        content = push_token(content, source, open, PREFIX_HIDE, "<");
                        content = push_token(content, source, close, PREFIX_HIDE, ">");
                    }
                }
            }
            MarkdownInlineToken::Bold { open, body, close } => {
                content = push_styled_span(
                    content,
                    source,
                    open,
                    body,
                    close,
                    PREFIX_BOLD,
                    strike_all,
                    touches,
                );
            }
            MarkdownInlineToken::Italic { open, body, close } => {
                content = push_styled_span(
                    content,
                    source,
                    open,
                    body,
                    close,
                    PREFIX_ITALIC,
                    strike_all,
                    touches,
                );
            }
            MarkdownInlineToken::BoldItalic { open, body, close } => {
                content = push_styled_span(
                    content,
                    source,
                    open,
                    body,
                    close,
                    PREFIX_BOLD_ITALIC,
                    strike_all,
                    touches,
                );
            }
            MarkdownInlineToken::Strike { open, body, close } => {
                content = push_styled_span(
                    content,
                    source,
                    open,
                    body,
                    close,
                    PREFIX_STRIKE,
                    strike_all,
                    touches,
                );
            }
            MarkdownInlineToken::Highlight { open, body, close } => {
                content = push_styled_span(
                    content,
                    source,
                    open,
                    body,
                    close,
                    PREFIX_HIGHLIGHT,
                    strike_all,
                    touches,
                );
            }
            MarkdownInlineToken::Tag(range) => {
                if !touches(&range) {
                    let tag_str = &source[range.clone()];
                    content = push_token(
                        content,
                        source,
                        range,
                        with_strike_flag(PREFIX_TAG, strike_all),
                        tag_str,
                    );
                }
            }
            MarkdownInlineToken::BareUrl(_) | MarkdownInlineToken::Plain(_) => {}
        }
        i = next_i.max(i + 1);
    }

    content
}

#[allow(clippy::too_many_arguments)]
fn push_styled_span(
    content: InputContent,
    source: &str,
    open: Range<usize>,
    body: Range<usize>,
    close: Range<usize>,
    prefix_id: &str,
    strike_all: bool,
    touches: &dyn Fn(&Range<usize>) -> bool,
) -> InputContent {
    let full = open.start..close.end;
    if touches(&full) {
        // Even when the outer span is unfolded, keep untouched inner spans
        // (e.g. a link or code span inside a bold sentence) folded unless the
        // cursor touches them too.
        return scan_inline_tokens(content, source, body.start, body.end, strike_all, touches);
    }
    let body_str = &source[body.clone()];
    if body_str.chars().count() <= MAX_ATOMIC_SPAN_CHARS && !has_nested_inline_syntax(body_str) {
        push_token(
            content,
            source,
            full,
            with_strike_flag(prefix_id, strike_all),
            body_str,
        )
    } else {
        let open_lbl = &source[open.clone()];
        let close_lbl = &source[close.clone()];
        let content = push_token(content, source, open, PREFIX_HIDE, open_lbl);
        let content = scan_inline_tokens(
            content,
            source,
            body.start,
            body.end,
            strike_all || prefix_id == PREFIX_STRIKE,
            touches,
        );
        push_token(content, source, close, PREFIX_HIDE, close_lbl)
    }
}

/// Renders one Live Preview [`InlineToken`] inside the active `Textarea`.
pub(super) fn render_live_token(
    ctx: &InlineTokenContext,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let raw_id = ctx.token().id().as_ref();
    let (strike_all, id) = match raw_id.strip_prefix(STRIKE_FLAG) {
        Some(rest) => (true, rest),
        None => (false, raw_id),
    };
    let label = ctx.token().label().clone();
    let lh = ctx.line_height();
    let (fs, _, _) = unit_typography(ActiveBlockStyle::Body);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let link_color = if strike_all { muted } else { theme.link };

    if id == PREFIX_HIDE || id.starts_with(PREFIX_QUOTE) {
        return div().w(px(1.)).h(lh).cursor_text().into_any_element();
    }

    if id.starts_with(PREFIX_BULLET) {
        return div()
            .min_w(rems(1.1))
            .h(lh)
            .flex()
            .items_center()
            .text_size(fs)
            .line_height(lh)
            .text_color(muted)
            .child("•")
            .into_any_element();
    }

    if let Some(rest) = id.strip_prefix(PREFIX_OL) {
        let mut parts = rest.splitn(2, ':');
        let _indent: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let num = parts.next().unwrap_or("1.").to_owned();
        return div()
            .min_w(rems(1.4))
            .pr_1()
            .h(lh)
            .flex()
            .items_center()
            .text_size(fs)
            .line_height(lh)
            .text_color(muted)
            .child(num)
            .into_any_element();
    }

    if let Some(rest) = id.strip_prefix(PREFIX_TASK) {
        let mut parts = rest.split(':');
        let _indent: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let checked = parts.next() == Some("1");
        let primary = theme.primary;
        let checkbox_bg = if checked {
            primary
        } else {
            transparent_black()
        };
        let checkbox_border = if checked { primary } else { muted };
        let check_fg = theme.primary_foreground;
        return div()
            .h(lh)
            .mr_2()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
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
                    .when(checked, |this| {
                        this.child(
                            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Check)
                                .size(px(11.)),
                        )
                    }),
            )
            .into_any_element();
    }

    if let Some(fn_id) = id.strip_prefix(PREFIX_FNDEF) {
        return div()
            .h(lh)
            .mr_2()
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .px(px(4.))
                    .rounded(px(4.))
                    .bg(theme.muted.opacity(0.6))
                    .text_xs()
                    .text_color(theme.link)
                    .child(format!("[{fn_id}]")),
            )
            .into_any_element();
    }

    if id == PREFIX_CODE {
        return div()
            .h(lh)
            .rounded(px(3.))
            .bg(theme.muted.opacity(0.85))
            .font_family(theme.mono_font_family.clone())
            .text_color(if strike_all {
                muted
            } else {
                theme.accent_foreground
            })
            .when(strike_all, |this| this.line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id.starts_with(PREFIX_LINK) || id.starts_with(PREFIX_WIKI) {
        return div()
            .h(lh)
            .text_color(link_color)
            .underline()
            .when(strike_all, |this| this.line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id == PREFIX_IMAGE {
        return div()
            .h(lh)
            .px(px(4.))
            .rounded(px(4.))
            .bg(theme.muted.opacity(0.45))
            .text_color(muted)
            .when(strike_all, |this| this.line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id == PREFIX_MATH {
        return div()
            .h(lh)
            .px(px(4.))
            .rounded(px(4.))
            .bg(theme.muted.opacity(0.45))
            .italic()
            .text_color(if strike_all { muted } else { theme.foreground })
            .when(strike_all, |this| this.line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id == PREFIX_FNREF || id == PREFIX_INLINE_FN {
        let badge = if id == PREFIX_FNREF {
            format!("[{label}]")
        } else {
            "[*]".to_owned()
        };
        return div()
            .h(lh)
            .cursor_pointer()
            .flex()
            .items_start()
            .child(div().text_xs().text_color(link_color).child(badge))
            .into_any_element();
    }

    if id == PREFIX_TAG {
        let pill_bg = if strike_all {
            theme.muted.opacity(0.6)
        } else {
            theme.primary.opacity(0.14)
        };
        return div()
            .h(lh)
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_2()
                    .py(px(1.))
                    .rounded(px(999.))
                    .bg(pill_bg)
                    .text_sm()
                    .line_height(rems(1.2))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(link_color)
                    .when(strike_all, |this| this.line_through())
                    .child(label),
            )
            .into_any_element();
    }

    if id == PREFIX_BOLD {
        return div()
            .h(lh)
            .font_weight(FontWeight::BOLD)
            .when(strike_all, |this| this.text_color(muted).line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id == PREFIX_ITALIC {
        return div()
            .h(lh)
            .italic()
            .when(strike_all, |this| this.text_color(muted).line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id == PREFIX_BOLD_ITALIC {
        return div()
            .h(lh)
            .font_weight(FontWeight::BOLD)
            .italic()
            .when(strike_all, |this| this.text_color(muted).line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id == PREFIX_STRIKE {
        return div()
            .h(lh)
            .text_color(muted)
            .line_through()
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    if id == PREFIX_HIGHLIGHT {
        return div()
            .h(lh)
            .rounded(px(2.))
            .bg(theme.warning.opacity(0.28))
            .when(strike_all, |this| this.text_color(muted).line_through())
            .cursor_text()
            .flex()
            .items_center()
            .child(label)
            .into_any_element();
    }

    div()
        .h(lh)
        .cursor_text()
        .flex()
        .items_center()
        .child(label)
        .into_any_element()
}

/// Computes the byte offset inside `raw` where the displayed `label` begins so
/// plain-clicking a folded token maps the click X fraction onto the visible
/// label text rather than hidden URL/delimiter syntax.
fn label_start_in_raw(id: &str, raw: &str, label: &str) -> usize {
    if id.starts_with(PREFIX_LINK) {
        if raw.starts_with('[') || raw.starts_with('<') {
            1.min(raw.len())
        } else {
            0
        }
    } else if id.starts_with(PREFIX_WIKI) {
        raw.len()
            .saturating_sub(2)
            .saturating_sub(label.len())
            .max(2.min(raw.len()))
    } else if id == PREFIX_IMAGE {
        2.min(raw.len())
    } else if id == PREFIX_CODE {
        raw.bytes()
            .take_while(|&b| b == b'`')
            .count()
            .min(raw.len())
    } else if id == PREFIX_BOLD_ITALIC {
        3.min(raw.len())
    } else if id == PREFIX_BOLD
        || id == PREFIX_STRIKE
        || id == PREFIX_HIGHLIGHT
        || id == PREFIX_FNREF
        || id == PREFIX_INLINE_FN
    {
        2.min(raw.len())
    } else if id == PREFIX_ITALIC || id == PREFIX_MATH {
        1.min(raw.len())
    } else {
        0
    }
}

impl<B: Hooks> RenderedEditor<B> {
    /// Clears all atomic Live Preview tokens on `self.input` without changing
    /// its text, selections, or undo history. Must be called before
    /// programmatic `set_selected_range` / `set_cursor_position` or sub-token
    /// text edits so `gpui-base`'s `normalize_token_range` does not clamp or
    /// expand across folded tokens.
    pub(super) fn clear_input_tokens(&mut self, cx: &mut Context<Self>) {
        if self.input.read(cx).tokens().is_empty() {
            return;
        }
        let was_syncing = self.syncing_live_tokens;
        self.syncing_live_tokens = true;
        self.input.update(cx, |input, cx| {
            let empty = InputContent::new(input.value());
            let _ = input.set_tokens(empty, cx);
        });
        self.syncing_live_tokens = was_syncing;
    }

    /// Synchronizes Live Preview inline tokens on `self.input`
    /// according to the current selection, active unit kind, and Neovim state.
    pub(super) fn sync_live_tokens(&mut self, cx: &mut Context<Self>) {
        if self.syncing_live_tokens
            || self.input.read(cx).is_composing()
            || self.mouse_drag.is_some_and(|d| d.activated)
        {
            return;
        }
        let content = if self.display_mode != super::DisplayMode::LivePreview {
            InputContent::new(self.input.read(cx).value())
        } else if let Some(active) = self.active.clone() {
            let (source, sel) = {
                let input = self.input.read(cx);
                (input.value().to_string(), input.selected_range())
            };
            let active_kind = self.active_unit().map(|u| u.kind.clone());
            let mut extra_touched = Vec::new();
            let ed = self.editor.read(cx);
            if ed.nvim_ready() && !ed.nvim_is_insert() {
                let st = ed.nvim_state();
                if let Some(doc_range) =
                    crate::shared::nvim::block_cursor_byte_range(&self.text, st.line, st.col)
                {
                    let s = doc_range.start.max(active.start);
                    let e = doc_range.end.min(active.end);
                    if s <= e && s <= active.end {
                        extra_touched.push((s - active.start)..(e - active.start));
                    }
                }
                if let Some(vis) = st.selection {
                    for doc_range in
                        crate::shared::nvim::visual_byte_ranges(&self.text, st.mode, vis)
                    {
                        let s = doc_range.start.max(active.start);
                        let e = doc_range.end.min(active.end);
                        if s < e {
                            extra_touched.push((s - active.start)..(e - active.start));
                        }
                    }
                }
            }
            build_live_preview_tokens(&source, active_kind.as_ref(), sel, &extra_touched, true)
        } else if self.active_table.is_some() {
            let (source, sel) = {
                let input = self.input.read(cx);
                (input.value().to_string(), input.selected_range())
            };
            build_live_preview_tokens(&source, None, sel, &[], false)
        } else {
            return;
        };
        self.syncing_live_tokens = true;
        let _ = self
            .input
            .update(cx, |input, cx| input.set_tokens(content, cx));
        self.syncing_live_tokens = false;
    }

    /// Handles `Left` / `Backspace` when the collapsed caret sits directly
    /// after an atomic Live Preview block-prefix token (`0..cs`) so `Left`
    /// steps 1 character into the prefix (unfolding it) instead of jumping to
    /// column 0, and `Backspace` deletes 1 character instead of the whole
    /// prefix. Returns `true` when the keystroke was fully consumed.
    pub(super) fn handle_prefix_boundary_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.display_mode != super::DisplayMode::LivePreview || self.active.is_none() {
            return false;
        }
        let (value, sel, cursor, composing, prefix_end, visual_row, visual_rows) = {
            let input = self.input.read(cx);
            let sel = input.selected_range();
            let cursor = input.cursor().min(input.value().len());
            let prefix_end = input.tokens().first().and_then(|span| {
                let r = span.range();
                is_block_prefix_token_id(span.token().id()).then_some(r.end)
            });
            let (vr, vrs) = super::navigation::active_visual_row(input);
            (
                input.value().to_string(),
                sel,
                cursor,
                input.is_composing(),
                prefix_end,
                vr,
                vrs,
            )
        };
        if composing {
            return false;
        }
        // 2-stage wrapped-row Home / End: `TextareaState` is not a code editor,
        // so its native MoveHome/MoveEnd jumps straight to the logical line
        // start/end. Intercept here so Stage 1 stops at the current visual
        // wrapped row boundary and Stage 2 moves to the logical boundary.
        if key == "home" && sel.is_empty() && visual_row > 0 {
            let row_start = {
                let input = self.input.read(cx);
                input.cursor_layout().map(|(c, lh)| {
                    let mid_y = c.top() + lh * 0.5;
                    let (off, _) = input.index_for_mouse_position(point(px(-1_000_000.0), mid_y));
                    boundary(&value, off.min(value.len()))
                })
            };
            if let Some(rs) = row_start {
                let target = if cursor > rs {
                    rs
                } else {
                    prefix_end.unwrap_or(0)
                };
                self.input.update(cx, |input, cx| {
                    input.set_selected_range(target..target, cx);
                    input.focus(window, cx);
                });
                return true;
            }
            return false;
        }
        if key == "end" && sel.is_empty() && visual_row + 1 < visual_rows {
            let row_end = {
                let input = self.input.read(cx);
                input.cursor_layout().map(|(c, lh)| {
                    let mid_y = c.top() + lh * 0.5;
                    let (raw, aff) = input.index_for_mouse_position(point(px(1_000_000.0), mid_y));
                    let raw = boundary(&value, raw.min(value.len()));
                    // Step back one char before a soft-wrap boundary so
                    // `set_selected_range` keeps the caret on `visual_row`.
                    if aff && raw > 0 {
                        value[..raw]
                            .char_indices()
                            .next_back()
                            .map_or(0, |(b, _)| b)
                    } else {
                        raw
                    }
                })
            };
            if let Some(re) = row_end {
                let target = if cursor < re {
                    re
                } else {
                    value[cursor..]
                        .find('\n')
                        .map_or(value.len(), |i| cursor + i)
                };
                self.input.update(cx, |input, cx| {
                    input.set_selected_range(target..target, cx);
                    input.focus(window, cx);
                });
                return true;
            }
            return false;
        }
        let Some(cs) = prefix_end else {
            return false;
        };
        if cs == 0 {
            return false;
        }
        match key {
            "left" if sel.is_empty() && sel.start == cs => {
                let prev = value[..cs].char_indices().next_back().map_or(0, |(b, _)| b);
                self.preferred_x = None;
                self.preferred_col = None;
                self.clear_input_tokens(cx);
                self.input.update(cx, |input, cx| {
                    input.set_selected_range(prev..prev, cx);
                    input.focus(window, cx);
                });
                self.sync_live_tokens(cx);
                true
            }
            "backspace" if sel.is_empty() && sel.start == cs => {
                // Clear tokens and let `Textarea`'s native Backspace delete a
                // single character (`cs - 1..cs`) instead of `0..cs`.
                self.preferred_x = None;
                self.preferred_col = None;
                self.clear_input_tokens(cx);
                false
            }
            "home" if sel.is_empty() && visual_row == 0 && sel.start > cs => {
                // Smart Home on lists/quotes/footnotes (first visual row):
                // jump to the start of the body text (`cs`) first, keeping the
                // prefix rendered.
                self.input.update(cx, |input, cx| {
                    input.set_selected_range(cs..cs, cx);
                    input.focus(window, cx);
                });
                true
            }
            "shift-home" if visual_row == 0 && cursor > cs => {
                // Smart Shift+Home on lists/quotes/footnotes: select back to
                // `cs` first with `reversed = cs < anchor` so a second
                // Shift+Home extends to `0` instead of collapsing.
                let anchor = if cursor == sel.start {
                    sel.end
                } else {
                    sel.start
                };
                let (s, e) = if cs <= anchor {
                    (cs, anchor)
                } else {
                    (anchor, cs)
                };
                self.input.update(cx, |input, cx| {
                    input.set_selected_range_with_direction(s..e, cs < anchor, cx);
                    input.focus(window, cx);
                });
                true
            }
            _ => false,
        }
    }

    /// Dispatches an inline link / wikilink / heading / block-id / footnote /
    /// tag target consistently across both inactive rendered rows and active
    /// Live Preview tokens.
    pub(super) fn activate_inline_target(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tag) = target.strip_prefix("#tag:") {
            crate::shared::links::activate_tag(tag, window, cx);
        } else if let Some(fn_id) = target.strip_prefix("#fn:") {
            self.jump_to_footnote(fn_id, window, cx);
        } else if let Some(block_id) = target.strip_prefix("#^") {
            self.jump_to_block_id(block_id, window, cx);
        } else if let Some(heading) = target.strip_prefix('#') {
            self.jump_to_heading(heading, window, cx);
        } else if crate::shared::links::classify(target)
            == crate::shared::links::LinkTarget::Refused
            && !target.contains(':')
        {
            self.open_wikilink(target, window, cx);
        } else {
            crate::shared::links::activate(target, window, cx);
        }
    }

    /// Handles clicks on Live Preview inline tokens inside `self.input`:
    /// - Task checkboxes toggle `[ ]` <-> `[x]` in place.
    /// - Accel-clicks on links/wikilinks/tags/footnotes activate the target.
    /// - Plain clicks unfold the token and place the caret inside its visible
    ///   label text at the clicked X position.
    pub(super) fn handle_live_token_click(
        &mut self,
        event: &InlineTokenClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw_id = event.token().id().as_ref();
        let id = raw_id.strip_prefix(STRIKE_FLAG).unwrap_or(raw_id);
        let range = event.range();
        let mods = event.click().modifiers();
        let accel = (mods.control || mods.platform) && !mods.alt;

        if let Some(rest) = id.strip_prefix(PREFIX_TASK) {
            let mut parts = rest.split(':');
            let _indent = parts.next();
            let checked = parts.next() == Some("1");
            let marker_start: Option<usize> = parts.next().and_then(|s| s.parse().ok());
            let marker_end: Option<usize> = parts.next().and_then(|s| s.parse().ok());
            if let (Some(active), Some(ms), Some(me)) =
                (self.active.clone(), marker_start, marker_end)
            {
                let doc_range = (active.start + ms)..(active.start + me);
                let next_checked = !checked;
                self.toggle_task_range(doc_range, next_checked, window, cx);
                // Keep caret right after the checkbox prefix so the checkbox
                // stays rendered live instead of unfolding into raw `- [x] `.
                let after = range.end;
                let val = self.text.get(active).unwrap_or("").to_owned();
                self.input.update(cx, |input, cx| {
                    let caret = boundary(&val, after.min(val.len()));
                    input.set_value(val, window, cx);
                    input.set_selected_range(caret..caret, cx);
                });
                self.decorate(cx);
            }
            return;
        }

        if accel {
            if let Some(url) = id.strip_prefix(PREFIX_LINK) {
                self.activate_inline_target(url, window, cx);
                return;
            }
            if let Some(target) = id.strip_prefix(PREFIX_WIKI) {
                self.activate_inline_target(target, window, cx);
                return;
            }
            if id == PREFIX_FNREF {
                let fn_id = event.token().label().to_string();
                self.jump_to_footnote(&fn_id, window, cx);
                return;
            }
            if id == PREFIX_TAG {
                let tag = event.token().label().to_string();
                crate::shared::links::activate_tag(&tag, window, cx);
                return;
            }
        }

        // Plain click: clear tokens BEFORE calling `set_selected_range` so
        // `gpui-base`'s `normalize_token_range` does not clamp the caret to
        // `range.end`.
        let target_offset = if is_block_prefix_token_id(id) {
            range.start
        } else {
            let bounds = event.bounds();
            let click_x = event.click().position().x;
            let frac = if bounds.size.width > px(1.) {
                ((f32::from(click_x) - f32::from(bounds.left())) / f32::from(bounds.size.width))
                    .clamp(0., 1.)
            } else {
                0.5
            };
            let source = self.input.read(cx).value().to_string();
            let raw = source.get(range.clone()).unwrap_or("");
            let label = event.token().label().as_ref();
            let label_start = label_start_in_raw(id, raw, label);
            let label_slice = raw
                .get(label_start..(label_start + label.len()).min(raw.len()))
                .unwrap_or(raw);
            let chars = label_slice.chars().count();
            let char_ix = ((chars as f32) * frac).round() as usize;
            let rel_in_label = label_slice
                .char_indices()
                .nth(char_ix)
                .map_or(label_slice.len(), |(b, _)| b);
            boundary(&source, range.start + label_start + rel_in_label)
        };

        self.preferred_x = None;
        self.preferred_col = None;
        self.clear_input_tokens(cx);
        self.input.update(cx, |input, cx| {
            input.set_selected_range(target_offset..target_offset, cx);
            input.focus(window, cx);
        });
        self.sync_live_tokens(cx);
    }
}
