//! Inline Markdown rendering, block text caching, and remote caret overlays.

use std::ops::Range;

use gpui_kit::component::text::{RangeHighlight, TextViewState};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::*;

use super::helpers::*;
use super::{BlockText, RenderedEditor, TextHitSegment};
use crate::shared::presence::{self, Caret};
use crate::shared::rendered_markdown::{
    map_display_byte_to_source_byte, map_source_byte_to_display_byte,
    map_source_char_to_display_byte, render_inline_styled,
};
use crate::shared::workbench::Hooks;

impl<B: Hooks> RenderedEditor<B> {
    /// The Markdown view's text of a rendered block, made anew when its
    /// source changes or fonts are added, with the comments on it marked.
    pub(super) fn block_text(
        &mut self,
        index: usize,
        source: &str,
        range: &Range<usize>,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        let generation = crate::shared::late_fonts::generation(cx);
        let fresh = self
            .block_texts
            .get(&index)
            .is_some_and(|block| block.generation == generation);
        if !fresh {
            let state = cx.new(|cx| TextViewState::markdown(source, cx).selectable(true));
            self.block_texts.insert(
                index,
                BlockText {
                    generation,
                    source: source.to_owned(),
                    state,
                    marked: None,
                },
            );
        }
        let start = presence::char_offset(&self.text, range.start);
        let length = source.chars().count();
        let marks: Vec<(Range<usize>, bool)> = self
            .marks
            .iter()
            .filter_map(|mark| {
                let from = mark.range.start.saturating_sub(start).min(length);
                let to = mark.range.end.saturating_sub(start).min(length);
                (mark.range.end > start && from < to).then_some((from..to, mark.active))
            })
            .collect();
        let warning = cx.theme().warning;
        let block = self.block_texts.get_mut(&index).expect("made above");
        if block.source != source {
            block.source = source.to_owned();
            block
                .state
                .update(cx, |state, cx| state.set_text(source, cx));
        }
        let state = block.state.clone();
        let rendered = state.read(cx).rendered_text();
        let landed = rendered.source() == source;
        if landed && block.marked.as_ref() != Some(&marks) {
            block.marked = Some(marks.clone());
            let highlights: Vec<RangeHighlight> = marks
                .iter()
                .filter_map(|(range, active)| {
                    let bytes = crate::shared::comments::byte_range(source, range);
                    Some(RangeHighlight::new(
                        rendered.range_for_source(bytes)?,
                        warning.opacity(if *active { 0.4 } else { 0.18 }),
                    ))
                })
                .collect();
            state.update(cx, |state, cx| {
                if highlights.is_empty() {
                    state.clear_range_highlights(cx);
                } else {
                    let _ = state.set_range_highlights(highlights, cx);
                }
            });
        } else if !landed {
            // Marked once the text's parse lands, which draws the editor
            // again, as it read the text here.
            block.marked = None;
        }
        state
    }

    /// Renders one inline Markdown string using GPUI `StyledText` (or
    /// `InteractiveText` when links are present so clicking a link navigates
    /// directly without entering edit mode).
    pub(super) fn render_inline_for_unit(
        &self,
        id: ElementId,
        source: &str,
        strike_all: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_inline_for_unit_at(id, source, None, strike_all, cx)
    }

    /// Like [`Self::render_inline_for_unit`], also applying any plugin
    /// `inline.render` replacements whose document byte ranges fall within
    /// `source_offset..source_offset + source.len()` (docs/plugins.md 6.4).
    pub(super) fn render_inline_for_unit_at(
        &self,
        id: ElementId,
        source: &str,
        source_offset: Option<usize>,
        strike_all: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(base) = source_offset
            && !self.inline_renders.is_empty()
            && self.text == self.inline_text
        {
            let end = base + source.len();
            let matching: Vec<(
                Range<usize>,
                &crate::shared::plugins::editor_ext::InlineRender,
            )> = self
                .inline_renders
                .iter()
                .filter(|(range, _)| {
                    range.start >= base
                        && range.end <= end
                        && range.start < range.end
                        && source.is_char_boundary(range.start - base)
                        && source.is_char_boundary(range.end - base)
                })
                .map(|(range, render)| (range.start - base..range.end - base, render))
                .collect();
            if !matching.is_empty() {
                let mut children: Vec<AnyElement> = Vec::new();
                let mut cursor = 0usize;
                for (part_idx, (range, render)) in matching.into_iter().enumerate() {
                    if range.start < cursor {
                        continue;
                    }
                    if range.start > cursor {
                        let seg = &source[cursor..range.start];
                        children.push(self.render_inline_plain(
                            ElementId::NamedInteger(
                                format!("{id}-seg-{part_idx}").into(),
                                (base + cursor) as u64,
                            ),
                            seg,
                            Some(base + cursor),
                            strike_all,
                            cx,
                        ));
                    }
                    match render {
                        crate::shared::plugins::editor_ext::InlineRender::Class {
                            plugin,
                            part,
                            class,
                            click,
                            matched,
                        } => {
                            let theme = cx.theme();
                            let (mut bg, mut fg) = match class.as_str() {
                                "danger" | "error" => (theme.danger.opacity(0.15), theme.danger),
                                "warning" => (theme.warning.opacity(0.15), theme.warning),
                                "success" => (theme.success.opacity(0.15), theme.success),
                                "muted" => (theme.muted, theme.muted_foreground),
                                _ => (theme.primary.opacity(0.14), theme.primary),
                            };
                            if let Some((host, _)) = &self.inline_host {
                                let (css_bg, css_fg) =
                                    crate::shared::plugins::view::resolve_inline_class_colors(
                                        host, plugin, class, cx,
                                    );
                                if let Some(background) = css_bg {
                                    bg = background;
                                }
                                if let Some(color) = css_fg {
                                    fg = color;
                                }
                            }
                            let mut chip = div()
                                .id(ElementId::NamedInteger(
                                    format!("plugin-inline-{plugin}-{part}").into(),
                                    (base + range.start) as u64,
                                ))
                                .test_support()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(bg)
                                .text_color(fg)
                                .child(matched.clone());
                            if *click {
                                let host = self.inline_host.clone();
                                let workbench = self.inline_workbench.clone();
                                let plugin = plugin.clone();
                                let part = part.clone();
                                let matched = matched.clone();
                                chip = chip
                                    .cursor_pointer()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some((host, doc)) = &host {
                                            let params = serde_json::json!({
                                                "view": part,
                                                "document": doc,
                                                "event": {
                                                    "type": "click",
                                                    "target": part,
                                                    "value": matched,
                                                },
                                            });
                                            let reply = host.request(
                                                &plugin,
                                                "view.event",
                                                params,
                                                vec![doc.clone()],
                                                cx,
                                            );
                                            let workbench = workbench.clone();
                                            window
                                                .spawn(cx, async move |cx| {
                                                    let _ = reply.await;
                                                    if let Some(wb) = workbench {
                                                        let _ =
                                                            wb.update_in(cx, |wb, window, cx| {
                                                                wb.after_plugin_request(window, cx);
                                                            });
                                                    }
                                                })
                                                .detach();
                                        }
                                    });
                            }
                            children.push(chip.into_any_element());
                        }
                        crate::shared::plugins::editor_ext::InlineRender::View {
                            plugin,
                            part,
                            template,
                            data,
                        } => {
                            if let Some((host, doc)) = &self.inline_host {
                                let answer = serde_json::json!({
                                    "template": template,
                                    "data": data,
                                });
                                let cache_key =
                                    format!("{plugin}\0{part}\0{}\0{answer}", base + range.start);
                                let view = {
                                    let mut map = self.inline_views.borrow_mut();
                                    if let Some(existing) = map.get(&cache_key) {
                                        existing.clone()
                                    } else {
                                        let elem_id = format!(
                                            "plugin-inline-view-{part}-{}",
                                            base + range.start
                                        );
                                        let created = cx.new(|cx| {
                                            crate::shared::plugins::view::PluginView::inline(
                                                host.clone(),
                                                plugin.clone(),
                                                part.clone(),
                                                doc.clone(),
                                                answer.clone(),
                                                elem_id,
                                                cx,
                                            )
                                        });
                                        if let Some(wb) = self.inline_workbench.clone() {
                                            let watched = created.clone();
                                            cx.defer(move |cx| {
                                                let _ = wb.update(cx, |wb, cx| {
                                                    wb.watch_view(&watched, cx);
                                                });
                                            });
                                        }
                                        map.insert(cache_key, created.clone());
                                        created
                                    }
                                };
                                children.push(
                                    div()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(view)
                                        .into_any_element(),
                                );
                            }
                        }
                    }
                    cursor = range.end;
                }
                if cursor < source.len() {
                    children.push(self.render_inline_plain(
                        ElementId::NamedInteger(
                            format!("{id}-tail").into(),
                            (base + cursor) as u64,
                        ),
                        &source[cursor..],
                        Some(base + cursor),
                        strike_all,
                        cx,
                    ));
                }
                return h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .children(children)
                    .into_any_element();
            }
        }
        self.render_inline_plain(id, source, source_offset, strike_all, cx)
    }

    pub(super) fn render_inline_plain(
        &self,
        id: ElementId,
        source: &str,
        source_offset: Option<usize>,
        strike_all: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rendered = render_inline_styled(source, cx);
        if strike_all && !rendered.text.is_empty() {
            rendered.highlights.insert(
                0,
                (
                    0..rendered.text.len(),
                    HighlightStyle {
                        color: Some(cx.theme().muted_foreground),
                        strikethrough: Some(StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(cx.theme().muted_foreground),
                        }),
                        ..Default::default()
                    },
                ),
            );
        }

        enum InlineChip {
            Tag(String),
            Math(String),
        }

        let math_renderer = if !rendered.math_spans.is_empty() {
            B::block_renderer(&self.backend, cx).filter(|r| r.renders("math"))
        } else {
            None
        };

        let mut chips: Vec<(Range<usize>, InlineChip)> = rendered
            .links
            .iter()
            .filter_map(|(range, url)| {
                url.strip_prefix("#tag:")
                    .map(|tag| (range.clone(), InlineChip::Tag(tag.to_owned())))
            })
            .collect();
        if math_renderer.is_some() {
            for (range, expr) in &rendered.math_spans {
                chips.push((range.clone(), InlineChip::Math(expr.clone())));
            }
        }
        chips.sort_by_key(|(r, _)| r.start);

        if chips.is_empty() {
            return self.render_inline_styled_segment_mapped(
                id,
                rendered.text,
                rendered.highlights,
                rendered.links,
                source_offset.map(|start| (start, source)),
                cx,
            );
        }

        let non_tag_links: Vec<(Range<usize>, String)> = rendered
            .links
            .into_iter()
            .filter(|(_, url)| !url.starts_with("#tag:"))
            .collect();

        let math_theme = math_renderer
            .as_ref()
            .map(|_| crate::shared::plugins::view_theme(cx).to_string());

        let theme = cx.theme();
        let primary = theme.primary;
        let link_color = theme.link;
        let muted = theme.muted_foreground;
        let muted_bg = theme.muted;

        let mut children: Vec<AnyElement> = Vec::new();
        let mut cursor = 0usize;

        for (chip_idx, (range, chip)) in chips.into_iter().enumerate() {
            if range.start < cursor {
                continue;
            }
            if range.start > cursor {
                let seg_text = &rendered.text[cursor..range.start];
                if seg_text.trim().is_empty() && !children.is_empty() {
                    children.push(div().w(px(4.)).into_any_element());
                } else {
                    let (seg_hl, seg_links) = slice_styled_ranges(
                        cursor..range.start,
                        &rendered.highlights,
                        &non_tag_links,
                    );
                    let seg_map = source_offset.map(|base| {
                        let raw_s = map_display_byte_to_source_byte(source, &rendered.text, cursor);
                        let raw_e =
                            map_display_byte_to_source_byte(source, &rendered.text, range.start)
                                .max(raw_s);
                        (base + raw_s, &source[raw_s..raw_e])
                    });
                    children.push(self.render_inline_styled_segment_mapped(
                        ElementId::NamedInteger(
                            format!("{id}-prechip-{chip_idx}").into(),
                            cursor as u64,
                        ),
                        seg_text.to_owned(),
                        seg_hl,
                        seg_links,
                        seg_map,
                        cx,
                    ));
                }
            }

            match chip {
                InlineChip::Tag(tag) => {
                    let raw_label = rendered.text[range.clone()].to_owned();
                    let tag_for_click = tag.clone();
                    let pill_bg = if strike_all {
                        muted_bg
                    } else {
                        primary.opacity(0.14)
                    };
                    let pill_hover_bg = if strike_all {
                        muted_bg
                    } else {
                        primary.opacity(0.24)
                    };
                    let pill_fg = if strike_all { muted } else { link_color };
                    let mut pill = div()
                        .id(ElementId::NamedInteger(
                            format!("{id}-tag-{chip_idx}").into(),
                            range.start as u64,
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
                        .cursor_pointer()
                        .hover(move |s| s.bg(pill_hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            crate::shared::links::activate_tag(&tag_for_click, window, cx);
                        });
                    if strike_all {
                        pill = pill.line_through();
                    }
                    children.push(pill.child(raw_label).into_any_element());
                }
                InlineChip::Math(expr) => {
                    let rendered_math = math_renderer
                        .as_ref()
                        .zip(math_theme.as_deref())
                        .map(|(renderer, theme_json)| renderer.get("math", &expr, theme_json));
                    match rendered_math {
                        Some(crate::shared::preview::Rendered::Image(image, w, h))
                            if w > 0.0 && h > 0.0 =>
                        {
                            // Scale RaTeX's 20px base font SVG down to inline text proportion.
                            let scale = 0.78_f32;
                            let mut draw_w = (w * scale).max(8.0);
                            let mut draw_h = (h * scale).max(14.0);
                            if draw_h > 42.0 {
                                let ratio = 42.0 / draw_h;
                                draw_w *= ratio;
                                draw_h = 42.0;
                            }
                            children.push(
                                div()
                                    .id(ElementId::NamedInteger(
                                        format!("{id}-math-{chip_idx}").into(),
                                        range.start as u64,
                                    ))
                                    .test_support()
                                    .flex()
                                    .items_center()
                                    .px(px(2.))
                                    .child(img(image).w(px(draw_w)).h(px(draw_h)))
                                    .into_any_element(),
                            );
                        }
                        other => {
                            if matches!(other, Some(crate::shared::preview::Rendered::Pending)) {
                                self.inline_math_pending.set(true);
                            }
                            let (seg_hl, seg_links) = slice_styled_ranges(
                                range.clone(),
                                &rendered.highlights,
                                &non_tag_links,
                            );
                            let seg_map = source_offset.map(|base| {
                                let raw_s = map_display_byte_to_source_byte(
                                    source,
                                    &rendered.text,
                                    range.start,
                                );
                                let raw_e = map_display_byte_to_source_byte(
                                    source,
                                    &rendered.text,
                                    range.end,
                                )
                                .max(raw_s);
                                (base + raw_s, &source[raw_s..raw_e])
                            });
                            children.push(self.render_inline_styled_segment_mapped(
                                ElementId::NamedInteger(
                                    format!("{id}-mathfallback-{chip_idx}").into(),
                                    range.start as u64,
                                ),
                                rendered.text[range.clone()].to_owned(),
                                seg_hl,
                                seg_links,
                                seg_map,
                                cx,
                            ));
                        }
                    }
                }
            }
            cursor = range.end;
        }

        if cursor < rendered.text.len() {
            let tail_text = &rendered.text[cursor..];
            if !tail_text.trim().is_empty() {
                let (tail_hl, tail_links) = slice_styled_ranges(
                    cursor..rendered.text.len(),
                    &rendered.highlights,
                    &non_tag_links,
                );
                let tail_map = source_offset.map(|base| {
                    let raw_s = map_display_byte_to_source_byte(source, &rendered.text, cursor);
                    (base + raw_s, &source[raw_s..])
                });
                children.push(self.render_inline_styled_segment_mapped(
                    ElementId::NamedInteger(format!("{id}-posttag").into(), cursor as u64),
                    tail_text.to_owned(),
                    tail_hl,
                    tail_links,
                    tail_map,
                    cx,
                ));
            }
        }

        h_flex()
            .flex_wrap()
            .items_center()
            .gap_y(px(2.))
            .children(children)
            .into_any_element()
    }

    /// Builds a `StyledText` for a raw source slice (e.g. code lines, fences,
    /// frontmatter, or table lines), overlaying character-accurate selection
    /// highlights and registering its `TextLayout` for mouse hit-testing.
    pub(super) fn styled_raw_text(
        &self,
        source_start: usize,
        text: String,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        cx: &App,
    ) -> StyledText {
        let overlays = self.selection_display_overlays(source_start, &text, &text, cx);
        let highlights = overlay_background_highlights(text.len(), highlights, &overlays);
        let styled = StyledText::new(text.clone()).with_highlights(highlights);
        self.current_unit_segments
            .borrow_mut()
            .push(TextHitSegment {
                layout: styled.layout().clone(),
                source_start,
                raw: text.clone(),
                display: text,
            });
        styled
    }

    /// Computes display-byte selection highlight overlays for a text segment
    /// whose raw source slice begins at `source_start` in `self.text`.
    pub(super) fn selection_display_overlays(
        &self,
        source_start: usize,
        raw: &str,
        display: &str,
        cx: &App,
    ) -> Vec<(Range<usize>, Hsla)> {
        if raw.is_empty() || display.is_empty() {
            return Vec::new();
        }
        let seg_end = source_start + raw.len();
        let bg = cx.theme().primary.opacity(0.24);
        let doc_ranges = self.active_selection_byte_ranges(cx);
        let mut out = Vec::new();
        for range in doc_ranges {
            let s = range.start.max(source_start);
            let e = range.end.min(seg_end);
            if s < e {
                let ds = map_source_byte_to_display_byte(raw, display, s - source_start);
                let de = map_source_byte_to_display_byte(raw, display, e - source_start);
                if ds < de {
                    out.push((ds..de, bg));
                }
            }
        }
        out
    }

    pub(super) fn render_inline_styled_segment_mapped(
        &self,
        id: ElementId,
        text: String,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
        links: Vec<(Range<usize>, String)>,
        source_map: Option<(usize, &str)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let highlights = if let Some((query, case_sensitive)) = self.find_query_for_highlight() {
            let warning = cx.theme().warning;
            super::find::overlay_find_highlights(
                &text,
                highlights,
                query,
                case_sensitive,
                None,
                warning.opacity(0.32),
                warning.opacity(0.65),
            )
        } else {
            highlights
        };
        let highlights = if let Some((source_start, raw)) = source_map {
            let overlays = self.selection_display_overlays(source_start, raw, &text, cx);
            overlay_background_highlights(text.len(), highlights, &overlays)
        } else {
            highlights
        };
        let styled = StyledText::new(text.clone()).with_highlights(highlights);
        if let Some((source_start, raw)) = source_map {
            self.current_unit_segments
                .borrow_mut()
                .push(TextHitSegment {
                    layout: styled.layout().clone(),
                    source_start,
                    raw: raw.to_owned(),
                    display: text,
                });
        }
        if links.is_empty() {
            styled.into_any_element()
        } else {
            let ranges: Vec<Range<usize>> = links.iter().map(|(r, _)| r.clone()).collect();
            let hover_links: Vec<(Range<usize>, SharedString)> = links
                .iter()
                .map(|(r, u)| (r.clone(), SharedString::from(u.clone())))
                .collect();
            let tooltip_links = hover_links.clone();
            let hovered_for_hover = self.hovered_link_url.clone();
            let hovered_for_move = self.hovered_link_url.clone();
            let down_links: Vec<(Range<usize>, String)> = links.clone();
            let up_links: Vec<(Range<usize>, String)> = links;
            let text_layout_down = styled.layout().clone();
            let text_layout_up = styled.layout().clone();
            let pending_down = self.pending_link_click.clone();
            let pending_up = self.pending_link_click.clone();
            let workspace = self.editor.read(cx).workspace();
            let docs_for_move = self.workspace_docs.clone();
            let docs_for_hover = self.workspace_docs.clone();
            let entity = cx.entity().downgrade();
            let entity_for_tooltip = entity.clone();
            div()
                .on_mouse_down(
                    MouseButton::Left,
                    move |event: &MouseDownEvent, _window, cx| {
                        if event.modifiers.shift {
                            *pending_down.borrow_mut() = None;
                            return;
                        }
                        let hit = text_layout_down
                            .index_for_position(event.position)
                            .ok()
                            .and_then(|offset| {
                                down_links
                                    .iter()
                                    .find(|(range, _)| range.contains(&offset))
                                    .map(|(_, url)| url.clone())
                            });
                        if let Some(url) = hit {
                            *pending_down.borrow_mut() = Some(url);
                            cx.stop_propagation();
                        } else {
                            *pending_down.borrow_mut() = None;
                        }
                    },
                )
                .on_mouse_up(
                    MouseButton::Left,
                    move |event: &MouseUpEvent, window, cx| {
                        let Some(pressed_url) = pending_up.borrow_mut().take() else {
                            return;
                        };
                        let released_url = text_layout_up
                            .index_for_position(event.position)
                            .ok()
                            .and_then(|offset| {
                                up_links
                                    .iter()
                                    .find(|(range, _)| range.contains(&offset))
                                    .map(|(_, url)| url.clone())
                            });
                        if released_url.as_deref() == Some(pressed_url.as_str()) {
                            cx.stop_propagation();
                            if let Some(tag) = pressed_url.strip_prefix("#tag:") {
                                crate::shared::links::activate_tag(tag, window, cx);
                            } else if let Some(fn_id) = pressed_url.strip_prefix("#fn:") {
                                let fn_id = fn_id.to_owned();
                                let _ = entity.update(cx, |this, cx| {
                                    this.jump_to_footnote(&fn_id, window, cx);
                                });
                            } else if let Some(block_id) = pressed_url.strip_prefix("#^") {
                                let block_id = block_id.to_owned();
                                let _ = entity.update(cx, |this, cx| {
                                    this.jump_to_block_id(&block_id, window, cx);
                                });
                            } else if let Some(heading) = pressed_url.strip_prefix('#') {
                                let heading = heading.to_owned();
                                let _ = entity.update(cx, |this, cx| {
                                    this.jump_to_heading(&heading, window, cx);
                                });
                            } else if crate::shared::links::classify(&pressed_url)
                                == crate::shared::links::LinkTarget::Refused
                                && !pressed_url.contains(':')
                            {
                                let target = pressed_url.clone();
                                let _ = entity.update(cx, |this, cx| {
                                    this.open_wikilink(&target, window, cx);
                                });
                            } else {
                                crate::shared::links::activate(&pressed_url, window, cx);
                            }
                        }
                    },
                )
                .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                    let entry = hovered_for_move.borrow().clone();
                    if let Some((url, anchor)) = entry {
                        let dx = f32::from(event.position.x - anchor.x).abs();
                        let dy = f32::from(event.position.y - anchor.y).abs();
                        if dx <= 24. && dy <= 24. {
                            if let Some(resolved) =
                                resolve_hover_document_url(&url, workspace, &docs_for_move.borrow())
                            {
                                crate::shared::links::notify_document_hover(
                                    &resolved,
                                    event.position,
                                    window,
                                    cx,
                                );
                            }
                        } else {
                            *hovered_for_move.borrow_mut() = None;
                        }
                    }
                })
                .child(
                    InteractiveText::new(id, styled)
                        .on_hover(move |offset, event, window, cx| {
                            let found = offset.and_then(|offset| {
                                hover_links
                                    .iter()
                                    .find(|(range, _)| range.contains(&offset))
                                    .map(|(_, url)| url.clone())
                            });
                            *hovered_for_hover.borrow_mut() =
                                found.clone().map(|url| (url, event.position));
                            if let Some(url) = found
                                && let Some(resolved) = resolve_hover_document_url(
                                    &url,
                                    workspace,
                                    &docs_for_hover.borrow(),
                                )
                            {
                                crate::shared::links::notify_document_hover(
                                    &resolved,
                                    event.position,
                                    window,
                                    cx,
                                );
                            }
                        })
                        .tooltip(move |offset, window, cx| {
                            tooltip_links
                                .iter()
                                .find(|(range, _)| range.contains(&offset))
                                .and_then(|(_, url)| {
                                    if let Some(fn_id) = url.strip_prefix("#fn:") {
                                        let preview =
                                            entity_for_tooltip.upgrade().and_then(|e| {
                                                e.read(cx).footnote_definition_preview(fn_id)
                                            })?;
                                        return Some(crate::shared::links::hover_tooltip(
                                            &SharedString::from(preview),
                                            window,
                                            cx,
                                        ));
                                    }
                                    match crate::shared::links::classify(url) {
                                        crate::shared::links::LinkTarget::External(_) => Some(
                                            crate::shared::links::hover_tooltip(url, window, cx),
                                        ),
                                        _ => None,
                                    }
                                })
                        })
                        // Keep clickable ranges registered so GPUI sets the
                        // pointer cursor over links; actual click activation
                        // runs on the wrapper div's mouse_down/mouse_up above.
                        .on_click(ranges, |_, _, _| {}),
                )
                .into_any_element()
        }
    }

    /// Paints normal vertical caret bars + compact name pills for remote
    /// collaborators positioned on a non-active rendered line.
    pub(super) fn render_remote_carets_overlay(
        &self,
        raw_text: &str,
        display_text: String,
        line_start_char: usize,
        content_char_offset: usize,
        here: &[Caret],
        cx: &App,
    ) -> Option<AnyElement> {
        if here.is_empty() {
            return None;
        }
        let marks: Vec<(usize, Hsla, SharedString)> = here
            .iter()
            .map(|caret| {
                let rel_char = caret
                    .head
                    .saturating_sub(line_start_char + content_char_offset);
                let byte_at = map_source_char_to_display_byte(raw_text, &display_text, rel_char);
                (
                    byte_at,
                    presence::color(caret.color, cx),
                    SharedString::from(caret.name.clone()),
                )
            })
            .collect();
        let fg = cx.theme().primary_foreground;
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let style = window.text_style();
                    let font = style.font();
                    let font_size = style.font_size.to_pixels(window.rem_size());
                    let shaped = if display_text.is_empty() {
                        None
                    } else {
                        Some(window.text_system().shape_line(
                            SharedString::from(display_text.clone()),
                            font_size,
                            &[TextRun {
                                len: display_text.len(),
                                font: font.clone(),
                                color: style.color,
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            }],
                            None,
                        ))
                    };
                    let mut badge_font = font;
                    badge_font.weight = FontWeight::MEDIUM;
                    let badge_font_size = px(10.5);
                    let badge_h = px(15.);
                    let pad_x = px(4.);
                    for (idx, (byte_at, color, name)) in marks.iter().enumerate() {
                        let x = shaped
                            .as_ref()
                            .map_or(px(0.), |line| line.x_for_index(*byte_at));
                        let caret_x = bounds.origin.x + x;
                        let bar = Bounds::new(
                            point(caret_x, bounds.origin.y),
                            size(px(2.), bounds.size.height.max(px(14.))),
                        );
                        window.paint_quad(fill(bar, *color));

                        if !name.is_empty() {
                            let label = window.text_system().shape_line(
                                name.clone(),
                                badge_font_size,
                                &[TextRun {
                                    len: name.len(),
                                    font: badge_font.clone(),
                                    color: fg,
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                }],
                                None,
                            );
                            let pill_w = label.width + pad_x * 2.;
                            let pill_y = bounds.origin.y
                                - badge_h
                                - px(1.)
                                - (badge_h + px(2.)) * (idx as f32);
                            let pill = Bounds::new(point(caret_x, pill_y), size(pill_w, badge_h));
                            window.paint_quad(fill(pill, *color).corner_radii(px(3.)));
                            let _ = label.paint(
                                point(caret_x + pad_x, pill_y + px(1.)),
                                badge_h,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }
}

type HighlightRuns = Vec<(Range<usize>, HighlightStyle)>;
type LinkRuns = Vec<(Range<usize>, String)>;

/// Slices `highlights` and `links` to a sub-range `window`, shifting every
/// overlapping byte range so it is relative to `window.start`.
fn slice_styled_ranges(
    window: Range<usize>,
    highlights: &[(Range<usize>, HighlightStyle)],
    links: &[(Range<usize>, String)],
) -> (HighlightRuns, LinkRuns) {
    let hl = highlights
        .iter()
        .filter_map(|(r, style)| {
            let start = r.start.max(window.start);
            let end = r.end.min(window.end);
            (start < end).then_some(((start - window.start)..(end - window.start), *style))
        })
        .collect();
    let ln = links
        .iter()
        .filter_map(|(r, url)| {
            let start = r.start.max(window.start);
            let end = r.end.min(window.end);
            (start < end).then(|| ((start - window.start)..(end - window.start), url.clone()))
        })
        .collect();
    (hl, ln)
}
