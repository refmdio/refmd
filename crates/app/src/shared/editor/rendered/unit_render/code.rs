//! Code block, fenced code line, and display math block unit renderers.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::UnitRenderCtx;
use crate::shared::rendered::RenderedEditor;
use crate::shared::rendered::helpers::slice_code_highlights;
use crate::shared::rendered_markdown::{ActiveBlockStyle, math_block_body, unit_typography};
use crate::shared::theme_parts::{self, Themed as _, block_part, content_chain, within};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    pub(super) fn render_code_fence_open(
        &self,
        block_start: usize,
        language: &str,
        has_body: bool,
        has_close: bool,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;
        let block_active = ctx.active_code_block == Some(block_start);
        let overlay = self.render_code_block_overlay(
            block_start,
            language,
            !block_active && !language.is_empty(),
            cx,
        );
        let card = if block_active {
            let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
            let mono = cx.theme().mono_font_family.clone();
            div()
                .id(ElementId::NamedInteger(
                    "rendered-code-fence-open".into(),
                    ctx.index as u64,
                ))
                .test_support()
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
                .child(overlay)
                .into_any_element()
        } else {
            let cap_h = if has_body {
                px(10.)
            } else if has_close {
                px(18.)
            } else {
                px(28.)
            };
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .px_3()
                .h(cap_h)
                .rounded_t(cx.theme().radius)
                .when(!has_body && !has_close, |this| {
                    this.rounded_b(cx.theme().radius).border_b_1()
                })
                .bg(code_bg)
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(code_border)
                .child(overlay)
                .into_any_element()
        };
        self.wrap_code_row(ctx.index, Some(px(4.)), None, card, cx)
    }

    pub(super) fn render_code_line(
        &mut self,
        block_start: usize,
        is_last_unclosed: bool,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
        let mono = cx.theme().mono_font_family.clone();
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;
        let line_highlights = if ctx.source.is_empty() {
            Vec::new()
        } else {
            self.code_block_highlights_for(block_start, cx)
                .map(|(body_start, spans)| {
                    slice_code_highlights(&spans, body_start, &ctx.unit.range)
                })
                .unwrap_or_default()
        };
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
                this.child(
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-code-line".into(),
                            ctx.index as u64,
                        ))
                        .test_support()
                        .w_full()
                        // Match `gpui-base`'s `Textarea` `RIGHT_MARGIN` (`10px`)
                        // so wrapped code lines do not re-wrap on focus.
                        .pr(px(10.))
                        .child(self.styled_raw_text(
                            ctx.unit.range.start,
                            ctx.source.to_owned(),
                            line_highlights,
                            cx,
                        )),
                )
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

    pub(super) fn render_code_fence_close(
        &self,
        block_start: usize,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;
        let block_active = ctx.active_code_block == Some(block_start);
        let card = if block_active {
            let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
            let mono = cx.theme().mono_font_family.clone();
            div()
                .id(ElementId::NamedInteger(
                    "rendered-code-fence-close".into(),
                    ctx.index as u64,
                ))
                .test_support()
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
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .px_3()
                .h(px(10.))
                .rounded_b(cx.theme().radius)
                .bg(code_bg)
                .border_b_1()
                .border_l_1()
                .border_r_1()
                .border_color(code_border)
                .into_any_element()
        };
        self.wrap_code_row(ctx.index, None, Some(px(4.)), card, cx)
    }

    pub(super) fn render_math_block_unit(
        &mut self,
        ctx: &UnitRenderCtx<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expr = math_block_body(ctx.source);
        let fenced = format!("```math\n{expr}\n```");
        let view = self.get_or_create_markdown_view(&fenced, ctx.workspace, false, window, cx);
        if let Some(view) = view {
            div()
                .id(ElementId::NamedInteger(
                    "rendered-math-block".into(),
                    ctx.index as u64,
                ))
                .test_support()
                .w_full()
                .py_1()
                .child(view.into_any_element())
                .into_any_element()
        } else {
            let (fs, lh, _) = unit_typography(ActiveBlockStyle::Code);
            div()
                .id(ElementId::NamedInteger(
                    "rendered-math-block".into(),
                    ctx.index as u64,
                ))
                .test_support()
                .w_full()
                .py_1()
                .child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().muted.opacity(0.35))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(fs)
                        .line_height(lh)
                        .text_center()
                        .italic()
                        .text_color(cx.theme().foreground)
                        .child(expr.to_owned()),
                )
                .into_any_element()
        }
    }

    pub(super) fn render_code_block_unit(
        &mut self,
        ctx: &UnitRenderCtx<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.get_or_create_markdown_view(ctx.source, ctx.workspace, true, window, cx);
        let part = block_part(&ctx.unit.kind, ctx.source, view.is_some());
        let content_parts = content_chain("rendered");
        let index = ctx.index;
        let inner = match view {
            Some(view) => view.into_any_element(),
            None => {
                let tv = crate::shared::links::guard(TextView::new(&self.block_text(
                    index,
                    ctx.source,
                    &ctx.unit.range,
                    cx,
                )))
                .code_block_actions(move |block, _, _| {
                    let code = block.code();
                    let key =
                        ((index as u64) << 16) | block.span.as_ref().map_or(0, |s| s.start as u64);
                    div()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            gpui_kit::component::clipboard::Clipboard::new(
                                ElementId::NamedInteger("textview-code-copy".into(), key),
                            )
                            .value(code)
                            .accessibility_label(crate::i18n::tr("common.copy")),
                        )
                });
                theme_parts::text_view(tv, &content_parts, cx).into_any_element()
            }
        };
        div()
            .w_full()
            .py_1()
            .themed(&within(&content_parts, part), cx)
            .child(inner)
            .into_any_element()
    }
}
