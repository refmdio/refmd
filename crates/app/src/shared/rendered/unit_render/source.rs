//! Styled Source Mode unit renderer: keeps every Markdown syntax character
//! visible and dimmed while preserving heading scale, monospace frontmatter &
//! code blocks, and inline styling.

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::UnitRenderCtx;
use crate::shared::rendered::helpers::slice_code_highlights;
use crate::shared::rendered::{CodeBlockHighlights, RenderedEditor};
use crate::shared::rendered_markdown::{
    ActiveBlockStyle, LiveUnitKind, decorations_to_highlights, source_line_decorations,
    unit_typography,
};
use crate::shared::workbench::Hooks;

fn source_unit_style(kind: &LiveUnitKind, cx: &App) -> (ActiveBlockStyle, bool, Hsla, Hsla) {
    match kind {
        LiveUnitKind::Heading(level) => (
            ActiveBlockStyle::Heading(*level),
            false,
            transparent_black(),
            if *level >= 6 {
                cx.theme().muted_foreground
            } else {
                cx.theme().foreground
            },
        ),
        LiveUnitKind::FrontMatterLine { .. } => (
            ActiveBlockStyle::FrontMatter,
            true,
            cx.theme().border.opacity(0.6),
            cx.theme().muted_foreground,
        ),
        LiveUnitKind::TableLine => (
            ActiveBlockStyle::Table,
            true,
            transparent_black(),
            cx.theme().foreground,
        ),
        LiveUnitKind::Rule => (
            ActiveBlockStyle::Code,
            true,
            transparent_black(),
            cx.theme().muted_foreground.opacity(0.6),
        ),
        LiveUnitKind::Quote { .. } => (
            ActiveBlockStyle::Quote,
            false,
            cx.theme().muted_foreground.opacity(0.5),
            cx.theme().muted_foreground,
        ),
        _ => (
            ActiveBlockStyle::Body,
            false,
            transparent_black(),
            cx.theme().foreground,
        ),
    }
}

impl<B: Hooks> RenderedEditor<B> {
    /// Renders a single raw Markdown line in styled Source Mode:
    /// every syntax character stays visible and dimmed while preserving scaled
    /// H1–H6 heading typography, monospace frontmatter & code blocks, inline
    /// bold/italic/code/link/tag styling, and zero layout jump on click.
    pub(super) fn render_source_unit(
        &self,
        ctx: &UnitRenderCtx<'_>,
        code_highlights: &CodeBlockHighlights,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &ctx.unit.kind {
            LiveUnitKind::CodeFenceOpen {
                block_start,
                has_body,
                has_close,
                ..
            } => {
                return self.render_source_code_fence_open(
                    *block_start,
                    *has_body,
                    *has_close,
                    ctx,
                    cx,
                );
            }
            LiveUnitKind::CodeLine {
                block_start,
                is_last_unclosed,
            } => {
                return self.render_source_code_line(
                    *block_start,
                    *is_last_unclosed,
                    ctx,
                    code_highlights,
                    cx,
                );
            }
            LiveUnitKind::CodeFenceClose { .. } => {
                return self.render_source_code_fence_close(ctx, cx);
            }
            _ => {}
        }

        let mono = cx.theme().mono_font_family.clone();
        let (style, use_mono, left_border_color, base_color) =
            source_unit_style(&ctx.unit.kind, cx);
        let (fs, lh, fw) = unit_typography(style);
        let decs = source_line_decorations(ctx.source, &ctx.unit.kind, cx);
        let highlights = decorations_to_highlights(ctx.source.len(), &decs);
        let is_quote = matches!(ctx.unit.kind, LiveUnitKind::Quote { .. });
        let is_fm = matches!(ctx.unit.kind, LiveUnitKind::FrontMatterLine { .. });

        let mut row_content = div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .text_color(base_color)
            .when(use_mono, |this| this.font_family(mono));

        if !ctx.source.is_empty() {
            let tag_links: Vec<(std::ops::Range<usize>, String)> = if is_fm {
                Vec::new()
            } else {
                refmd_markdown::references::inline_tag_spans(ctx.source)
                    .into_iter()
                    .map(|(range, tag)| (range, format!("#tag:{tag}")))
                    .collect()
            };
            row_content = row_content.child(self.render_inline_styled_segment_mapped(
                ElementId::NamedInteger("source-inline".into(), ctx.index as u64),
                ctx.source.to_owned(),
                highlights,
                tag_links,
                Some((ctx.unit.range.start, ctx.source)),
                cx,
            ));
        } else if ctx.blank_selected {
            row_content =
                row_content.child(div().w(px(8.)).h(lh).rounded(px(2.)).bg(ctx.visual_bg));
        }
        if !ctx.here.is_empty() {
            row_content = row_content.children(self.render_remote_carets_overlay(
                ctx.source,
                ctx.source.to_owned(),
                ctx.start,
                0,
                ctx.here,
                cx,
            ));
        }

        let index = ctx.index;
        h_flex()
            .id(ElementId::NamedInteger(
                "rendered-block".into(),
                index as u64,
            ))
            .test_support()
            .relative()
            .w_full()
            .items_start()
            .when(is_quote, |this| this.pl_3())
            .when(!is_quote, |this| this.pl_2())
            .when(!is_fm, |this| this.py(px(1.)))
            .border_l_2()
            .border_color(left_border_color)
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.edit_unit_at_point(index, event.position(), window, cx);
            }))
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<crate::shared::dragging::DraggedItem>, _, _| {
                    if event.bounds.contains(&event.event.position) {
                        this.drag_block = Some(index);
                    }
                },
            ))
            .child(div().flex_1().min_w_0().child(row_content))
            .into_any_element()
    }

    fn render_source_code_fence_open(
        &self,
        block_start: usize,
        has_body: bool,
        has_close: bool,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
        let mono = cx.theme().mono_font_family.clone();
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;
        let card = div()
            .relative()
            .flex_1()
            .min_w_0()
            .pl_3()
            .pr_9()
            .pt(px(4.))
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .font_family(mono)
            .text_color(cx.theme().muted_foreground.opacity(0.65))
            .rounded_t(cx.theme().radius)
            .when(!has_body && !has_close, |this| {
                this.pb(px(4.)).rounded_b(cx.theme().radius).border_b_1()
            })
            .bg(code_bg)
            .border_t_1()
            .border_l_1()
            .border_r_1()
            .border_color(code_border)
            .child(self.styled_raw_text(
                ctx.unit.range.start,
                ctx.source.to_owned(),
                Vec::new(),
                cx,
            ))
            .child(self.render_code_block_overlay(block_start, "", false, cx))
            .children(
                (!ctx.here.is_empty())
                    .then(|| {
                        self.render_remote_carets_overlay(
                            ctx.source,
                            ctx.source.to_owned(),
                            ctx.start,
                            0,
                            ctx.here,
                            cx,
                        )
                    })
                    .flatten(),
            )
            .into_any_element();
        self.wrap_code_row(ctx.index, Some(px(4.)), None, card, cx)
    }

    fn render_source_code_line(
        &self,
        block_start: usize,
        is_last_unclosed: bool,
        ctx: &UnitRenderCtx<'_>,
        code_highlights: &CodeBlockHighlights,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
        let mono = cx.theme().mono_font_family.clone();
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;
        let line_highlights = code_highlights
            .get(&block_start)
            .map(|(body_start, spans)| slice_code_highlights(spans, *body_start, &ctx.unit.range))
            .unwrap_or_default();
        let card = div()
            .relative()
            .flex_1()
            .min_w_0()
            .px_3()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .font_family(mono)
            .text_color(cx.theme().foreground)
            .bg(code_bg)
            .border_l_1()
            .border_r_1()
            .border_color(code_border)
            .when(is_last_unclosed, |this| {
                this.pb(px(10.))
                    .mb(px(4.))
                    .rounded_b(cx.theme().radius)
                    .border_b_1()
            })
            .when(!ctx.source.is_empty(), |this| {
                this.child(self.styled_raw_text(
                    ctx.unit.range.start,
                    ctx.source.to_owned(),
                    line_highlights,
                    cx,
                ))
            })
            .when(ctx.source.is_empty() && ctx.blank_selected, |this| {
                this.child(div().w(px(8.)).h(lh).rounded(px(2.)).bg(ctx.visual_bg))
            })
            .children(
                (!ctx.here.is_empty())
                    .then(|| {
                        self.render_remote_carets_overlay(
                            ctx.source,
                            ctx.source.to_owned(),
                            ctx.start,
                            0,
                            ctx.here,
                            cx,
                        )
                    })
                    .flatten(),
            )
            .into_any_element();
        self.wrap_code_row(ctx.index, None, None, card, cx)
    }

    fn render_source_code_fence_close(
        &self,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
        let mono = cx.theme().mono_font_family.clone();
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;
        let card = div()
            .relative()
            .flex_1()
            .min_w_0()
            .px_3()
            .pb(px(4.))
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .font_family(mono)
            .text_color(cx.theme().muted_foreground.opacity(0.65))
            .rounded_b(cx.theme().radius)
            .bg(code_bg)
            .border_b_1()
            .border_l_1()
            .border_r_1()
            .border_color(code_border)
            .child(self.styled_raw_text(
                ctx.unit.range.start,
                ctx.source.to_owned(),
                Vec::new(),
                cx,
            ))
            .children(
                (!ctx.here.is_empty())
                    .then(|| {
                        self.render_remote_carets_overlay(
                            ctx.source,
                            ctx.source.to_owned(),
                            ctx.start,
                            0,
                            ctx.here,
                            cx,
                        )
                    })
                    .flatten(),
            )
            .into_any_element();
        self.wrap_code_row(ctx.index, None, Some(px(4.)), card, cx)
    }
}
