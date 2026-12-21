//! Inline run layout, styled-text detection, and span/link collection for [`PluginView`].

use gpui_kit::*;

use super::super::helpers::*;
use super::super::{PluginView, SpanCollector, hash_of};
use super::RenderCtx;
use super::flow::ElementPos;
use crate::shared::plugins::markup::{Element, Node};
use crate::shared::theme_values::Display as CssDisplay;

impl PluginView {
    /// Draws a run of text and inline elements: as one text with styled
    /// spans where its elements are only styled text, or else as a row
    /// that wraps.
    pub(super) fn line_in(
        &self,
        run: &[(usize, usize, &Node)],
        count: usize,
        rctx: &mut RenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let textual = run.iter().all(|(child_idx, _, node)| match node {
            Node::Text(_) => true,
            Node::Element(element) => {
                rctx.path.push(*child_idx);
                let ok = self.is_styled_text_in(element, rctx, cx);
                rctx.path.pop();
                ok
            }
        });
        if textual {
            return self.render_textual_run(run, count, rctx, cx);
        }
        let pieces: Vec<AnyElement> = run
            .iter()
            .filter_map(|(child_idx, position, node)| match node {
                Node::Text(text) => {
                    let text = if rctx.pre {
                        text.clone()
                    } else {
                        collapse(text)
                    };
                    (!text.trim().is_empty())
                        .then(|| div().child(SharedString::from(text)).into_any_element())
                }
                Node::Element(element) => {
                    rctx.path.push(*child_idx);
                    let pos = ElementPos {
                        first: *position == 0,
                        last: position.saturating_add(1) == count,
                        li_ordinal: 0,
                    };
                    let drawn = self.element_in(element, pos, rctx, cx);
                    rctx.path.pop();
                    Some(drawn)
                }
            })
            .collect();
        (!pieces.is_empty()).then(|| {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x(px(4.))
                .children(pieces)
                .into_any_element()
        })
    }

    fn render_textual_run(
        &self,
        run: &[(usize, usize, &Node)],
        count: usize,
        rctx: &mut RenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut collector = SpanCollector::default();
        for (child_idx, position, node) in run {
            rctx.path.push(*child_idx);
            let first = *position == 0;
            let last = position.saturating_add(1) == count;
            self.collect_spans_in(node, (first, last), rctx, &mut collector, cx);
            rctx.path.pop();
        }
        let SpanCollector {
            text: raw_text,
            spans,
            clicks,
        } = collector;
        let (text, byte_map) = collapse_with_map(&raw_text, rctx.pre);
        if text.is_empty() {
            return None;
        }
        let spans = remap_ranges(&spans, &byte_map);
        let styled = StyledText::new(SharedString::from(text.clone())).with_highlights(spans);
        if clicks.is_empty() {
            return Some(styled.into_any_element());
        }
        let mut ranges = Vec::with_capacity(clicks.len());
        let mut targets = Vec::with_capacity(clicks.len());
        for (raw_range, target) in clicks {
            if let Some(mapped) = map_range(&raw_range, &byte_map) {
                ranges.push(mapped);
                targets.push(target);
            }
        }
        if ranges.is_empty() {
            return Some(styled.into_any_element());
        }
        let view = cx.entity().downgrade();
        Some(
            InteractiveText::new(
                SharedString::from(format!(
                    "{}-text-{}-{}",
                    self.id,
                    hash_of(&rctx.path),
                    hash_of(&text)
                )),
                styled,
            )
            .on_click(ranges, move |index, window, cx| {
                let Some(target) = targets.get(index).cloned() else {
                    return;
                };
                let mods = modifiers_list(&window.modifiers());
                view.update(cx, |this, cx| {
                    this.activate_link_with_modifiers(&target, mods, window, cx)
                })
                .ok();
            })
            .into_any_element(),
        )
    }

    /// Whether an element is only styled text: an inline element of text,
    /// without boxes of its own.
    pub(super) fn is_styled_text_in(
        &self,
        element: &Element,
        rctx: &mut RenderCtx<'_>,
        cx: &App,
    ) -> bool {
        if !matches!(
            element.tag.as_str(),
            "span"
                | "strong"
                | "b"
                | "em"
                | "i"
                | "u"
                | "s"
                | "code"
                | "small"
                | "mark"
                | "a"
                | "label"
                | "time"
                | "br"
        ) {
            return false;
        }
        rctx.steps.push(self.step(element, rctx.path, false, false));
        let style = self.style_of(rctx.steps, rctx.font, cx);
        let boxed = style.padding.iter().any(Option::is_some)
            || style.border_width.iter().any(Option::is_some)
            || style.border_radius.is_some()
            || style.width.is_some()
            || style.height.is_some()
            || matches!(
                style.display,
                Some(CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid)
            )
            || element.has("data-drag")
            || element.has("data-context")
            || element.has("data-hover");
        let ok = if boxed {
            false
        } else {
            let child_font = style.font_size.unwrap_or(rctx.font);
            let parent_pre = rctx.pre;
            let parent_scroll = rctx.scroll_ctx;
            let mut child_ctx = rctx.child(child_font, parent_pre, parent_scroll);
            element
                .children
                .iter()
                .enumerate()
                .all(|(idx, child)| match child {
                    Node::Text(_) => true,
                    Node::Element(child) => {
                        child_ctx.path.push(idx);
                        let child_ok = self.is_styled_text_in(child, &mut child_ctx, cx);
                        child_ctx.path.pop();
                        child_ok
                    }
                })
        };
        rctx.steps.pop();
        ok
    }

    /// Adds the text of `node` to `out`, with a span for each styled
    /// element and a click range for each link or clickable element.
    pub(super) fn collect_spans_in(
        &self,
        node: &Node,
        first_last: (bool, bool),
        rctx: &mut RenderCtx<'_>,
        out: &mut SpanCollector,
        cx: &App,
    ) {
        let (first, last) = first_last;
        match node {
            Node::Text(own) => out.text.push_str(own),
            Node::Element(element) if element.tag == "br" => out.text.push('\n'),
            Node::Element(element) => {
                rctx.steps.push(self.step(element, rctx.path, first, last));
                let style = self.style_of(rctx.steps, rctx.font, cx);
                let start = out.text.len();
                let child_font = style.font_size.unwrap_or(rctx.font);
                let parent_pre = rctx.pre;
                let parent_scroll = rctx.scroll_ctx;
                let count = element.children.len();
                {
                    let mut child_ctx = rctx.child(child_font, parent_pre, parent_scroll);
                    for (index, child) in element.children.iter().enumerate() {
                        child_ctx.path.push(index);
                        self.collect_spans_in(
                            child,
                            (index == 0, index + 1 == count),
                            &mut child_ctx,
                            out,
                            cx,
                        );
                        child_ctx.path.pop();
                    }
                }
                let end = out.text.len();
                out.spans.push((start..end, highlight(&style)));
                let clickable =
                    element.tag == "a" || element.words("data-events").any(|word| word == "click");
                if clickable && start < end {
                    let target = match element.attribute("href") {
                        Some(href) => format!("href:{href}"),
                        None => element.id().unwrap_or_default().to_owned(),
                    };
                    if !target.is_empty() {
                        out.clicks.push((start..end, target));
                    }
                }
                rctx.steps.pop();
            }
        }
    }
}
