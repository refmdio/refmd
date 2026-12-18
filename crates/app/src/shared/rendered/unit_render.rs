//! Per-unit rendered block layout for [`RenderedEditor`].

use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::helpers::*;
use super::{CodeBlockHighlights, EmbedCacheEntry, RenderedEditor};
use crate::shared::presence::Caret;
use crate::shared::rendered_markdown::{
    ActiveBlockStyle, LiveUnit, LiveUnitKind, callout_body_lines, decorations_to_highlights,
    math_block_body, parse_gfm_table, render_inline_styled, source_line_decorations,
    unit_typography,
};
use crate::shared::theme_parts::{self, Themed as _, block_part, content_chain, within};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    pub(super) fn render_unit(
        &mut self,
        index: usize,
        unit: &LiveUnit,
        char_range: (usize, usize),
        code_highlights: &CodeBlockHighlights,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = self.editor.read(cx).workspace();
        let editable = !self.read_only && self.editor.read(cx).editable();
        let source = self.text[unit.range.clone()].to_owned();
        let (start, end) = char_range;
        let here: Vec<Caret> = self
            .carets
            .iter()
            .filter(|caret| (start..=end).contains(&caret.head))
            .cloned()
            .collect();
        let visual_bg = cx.theme().primary.opacity(0.24);
        let blank_selected = unit.range.is_empty() && self.unit_is_selected(unit, cx);
        let block_selected = !unit.range.is_empty() && self.unit_is_selected(unit, cx);
        let drag_block_index = index;
        // Text-bearing units highlight exact selected character spans via
        // `StyledText` instead of painting the full row width.
        let use_block_bg = matches!(
            unit.kind,
            LiveUnitKind::Rule
                | LiveUnitKind::Embed(_)
                | LiveUnitKind::Image(_)
                | LiveUnitKind::Callout { .. }
                | LiveUnitKind::MathBlock
                | LiveUnitKind::Table
                | LiveUnitKind::FrontMatter
                | LiveUnitKind::Code { .. }
        );

        if self.display_mode.is_source() {
            return self.render_source_unit(
                index,
                unit,
                &source,
                start,
                &here,
                code_highlights,
                blank_selected,
                visual_bg,
                cx,
            );
        }

        let content: AnyElement = match &unit.kind {
            LiveUnitKind::Blank => {
                let (_, lh, _) = unit_typography(ActiveBlockStyle::Body);
                div()
                    .relative()
                    .h(lh)
                    .w_full()
                    .when(blank_selected, |this| {
                        this.child(div().w(px(8.)).h(lh).rounded(px(2.)).bg(visual_bg))
                    })
                    .children(self.render_remote_carets_overlay(
                        "",
                        String::new(),
                        start,
                        0,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Rule => {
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
                        start,
                        0,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Heading(level) => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Heading(*level));
                let trimmed = source.trim_start();
                let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
                let body = trimmed[hashes..].trim_start();
                let prefix_chars = source[..source.len() - body.len()].chars().count();
                let display_text = render_inline_styled(body, cx).text;
                let body_offset = unit.range.start + (source.len() - body.len());
                div()
                    .relative()
                    .w_full()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .child(self.render_inline_for_unit_at(
                        ElementId::NamedInteger("rendered-inline".into(), index as u64),
                        body,
                        Some(body_offset),
                        false,
                        cx,
                    ))
                    .children(self.render_remote_carets_overlay(
                        body,
                        display_text,
                        start,
                        prefix_chars,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Paragraph => {
                if B::renders_block(&source) {
                    let view = match self.views.get(&source) {
                        Some(view) => Some(view.clone()),
                        None => {
                            let created = B::markdown_view(
                                &self.backend,
                                source.clone().into(),
                                workspace,
                                window,
                                cx,
                            );
                            if let Some(view) = &created {
                                let document = self.editor.read(cx).resource();
                                B::set_markdown_document(view, document, cx);
                                B::set_markdown_attachments(view, self.attachments.clone(), cx);
                                if let Ok(preview) =
                                    view.clone().downcast::<crate::shared::preview::Preview>()
                                {
                                    preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                                }
                                self.views.insert(source.clone(), view.clone());
                            }
                            created
                        }
                    };
                    if let Some(view) = view {
                        let interactive = is_interactive_attachment_embed(&source);
                        return div()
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
                                this.on_click(cx.listener(
                                    move |this, event: &ClickEvent, window, cx| {
                                        this.edit_unit_at_point(
                                            index,
                                            event.position(),
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                            })
                            .on_drag_move(cx.listener(
                                move |this,
                                      event: &DragMoveEvent<
                                    crate::shared::dragging::DraggedItem,
                                >,
                                      _,
                                      _| {
                                    if event.bounds.contains(&event.event.position) {
                                        this.drag_block = Some(index);
                                    }
                                },
                            ))
                            .child(view.into_any_element())
                            .into_any_element();
                    }
                }
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Body);
                let display_text = render_inline_styled(&source, cx).text;
                div()
                    .relative()
                    .w_full()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .child(self.render_inline_for_unit_at(
                        ElementId::NamedInteger("rendered-inline".into(), index as u64),
                        &source,
                        Some(unit.range.start),
                        false,
                        cx,
                    ))
                    .children(self.render_remote_carets_overlay(
                        &source,
                        display_text,
                        start,
                        0,
                        &here,
                        cx,
                    ))
                    .into_any_element()
            }
            LiveUnitKind::Quote {
                depth,
                content_start,
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Quote);
                let body = source.get(*content_start..).unwrap_or("");
                let prefix_chars = source[..(*content_start).min(source.len())].chars().count();
                let display_text = render_inline_styled(body, cx).text;
                let body_offset = unit.range.start + (*content_start).min(source.len());
                let mut inner = div()
                    .relative()
                    .w_full()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .text_color(cx.theme().muted_foreground)
                    .child(self.render_inline_for_unit_at(
                        ElementId::NamedInteger("rendered-inline".into(), index as u64),
                        body,
                        Some(body_offset),
                        false,
                        cx,
                    ))
                    .children(self.render_remote_carets_overlay(
                        body,
                        display_text,
                        start,
                        prefix_chars,
                        &here,
                        cx,
                    ));
                for _ in 0..(*depth).max(1) {
                    inner = div()
                        .w_full()
                        .pl_3()
                        .border_l_2()
                        .border_color(cx.theme().muted_foreground.opacity(0.5))
                        .child(inner);
                }
                inner.into_any_element()
            }
            LiveUnitKind::ListItem {
                indent,
                ordered,
                task,
                content_start,
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Body);
                let body = source.get(*content_start..).unwrap_or("");
                let prefix_chars = source[..(*content_start).min(source.len())].chars().count();
                let display_text = render_inline_styled(body, cx).text;
                let indent_rem = rems((*indent as f32) * 0.6);
                let muted = cx.theme().muted_foreground;
                let primary = cx.theme().primary;
                let checked = task.as_ref().is_some_and(|(c, _)| *c);
                let prefix: AnyElement = if let Some((is_checked, marker_rel)) = task {
                    let doc_range =
                        (unit.range.start + marker_rel.start)..(unit.range.start + marker_rel.end);
                    let next_checked = !*is_checked;
                    let checkbox_bg = if *is_checked {
                        primary
                    } else {
                        transparent_black()
                    };
                    let checkbox_border = if *is_checked { primary } else { muted };
                    let check_fg = cx.theme().primary_foreground;
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-task".into(),
                            index as u64,
                        ))
                        .h(lh)
                        .mr_2()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .when(editable, |this| {
                            this.on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.toggle_task_range(
                                        doc_range.clone(),
                                        next_checked,
                                        window,
                                        cx,
                                    );
                                },
                            ))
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
                                        gpui_kit::component::Icon::new(
                                            gpui_kit::assets::IconName::Check,
                                        )
                                        .size(px(11.)),
                                    )
                                }),
                        )
                        .into_any_element()
                } else if let Some(num) = ordered {
                    div()
                        .min_w(rems(1.4))
                        .pr_1()
                        .h(lh)
                        .text_size(fs)
                        .line_height(lh)
                        .text_color(muted)
                        .child(num.clone())
                        .into_any_element()
                } else {
                    div()
                        .min_w(rems(1.1))
                        .h(lh)
                        .text_size(fs)
                        .line_height(lh)
                        .text_color(muted)
                        .child("•")
                        .into_any_element()
                };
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
                                ElementId::NamedInteger("rendered-inline".into(), index as u64),
                                body,
                                Some(unit.range.start + (source.len() - body.len())),
                                checked,
                                cx,
                            ))
                            .children(self.render_remote_carets_overlay(
                                body,
                                display_text,
                                start,
                                prefix_chars,
                                &here,
                                cx,
                            )),
                    )
                    .into_any_element()
            }
            LiveUnitKind::CodeFenceOpen {
                block_start,
                language,
                has_body,
                has_close,
            } => {
                let code_bg = cx.theme().muted.opacity(0.45);
                let code_border = cx.theme().border;
                let block_active = self.active_code_block_start() == Some(*block_start);
                let code_body = self.code_block_body(*block_start);
                let copy_btn = div()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        gpui_kit::component::clipboard::Clipboard::new(ElementId::NamedInteger(
                            "code-block-copy".into(),
                            *block_start as u64,
                        ))
                        .value(code_body)
                        .accessibility_label(crate::i18n::tr("common.copy")),
                    );
                let card = if block_active {
                    let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                    let mono = cx.theme().mono_font_family.clone();
                    h_flex()
                        .id(ElementId::NamedInteger(
                            "rendered-code-fence-open".into(),
                            index as u64,
                        ))
                        .test_support()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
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
                        .child(div().flex_1().min_w_0().child(self.styled_raw_text(
                            unit.range.start,
                            source,
                            Vec::new(),
                            cx,
                        )))
                        .child(copy_btn)
                        .into_any_element()
                } else {
                    let mono = cx.theme().mono_font_family.clone();
                    h_flex()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py(px(1.))
                        .min_h(px(22.))
                        .rounded_t(cx.theme().radius)
                        .when(!has_body && !has_close, |this| {
                            this.rounded_b(cx.theme().radius).border_b_1()
                        })
                        .bg(code_bg)
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(code_border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(language.clone()),
                        )
                        .child(copy_btn)
                        .into_any_element()
                };
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .mt(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this,
                              event: &DragMoveEvent<crate::shared::dragging::DraggedItem>,
                              _,
                              _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(card)
                    .into_any_element();
            }
            LiveUnitKind::CodeLine {
                block_start,
                is_last_unclosed,
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                let mono = cx.theme().mono_font_family.clone();
                let code_bg = cx.theme().muted.opacity(0.45);
                let code_border = cx.theme().border;
                let line_highlights = code_highlights
                    .get(block_start)
                    .map(|(body_start, spans)| {
                        slice_code_highlights(spans, *body_start, &unit.range)
                    })
                    .unwrap_or_default();
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this,
                              event: &DragMoveEvent<crate::shared::dragging::DraggedItem>,
                              _,
                              _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(
                        div()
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
                            .when(*is_last_unclosed, |this| {
                                this.pb(px(10.))
                                    .mb(px(4.))
                                    .rounded_b(cx.theme().radius)
                                    .border_b_1()
                            })
                            .when(!source.is_empty(), |this| {
                                this.child(
                                    div()
                                        .id(ElementId::NamedInteger(
                                            "rendered-code-line".into(),
                                            index as u64,
                                        ))
                                        .test_support()
                                        .w_full()
                                        .child(self.styled_raw_text(
                                            unit.range.start,
                                            source.clone(),
                                            line_highlights,
                                            cx,
                                        )),
                                )
                            })
                            .when(source.is_empty() && blank_selected, |this| {
                                this.child(div().w(px(8.)).h(lh).rounded(px(2.)).bg(visual_bg))
                            })
                            .children(self.render_remote_carets_overlay(
                                &source,
                                source.clone(),
                                start,
                                0,
                                &here,
                                cx,
                            )),
                    )
                    .into_any_element();
            }
            LiveUnitKind::CodeFenceClose { block_start } => {
                let code_bg = cx.theme().muted.opacity(0.45);
                let code_border = cx.theme().border;
                let block_active = self.active_code_block_start() == Some(*block_start);
                let card = if block_active {
                    let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                    let mono = cx.theme().mono_font_family.clone();
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-code-fence-close".into(),
                            index as u64,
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
                        .child(self.styled_raw_text(unit.range.start, source, Vec::new(), cx))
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
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .mb(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this,
                              event: &DragMoveEvent<crate::shared::dragging::DraggedItem>,
                              _,
                              _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(card)
                    .into_any_element();
            }
            LiveUnitKind::Embed(embed) => {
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
                    .id(ElementId::NamedInteger(
                        "rendered-embed".into(),
                        index as u64,
                    ))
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
                                                ((index as u64) << 16) | (line_idx as u64),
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
            LiveUnitKind::Image(image) => {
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
                        .id(ElementId::NamedInteger(
                            "rendered-image".into(),
                            index as u64,
                        ))
                        .test_support()
                        .w_full()
                        .py_1()
                        .gap_1()
                        .child(
                            div()
                                .id(ElementId::NamedInteger(
                                    "rendered-image-open".into(),
                                    index as u64,
                                ))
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
                        .id(ElementId::NamedInteger(
                            "rendered-image".into(),
                            index as u64,
                        ))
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
            LiveUnitKind::FootnoteDef { id, content_start } => {
                let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
                let mut raw_lines = source.lines();
                let first_raw = raw_lines.next().unwrap_or("");
                let first_body = first_raw.get(*content_start..).unwrap_or("");
                let cont_lines: Vec<&str> = raw_lines.map(str::trim_start).collect();
                let muted = cx.theme().muted_foreground;
                let link_color = cx.theme().link;
                let back_id = id.clone();
                let mut body_col =
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(self.render_inline_for_unit_at(
                            ElementId::NamedInteger("rendered-inline".into(), index as u64),
                            first_body,
                            Some(unit.range.start + (*content_start).min(first_raw.len())),
                            false,
                            cx,
                        ));
                for (cont_idx, cont_line) in cont_lines.into_iter().enumerate() {
                    if !cont_line.is_empty() {
                        body_col = body_col.child(self.render_inline_for_unit(
                            ElementId::NamedInteger(
                                "rendered-footnote-cont".into(),
                                ((index as u64) << 16) | (cont_idx as u64),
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
                                index as u64,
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
                                index as u64,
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
            LiveUnitKind::Callout {
                kind,
                title,
                foldable,
            } => {
                let (accent, icon, radius, fg) = {
                    use gpui_kit::assets::IconName as Lucide;
                    let theme = cx.theme();
                    let (accent, icon) = match kind.as_str() {
                        "tip" | "hint" | "important" => (theme.success, Lucide::Lightbulb),
                        "warning" | "caution" | "attention" => {
                            (theme.warning, Lucide::TriangleAlert)
                        }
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
                };
                let default_collapsed = *foldable == Some(false);
                let collapsed = self
                    .callout_collapsed
                    .get(&unit.range.start)
                    .copied()
                    .unwrap_or(default_collapsed);
                let start_offset = unit.range.start;
                let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
                let header = h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(accent)
                    .child(gpui_kit::component::Icon::new(icon).size(px(15.)))
                    .child(div().flex_1().min_w_0().child(title.clone()))
                    .when(foldable.is_some(), |this| {
                        this.child(
                            div()
                                .id(ElementId::NamedInteger("callout-fold".into(), index as u64))
                                .test_support()
                                .px_1()
                                .rounded(px(4.))
                                .cursor_pointer()
                                .text_xs()
                                .hover(|s| s.bg(accent.opacity(0.15)))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_callout_fold(start_offset, default_collapsed, cx);
                                }))
                                .child(
                                    gpui_kit::component::Icon::new(if collapsed {
                                        gpui_kit::assets::IconName::ChevronRight
                                    } else {
                                        gpui_kit::assets::IconName::ChevronDown
                                    })
                                    .size(px(13.)),
                                ),
                        )
                    });
                let body_lines = callout_body_lines(&source);
                let mut card = v_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-callout".into(),
                        index as u64,
                    ))
                    .test_support()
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
                    let mono = cx.theme().mono_font_family.clone();
                    let code_bg = cx.theme().muted.opacity(0.55);
                    let mut in_fence = false;
                    let mut code_buf: Vec<&str> = Vec::new();
                    for (line_idx, body_line) in body_lines.into_iter().enumerate() {
                        let trimmed = body_line.trim_start();
                        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                            if in_fence {
                                let code_text = code_buf.join("\n");
                                code_buf.clear();
                                in_fence = false;
                                let copy_val = code_text.clone();
                                card = card.child(
                                    h_flex()
                                        .w_full()
                                        .items_start()
                                        .justify_between()
                                        .gap_2()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded(px(4.))
                                        .bg(code_bg)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .font_family(mono.clone())
                                                .text_xs()
                                                .line_height(rems(1.4))
                                                .text_color(fg)
                                                .child(code_text),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .child(
                                                    gpui_kit::component::clipboard::Clipboard::new(
                                                        ElementId::NamedInteger(
                                                            "callout-code-copy".into(),
                                                            ((index as u64) << 16)
                                                                | (line_idx as u64),
                                                        ),
                                                    )
                                                    .value(copy_val)
                                                    .accessibility_label(crate::i18n::tr(
                                                        "common.copy",
                                                    )),
                                                ),
                                        ),
                                );
                            } else {
                                in_fence = true;
                            }
                            continue;
                        }
                        if in_fence {
                            code_buf.push(body_line);
                            continue;
                        }
                        if let Some(rest) = trimmed
                            .strip_prefix("- [ ] ")
                            .or_else(|| trimmed.strip_prefix("- [x] "))
                            .or_else(|| trimmed.strip_prefix("- [X] "))
                        {
                            let checked = !trimmed.starts_with("- [ ] ");
                            card = card.child(
                                h_flex()
                                    .w_full()
                                    .pl_2()
                                    .gap_1p5()
                                    .items_start()
                                    .text_size(fs)
                                    .line_height(lh)
                                    .text_color(fg)
                                    .child(if checked { "☑" } else { "☐" })
                                    .child(div().flex_1().min_w_0().child(
                                        self.render_inline_for_unit(
                                            ElementId::NamedInteger(
                                                "rendered-callout-line".into(),
                                                ((index as u64) << 16) | (line_idx as u64),
                                            ),
                                            rest,
                                            checked,
                                            cx,
                                        ),
                                    )),
                            );
                        } else if let Some(rest) = trimmed
                            .strip_prefix("- ")
                            .or_else(|| trimmed.strip_prefix("* "))
                            .or_else(|| trimmed.strip_prefix("+ "))
                        {
                            card = card.child(
                                h_flex()
                                    .w_full()
                                    .pl_2()
                                    .gap_1p5()
                                    .items_start()
                                    .text_size(fs)
                                    .line_height(lh)
                                    .text_color(fg)
                                    .child("•")
                                    .child(div().flex_1().min_w_0().child(
                                        self.render_inline_for_unit(
                                            ElementId::NamedInteger(
                                                "rendered-callout-line".into(),
                                                ((index as u64) << 16) | (line_idx as u64),
                                            ),
                                            rest,
                                            false,
                                            cx,
                                        ),
                                    )),
                            );
                        } else {
                            card = card.child(
                                div()
                                    .w_full()
                                    .min_h(lh)
                                    .text_size(fs)
                                    .line_height(lh)
                                    .text_color(fg)
                                    .when(!body_line.is_empty(), |this| {
                                        this.child(self.render_inline_for_unit(
                                            ElementId::NamedInteger(
                                                "rendered-callout-line".into(),
                                                ((index as u64) << 16) | (line_idx as u64),
                                            ),
                                            body_line,
                                            false,
                                            cx,
                                        ))
                                    }),
                            );
                        }
                    }
                    if in_fence && !code_buf.is_empty() {
                        let code_text = code_buf.join("\n");
                        let copy_val = code_text.clone();
                        card = card.child(
                            h_flex()
                                .w_full()
                                .items_start()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_1p5()
                                .rounded(px(4.))
                                .bg(code_bg)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono)
                                        .text_xs()
                                        .line_height(rems(1.4))
                                        .text_color(fg)
                                        .child(code_text),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(
                                            gpui_kit::component::clipboard::Clipboard::new(
                                                ElementId::NamedInteger(
                                                    "callout-code-copy-tail".into(),
                                                    index as u64,
                                                ),
                                            )
                                            .value(copy_val)
                                            .accessibility_label(crate::i18n::tr("common.copy")),
                                        ),
                                ),
                        );
                    }
                }
                div().w_full().py_1().child(card).into_any_element()
            }
            LiveUnitKind::MathBlock => {
                let expr = math_block_body(&source);
                let fenced = format!("```math\n{expr}\n```");
                let view = match self.views.get(&fenced) {
                    Some(view) => Some(view.clone()),
                    None if !B::renders_block(&fenced) => None,
                    None => {
                        let created = B::markdown_view(
                            &self.backend,
                            fenced.clone().into(),
                            workspace,
                            window,
                            cx,
                        );
                        if let Some(view) = &created {
                            if let Ok(preview) =
                                view.clone().downcast::<crate::shared::preview::Preview>()
                            {
                                preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                            }
                            self.views.insert(fenced, view.clone());
                        }
                        created
                    }
                };
                if let Some(view) = view {
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-math-block".into(),
                            index as u64,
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
                            index as u64,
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
            LiveUnitKind::Table => {
                if let Some(table) = parse_gfm_table(&source) {
                    return self.render_table_unit(
                        index,
                        unit,
                        &table,
                        block_selected,
                        visual_bg,
                        cx,
                    );
                }
                let part = block_part(&unit.kind, &source, false);
                let content_parts = content_chain("rendered");
                let tv = crate::shared::links::guard(TextView::new(&self.block_text(
                    index,
                    &source,
                    &unit.range,
                    cx,
                )));
                div()
                    .w_full()
                    .py_1()
                    .themed(&within(&content_parts, part), cx)
                    .child(theme_parts::text_view(tv, &content_parts, cx))
                    .into_any_element()
            }
            LiveUnitKind::FrontMatter => {
                if let Some(card) = self.render_properties_unit(index, cx) {
                    return div()
                        .id(ElementId::NamedInteger(
                            "rendered-block".into(),
                            index as u64,
                        ))
                        .test_support()
                        .w_full()
                        .pl_2()
                        .border_l_2()
                        .border_color(transparent_black())
                        .when(block_selected, |this| this.bg(visual_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(card)
                        .into_any_element();
                }
                let (fs, lh, _) = unit_typography(ActiveBlockStyle::FrontMatter);
                let mono = cx.theme().mono_font_family.clone();
                let banner = self.invalid_frontmatter_banner(cx);
                v_flex()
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
                            .child(StyledText::new(source)),
                    )
                    .into_any_element()
            }
            LiveUnitKind::FrontMatterLine { .. } | LiveUnitKind::TableLine => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                let mono = cx.theme().mono_font_family.clone();
                let decs = source_line_decorations(&source, &unit.kind, cx);
                let hl = decorations_to_highlights(source.len(), &decs);
                div()
                    .relative()
                    .w_full()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(fw)
                    .font_family(mono)
                    .child(self.styled_raw_text(unit.range.start, source, hl, cx))
                    .into_any_element()
            }
            LiveUnitKind::Code { .. } => {
                let view = match self.views.get(&source) {
                    Some(view) => Some(view.clone()),
                    None if !B::renders_block(&source) => None,
                    None => {
                        let created = B::markdown_view(
                            &self.backend,
                            source.clone().into(),
                            workspace,
                            window,
                            cx,
                        );
                        if let Some(view) = &created {
                            let document = self.editor.read(cx).resource();
                            B::set_markdown_document(view, document, cx);
                            B::set_markdown_attachments(view, self.attachments.clone(), cx);
                            if let Ok(preview) =
                                view.clone().downcast::<crate::shared::preview::Preview>()
                            {
                                preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                            }
                            self.views.insert(source.clone(), view.clone());
                        }
                        created
                    }
                };
                let part = block_part(&unit.kind, &source, view.is_some());
                let content_parts = content_chain("rendered");
                let inner = match view {
                    Some(view) => view.into_any_element(),
                    None => {
                        let tv = crate::shared::links::guard(TextView::new(&self.block_text(
                            index,
                            &source,
                            &unit.range,
                            cx,
                        )))
                        .code_block_actions(move |block, _, _| {
                            let code = block.code();
                            let key = ((index as u64) << 16)
                                | block.span.as_ref().map_or(0, |s| s.start as u64);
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
        };

        let foldable = fold_end_index(&self.units, index).is_some();
        let is_folded = foldable && self.folded_starts.contains(&unit.range.start);
        let fold_start = unit.range.start;
        let muted = cx.theme().muted_foreground;

        h_flex()
            .id(ElementId::NamedInteger(
                "rendered-block".into(),
                index as u64,
            ))
            .group("rendered-unit")
            .test_support()
            .relative()
            .w_full()
            .items_start()
            .gap_2()
            .pl_2()
            .py(px(1.))
            .border_l_2()
            .border_color(transparent_black())
            .when(use_block_bg && block_selected, |this| this.bg(visual_bg))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.edit_unit_at_point(index, event.position(), window, cx);
            }))
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<crate::shared::dragging::DraggedItem>, _, _| {
                    if event.bounds.contains(&event.event.position) {
                        this.drag_block = Some(drag_block_index);
                    }
                },
            ))
            .when(foldable, |this| {
                this.child(
                    div()
                        .id(ElementId::NamedInteger(
                            "rendered-fold-toggle".into(),
                            index as u64,
                        ))
                        .test_support()
                        .absolute()
                        .left(px(-16.))
                        .top(px(2.))
                        .w(px(16.))
                        .h(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(if is_folded {
                            muted
                        } else {
                            transparent_black()
                        })
                        .when(!is_folded, |s| {
                            s.group_hover("rendered-unit", |s| s.text_color(muted))
                        })
                        .hover(|s| s.text_color(cx.theme().foreground))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_fold(fold_start, cx);
                        }))
                        .child(
                            gpui_kit::component::Icon::new(if is_folded {
                                gpui_kit::assets::IconName::ChevronRight
                            } else {
                                gpui_kit::assets::IconName::ChevronDown
                            })
                            .size(px(13.)),
                        ),
                )
            })
            .child(div().flex_1().min_w_0().child(content))
            .into_any_element()
    }

    /// Renders a single raw Markdown line in styled Source Mode:
    /// every syntax character stays visible and dimmed while preserving scaled
    /// H1–H6 heading typography, monospace frontmatter & code blocks, inline
    /// bold/italic/code/link/tag styling, and zero layout jump on click.
    #[allow(clippy::too_many_arguments)]
    fn render_source_unit(
        &self,
        index: usize,
        unit: &LiveUnit,
        source: &str,
        start_char: usize,
        here: &[Caret],
        code_highlights: &CodeBlockHighlights,
        blank_selected: bool,
        visual_bg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let drag_block_index = index;
        let mono = cx.theme().mono_font_family.clone();
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;

        match &unit.kind {
            LiveUnitKind::CodeFenceOpen {
                block_start,
                has_body,
                has_close,
                ..
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                let code_body = self.code_block_body(*block_start);
                let copy_btn = div()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        gpui_kit::component::clipboard::Clipboard::new(ElementId::NamedInteger(
                            "code-block-copy".into(),
                            *block_start as u64,
                        ))
                        .value(code_body)
                        .accessibility_label(crate::i18n::tr("common.copy")),
                    );
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .mt(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this,
                              event: &DragMoveEvent<crate::shared::dragging::DraggedItem>,
                              _,
                              _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(
                        h_flex()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_3()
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
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.styled_raw_text(
                                        unit.range.start,
                                        source.to_owned(),
                                        Vec::new(),
                                        cx,
                                    ))
                                    .children(self.render_remote_carets_overlay(
                                        source,
                                        source.to_owned(),
                                        start_char,
                                        0,
                                        here,
                                        cx,
                                    )),
                            )
                            .child(copy_btn),
                    )
                    .into_any_element();
            }
            LiveUnitKind::CodeLine {
                block_start,
                is_last_unclosed,
            } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                let line_highlights = code_highlights
                    .get(block_start)
                    .map(|(body_start, spans)| {
                        slice_code_highlights(spans, *body_start, &unit.range)
                    })
                    .unwrap_or_default();
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this,
                              event: &DragMoveEvent<crate::shared::dragging::DraggedItem>,
                              _,
                              _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(
                        div()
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
                            .when(*is_last_unclosed, |this| {
                                this.pb(px(10.))
                                    .mb(px(4.))
                                    .rounded_b(cx.theme().radius)
                                    .border_b_1()
                            })
                            .when(!source.is_empty(), |this| {
                                this.child(self.styled_raw_text(
                                    unit.range.start,
                                    source.to_owned(),
                                    line_highlights,
                                    cx,
                                ))
                            })
                            .when(source.is_empty() && blank_selected, |this| {
                                this.child(div().w(px(8.)).h(lh).rounded(px(2.)).bg(visual_bg))
                            })
                            .children(self.render_remote_carets_overlay(
                                source,
                                source.to_owned(),
                                start_char,
                                0,
                                here,
                                cx,
                            )),
                    )
                    .into_any_element();
            }
            LiveUnitKind::CodeFenceClose { .. } => {
                let (fs, lh, fw) = unit_typography(ActiveBlockStyle::Code);
                return h_flex()
                    .id(ElementId::NamedInteger(
                        "rendered-block".into(),
                        index as u64,
                    ))
                    .test_support()
                    .w_full()
                    .items_start()
                    .mb(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black())
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.edit_unit_at_point(index, event.position(), window, cx);
                    }))
                    .on_drag_move(cx.listener(
                        move |this,
                              event: &DragMoveEvent<crate::shared::dragging::DraggedItem>,
                              _,
                              _| {
                            if event.bounds.contains(&event.event.position) {
                                this.drag_block = Some(drag_block_index);
                            }
                        },
                    ))
                    .child(
                        div()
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
                                unit.range.start,
                                source.to_owned(),
                                Vec::new(),
                                cx,
                            ))
                            .children(self.render_remote_carets_overlay(
                                source,
                                source.to_owned(),
                                start_char,
                                0,
                                here,
                                cx,
                            )),
                    )
                    .into_any_element();
            }
            _ => {}
        }

        let (style, use_mono, left_border_color, base_color) = match &unit.kind {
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
        };

        let (fs, lh, fw) = unit_typography(style);
        let decs = source_line_decorations(source, &unit.kind, cx);
        let highlights = decorations_to_highlights(source.len(), &decs);
        let is_quote = matches!(unit.kind, LiveUnitKind::Quote { .. });
        let is_fm = matches!(unit.kind, LiveUnitKind::FrontMatterLine { .. });

        let mut row_content = div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .text_color(base_color)
            .when(use_mono, |this| this.font_family(mono));

        if !source.is_empty() {
            let tag_links: Vec<(std::ops::Range<usize>, String)> = if is_fm {
                Vec::new()
            } else {
                refmd_markdown::references::inline_tag_spans(source)
                    .into_iter()
                    .map(|(range, tag)| (range, format!("#tag:{tag}")))
                    .collect()
            };
            row_content = row_content.child(self.render_inline_styled_segment_mapped(
                ElementId::NamedInteger("source-inline".into(), index as u64),
                source.to_owned(),
                highlights,
                tag_links,
                Some((unit.range.start, source)),
                cx,
            ));
        } else if blank_selected {
            row_content = row_content.child(div().w(px(8.)).h(lh).rounded(px(2.)).bg(visual_bg));
        }
        row_content = row_content.children(self.render_remote_carets_overlay(
            source,
            source.to_owned(),
            start_char,
            0,
            here,
            cx,
        ));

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
                        this.drag_block = Some(drag_block_index);
                    }
                },
            ))
            .child(div().flex_1().min_w_0().child(row_content))
            .into_any_element()
    }
}
