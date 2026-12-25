//! Text-oriented unit renderers: blanks, rules, headings, paragraphs, quotes,
//! list items, and footnote definitions.

use std::ops::Range;

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{UnitLayout, UnitRenderCtx};
use crate::shared::rendered::RenderedEditor;
use crate::shared::rendered::helpers::is_interactive_attachment_embed;
use crate::shared::rendered_markdown::{ActiveBlockStyle, render_inline_styled, unit_typography};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    pub(super) fn render_blank_unit(
        &self,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (_, lh, _) = unit_typography(ActiveBlockStyle::Body);
        div()
            .relative()
            .h(lh)
            .w_full()
            .when(ctx.blank_selected, |this| {
                this.child(div().w(px(8.)).h(lh).rounded(px(2.)).bg(ctx.visual_bg))
            })
            .children(self.render_remote_carets_overlay(
                "",
                String::new(),
                ctx.start,
                0,
                ctx.here,
                cx,
            ))
            .into_any_element()
    }

    pub(super) fn render_rule_unit(
        &self,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (_, lh, _) = unit_typography(ActiveBlockStyle::Body);
        div()
            .relative()
            .h(lh)
            .w_full()
            .flex()
            .items_center()
            .child(div().h(px(1.)).w_full().bg(cx.theme().border))
            .children(self.render_remote_carets_overlay(
                "",
                String::new(),
                ctx.start,
                0,
                ctx.here,
                cx,
            ))
            .into_any_element()
    }

    pub(super) fn render_heading_unit(
        &self,
        level: u8,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Heading(level));
        let trimmed = ctx.source.trim_start();
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        let body = trimmed[hashes..].trim_start();
        let body_offset = ctx.unit.range.start + (ctx.source.len() - body.len());
        let carets_overlay = (!ctx.here.is_empty())
            .then(|| {
                let prefix_chars = ctx.source[..ctx.source.len() - body.len()].chars().count();
                let display_text = render_inline_styled(body, cx).text;
                self.render_remote_carets_overlay(
                    body,
                    display_text,
                    ctx.start,
                    prefix_chars,
                    ctx.here,
                    cx,
                )
            })
            .flatten();
        div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .child(self.render_inline_for_unit_at(
                ElementId::NamedInteger("rendered-inline".into(), ctx.index as u64),
                body,
                Some(body_offset),
                false,
                cx,
            ))
            .children(carets_overlay)
            .into_any_element()
    }

    pub(super) fn render_paragraph_unit(
        &mut self,
        ctx: &UnitRenderCtx<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> UnitLayout {
        if B::renders_block(ctx.source)
            && let Some(view) =
                self.get_or_create_markdown_view(ctx.source, ctx.workspace, true, window, cx)
        {
            let index = ctx.index;
            let interactive = is_interactive_attachment_embed(ctx.source);
            let element = div()
                .id(ElementId::NamedInteger(
                    "rendered-block".into(),
                    index as u64,
                ))
                .test_support()
                .w_full()
                .py_1()
                .pl_2()
                .border_l_2()
                .border_color(transparent_black())
                .when(!interactive, |this| {
                    this.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                })
                .on_drag_move(cx.listener(
                    move |this,
                          event: &DragMoveEvent<crate::shared::dragging::DraggedItem>,
                          _,
                          _| {
                        if event.bounds.contains(&event.event.position) {
                            this.drag_block = Some(index);
                        }
                    },
                ))
                .child(view.into_any_element())
                .into_any_element();
            return UnitLayout::Complete(element);
        }

        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Body);
        let carets_overlay = (!ctx.here.is_empty())
            .then(|| {
                let display_text = render_inline_styled(ctx.source, cx).text;
                self.render_remote_carets_overlay(
                    ctx.source,
                    display_text,
                    ctx.start,
                    0,
                    ctx.here,
                    cx,
                )
            })
            .flatten();
        let element = div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .child(self.render_inline_for_unit_at(
                ElementId::NamedInteger("rendered-inline".into(), ctx.index as u64),
                ctx.source,
                Some(ctx.unit.range.start),
                false,
                cx,
            ))
            .children(carets_overlay)
            .into_any_element();
        UnitLayout::Content(element)
    }

    pub(super) fn render_quote_unit(
        &self,
        depth: usize,
        content_start: usize,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Quote);
        let body = ctx.source.get(content_start..).unwrap_or("");
        let body_offset = ctx.unit.range.start + content_start.min(ctx.source.len());
        let carets_overlay = (!ctx.here.is_empty())
            .then(|| {
                let prefix_chars = ctx.source[..content_start.min(ctx.source.len())]
                    .chars()
                    .count();
                let display_text = render_inline_styled(body, cx).text;
                self.render_remote_carets_overlay(
                    body,
                    display_text,
                    ctx.start,
                    prefix_chars,
                    ctx.here,
                    cx,
                )
            })
            .flatten();
        let mut inner = div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .text_color(cx.theme().muted_foreground)
            .child(self.render_inline_for_unit_at(
                ElementId::NamedInteger("rendered-inline".into(), ctx.index as u64),
                body,
                Some(body_offset),
                false,
                cx,
            ))
            .children(carets_overlay);
        for _ in 0..depth.max(1) {
            inner = div()
                .w_full()
                .pl_3()
                .border_l_2()
                .border_color(cx.theme().muted_foreground.opacity(0.5))
                .child(inner);
        }
        inner.into_any_element()
    }

    pub(super) fn render_list_item_unit(
        &self,
        indent: usize,
        ordered: Option<&String>,
        task: Option<&(bool, Range<usize>)>,
        content_start: usize,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Body);
        let body = ctx.source.get(content_start..).unwrap_or("");
        let indent_rem = rems((indent as f32) * 0.6);
        let checked = task.is_some_and(|(c, _)| *c);
        let prefix = self.render_list_item_prefix(ordered, task, fs, lh, ctx, cx);
        let carets_overlay = (!ctx.here.is_empty())
            .then(|| {
                let prefix_chars = ctx.source[..content_start.min(ctx.source.len())]
                    .chars()
                    .count();
                let display_text = render_inline_styled(body, cx).text;
                self.render_remote_carets_overlay(
                    body,
                    display_text,
                    ctx.start,
                    prefix_chars,
                    ctx.here,
                    cx,
                )
            })
            .flatten();

        h_flex()
            .w_full()
            .min_h(lh)
            .pl(indent_rem)
            .items_start()
            .child(prefix)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .child(self.render_inline_for_unit_at(
                        ElementId::NamedInteger("rendered-inline".into(), ctx.index as u64),
                        body,
                        Some(ctx.unit.range.start + (ctx.source.len() - body.len())),
                        checked,
                        cx,
                    ))
                    .children(carets_overlay),
            )
            .into_any_element()
    }

    fn render_list_item_prefix(
        &self,
        ordered: Option<&String>,
        task: Option<&(bool, Range<usize>)>,
        fs: Rems,
        lh: Rems,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        if let Some((is_checked, marker_rel)) = task {
            let primary = cx.theme().primary;
            let doc_range =
                (ctx.unit.range.start + marker_rel.start)..(ctx.unit.range.start + marker_rel.end);
            let next_checked = !*is_checked;
            let checkbox_bg = if *is_checked {
                primary
            } else {
                transparent_black()
            };
            let checkbox_border = if *is_checked { primary } else { muted };
            let check_fg = cx.theme().primary_foreground;
            return div()
                .id(ElementId::NamedInteger(
                    "rendered-task".into(),
                    ctx.index as u64,
                ))
                .h(lh)
                .mr_2()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(ctx.editable, |this| {
                    this.on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.toggle_task_range(doc_range.clone(), next_checked, window, cx);
                    }))
                })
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
                        .when(*is_checked, |this| {
                            this.child(
                                gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Check)
                                    .size(px(11.)),
                            )
                        }),
                )
                .into_any_element();
        }
        if let Some(num) = ordered {
            return div()
                .min_w(rems(1.4))
                .pr_1()
                .h(lh)
                .text_size(fs)
                .line_height(lh)
                .text_color(muted)
                .child(num.clone())
                .into_any_element();
        }
        div()
            .min_w(rems(1.1))
            .h(lh)
            .text_size(fs)
            .line_height(lh)
            .text_color(muted)
            .child("•")
            .into_any_element()
    }

    pub(super) fn render_footnote_def_unit(
        &self,
        id: &str,
        content_start: usize,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
        let mut raw_lines = ctx.source.lines();
        let first_raw = raw_lines.next().unwrap_or("");
        let first_body = first_raw.get(content_start..).unwrap_or("");
        let cont_lines: Vec<&str> = raw_lines.map(str::trim_start).collect();
        let muted = cx.theme().muted_foreground;
        let link_color = cx.theme().link;
        let back_id = id.to_owned();
        let mut body_col =
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(self.render_inline_for_unit_at(
                    ElementId::NamedInteger("rendered-inline".into(), ctx.index as u64),
                    first_body,
                    Some(ctx.unit.range.start + content_start.min(first_raw.len())),
                    false,
                    cx,
                ));
        for (cont_idx, cont_line) in cont_lines.into_iter().enumerate() {
            if !cont_line.is_empty() {
                body_col = body_col.child(self.render_inline_for_unit(
                    ElementId::NamedInteger(
                        "rendered-footnote-cont".into(),
                        ((ctx.index as u64) << 16) | (cont_idx as u64),
                    ),
                    cont_line,
                    false,
                    cx,
                ));
            }
        }
        h_flex()
            .w_full()
            .min_h(lh)
            .gap_2()
            .items_start()
            .text_size(fs * 0.9)
            .line_height(lh)
            .text_color(muted)
            .child(
                div()
                    .id(ElementId::NamedInteger(
                        "rendered-footnote-def".into(),
                        ctx.index as u64,
                    ))
                    .test_support()
                    .flex_shrink_0()
                    .px(px(4.))
                    .rounded(px(4.))
                    .bg(cx.theme().muted.opacity(0.6))
                    .text_xs()
                    .text_color(link_color)
                    .child(format!("[{id}]")),
            )
            .child(body_col)
            .child(
                div()
                    .id(ElementId::NamedInteger(
                        "rendered-footnote-back".into(),
                        ctx.index as u64,
                    ))
                    .test_support()
                    .flex_shrink_0()
                    .px(px(4.))
                    .rounded(px(4.))
                    .text_xs()
                    .text_color(link_color)
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().muted.opacity(0.6)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.jump_to_footnote_ref(&back_id, window, cx);
                    }))
                    .child("↩"),
            )
            .into_any_element()
    }
}
