//! Per-unit rendered block layout for [`RenderedEditor`].

mod blocks;
mod callout;
mod code;
mod source;
mod text;

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::RenderedEditor;
use super::helpers::*;
use crate::shared::model::ItemId;
use crate::shared::presence::Caret;
use crate::shared::rendered_markdown::{LiveUnit, LiveUnitKind};
use crate::shared::workbench::Hooks;

/// Shared per-unit rendering context threaded into unit-kind helpers.
struct UnitRenderCtx<'a> {
    pub index: usize,
    pub unit: &'a LiveUnit,
    pub source: &'a str,
    pub start: usize,
    pub here: &'a [Caret],
    pub workspace: ItemId,
    pub editable: bool,
    pub blank_selected: bool,
    pub block_selected: bool,
    pub visual_bg: Hsla,
    pub active_code_block: Option<usize>,
}

/// Outcome of rendering a unit's body: either a complete row element ready to
/// return directly, or inner content to wrap with the standard block chrome and
/// fold toggle.
enum UnitLayout {
    Complete(AnyElement),
    Content(AnyElement),
}

impl<B: Hooks> RenderedEditor<B> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_unit(
        &mut self,
        index: usize,
        unit: &LiveUnit,
        char_range: (usize, usize),
        active_code_block: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = self.editor.read(cx).workspace();
        let editable = !self.read_only && self.editor.read(cx).editable();
        let source = self.text[unit.range.clone()].to_owned();
        let (start, end) = char_range;
        let here: Vec<Caret> = if self.carets.is_empty() {
            Vec::new()
        } else {
            self.carets
                .iter()
                .filter(|caret| (start..=end).contains(&caret.head))
                .cloned()
                .collect()
        };
        let visual_bg = cx.theme().primary.opacity(0.24);
        let blank_selected = unit.range.is_empty() && self.unit_is_selected(unit, cx);
        let block_selected = !unit.range.is_empty() && self.unit_is_selected(unit, cx);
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

        let ctx = UnitRenderCtx {
            index,
            unit,
            source: &source,
            start,
            here: &here,
            workspace,
            editable,
            blank_selected,
            block_selected,
            visual_bg,
            active_code_block,
        };

        if self.display_mode.is_source() {
            return self.render_source_unit(&ctx, cx);
        }

        let layout = match &unit.kind {
            LiveUnitKind::Blank => UnitLayout::Content(self.render_blank_unit(&ctx, cx)),
            LiveUnitKind::Rule => UnitLayout::Content(self.render_rule_unit(&ctx, cx)),
            LiveUnitKind::Heading(level) => {
                UnitLayout::Content(self.render_heading_unit(*level, &ctx, cx))
            }
            LiveUnitKind::Paragraph => self.render_paragraph_unit(&ctx, window, cx),
            LiveUnitKind::Quote {
                depth,
                content_start,
            } => UnitLayout::Content(self.render_quote_unit(*depth, *content_start, &ctx, cx)),
            LiveUnitKind::ListItem {
                indent,
                ordered,
                task,
                content_start,
            } => UnitLayout::Content(self.render_list_item_unit(
                *indent,
                ordered.as_ref(),
                task.as_ref(),
                *content_start,
                &ctx,
                cx,
            )),
            LiveUnitKind::CodeFenceOpen {
                block_start,
                language,
                has_body,
                has_close,
            } => UnitLayout::Complete(self.render_code_fence_open(
                *block_start,
                language,
                *has_body,
                *has_close,
                &ctx,
                cx,
            )),
            LiveUnitKind::CodeLine {
                block_start,
                is_last_unclosed,
            } => UnitLayout::Complete(self.render_code_line(
                *block_start,
                *is_last_unclosed,
                &ctx,
                cx,
            )),
            LiveUnitKind::CodeFenceClose { block_start } => {
                UnitLayout::Complete(self.render_code_fence_close(*block_start, &ctx, cx))
            }
            LiveUnitKind::Embed(embed) => {
                UnitLayout::Content(self.render_embed_unit(embed, &ctx, cx))
            }
            LiveUnitKind::Image(image) => {
                UnitLayout::Content(self.render_image_unit(image, &ctx, cx))
            }
            LiveUnitKind::FootnoteDef { id, content_start } => {
                UnitLayout::Content(self.render_footnote_def_unit(id, *content_start, &ctx, cx))
            }
            LiveUnitKind::Callout {
                kind,
                title,
                foldable,
            } => UnitLayout::Content(self.render_callout_unit(kind, title, *foldable, &ctx, cx)),
            LiveUnitKind::MathBlock => {
                UnitLayout::Content(self.render_math_block_unit(&ctx, window, cx))
            }
            LiveUnitKind::Table => self.render_table_or_fallback(&ctx, cx),
            LiveUnitKind::FrontMatter => self.render_frontmatter_unit(&ctx, cx),
            LiveUnitKind::FrontMatterLine { .. } | LiveUnitKind::TableLine => {
                UnitLayout::Content(self.render_source_monospace_line(&ctx, cx))
            }
            LiveUnitKind::Code { .. } => {
                UnitLayout::Content(self.render_code_block_unit(&ctx, window, cx))
            }
        };

        match layout {
            UnitLayout::Complete(element) => element,
            UnitLayout::Content(content) => {
                self.wrap_rendered_unit_row(content, &ctx, use_block_bg, cx)
            }
        }
    }

    /// Wraps standard rendered unit content with click/drag handlers, optional
    /// block selection highlight, and the collapsible fold toggle.
    fn wrap_rendered_unit_row(
        &self,
        content: AnyElement,
        ctx: &UnitRenderCtx<'_>,
        use_block_bg: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let index = ctx.index;
        let drag_block_index = index;
        let foldable = fold_end_index(&self.units, index).is_some();
        let is_folded = foldable && self.folded_starts.contains(&ctx.unit.range.start);
        let fold_start = ctx.unit.range.start;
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
            .when(use_block_bg && ctx.block_selected, |this| {
                this.bg(ctx.visual_bg)
            })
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // Match `gpui-base`'s `Textarea` `RIGHT_MARGIN` (`10px`) so
                    // soft-wrapped paragraphs, headings, quotes, and list items
                    // wrap at the exact same width when inactive and active.
                    .when(!use_block_bg, |this| this.pr(px(10.)))
                    .child(content),
            )
            .into_any_element()
    }

    /// Shared outer row wrapper for fenced code block lines (`CodeFenceOpen`,
    /// `CodeLine`, `CodeFenceClose`) in both Live Preview and Source Mode.
    fn wrap_code_row(
        &self,
        index: usize,
        mt: Option<Pixels>,
        mb: Option<Pixels>,
        card: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .id(ElementId::NamedInteger(
                "rendered-block".into(),
                index as u64,
            ))
            .test_support()
            .w_full()
            .items_start()
            .when_some(mt, |this, v| this.mt(v))
            .when_some(mb, |this, v| this.mb(v))
            .pl_2()
            .border_l_2()
            .border_color(transparent_black())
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
            .child(card)
            .into_any_element()
    }

    /// Looks up or lazily creates a backend-rendered markdown block view
    /// (attachments, diagrams, math, etc.) and caches it in `self.views`.
    fn get_or_create_markdown_view(
        &mut self,
        source: &str,
        workspace: ItemId,
        attach_document: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyView> {
        if let Some(view) = self.views.get(source) {
            return Some(view.clone());
        }
        if !B::renders_block(source) {
            return None;
        }
        let created = B::markdown_view(
            &self.backend,
            source.to_owned().into(),
            workspace,
            window,
            cx,
        );
        if let Some(view) = &created {
            if attach_document {
                let document = self.editor.read(cx).resource();
                B::set_markdown_document(view, document, cx);
                B::set_markdown_attachments(view, self.attachments.clone(), cx);
            }
            if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>() {
                preview.update(cx, |preview, cx| preview.set_inline(true, cx));
            }
            self.views.insert(source.to_owned(), view.clone());
        }
        created
    }
}
