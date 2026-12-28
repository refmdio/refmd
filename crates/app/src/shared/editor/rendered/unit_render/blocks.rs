//! Structured block unit renderers: embeds, external images, GFM tables,
//! frontmatter, and raw monospace source lines.

use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{UnitLayout, UnitRenderCtx};
use crate::shared::rendered::{EmbedCacheEntry, RenderedEditor};
use crate::shared::rendered_markdown::{
    ActiveBlockStyle, decorations_to_highlights, parse_gfm_table, source_line_decorations,
    unit_typography,
};
use crate::shared::theme_parts::{self, Themed as _, block_part, content_chain, within};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    pub(super) fn render_embed_unit(
        &mut self,
        embed: &refmd_markdown::references::Embed,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_embed_card(
            embed,
            ctx.workspace,
            ElementId::NamedInteger("rendered-embed".into(), ctx.index as u64),
            ctx.index as u64,
            cx,
        )
    }

    pub(in crate::shared::editor::rendered) fn render_embed_card(
        &mut self,
        embed: &refmd_markdown::references::Embed,
        workspace: crate::shared::model::ItemId,
        card_id: ElementId,
        line_id_salt: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cache_key = format!(
            "{}#{}#^{}",
            embed.target,
            embed.heading.as_deref().unwrap_or(""),
            embed.block_id.as_deref().unwrap_or("")
        );
        self.ensure_embed_loaded(cache_key.clone(), embed, workspace, cx);
        let entry = self
            .embed_cache
            .get(&cache_key)
            .cloned()
            .unwrap_or(EmbedCacheEntry::Loading);
        let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
        let (border, muted, radius, fg, bg) = {
            let t = cx.theme();
            (
                t.border,
                t.muted_foreground,
                t.radius,
                t.foreground,
                t.muted.opacity(0.28),
            )
        };
        let label = match (&embed.alias, &embed.heading, &embed.block_id) {
            (Some(alias), _, _) => alias.clone(),
            (None, Some(h), _) => format!("{} › {}", embed.target, h),
            (None, None, Some(b)) => format!("{} ^{}", embed.target, b),
            (None, None, None) => embed.target.clone(),
        };
        let mut card = v_flex()
            .id(card_id)
            .test_support()
            .w_full()
            .px_3()
            .py_2()
            .gap_1()
            .rounded(radius)
            .bg(bg)
            .border_l_2()
            .border_color(border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(label),
            );
        match entry {
            EmbedCacheEntry::Loading => {
                card = card.child(div().text_xs().text_color(muted).child("…"));
            }
            EmbedCacheEntry::Missing => {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(embed.target.clone()),
                );
            }
            EmbedCacheEntry::Ready { lines } => {
                for (line_idx, line) in lines.into_iter().enumerate() {
                    card = card.child(
                        div()
                            .w_full()
                            .min_h(lh)
                            .text_size(fs * 0.95)
                            .line_height(lh)
                            .text_color(fg)
                            .when(!line.is_empty(), |this| {
                                this.child(self.render_inline_for_unit(
                                    ElementId::NamedInteger(
                                        "rendered-embed-line".into(),
                                        (line_id_salt << 16) | (line_idx as u64),
                                    ),
                                    &line,
                                    false,
                                    cx,
                                ))
                            }),
                    );
                }
            }
        }
        div().w_full().py_1().child(card).into_any_element()
    }

    pub(super) fn render_image_unit(
        &self,
        image: &refmd_markdown::references::ImageRef,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_image_preview(
            image,
            ElementId::NamedInteger("rendered-image".into(), ctx.index as u64),
            ElementId::NamedInteger("rendered-image-open".into(), ctx.index as u64),
            cx,
        )
    }

    pub(in crate::shared::editor::rendered) fn render_image_preview(
        &self,
        image: &refmd_markdown::references::ImageRef,
        container_id: ElementId,
        open_id: ElementId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let allowed = crate::shared::links::content_image(&image.url);
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;
        if let Some(safe_url) = allowed {
            let mut img_el = img(safe_url.clone())
                .rounded(radius)
                .max_w_full()
                .object_fit(ObjectFit::Contain);
            if let Some(w) = image.width {
                img_el = img_el.w(px(w as f32));
            }
            if let Some(h) = image.height {
                img_el = img_el.h(px(h as f32));
            }
            let lb_title = if image.alt.is_empty() {
                image.url.clone()
            } else {
                image.alt.clone()
            };
            let lb_img = safe_url.clone();
            v_flex()
                .id(container_id)
                .test_support()
                .w_full()
                .py_1()
                .gap_1()
                .child(
                    div()
                        .id(open_id)
                        .test_support()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            crate::shared::preview::open_image_lightbox(
                                lb_img.clone(),
                                None,
                                lb_title.clone(),
                                None,
                                window,
                                cx,
                            );
                        })
                        .child(img_el),
                )
                .when(!image.alt.is_empty(), |this| {
                    this.child(div().text_xs().text_color(muted).child(image.alt.clone()))
                })
                .into_any_element()
        } else {
            div()
                .id(container_id)
                .test_support()
                .w_full()
                .py_1()
                .text_xs()
                .text_color(muted)
                .child(if image.alt.is_empty() {
                    image.url.clone()
                } else {
                    image.alt.clone()
                })
                .into_any_element()
        }
    }

    pub(super) fn render_table_or_fallback(
        &mut self,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> UnitLayout {
        if let Some(table) = parse_gfm_table(ctx.source) {
            return UnitLayout::Complete(self.render_table_unit(
                ctx.index,
                ctx.unit,
                &table,
                ctx.block_selected,
                ctx.visual_bg,
                cx,
            ));
        }
        let part = block_part(&ctx.unit.kind, ctx.source, false);
        let content_parts = content_chain("rendered");
        let tv = crate::shared::links::guard(TextView::new(&self.block_text(
            ctx.index,
            ctx.source,
            &ctx.unit.range,
            cx,
        )));
        UnitLayout::Content(
            div()
                .w_full()
                .py_1()
                .themed(&within(&content_parts, part), cx)
                .child(theme_parts::text_view(tv, &content_parts, cx))
                .into_any_element(),
        )
    }

    pub(super) fn render_frontmatter_unit(
        &self,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> UnitLayout {
        if let Some(card) = self.render_properties_unit(ctx.index, cx) {
            let element = div()
                .id(ElementId::NamedInteger(
                    "rendered-block".into(),
                    ctx.index as u64,
                ))
                .test_support()
                .w_full()
                .pl_2()
                .border_l_2()
                .border_color(transparent_black())
                .when(ctx.block_selected, |this| this.bg(ctx.visual_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(card)
                .into_any_element();
            return UnitLayout::Complete(element);
        }
        let (fs, lh, _) = unit_typography(ActiveBlockStyle::FrontMatter);
        let mono = cx.theme().mono_font_family.clone();
        let banner = self.invalid_frontmatter_banner(cx);
        let element = v_flex()
            .w_full()
            .py_1()
            .children(banner)
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted.opacity(0.45))
                    .border_1()
                    .border_color(cx.theme().border)
                    .font_family(mono)
                    .text_size(fs)
                    .line_height(lh)
                    .text_color(cx.theme().muted_foreground)
                    .child(StyledText::new(ctx.source.to_owned())),
            )
            .into_any_element();
        UnitLayout::Content(element)
    }

    pub(super) fn render_source_monospace_line(
        &self,
        ctx: &UnitRenderCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
        let mono = cx.theme().mono_font_family.clone();
        let decs = source_line_decorations(ctx.source, &ctx.unit.kind, cx);
        let hl = decorations_to_highlights(ctx.source.len(), &decs);
        div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .font_family(mono)
            .child(self.styled_raw_text(ctx.unit.range.start, ctx.source.to_owned(), hl, cx))
            .into_any_element()
    }
}
