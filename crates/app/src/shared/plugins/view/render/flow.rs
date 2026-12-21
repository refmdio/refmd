//! Block/flex flow layout and element tag dispatch for [`PluginView`].

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::super::helpers::*;
use super::super::{InteractiveStyles, PluginView, Step};
use super::RenderCtx;
use super::boxed::BoxSpec;
use crate::shared::plugins::markup::{Element, Node};
use crate::shared::theme_parts::refine;
use crate::shared::theme_values::Display as CssDisplay;

/// Options controlling how [`PluginView::flow_in`] lays out child nodes.
#[derive(Clone, Copy, Default)]
pub(super) struct FlowOpts {
    pub(super) items: bool,
    pub(super) skip_summary: bool,
}

/// Positional metadata for an element within its parent container.
#[derive(Clone, Copy)]
pub(super) struct ElementPos {
    pub(super) first: bool,
    pub(super) last: bool,
    pub(super) li_ordinal: usize,
}

impl PluginView {
    /// Draws `nodes` as the content of a box: blocks one under the other,
    /// and runs of text and inline elements as lines.
    // Thin compatibility shim for callers outside `render/` (`view.rs`, `controls.rs`).
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn flow_with(
        &self,
        nodes: &[Node],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rctx = RenderCtx::new(steps, path, font, pre, scroll_ctx);
        self.flow_in(nodes, FlowOpts::default(), &mut rctx, cx)
    }

    /// Draws the body children of a `<details>` element (skipping `<summary>`)
    /// without cloning nodes or shifting `path` child indices relative to
    /// [`StructuralIndex`].
    // Thin compatibility shim for `controls.rs`.
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn flow_details_body(
        &self,
        nodes: &[Node],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rctx = RenderCtx::new(steps, path, font, pre, scroll_ctx);
        let opts = FlowOpts {
            items: false,
            skip_summary: true,
        };
        self.flow_in(nodes, opts, &mut rctx, cx)
    }

    /// Draws `nodes` as the content of a box; in a flex container, each
    /// element is an item of its own, as CSS lays them out.
    // Thin compatibility shim for callers outside `render/` (`view.rs`, `controls.rs`).
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn flow_as_with(
        &self,
        nodes: &[Node],
        steps: &mut Vec<Step>,
        path: &mut Vec<usize>,
        font: f32,
        pre: bool,
        items: bool,
        scroll_ctx: Option<&ScrollHandle>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rctx = RenderCtx::new(steps, path, font, pre, scroll_ctx);
        let opts = FlowOpts {
            items,
            skip_summary: false,
        };
        self.flow_in(nodes, opts, &mut rctx, cx)
    }

    /// Draws `nodes` according to `opts` using the shared [`RenderCtx`].
    pub(super) fn flow_in(
        &self,
        nodes: &[Node],
        opts: FlowOpts,
        rctx: &mut RenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let skipped = |node: &Node| {
            matches!(
                node,
                Node::Element(el)
                    if el.tag == "refmd-menu"
                        || el.has("popover")
                        || (opts.skip_summary && el.tag == "summary")
            )
        };
        let count = nodes
            .iter()
            .filter(|node| matches!(node, Node::Element(_)) && !skipped(node))
            .count();
        if opts.items {
            return self.flow_flex_items(nodes, count, &skipped, rctx, cx);
        }
        let mut out = Vec::new();
        let mut run: Vec<(usize, usize, &Node)> = Vec::new();
        let mut position = 0usize;
        let mut li_ordinal = 0usize;
        for (child_idx, node) in nodes.iter().enumerate() {
            if skipped(node) {
                continue;
            }
            let elem_pos = if matches!(node, Node::Element(_)) {
                let p = position;
                position += 1;
                p
            } else {
                usize::MAX
            };
            let block = match node {
                Node::Element(element) => {
                    rctx.path.push(child_idx);
                    let step = self.step(
                        element,
                        rctx.path,
                        elem_pos == 0,
                        elem_pos.saturating_add(1) == count,
                    );
                    rctx.steps.push(step);
                    let style = self.style_of(rctx.steps, rctx.font, cx);
                    rctx.steps.pop();
                    rctx.path.pop();
                    style.display.is_some() && is_block(element, &style)
                        || is_block_tag(&element.tag) && style.display != Some(CssDisplay::None)
                }
                Node::Text(_) => false,
            };
            if block {
                if !run.is_empty() {
                    out.extend(self.line_in(&run, count, rctx, cx));
                    run.clear();
                }
                if let Node::Element(element) = node {
                    let ordinal = if element.tag == "li" {
                        li_ordinal += 1;
                        li_ordinal
                    } else {
                        0
                    };
                    rctx.path.push(child_idx);
                    let pos = ElementPos {
                        first: elem_pos == 0,
                        last: elem_pos.saturating_add(1) == count,
                        li_ordinal: ordinal,
                    };
                    out.push(self.element_in(element, pos, rctx, cx));
                    rctx.path.pop();
                }
            } else {
                run.push((child_idx, elem_pos, node));
            }
        }
        if !run.is_empty() {
            out.extend(self.line_in(&run, count, rctx, cx));
        }
        out
    }

    fn flow_flex_items(
        &self,
        nodes: &[Node],
        count: usize,
        skipped: &impl Fn(&Node) -> bool,
        rctx: &mut RenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut position: usize = 0;
        let mut li_ordinal: usize = 0;
        let mut out = Vec::new();
        for (child_idx, node) in nodes.iter().enumerate() {
            if skipped(node) {
                continue;
            }
            match node {
                Node::Element(element) => {
                    let ordinal = if element.tag == "li" {
                        li_ordinal += 1;
                        li_ordinal
                    } else {
                        0
                    };
                    rctx.path.push(child_idx);
                    let pos = ElementPos {
                        first: position == 0,
                        last: position.saturating_add(1) == count,
                        li_ordinal: ordinal,
                    };
                    out.push(self.element_in(element, pos, rctx, cx));
                    rctx.path.pop();
                    position += 1;
                }
                Node::Text(text) => {
                    let text = if rctx.pre {
                        text.clone()
                    } else {
                        collapse(text)
                    };
                    if !text.trim().is_empty() {
                        out.push(
                            div()
                                .child(SharedString::from(text.trim().to_owned()))
                                .into_any_element(),
                        );
                    }
                }
            }
        }
        out
    }

    /// Draws an element.
    pub(super) fn element_in(
        &self,
        element: &Element,
        pos: ElementPos,
        rctx: &mut RenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let parent_font = rctx.font;
        let parent_pre = rctx.pre;
        let scroll_ctx = rctx.scroll_ctx;
        rctx.steps
            .push(self.step(element, rctx.path, pos.first, pos.last));
        let style = self.style_of(rctx.steps, parent_font, cx);
        if style.display == Some(CssDisplay::None)
            || element.has("hidden")
            || element.has("popover")
        {
            rctx.steps.pop();
            return div().into_any_element();
        }
        let font = style
            .font_size
            .or(style.font_size_em.map(|em| em * parent_font))
            .unwrap_or(parent_font);
        let pre = parent_pre || element.tag == "pre";
        let mut refinement = StyleRefinement::default();
        if style.font_size.is_none() && style.font_size_em.is_some() {
            let mut resolved = (*style).clone();
            resolved.font_size = Some(font);
            refine(&mut refinement, &resolved, cx);
        } else {
            refine(&mut refinement, &style, cx);
        }
        let (hover, active) = self.interactive_refinements(rctx.steps, &style, parent_font, cx);
        let element_id = element_id_for(&self.id, element, rctx.path);
        let drawn = match element.tag.as_str() {
            "button" => self.button(
                element,
                element_id,
                InteractiveStyles {
                    base: refinement,
                    hover,
                    active,
                },
                rctx.steps,
                rctx.path,
                font,
                pre,
                scroll_ctx,
                cx,
            ),
            "input" => self.input(element, refinement, cx),
            "textarea" => self.textarea(element, refinement, cx),
            "select" => self.select(element, element_id, refinement, cx),
            "img" => self.image(element, element_id, refinement),
            "svg" => self.inline_svg(element, element_id, refinement),
            "refmd-icon" => self.render_icon(element, element_id, refinement),
            "refmd-markdown" => {
                self.markdown(element, element_id, refinement, rctx.steps, font, cx)
            }
            "refmd-list" => self.list(
                element, element_id, refinement, rctx.steps, rctx.path, font, pre, cx,
            ),
            "refmd-timer" | "refmd-clock" => self.clock(element, refinement),
            "refmd-menu" => div().into_any_element(),
            "details" => self.details(
                element, element_id, refinement, rctx.steps, rctx.path, font, pre, scroll_ctx, cx,
            ),
            "hr" => {
                let mut rule = div().w_full();
                rule.style().refine(&refinement);
                rule.into_any_element()
            }
            _ => {
                let mut child_ctx = rctx.child(font, pre, scroll_ctx);
                self.boxed_in(
                    element,
                    BoxSpec {
                        element_id,
                        styles: InteractiveStyles {
                            base: refinement,
                            hover,
                            active,
                        },
                        style: &style,
                        li_ordinal: pos.li_ordinal,
                    },
                    &mut child_ctx,
                    cx,
                )
            }
        };
        rctx.steps.pop();
        drawn
    }

    fn render_icon(
        &self,
        element: &Element,
        element_id: ElementId,
        refinement: StyleRefinement,
    ) -> AnyElement {
        let name = element.attribute("name").unwrap_or_default();
        let icon =
            crate::shared::plugins::icon::PluginIcon::parse(&Value::String(name.to_owned())).icon();
        let mut wrapper = div().flex().items_center().child(icon);
        wrapper.style().refine(&refinement);
        let label = element.attribute("label").map(str::to_owned);
        wrapper
            .id(element_id)
            .when_some(label, |this, label| {
                this.role(Role::Image).aria_label(label)
            })
            .into_any_element()
    }
}
