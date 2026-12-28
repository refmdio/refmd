//! Shared RefMD Markdown extensions for [`gpui_kit::component::text::TextView`]
//! (used by `<refmd-markdown>` in plugin views, the split Preview pane, and
//! page link hover previews).
//!
//! Unifies RefMD's extended syntax with [`crate::shared::rendered::RenderedEditor`]:
//! - `#tag` inline tags (parsed with the same `next_inline_token` rules,
//!   styled with `theme.link` + `theme.primary.opacity(0.14)`).
//! - `==highlight==` spans (`theme.warning.opacity(0.28)`).
//! - `%%comment%%` spans (hidden in reading/plugin views).
//! - Trailing `^block-id` anchors (hidden in reading/plugin views).
//! - `> [!kind] Title` callout blocks (rendered with the same card & icon
//!   palette as `RenderedEditor`).

use std::ops::Range;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, RangeHighlight,
    TextViewState, markdown_ast,
};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::*;

use super::inline_render::render_inline_styled;
use super::inline_tokens::{InlineToken, next_inline_token, split_trailing_block_id};
use super::units::{ActiveBlockStyle, callout_body_lines, parse_callout_header, unit_typography};

/// Shared icon and accent-color palette for callout kinds (`> [!note]`, etc.)
/// used by both [`crate::shared::rendered::RenderedEditor`] and
/// [`TextView`]'s [`CalloutPlugin`].
pub fn callout_appearance(kind: &str, cx: &App) -> (Hsla, Lucide, Pixels, Hsla) {
    let theme = cx.theme();
    let (accent, icon) = match kind {
        "tip" | "hint" | "important" => (theme.success, Lucide::Lightbulb),
        "warning" | "caution" | "attention" => (theme.warning, Lucide::TriangleAlert),
        "danger" | "error" | "bug" | "failure" | "fail" | "missing" => {
            (theme.danger, Lucide::CircleX)
        }
        "example" => (theme.accent_foreground, Lucide::List),
        "quote" | "cite" => (theme.muted_foreground, Lucide::Quote),
        "success" | "check" | "done" => (theme.success, Lucide::Check),
        "question" | "help" | "faq" => (theme.warning, Lucide::CircleQuestionMark),
        _ => (theme.primary, Lucide::Info),
    };
    (accent, icon, theme.radius, theme.foreground)
}

/// Output of [`prepare_markdown_for_text_view`]: preprocessed Markdown source
/// plus UTF-8 byte ranges within `markdown` that should receive background
/// highlights once `TextViewState` finishes parsing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreparedMarkdown {
    pub markdown: String,
    pub highlight_ranges: Vec<Range<usize>>,
    pub tag_ranges: Vec<Range<usize>>,
    /// Monotonic `(orig_byte, prep_byte)` anchors mapping UTF-8 byte offsets
    /// from the un-rewritten source into `self.markdown`.
    offset_map: Vec<(usize, usize)>,
}

impl PreparedMarkdown {
    /// Maps a single UTF-8 byte offset from the un-rewritten source into
    /// `self.markdown`, clamping to valid char boundaries.
    pub fn map_byte_offset(&self, orig: usize) -> usize {
        if self.offset_map.is_empty() {
            return orig.min(self.markdown.len());
        }
        let idx = self.offset_map.partition_point(|&(o, _)| o <= orig);
        let mapped = if idx == 0 {
            0
        } else {
            let (o0, p0) = self.offset_map[idx - 1];
            let delta = orig.saturating_sub(o0);
            if let Some(&(o1, p1)) = self.offset_map.get(idx) {
                if o1 > o0 {
                    // Clamp linear delta inside `[p0, p1]`.
                    (p0 + delta).min(p1)
                } else {
                    p0
                }
            } else {
                p0 + delta
            }
        };
        let mut clamped = mapped.min(self.markdown.len());
        while clamped > 0 && !self.markdown.is_char_boundary(clamped) {
            clamped -= 1;
        }
        clamped
    }

    /// Maps an un-rewritten source UTF-8 byte range into `self.markdown`.
    pub fn map_byte_range(&self, orig: Range<usize>) -> Range<usize> {
        let start = self.map_byte_offset(orig.start);
        let end = self.map_byte_offset(orig.end).max(start);
        start..end
    }
}

/// Preprocesses RefMD extended inline syntax for [`TextView`]:
/// - Strips `%%comment%%` spans outside code blocks, callouts, and inline code.
/// - Strips trailing `^block-id` anchors.
/// - Unwraps `==highlight==` and records `highlight_ranges`.
/// - When `rewrite_tags` is true, rewrites `#tag` into `[#tag](#tag:<name>)`
///   and records `tag_ranges` for unified tag pill backgrounds.
/// - Leaves `> [!callout]` blocks untouched so [`parse_callout_node`] and
///   [`render_callout_node`] render their raw Markdown natively.
pub fn prepare_markdown_for_text_view(source: &str, rewrite_tags: bool) -> PreparedMarkdown {
    let mut out = String::with_capacity(source.len());
    let mut highlight_ranges = Vec::new();
    let mut tag_ranges = Vec::new();
    let mut offset_map = vec![(0usize, 0usize)];
    let mut in_fence: Option<(u8, usize)> = None;
    let mut in_callout = false;
    let mut line_orig_start = 0usize;

    for raw_line in source.split_inclusive('\n') {
        let (line_body, line_ending) = if let Some(s) = raw_line.strip_suffix("\r\n") {
            (s, "\r\n")
        } else if let Some(s) = raw_line.strip_suffix('\n') {
            (s, "\n")
        } else {
            (raw_line, "")
        };

        let trimmed = line_body.trim_start();
        let leading = line_body.len() - trimmed.len();
        if let Some((ch, count)) = in_fence {
            let run = trimmed.bytes().take_while(|&b| b == ch).count();
            if leading <= 3 && run >= count && trimmed[run..].trim().is_empty() {
                in_fence = None;
            }
            out.push_str(raw_line);
            line_orig_start += raw_line.len();
            offset_map.push((line_orig_start, out.len()));
            continue;
        }
        if leading <= 3 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            let ch = trimmed.as_bytes()[0];
            let run = trimmed.bytes().take_while(|&b| b == ch).count();
            if run >= 3 && (ch != b'`' || !trimmed[run..].contains('`')) {
                in_fence = Some((ch, run));
                in_callout = false;
                out.push_str(raw_line);
                line_orig_start += raw_line.len();
                offset_map.push((line_orig_start, out.len()));
                continue;
            }
        }

        // Preserve `> [!callout]` headers and contiguous `>` body lines raw
        // so `CalloutPlugin` receives unmodified Markdown (`==highlight==`,
        // `#tag`, `**bold**`).
        if in_callout {
            if trimmed.starts_with('>') {
                out.push_str(raw_line);
                line_orig_start += raw_line.len();
                offset_map.push((line_orig_start, out.len()));
                continue;
            }
            in_callout = false;
        }
        if parse_callout_header(line_body).is_some() {
            in_callout = true;
            out.push_str(raw_line);
            line_orig_start += raw_line.len();
            offset_map.push((line_orig_start, out.len()));
            continue;
        }

        // Strip trailing `^block-id` outside code blocks and callouts.
        let (content, _) = split_trailing_block_id(line_body);
        rewrite_inline_slice(
            content,
            0,
            content.len(),
            line_orig_start,
            rewrite_tags,
            &mut out,
            &mut highlight_ranges,
            &mut tag_ranges,
            &mut offset_map,
        );
        if content.len() < line_body.len() {
            offset_map.push((line_orig_start + line_body.len(), out.len()));
        }
        out.push_str(line_ending);
        line_orig_start += raw_line.len();
        offset_map.push((line_orig_start, out.len()));
    }

    PreparedMarkdown {
        markdown: out,
        highlight_ranges,
        tag_ranges,
        offset_map,
    }
}

#[allow(clippy::too_many_arguments)]
fn rewrite_inline_slice(
    line: &str,
    from: usize,
    to: usize,
    line_orig_start: usize,
    rewrite_tags: bool,
    out: &mut String,
    highlight_ranges: &mut Vec<Range<usize>>,
    tag_ranges: &mut Vec<Range<usize>>,
    offset_map: &mut Vec<(usize, usize)>,
) {
    let mut pos = from;
    while pos < to {
        let (token, next_pos) = next_inline_token(line, pos, from, to);
        match token {
            InlineToken::Plain(range) => {
                out.push_str(&line[range]);
            }
            InlineToken::Comment(_) => {
                // Comments are concealed in rendered/plugin views.
                offset_map.push((line_orig_start + next_pos, out.len()));
            }
            InlineToken::Highlight { body, .. } => {
                offset_map.push((line_orig_start + body.start, out.len()));
                let start = out.len();
                rewrite_inline_slice(
                    line,
                    body.start,
                    body.end,
                    line_orig_start,
                    rewrite_tags,
                    out,
                    highlight_ranges,
                    tag_ranges,
                    offset_map,
                );
                let end = out.len();
                if start < end {
                    highlight_ranges.push(start..end);
                }
                offset_map.push((line_orig_start + next_pos, out.len()));
            }
            InlineToken::Tag(range) if rewrite_tags => {
                let raw = &line[range];
                if let Some(name) = raw.strip_prefix('#') {
                    let escaped = raw.replace('[', "\\[").replace(']', "\\]");
                    out.push('[');
                    let label_start = out.len();
                    offset_map.push((line_orig_start + pos, label_start));
                    out.push_str(&escaped);
                    let label_end = out.len();
                    out.push_str("](#tag:");
                    out.push_str(name);
                    out.push(')');
                    tag_ranges.push(label_start..label_end);
                    offset_map.push((line_orig_start + next_pos, out.len()));
                } else {
                    out.push_str(raw);
                }
            }
            InlineToken::Bold { open, body, close }
            | InlineToken::Italic { open, body, close }
            | InlineToken::BoldItalic { open, body, close }
            | InlineToken::Strike { open, body, close } => {
                out.push_str(&line[open]);
                rewrite_inline_slice(
                    line,
                    body.start,
                    body.end,
                    line_orig_start,
                    rewrite_tags,
                    out,
                    highlight_ranges,
                    tag_ranges,
                    offset_map,
                );
                out.push_str(&line[close]);
            }
            _ => {
                out.push_str(&line[pos..next_pos]);
            }
        }
        pos = next_pos;
    }
}

/// Applies RefMD background highlights (`==highlight==`, `#tag`, and optional
/// caller-supplied mark ranges) to `state` once its parsed [`RenderedText`]
/// matches `prepared.markdown`. Returns `true` when highlights were applied.
pub fn apply_refmd_range_highlights(
    state: &Entity<TextViewState>,
    prepared: &PreparedMarkdown,
    extra_ranges: &[Range<usize>],
    extra_bg: Option<Hsla>,
    cx: &mut App,
) -> bool {
    let rendered = state.read(cx).rendered_text();
    if rendered.source() != prepared.markdown {
        return false;
    }
    let theme = cx.theme();
    let hl_bg = theme.warning.opacity(0.28);
    let tag_bg = theme.primary.opacity(0.14);
    let mut highlights = Vec::new();
    for range in &prepared.highlight_ranges {
        if let Some(mapped) = rendered.range_for_source(range.clone()) {
            highlights.push(RangeHighlight::new(mapped, hl_bg));
        }
    }
    for range in &prepared.tag_ranges {
        if let Some(mapped) = rendered.range_for_source(range.clone()) {
            highlights.push(RangeHighlight::new(mapped, tag_bg));
        }
    }
    if let Some(bg) = extra_bg {
        for range in extra_ranges {
            if let Some(mapped) = rendered.range_for_source(range.clone()) {
                highlights.push(RangeHighlight::new(mapped, bg));
            }
        }
    }
    state.update(cx, |state, cx| {
        let _ = state.set_range_highlights(highlights, cx);
    });
    true
}

/// Stable node name for `> [!kind]` callout blocks in `TextView`.
pub const CALLOUT_NODE: &str = "refmd-callout";

#[derive(Clone, Debug)]
struct CalloutData {
    kind: String,
    title: String,
    body_lines: Vec<String>,
}

/// Parses a `> [!kind] Title` blockquote mdast node into a [`MarkdownNode`]
/// with name [`CALLOUT_NODE`].
pub fn parse_callout_node(
    node: &markdown_ast::Node,
    cx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    if !matches!(node, markdown_ast::Node::Blockquote(_)) {
        return None;
    }
    let raw = cx.node_source(node)?;
    let first_line = raw.lines().next()?;
    let (kind, title, _foldable) = parse_callout_header(first_line)?;
    let body_lines: Vec<String> = callout_body_lines(raw)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut plain = title.clone();
    for line in &body_lines {
        if !line.is_empty() {
            plain.push('\n');
            plain.push_str(line);
        }
    }
    Some(
        MarkdownNode::new(
            CALLOUT_NODE,
            CalloutData {
                kind,
                title,
                body_lines,
            },
        )
        .text(plain)
        .markdown(raw.to_owned()),
    )
}

/// Renders a [`CALLOUT_NODE`] custom block using the shared callout palette.
pub fn render_callout_node(node: &MarkdownNode, cx: &mut App) -> AnyElement {
    let Some(data) = node.data::<CalloutData>() else {
        return div().child(node.as_text().to_owned()).into_any_element();
    };
    let (accent, icon, radius, fg) = callout_appearance(&data.kind, cx);
    let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
    let title_styled = render_inline_styled(&data.title, cx);
    let header =
        h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .text_size(fs)
            .line_height(lh)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(accent)
            .child(gpui_kit::component::Icon::new(icon).size(px(15.)))
            .child(div().flex_1().min_w_0().child(
                StyledText::new(title_styled.text).with_highlights(title_styled.highlights),
            ));
    let mut card = v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_1()
        .rounded(radius)
        .bg(accent.opacity(0.08))
        .border_l_4()
        .border_color(accent)
        .child(header);
    for line in &data.body_lines {
        if line.is_empty() {
            card = card.child(div().h(px(4.)));
        } else {
            let styled = render_inline_styled(line, cx);
            card = card.child(
                div()
                    .w_full()
                    .text_size(fs)
                    .line_height(lh)
                    .text_color(fg)
                    .child(StyledText::new(styled.text).with_highlights(styled.highlights)),
            );
        }
    }
    div().w_full().py_1().child(card).into_any_element()
}

struct CalloutPlugin;

impl MarkdownPlugin for CalloutPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        CALLOUT_NODE
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        parse_callout_node(node, cx)
    }

    fn render(&self, node: &MarkdownNode, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        render_callout_node(node, cx)
    }
}

/// Returns the shared [`MarkdownExtensions`] set for RefMD `TextView` surfaces
/// (currently registering `> [!callout]` blocks).
pub fn refmd_markdown_extensions() -> MarkdownExtensions {
    MarkdownExtensions::default()
        .parser_revision(1)
        .plugin(CalloutPlugin)
}
