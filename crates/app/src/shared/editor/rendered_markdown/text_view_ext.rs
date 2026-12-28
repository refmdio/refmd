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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::base::text::{
    InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin, RangeHighlight, TextViewState, markdown_ast,
};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::inline_render::render_inline_styled;
use super::inline_tokens::{InlineToken, next_inline_token, split_trailing_block_id};
use super::units::{ActiveBlockStyle, callout_body_lines, parse_callout_header, unit_typography};
use crate::shared::preview::{BlockRenderer, Rendered};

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
    let mut in_math_block: Option<(Vec<String>, String)> = None;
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
        if let Some((ref mut math_lines, ref mut raw_buf)) = in_math_block {
            raw_buf.push_str(raw_line);
            if leading <= 3 && trimmed.trim_end() == "$$" {
                let expr = math_lines.join("\n");
                out.push_str("```math\n");
                out.push_str(&expr);
                out.push_str("\n```");
                out.push_str(line_ending);
                in_math_block = None;
                line_orig_start += raw_line.len();
                offset_map.push((line_orig_start, out.len()));
            } else {
                math_lines.push(line_body.to_owned());
                line_orig_start += raw_line.len();
            }
            continue;
        }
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
        // `#tag`, `$math$`, `**bold**`).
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

        // Normalize `$$...$$` display math blocks into fenced `math` blocks so
        // `Preview` and `<refmd-markdown>` render them identically to
        // `RenderedEditor`.
        let trimmed_both = trimmed.trim_end();
        if leading <= 3 && trimmed_both.starts_with("$$") {
            if trimmed_both == "$$" {
                in_math_block = Some((Vec::new(), raw_line.to_owned()));
                line_orig_start += raw_line.len();
                continue;
            }
            if let Some(inner) = trimmed_both
                .strip_prefix("$$")
                .and_then(|s| s.strip_suffix("$$"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push_str("```math\n");
                out.push_str(inner);
                out.push_str("\n```");
                out.push_str(line_ending);
                line_orig_start += raw_line.len();
                offset_map.push((line_orig_start, out.len()));
                continue;
            }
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

    // Flush an unclosed `$$` block verbatim so partial input isn't lost.
    if let Some((_, raw_buf)) = in_math_block {
        out.push_str(&raw_buf);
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
            InlineToken::Math { open, body, close } => {
                let raw = &line[open.start..close.end];
                let expr = line[body].trim();
                if !expr.is_empty() {
                    out.push('[');
                    let label_start = out.len();
                    offset_map.push((line_orig_start + pos, label_start));
                    // Escape all ASCII punctuation so CommonMark unescapes the
                    // label to literal `raw` without triggering emphasis,
                    // backticks, or unclaimed-math flattening before
                    // `MathInlinePlugin` runs.
                    for ch in raw.chars() {
                        if ch.is_ascii_punctuation() {
                            out.push('\\');
                        }
                        out.push(ch);
                    }
                    out.push_str("](#math:");
                    push_hex(expr.as_bytes(), out);
                    out.push(')');
                    offset_map.push((line_orig_start + next_pos, out.len()));
                } else {
                    out.push_str(raw);
                }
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

/// Applies RefMD background highlights (`==highlight==` and optional
/// caller-supplied mark ranges) to `state` once its parsed [`RenderedText`]
/// matches `prepared.markdown`. Returns `true` when highlights were applied.
///
/// `#tag` pills are rendered directly as inline chips by [`TagPlugin`] and do
/// not need rectangular `RangeHighlight` backgrounds.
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
    let mut highlights = Vec::new();
    for range in &prepared.highlight_ranges {
        if let Some(mapped) = rendered.range_for_source(range.clone()) {
            highlights.push(RangeHighlight::new(mapped, hl_bg));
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

/// Stable node name for inline `#tag` pill chips in `TextView`.
const TAG_NODE: &str = "refmd-tag";

/// Callback invoked when a rendered `#tag` pill is clicked in a `TextView`.
pub type TagClickHandler = Arc<dyn Fn(&str, &mut Window, &mut App) + Send + Sync>;

#[derive(Clone, Debug)]
struct TagData {
    name: String,
    label: String,
}

/// Parses a `[#tag](#tag:<name>)` mdast link node into a [`MarkdownNode`] with
/// name [`TAG_NODE`] so `TextView` renders it as a rounded pill chip matching
/// [`crate::shared::rendered::RenderedEditor`].
fn parse_tag_node(
    node: &markdown_ast::Node,
    _cx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let markdown_ast::Node::Link(link) = node else {
        return None;
    };
    let name = link.url.strip_prefix("#tag:")?;
    if name.is_empty() {
        return None;
    }
    let label = format!("#{name}");
    Some(
        MarkdownNode::new(
            TAG_NODE,
            TagData {
                name: name.to_owned(),
                label: label.clone(),
            },
        )
        .text(label.clone())
        .markdown(label),
    )
}

/// Renders a [`TAG_NODE`] inline chip matching the pill style of
/// `RenderedEditor` (`rounded(999px)`, `px_2`, `py(1px)`, `primary 14%` bg,
/// hover `24%`, `MEDIUM` weight, `theme.link`, no underline).
fn render_tag_pill(
    node: &MarkdownNode,
    on_click: Option<TagClickHandler>,
    cx: &mut App,
) -> AnyElement {
    let Some(data) = node.data::<TagData>() else {
        return div().child(node.as_text().to_owned()).into_any_element();
    };
    let key = node.source_range().map_or(0, |r| r.start as u64);
    render_tag_pill_parts(&data.name, &data.label, key, on_click, cx)
}

struct TagPlugin {
    on_click: Option<TagClickHandler>,
}

impl MarkdownPlugin for TagPlugin {
    fn is_block(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        TAG_NODE
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        parse_tag_node(node, cx)
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        _context: &InlineRenderContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        Some(InlineElement::new(render_tag_pill(
            node,
            self.on_click.clone(),
            cx,
        )))
    }
}

/// Stable node name for inline `$math$` expressions in `TextView`.
const MATH_INLINE_NODE: &str = "refmd-math-inline";
/// Stable node name for fenced `math` / `$$...$$` display math blocks in `TextView`.
const MATH_BLOCK_NODE: &str = "refmd-math-block";

/// Configuration for [`refmd_markdown_extensions_with`].
#[derive(Clone, Default)]
pub struct RefmdMarkdownOptions {
    /// Optional click handler for `#tag` pills (defaults to global tag search).
    pub on_tag_click: Option<TagClickHandler>,
    /// Optional block renderer used for inline `$math$` and display math blocks.
    pub block_renderer: Option<Arc<dyn BlockRenderer>>,
    /// When true (e.g. `<refmd-markdown>` in plugins), registers a fenced
    /// `math` / `latex` / `tex` / `katex` block plugin. `Preview` leaves this
    /// false because it handles all renderer plugins in `parse_markdown_block`.
    pub render_math_blocks: bool,
    /// Optional flag flipped to `true` when an async math rendering is pending,
    /// allowing the host view to schedule a poll and re-render when ready.
    pub math_pending: Option<Arc<AtomicBool>>,
}

fn push_hex(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

fn decode_hex_utf8(hex: &str) -> Option<String> {
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    String::from_utf8(out).ok()
}

#[derive(Clone, Debug)]
struct MathInlineData {
    expr: String,
    raw: String,
}

fn parse_math_inline_node(
    node: &markdown_ast::Node,
    _cx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let markdown_ast::Node::Link(link) = node else {
        return None;
    };
    let encoded = link.url.strip_prefix("#math:")?;
    let expr = decode_hex_utf8(encoded)?;
    if expr.is_empty() {
        return None;
    }
    let raw = format!("${expr}$");
    Some(
        MarkdownNode::new(
            MATH_INLINE_NODE,
            MathInlineData {
                expr,
                raw: raw.clone(),
            },
        )
        .text(raw.clone())
        .markdown(raw),
    )
}

fn render_inline_math_chip(
    expr: &str,
    raw: &str,
    key: u64,
    block_renderer: Option<&Arc<dyn BlockRenderer>>,
    math_pending: Option<&Arc<AtomicBool>>,
    cx: &App,
) -> AnyElement {
    if let Some(renderer) = block_renderer.filter(|r| r.renders("math")) {
        let theme_json = crate::shared::plugins::view_theme(cx).to_string();
        match renderer.get("math", expr, &theme_json) {
            Rendered::Image(image, w, h) if w > 0.0 && h > 0.0 => {
                // Scale RaTeX's 20px base font SVG down to inline text proportion,
                // matching `RenderedEditor`'s `InlineChip::Math`.
                let scale = 0.78_f32;
                let mut draw_w = (w * scale).max(8.0);
                let mut draw_h = (h * scale).max(14.0);
                if draw_h > 42.0 {
                    let ratio = 42.0 / draw_h;
                    draw_w *= ratio;
                    draw_h = 42.0;
                }
                return div()
                    .id(ElementId::NamedInteger("refmd-math-inline".into(), key))
                    .test_support()
                    .flex()
                    .items_center()
                    .px(px(2.))
                    .child(img(image).w(px(draw_w)).h(px(draw_h)))
                    .into_any_element();
            }
            Rendered::Pending => {
                if let Some(flag) = math_pending {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
    let theme = cx.theme();
    div()
        .px(px(2.))
        .rounded(px(3.))
        .bg(theme.muted.opacity(0.6))
        .font_family(theme.mono_font_family.clone())
        .text_color(theme.accent_foreground)
        .whitespace_nowrap()
        .child(raw.to_owned())
        .into_any_element()
}

struct MathInlinePlugin {
    block_renderer: Option<Arc<dyn BlockRenderer>>,
    math_pending: Option<Arc<AtomicBool>>,
}

impl MarkdownPlugin for MathInlinePlugin {
    fn is_block(&self) -> bool {
        false
    }

    fn name(&self) -> &str {
        MATH_INLINE_NODE
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        parse_math_inline_node(node, cx)
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        _context: &InlineRenderContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let data = node.data::<MathInlineData>()?;
        let key = node.source_range().map_or(0, |r| r.start as u64);
        Some(InlineElement::new(render_inline_math_chip(
            &data.expr,
            &data.raw,
            key,
            self.block_renderer.as_ref(),
            self.math_pending.as_ref(),
            cx,
        )))
    }
}

struct MathBlockPlugin {
    block_renderer: Arc<dyn BlockRenderer>,
    math_pending: Option<Arc<AtomicBool>>,
}

impl MarkdownPlugin for MathBlockPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        MATH_BLOCK_NODE
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        let lang = code.lang.as_deref()?.trim().to_ascii_lowercase();
        if !matches!(lang.as_str(), "math" | "latex" | "tex" | "katex") {
            return None;
        }
        let expr = code.value.trim().to_owned();
        if expr.is_empty() {
            return None;
        }
        Some(
            MarkdownNode::new(MATH_BLOCK_NODE, expr.clone())
                .text(expr.clone())
                .markdown(format!("$$\n{expr}\n$$")),
        )
    }

    fn render(&self, node: &MarkdownNode, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(expr) = node.data::<String>() else {
            return div().child(node.as_text().to_owned()).into_any_element();
        };
        let key = node.source_range().map_or(0, |r| r.start as u64);
        if self.block_renderer.renders("math") {
            let theme_json = crate::shared::plugins::view_theme(cx).to_string();
            match self.block_renderer.get("math", expr, &theme_json) {
                Rendered::Image(image, w, h) if w > 0.0 && h > 0.0 => {
                    return div()
                        .id(ElementId::NamedInteger("refmd-math-block".into(), key))
                        .test_support()
                        .w_full()
                        .py_2()
                        .flex()
                        .justify_center()
                        .overflow_x_hidden()
                        .child(img(image).w(px(w)).h(px(h)).max_w_full())
                        .into_any_element();
                }
                Rendered::Pending => {
                    if let Some(flag) = &self.math_pending {
                        flag.store(true, Ordering::Relaxed);
                    }
                }
                _ => {}
            }
        }
        let theme = cx.theme();
        div()
            .w_full()
            .px_3()
            .py_2()
            .my_1()
            .rounded(theme.radius)
            .bg(theme.muted.opacity(0.6))
            .font_family(theme.mono_font_family.clone())
            .text_sm()
            .text_color(theme.foreground)
            .child(expr.clone())
            .into_any_element()
    }
}

/// Renders a `#tag` pill chip matching `RenderedEditor`.
fn render_tag_pill_parts(
    name: &str,
    label: &str,
    key: u64,
    on_click: Option<TagClickHandler>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let pill_bg = theme.primary.opacity(0.14);
    let pill_hover_bg = theme.primary.opacity(0.24);
    let pill_fg = theme.link;
    let tag_name = name.to_owned();
    div()
        .id(ElementId::NamedInteger(
            SharedString::from(format!("refmd-tag-{name}")),
            key,
        ))
        .test_support()
        .flex()
        .items_center()
        .px_2()
        .py(px(1.))
        .rounded(px(999.))
        .bg(pill_bg)
        .text_sm()
        .line_height(rems(1.2))
        .font_weight(FontWeight::MEDIUM)
        .text_color(pill_fg)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(pill_hover_bg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if let Some(handler) = &on_click {
                handler(&tag_name, window, cx);
            } else {
                crate::shared::links::activate_tag(&tag_name, window, cx);
            }
        })
        .child(label.to_owned())
        .into_any_element()
}

/// Stable node name for `> [!kind]` callout blocks in `TextView`.
const CALLOUT_NODE: &str = "refmd-callout";

#[derive(Clone, Debug)]
struct CalloutData {
    kind: String,
    title: String,
    foldable: Option<bool>,
    body_lines: Vec<String>,
}

/// Parses a `> [!kind] Title` blockquote mdast node into a [`MarkdownNode`]
/// with name [`CALLOUT_NODE`].
fn parse_callout_node(
    node: &markdown_ast::Node,
    cx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    if !matches!(node, markdown_ast::Node::Blockquote(_)) {
        return None;
    }
    let raw = cx.node_source(node)?;
    let first_line = raw.lines().next()?;
    let (kind, title, foldable) = parse_callout_header(first_line)?;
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
                foldable,
                body_lines,
            },
        )
        .text(plain)
        .markdown(raw.to_owned()),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_callout_body_line(
    line: &str,
    line_idx: usize,
    block_key: u64,
    opts: &RefmdMarkdownOptions,
    fs: Rems,
    lh: Rems,
    fg: Hsla,
    cx: &App,
) -> AnyElement {
    let mut chips: Vec<(Range<usize>, bool, String)> = Vec::new();
    let mut pos = 0usize;
    let len = line.len();
    while pos < len {
        let (tok, next_pos) = next_inline_token(line, pos, 0, len);
        match tok {
            InlineToken::Tag(range) => {
                if let Some(name) = line[range.clone()].strip_prefix('#') {
                    chips.push((range, true, name.to_owned()));
                }
            }
            InlineToken::Math { open, body, close } => {
                let expr = line[body].trim();
                if !expr.is_empty() {
                    chips.push((open.start..close.end, false, expr.to_owned()));
                }
            }
            _ => {}
        }
        pos = next_pos;
    }
    if chips.is_empty() {
        let styled = render_inline_styled(line, cx);
        return div()
            .w_full()
            .text_size(fs)
            .line_height(lh)
            .text_color(fg)
            .child(StyledText::new(styled.text).with_highlights(styled.highlights))
            .into_any_element();
    }
    let mut row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(2.))
        .text_size(fs)
        .line_height(lh)
        .text_color(fg);
    let mut cursor = 0usize;
    for (chip_idx, (range, is_tag, value)) in chips.into_iter().enumerate() {
        if range.start > cursor {
            let seg = &line[cursor..range.start];
            let styled = render_inline_styled(seg, cx);
            row = row.child(StyledText::new(styled.text).with_highlights(styled.highlights));
        }
        let chip_key = block_key
            .wrapping_mul(31)
            .wrapping_add((line_idx as u64) << 16)
            .wrapping_add(chip_idx as u64);
        if is_tag {
            let label = format!("#{value}");
            row = row.child(render_tag_pill_parts(
                &value,
                &label,
                chip_key,
                opts.on_tag_click.clone(),
                cx,
            ));
        } else {
            let raw = &line[range.clone()];
            row = row.child(render_inline_math_chip(
                &value,
                raw,
                chip_key,
                opts.block_renderer.as_ref(),
                opts.math_pending.as_ref(),
                cx,
            ));
        }
        cursor = range.end;
    }
    if cursor < line.len() {
        let seg = &line[cursor..];
        let styled = render_inline_styled(seg, cx);
        row = row.child(StyledText::new(styled.text).with_highlights(styled.highlights));
    }
    row.into_any_element()
}

/// Renders a [`CALLOUT_NODE`] custom block using the shared callout palette,
/// with foldable chevron state (`> [!note]-` / `> [!note]+`) and interactive
/// `#tag` pills and inline `$math$` inside the body.
fn render_callout_node(
    node: &MarkdownNode,
    opts: &RefmdMarkdownOptions,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(data) = node.data::<CalloutData>() else {
        return div().child(node.as_text().to_owned()).into_any_element();
    };
    let (accent, icon, radius, fg) = callout_appearance(&data.kind, cx);
    let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
    let block_key = node.source_range().map_or(0, |r| r.start as u64);
    let default_collapsed = data.foldable == Some(false);
    let fold_state = data.foldable.map(|_| {
        window.use_keyed_state(
            ElementId::NamedInteger("refmd-callout-fold".into(), block_key),
            cx,
            |_, _| default_collapsed,
        )
    });
    let collapsed = fold_state.as_ref().is_some_and(|state| *state.read(cx));

    let title_styled = render_inline_styled(&data.title, cx);
    let header = h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .text_size(fs)
        .line_height(lh)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(accent)
        .child(gpui_kit::component::Icon::new(icon).size(px(15.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(StyledText::new(title_styled.text).with_highlights(title_styled.highlights)),
        )
        .when_some(fold_state, |this, state| {
            this.child(
                div()
                    .id(ElementId::NamedInteger(
                        "refmd-callout-fold-btn".into(),
                        block_key,
                    ))
                    .test_support()
                    .px_1()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_xs()
                    .hover(move |s| s.bg(accent.opacity(0.15)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        state.update(cx, |c, cx| {
                            *c = !*c;
                            cx.notify();
                        });
                    })
                    .child(
                        gpui_kit::component::Icon::new(if collapsed {
                            Lucide::ChevronRight
                        } else {
                            Lucide::ChevronDown
                        })
                        .size(px(13.)),
                    ),
            )
        });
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
    if !collapsed {
        for (line_idx, line) in data.body_lines.iter().enumerate() {
            if line.is_empty() {
                card = card.child(div().h(px(4.)));
            } else {
                card = card.child(render_callout_body_line(
                    line, line_idx, block_key, opts, fs, lh, fg, cx,
                ));
            }
        }
    }
    div().w_full().py_1().child(card).into_any_element()
}

struct CalloutPlugin {
    opts: RefmdMarkdownOptions,
}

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

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        render_callout_node(node, &self.opts, window, cx)
    }
}

/// Returns the shared [`MarkdownExtensions`] set for RefMD `TextView` surfaces
/// (`> [!callout]` blocks, `#tag` inline pills, and `$math$` expressions).
pub fn refmd_markdown_extensions() -> MarkdownExtensions {
    refmd_markdown_extensions_with(RefmdMarkdownOptions::default())
}

/// Returns the shared [`MarkdownExtensions`] set configured with `opts`.
pub fn refmd_markdown_extensions_with(opts: RefmdMarkdownOptions) -> MarkdownExtensions {
    let mut exts = MarkdownExtensions::default()
        .parser_revision(3)
        .plugin(CalloutPlugin { opts: opts.clone() })
        .plugin(TagPlugin {
            on_click: opts.on_tag_click,
        })
        .plugin(MathInlinePlugin {
            block_renderer: opts.block_renderer.clone(),
            math_pending: opts.math_pending.clone(),
        });
    if opts.render_math_blocks
        && let Some(block_renderer) = opts.block_renderer
    {
        exts = exts.plugin(MathBlockPlugin {
            block_renderer,
            math_pending: opts.math_pending,
        });
    }
    exts
}
