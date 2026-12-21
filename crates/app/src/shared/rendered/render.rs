//! GPUI `Render` / `Focusable` implementation and block rendering for [`RenderedEditor`].

use super::*;

struct CodeBlockGroup {
    block_start: usize,
    language: String,
    rows: Vec<AnyElement>,
}

struct RowBuildCtx {
    is_source: bool,
    show_rel: bool,
    show_abs: bool,
    active_line: usize,
    active_start_line: usize,
    active_code_block: Option<usize>,
    active_code_info: Option<(usize, Option<String>)>,
}

fn code_block_info(kind: &LiveUnitKind) -> Option<(usize, Option<&str>)> {
    match kind {
        LiveUnitKind::CodeFenceOpen {
            block_start,
            language,
            ..
        } => Some((*block_start, Some(language.as_str()))),
        LiveUnitKind::CodeLine { block_start, .. }
        | LiveUnitKind::CodeFenceClose { block_start } => Some((*block_start, None)),
        _ => None,
    }
}

fn active_input_style(
    active_kind: &Option<LiveUnitKind>,
    value: &str,
    is_source: bool,
) -> ActiveBlockStyle {
    match active_kind {
        Some(
            LiveUnitKind::CodeFenceOpen { .. }
            | LiveUnitKind::CodeLine { .. }
            | LiveUnitKind::CodeFenceClose { .. },
        ) => ActiveBlockStyle::Code,
        Some(LiveUnitKind::FrontMatterLine { .. } | LiveUnitKind::FrontMatter) => {
            ActiveBlockStyle::FrontMatter
        }
        Some(LiveUnitKind::TableLine) => ActiveBlockStyle::Table,
        Some(LiveUnitKind::Rule) if is_source => ActiveBlockStyle::Code,
        _ => active_block_style(value),
    }
}

impl<B: Hooks> Focusable for RenderedEditor<B> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<B: Hooks> EventEmitter<Scrolled> for RenderedEditor<B> {}

impl<B: Hooks> Render for RenderedEditor<B> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.editor.read(cx).is_pending() {
            return self.render_loading_state(cx);
        }

        let doc_editable = self.editor.read(cx).editable();
        let editable = !self.read_only && doc_editable;
        let units = self.units.clone();
        let is_source = self.display_mode.is_source();
        let chain_name = if is_source { "source" } else { "rendered" };

        self.sync_nvim_viewport(window, cx);
        let children = self.build_rendered_rows(&units, window, cx);
        self.sync_post_render_state(&units, window, cx);

        let empty = self.units.is_empty() && self.active.is_none();
        let drag_listener_canvas = self.render_drag_listener_canvas(cx);
        let body_bounds_slot = self.body_bounds.clone();
        let body_bounds_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, _, _| {
                body_bounds_slot.set(Some(bounds));
            },
        )
        .absolute()
        .inset_0();
        let show_draft_props = !is_source
            && !self.read_only
            && self.props_edit == Some(super::ActivePropEdit::AddKey)
            && !self
                .units
                .iter()
                .any(|u| u.kind == LiveUnitKind::FrontMatter);

        let scroll_area = div()
            .id("rendered-editor")
            .test_support()
            .key_context("RenderedEditor")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !this.read_only && this.editor.read(cx).editable() {
                    this.handle_nvim_key(event, window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Undo, window, cx| {
                if !this.editor.read(cx).nvim_ready() && this.undo(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Redo, window, cx| {
                if !this.editor.read(cx).nvim_ready() && this.redo(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .relative()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(|_, _, window, cx| {
                cx.defer_in(window, |_, _, cx| cx.emit(Scrolled));
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.begin_pointer_selection(event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.finish_mouse_drag();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.finish_mouse_drag();
                }),
            )
            .flex()
            .flex_col()
            .items_center()
            .themed(&editor_chain(chain_name), cx)
            .child(drag_listener_canvas)
            .child(
                v_flex()
                    .id(if self.read_only {
                        "preview-content"
                    } else if is_source {
                        "source-content"
                    } else {
                        "rendered-content"
                    })
                    .test_support()
                    .flex_shrink_0()
                    .w_full()
                    .max_w(rems(crate::shared::panes::READABLE_WITH_MARGINS))
                    .when(window.viewport_size().width < px(640.), |this| {
                        this.px_6().pt_2()
                    })
                    .when(window.viewport_size().width >= px(640.), |this| {
                        this.px_8().pt_8()
                    })
                    .pb_16()
                    .gap_0()
                    .themed(&content_chain(chain_name), cx)
                    .when(!doc_editable, |this| {
                        this.child(crate::shared::editor::read_only_notice(cx))
                    })
                    .child(self.render_title_block(editable, cx))
                    .when(show_draft_props, |this| {
                        this.child(
                            v_flex()
                                .w_full()
                                .pb_3()
                                .mb_3()
                                .border_b_1()
                                .border_color(cx.theme().border)
                                .child(self.render_draft_property_row(cx)),
                        )
                    })
                    .child(
                        v_flex()
                            .id(if is_source {
                                "source-body"
                            } else {
                                "rendered-body"
                            })
                            .test_support()
                            .aria_label(tr("editor.text"))
                            .relative()
                            .w_full()
                            .gap_0()
                            .child(body_bounds_canvas)
                            .children(children),
                    )
                    // Empty canvas below the last block: clicking it appends a
                    // new paragraph and starts editing immediately.
                    .when(editable, |this| {
                        this.child(
                            div()
                                .id("rendered-canvas-tail")
                                .h(rems(8.))
                                .w_full()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.drag_selected {
                                        this.drag_selected = false;
                                        return;
                                    }
                                    this.append_block(window, cx);
                                })),
                        )
                    }),
            )
            .when(empty && editable, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        let end = this.text.len();
                        this.edit_range(0..end, true, window, cx)
                    }),
                )
            });

        div()
            .relative()
            .size_full()
            .child(scroll_area)
            .vertical_scrollbar(&self.scroll)
            .children(self.render_find_bar(cx))
            .children(self.editor.read(cx).render_nvim_cmdline(cx))
    }
}

impl<B: Hooks> RenderedEditor<B> {
    fn render_loading_state(&self, cx: &App) -> Div {
        div().relative().size_full().child(
            div()
                .id("rendered-editor")
                .test_support()
                .key_context("RenderedEditor")
                .track_focus(&self.focus)
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .themed(&editor_chain("rendered"), cx)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().color(cx.theme().muted_foreground))
                        .child(tr("editor.loading")),
                ),
        )
    }

    fn sync_nvim_viewport(&self, window: &mut Window, cx: &Context<Self>) {
        if self.editor.read(cx).nvim_ready() && self.is_focused(window, cx) {
            let input = self.input.read(cx);
            if let Some(row_bounds) = input.row_bounds(0) {
                let line_h = input
                    .range_to_bounds(&(0..0))
                    .map_or(px(22.), |b| b.size.height);
                let (cols, rows) = crate::shared::nvim::display_motion::estimate_viewport_cells(
                    row_bounds.size.width.max(px(120.)),
                    window.viewport_size().height,
                    line_h,
                );
                self.editor.read(cx).set_nvim_viewport(cols, rows);
            }
        }
    }

    fn build_rendered_rows(
        &mut self,
        units: &[LiveUnit],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let char_ranges = unit_char_ranges(&self.text, units);
        let code_highlights = self.compute_code_block_highlights(cx);
        let active = self.active.clone();
        let is_source = self.display_mode.is_source();
        let show_abs = is_source && self.show_line_numbers;
        let (show_rel, active_line) = {
            let ed = self.editor.read(cx);
            (
                ed.nvim_ready() && ed.relative_line_numbers(),
                ed.nvim_state().line.max(1),
            )
        };
        let active_start_line = active
            .as_ref()
            .map(|r| line_number_at(&self.text, r.start))
            .unwrap_or(active_line);
        let active_code_info = self.active_unit().and_then(|u| {
            code_block_info(&u.kind).map(|(start, lang)| (start, lang.map(str::to_owned)))
        });
        let row_ctx = RowBuildCtx {
            is_source,
            show_rel,
            show_abs,
            active_line,
            active_start_line,
            active_code_block: self.active_code_block_start(),
            active_code_info,
        };
        let active_find_match = self.active_find_match();
        let selection_head = self.doc_selection.map(|(_, h)| h);

        let mut children: Vec<AnyElement> = Vec::new();
        let mut code_group: Option<CodeBlockGroup> = None;
        let mut input_shown = false;
        let mut hidden_until: Option<usize> = None;

        for (index, unit) in units.iter().enumerate() {
            let overlaps = active
                .as_ref()
                .is_some_and(|active| unit_overlaps_active(unit, active));
            if overlaps {
                if !input_shown {
                    let active_range = active.clone().unwrap_or_else(|| unit.range.clone());
                    let wrapped = self.render_active_input_row(active_range, &row_ctx, window, cx);
                    let info = row_ctx
                        .active_code_info
                        .as_ref()
                        .map(|(s, l)| (*s, l.as_deref()))
                        .or_else(|| code_block_info(&unit.kind));
                    self.push_code_or_plain_row(
                        wrapped,
                        info,
                        &row_ctx,
                        &mut code_group,
                        &mut children,
                        cx,
                    );
                    input_shown = true;
                }
                continue;
            }
            if let Some(until) = hidden_until
                && index <= until
            {
                continue;
            }
            if let Some(active_range) = &active
                && !input_shown
                && unit.range.start >= active_range.end
            {
                let wrapped =
                    self.render_active_input_row(active_range.clone(), &row_ctx, window, cx);
                let info = row_ctx
                    .active_code_info
                    .as_ref()
                    .map(|(s, l)| (*s, l.as_deref()));
                self.push_code_or_plain_row(
                    wrapped,
                    info,
                    &row_ctx,
                    &mut code_group,
                    &mut children,
                    cx,
                );
                input_shown = true;
            }

            let unit_line = line_number_at(&self.text, unit.range.start);
            self.current_unit_segments.borrow_mut().clear();
            let mut row = self.render_unit(
                index,
                unit,
                char_ranges[index],
                &code_highlights,
                window,
                cx,
            );
            let segments = std::mem::take(&mut *self.current_unit_segments.borrow_mut());
            let has_selection_head = selection_head.is_some_and(|head| {
                head >= unit.range.start
                    && (head <= unit.range.end
                        || (unit.range.is_empty() && head == unit.range.start))
            });
            row = self.wrap_unit_hit_recorder(
                row,
                unit.range.clone(),
                false,
                segments,
                has_selection_head,
            );
            if let Some(find_match) = &active_find_match
                && unit.range.start <= find_match.start
                && (find_match.start < unit.range.end
                    || (unit.range.is_empty() && find_match.start == unit.range.start))
            {
                row = self.wrap_active_find_match(row, cx);
            }
            let wrapped = wrap_line_gutter(
                row,
                unit_line,
                row_ctx.active_line,
                row_ctx.show_rel,
                row_ctx.show_abs,
                cx,
            );
            self.push_code_or_plain_row(
                wrapped,
                code_block_info(&unit.kind),
                &row_ctx,
                &mut code_group,
                &mut children,
                cx,
            );
            if self.folded_starts.contains(&unit.range.start)
                && let Some(end_idx) = fold_end_index(units, index)
            {
                hidden_until = Some(hidden_until.map_or(end_idx, |cur| cur.max(end_idx)));
            }
        }

        if let Some(active_range) = &active
            && !input_shown
        {
            let wrapped = self.render_active_input_row(active_range.clone(), &row_ctx, window, cx);
            let info = row_ctx
                .active_code_info
                .as_ref()
                .map(|(s, l)| (*s, l.as_deref()));
            self.push_code_or_plain_row(
                wrapped,
                info,
                &row_ctx,
                &mut code_group,
                &mut children,
                cx,
            );
        }
        self.flush_code_group(&row_ctx, &mut code_group, &mut children, cx);
        children
    }

    fn render_active_input_row(
        &mut self,
        active_range: Range<usize>,
        row_ctx: &RowBuildCtx,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.current_unit_segments.borrow_mut().clear();
        let row = self.render_input(window, cx);
        let row = self.wrap_unit_hit_recorder(row, active_range, true, Vec::new(), false);
        wrap_line_gutter(
            row,
            row_ctx.active_start_line,
            row_ctx.active_line,
            row_ctx.show_rel,
            row_ctx.show_abs,
            cx,
        )
    }

    fn flush_code_group(
        &self,
        row_ctx: &RowBuildCtx,
        group: &mut Option<CodeBlockGroup>,
        children: &mut Vec<AnyElement>,
        cx: &App,
    ) {
        let Some(group) = group.take() else {
            return;
        };
        let block_active = row_ctx.active_code_block == Some(group.block_start);
        let show_language = !row_ctx.is_source && !block_active && !group.language.is_empty();
        let code_body = self.code_block_body(group.block_start);
        let copy_btn = div()
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                gpui_kit::component::clipboard::Clipboard::new(ElementId::NamedInteger(
                    "code-block-copy".into(),
                    group.block_start as u64,
                ))
                .value(code_body)
                .accessibility_label(tr("common.copy")),
            );
        let overlay = h_flex()
            .absolute()
            .top(px(8.))
            .right(px(6.))
            .items_center()
            .gap_1()
            .when(show_language, |this| {
                this.child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(group.language),
                )
            })
            .child(copy_btn);
        children.push(
            v_flex()
                .relative()
                .w_full()
                .gap_0()
                .children(group.rows)
                .child(overlay)
                .into_any_element(),
        );
    }

    fn push_code_or_plain_row(
        &self,
        row: AnyElement,
        info: Option<(usize, Option<&str>)>,
        row_ctx: &RowBuildCtx,
        code_group: &mut Option<CodeBlockGroup>,
        children: &mut Vec<AnyElement>,
        cx: &App,
    ) {
        match info {
            Some((block_start, language)) => {
                if code_group
                    .as_ref()
                    .is_some_and(|g| g.block_start != block_start)
                {
                    self.flush_code_group(row_ctx, code_group, children, cx);
                }
                let group = code_group.get_or_insert_with(|| CodeBlockGroup {
                    block_start,
                    language: String::new(),
                    rows: Vec::new(),
                });
                if let Some(lang) = language
                    && group.language.is_empty()
                {
                    group.language = lang.to_owned();
                }
                group.rows.push(row);
            }
            None => {
                self.flush_code_group(row_ctx, code_group, children, cx);
                children.push(row);
            }
        }
    }

    fn wrap_active_find_match(&self, row: AnyElement, cx: &App) -> AnyElement {
        let scroll_flag = self.scroll_to_find_match.clone();
        let scroll_handle = self.scroll.clone();
        let reveal_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if !scroll_flag.get() {
                    return;
                }
                let viewport = scroll_handle.bounds();
                if viewport.size.height <= px(1.) {
                    window.refresh();
                    return;
                }
                scroll_flag.set(false);
                let margin = px(56.).min(viewport.size.height / 3.);
                let offset = scroll_handle.offset();
                let max_y = scroll_handle.max_offset().y;
                let mut next_y = offset.y;
                if bounds.bottom() + margin > viewport.bottom() {
                    next_y -= (bounds.bottom() + margin) - viewport.bottom();
                } else if bounds.top() - margin < viewport.top() {
                    next_y += viewport.top() - (bounds.top() - margin);
                }
                let clamped_y = next_y.clamp(-max_y, px(0.));
                if (f32::from(clamped_y) - f32::from(offset.y)).abs() > 0.5 {
                    scroll_handle.set_offset(point(offset.x, clamped_y));
                    window.refresh();
                }
            },
        )
        .absolute()
        .inset_0();
        div()
            .relative()
            .w_full()
            .border_l_2()
            .border_color(cx.theme().warning)
            .child(row)
            .child(reveal_canvas)
            .into_any_element()
    }

    fn sync_post_render_state(
        &mut self,
        units: &[LiveUnit],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Views of blocks that are gone are dropped.
        let mut sources: std::collections::HashSet<String> = units
            .iter()
            .filter(|u| u.kind.is_multiline_block() || matches!(u.kind, LiveUnitKind::Paragraph))
            .map(|u| match u.kind {
                LiveUnitKind::MathBlock => {
                    format!(
                        "```math\n{}\n```",
                        math_block_body(&self.text[u.range.clone()])
                    )
                }
                _ => self.text[u.range.clone()].to_owned(),
            })
            .collect();
        self.views
            .retain(|source, _| sources.remove(source) || sources.contains(source));

        if self.inline_math_pending.replace(false)
            && self._inline_math_watch.is_none()
            && let Some(renderer) = B::block_renderer(&self.backend, cx)
        {
            let before = renderer.generation();
            self._inline_math_watch = Some(cx.spawn(async move |this, cx| {
                let mut attempts = 0u8;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(60))
                        .await;
                    attempts = attempts.saturating_add(1);
                    if renderer.generation() != before || !renderer.busy() || attempts >= 80 {
                        let _ = this.update(cx, |this, cx| {
                            this._inline_math_watch = None;
                            cx.notify();
                        });
                        return;
                    }
                }
            }));
        }

        // The placeholders follow the interface's language: this view's,
        // and those of the document's title and text it shows.
        let language = crate::i18n::current();
        if self.language != Some(language) {
            self.language = Some(language);
            self.editor
                .update(cx, |editor, cx| editor.follow_language(window, cx));
        }
    }

    fn render_drag_listener_canvas(&self, cx: &Context<Self>) -> AnyElement {
        let unit_hits_clear = self.unit_hits.clone();
        let entity_for_drag = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                unit_hits_clear.borrow_mut().clear();
                let entity_move = entity_for_drag.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        if phase.bubble() {
                            let _ = entity_move.update(cx, |this, cx| {
                                this.handle_window_drag_move(event.position, window, cx);
                            });
                        }
                    } else if phase.capture() {
                        let _ = entity_move.update(cx, |this, _| {
                            this.finish_mouse_drag();
                        });
                    }
                });
                let entity_up = entity_for_drag.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase.bubble() {
                        let _ = entity_up.update(cx, |this, _| {
                            this.finish_mouse_drag();
                        });
                    }
                });
                let entity_exit = entity_for_drag.clone();
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase.capture() {
                        let _ = entity_exit.update(cx, |this, _| {
                            this.finish_mouse_drag();
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    /// The title above the text, as its first heading: Enter in it goes on to
    /// the text's first line.
    fn render_title_block(&self, editable: bool, cx: &Context<Self>) -> Div {
        let title = self.editor.read(cx).title_input().clone();
        let editor = self.editor.clone();
        div()
            .pb_3()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_action(cx.listener(move |this, action: &Enter, window, cx| {
                if action.secondary || title.read(cx).is_composing() {
                    return;
                }
                cx.stop_propagation();
                editor.update(cx, |editor, cx| editor.save_now(cx));
                let first_idx = this
                    .units
                    .iter()
                    .enumerate()
                    .find(|(idx, _)| !this.is_structured_frontmatter_unit(*idx, cx))
                    .map(|(idx, _)| idx);
                if let Some(idx) = first_idx {
                    let first = this.units[idx].clone();
                    if first.kind == LiveUnitKind::Table {
                        this.edit_table_cell_in_range_at(first.range, 0, 0, false, window, cx);
                    } else {
                        this.last_block = idx;
                        this.edit_range(first.range, false, window, cx);
                    }
                } else {
                    this.append_block(window, cx);
                }
            }))
            .child(crate::shared::editor::title_field(
                self.editor.read(cx).title_input(),
                editable,
            ))
    }

    /// Wraps a rendered row (or active input row) with a paint-phase geometry
    /// recorder for character-accurate mouse hit-testing and keyboard-selection
    /// auto-scrolling.
    fn wrap_unit_hit_recorder(
        &self,
        row: AnyElement,
        range: Range<usize>,
        is_active: bool,
        segments: Vec<TextHitSegment>,
        has_selection_head: bool,
    ) -> AnyElement {
        let unit_hits = self.unit_hits.clone();
        let scroll_flag = has_selection_head.then(|| self.scroll_to_selection_head.clone());
        let scroll_handle = has_selection_head.then(|| self.scroll.clone());
        let recorder = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                unit_hits.borrow_mut().push(UnitHitEntry {
                    range: range.clone(),
                    bounds,
                    is_active,
                    segments: segments.clone(),
                });
                if let (Some(flag), Some(scroll)) = (&scroll_flag, &scroll_handle)
                    && flag.get()
                {
                    let viewport = scroll.bounds();
                    if viewport.size.height <= px(1.) {
                        window.refresh();
                    } else {
                        flag.set(false);
                        let margin = px(48.).min(viewport.size.height / 3.);
                        let offset = scroll.offset();
                        let max_y = scroll.max_offset().y;
                        let mut next_y = offset.y;
                        if bounds.bottom() + margin > viewport.bottom() {
                            next_y -= (bounds.bottom() + margin) - viewport.bottom();
                        } else if bounds.top() - margin < viewport.top() {
                            next_y += viewport.top() - (bounds.top() - margin);
                        }
                        let clamped_y = next_y.clamp(-max_y, px(0.));
                        if (f32::from(clamped_y) - f32::from(offset.y)).abs() > 0.5 {
                            scroll.set_offset(point(offset.x, clamped_y));
                            window.refresh();
                        }
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        div()
            .relative()
            .w_full()
            .child(row)
            .child(recorder)
            .into_any_element()
    }

    /// Resolves a `[[Title]]` or `[[Title#Heading]]` wikilink against the
    /// current workspace's documents and opens the matching document.
    pub(super) fn open_wikilink(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (doc_title, _heading) = match target.split_once('#') {
            Some((title, heading)) => (title.trim(), Some(heading.trim())),
            None => (target.trim(), None),
        };
        if doc_title.is_empty() {
            return;
        }
        let workspace = self.editor.read(cx).workspace();
        let reply = self.backend.documents(workspace);
        let title_owned = doc_title.to_owned();
        let fallback_url = target.to_owned();
        crate::shared::backend::settle_in(self, window, cx, reply, move |_, result, window, cx| {
            if let Ok(docs) = result
                && let Some(doc) = docs.iter().find(|doc| {
                    !doc.is_folder()
                        && doc.trashed.is_none()
                        && doc.title.trim().eq_ignore_ascii_case(&title_owned)
                })
            {
                let link = crate::shared::links::document_link(workspace, doc.resource);
                crate::shared::links::activate(&link, window, cx);
            } else {
                crate::shared::links::activate(&fallback_url, window, cx);
            }
        });
    }

    pub(super) fn render_empty_line_nvim_cursor(&self, cx: &App) -> Option<AnyElement> {
        let ed = self.editor.read(cx);
        if !ed.nvim_ready() || matches!(ed.nvim_state().mode, crate::shared::nvim::NvimMode::Insert)
        {
            return None;
        }
        let active = self.active.as_ref()?;
        let st = ed.nvim_state();
        if crate::shared::nvim::block_cursor_byte_range(&self.text, st.line, st.col).is_some() {
            return None;
        }
        let doc_offset = crate::shared::nvim::nvim_pos_to_byte_offset(&self.text, st.line, st.col);
        if doc_offset < active.start || doc_offset > active.end {
            return None;
        }
        let local_offset = doc_offset - active.start;
        let input = self.input.clone();
        let color = cx.theme().primary;
        let is_replace = matches!(st.mode, crate::shared::nvim::NvimMode::Replace);
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let Some(at) = input
                        .read(cx)
                        .range_to_bounds(&(local_offset..local_offset))
                    else {
                        return;
                    };
                    let cursor_bounds = if is_replace {
                        Bounds::new(
                            point(at.origin.x, at.bottom() - px(2.)),
                            size(px(8.), px(2.)),
                        )
                    } else {
                        Bounds::new(at.origin, size(px(8.), at.size.height.max(px(14.))))
                    };
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        window.paint_quad(fill(cursor_bounds, color).corner_radii(px(1.)));
                    });
                },
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    pub(super) fn render_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editable = !self.read_only && self.editor.read(cx).editable();
        if !editable {
            return div().into_any_element();
        }
        let value = self.input.read(cx).value();
        let is_source = self.display_mode.is_source();
        let active_kind = self.active_unit().map(|u| u.kind.clone());
        let style = active_input_style(&active_kind, value.as_ref(), is_source);

        self.input.update(cx, |input, _| {
            input.set_editor_paddings(Edges::default());
        });

        let field = self.build_active_input_field(style, cx);
        let container = div().id("rendered-source").test_support().w_full();
        let (container, child) =
            self.wrap_active_input_container(container, &active_kind, style, field, window, cx);
        let active_unit_idx = self.active.as_ref().and_then(|range| {
            self.units
                .iter()
                .position(|u| range.start >= u.range.start && range.start <= u.range.end)
        });

        container
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<crate::shared::dragging::DraggedItem>, _, _| {
                    if let Some(idx) = active_unit_idx
                        && event.bounds.contains(&event.event.position)
                    {
                        this.drag_block = Some(idx);
                    }
                },
            ))
            .child(child)
            // Before the text field takes them: Enter, Tab, and Shift+Tab in
            // Markdown lists and quotes, as in the source.
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert
                    && !action.secondary
                    && !action.shift
                    && this.list_key(ListKey::Enter, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert && this.list_key(ListKey::Indent, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if !nvim_non_insert && this.list_key(ListKey::Outdent, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                let nvim_non_insert =
                    this.editor.read(cx).nvim_ready() && !this.editor.read(cx).nvim_is_insert();
                if nvim_non_insert || this.read_only {
                    return;
                }
                let at_offset = this
                    .active
                    .as_ref()
                    .map(|active| active.start + this.input.read(cx).cursor().min(active.len()));
                let handled = this.editor.update(cx, |editor, cx| {
                    editor.paste_clipboard_attachments(at_offset, window, cx)
                });
                if handled {
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    fn build_active_input_field(&self, style: ActiveBlockStyle, cx: &Context<Self>) -> Div {
        let (fs, lh, fw) = unit_typography(style);
        let mono = cx.theme().mono_font_family.clone();
        let text_color = match style {
            ActiveBlockStyle::FrontMatter | ActiveBlockStyle::Quote => cx.theme().muted_foreground,
            ActiveBlockStyle::Heading(6) => cx.theme().muted_foreground,
            _ => cx.theme().foreground,
        };
        let mut field = div()
            .relative()
            .w_full()
            .min_h(lh)
            .text_size(fs)
            .line_height(lh)
            .font_weight(fw)
            .text_color(text_color);
        if matches!(
            style,
            ActiveBlockStyle::Code | ActiveBlockStyle::Table | ActiveBlockStyle::FrontMatter
        ) {
            field = field.font_family(mono);
        }

        let input_for_tag = self.input.clone();
        let allow_active_tag_click = !matches!(
            style,
            ActiveBlockStyle::Code | ActiveBlockStyle::FrontMatter
        );
        field
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.begin_input_pointer_selection(event, cx);
            }))
            .when(allow_active_tag_click, |this| {
                this.capture_any_mouse_down(move |event: &MouseDownEvent, window, cx| {
                    let accel = event.button == MouseButton::Left
                        && (event.modifiers.control || event.modifiers.platform)
                        && !event.modifiers.alt;
                    if !accel {
                        return;
                    }
                    let tag = {
                        let state = input_for_tag.read(cx);
                        match state.hit_test(event.position) {
                            Some(gpui_kit::component::input::InputHit {
                                area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                                ..
                            }) => {
                                let text = state.value().to_string();
                                refmd_markdown::references::tag_at(&text, offset)
                            }
                            _ => None,
                        }
                    };
                    if let Some(tag) = tag {
                        cx.stop_propagation();
                        crate::shared::links::activate_tag(&tag, window, cx);
                    }
                })
            })
            .child(gpui_kit::base::input::Textarea::new(&self.input))
            .child(presence::caret_layer(&self.input, self.caret_marks.clone()))
            .children(self.render_empty_line_nvim_cursor(cx))
            .child(self.render_input_click_resolver(cx))
    }

    fn render_input_click_resolver(&self, cx: &Context<Self>) -> AnyElement {
        let pending_click = self.pending_click.clone();
        let scroll_to_caret = self.scroll_to_caret.clone();
        let scroll_for_caret = self.scroll.clone();
        let input_for_click = self.input.clone();
        let editor_for_click = self.editor.clone();
        let focus_for_click = self.focus.clone();
        let rendered_for_click = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if scroll_to_caret.get() {
                    let viewport = scroll_for_caret.bounds();
                    if viewport.size.height <= px(1.) {
                        window.refresh();
                    } else {
                        scroll_to_caret.set(false);
                        let target = input_for_click
                            .read(cx)
                            .cursor_layout()
                            .map(|(b, _)| b)
                            .unwrap_or(bounds);
                        let margin = px(48.).min(viewport.size.height / 3.);
                        let offset = scroll_for_caret.offset();
                        let max_y = scroll_for_caret.max_offset().y;
                        let mut next_y = offset.y;
                        if target.bottom() + margin > viewport.bottom() {
                            next_y -= (target.bottom() + margin) - viewport.bottom();
                        } else if target.top() - margin < viewport.top() {
                            next_y += viewport.top() - (target.top() - margin);
                        }
                        let clamped_y = next_y.clamp(-max_y, px(0.));
                        if (f32::from(clamped_y) - f32::from(offset.y)).abs() > 0.5 {
                            scroll_for_caret.set_offset(point(offset.x, clamped_y));
                            window.refresh();
                        }
                    }
                }
                let Some((unit_start, pt)) = pending_click.get() else {
                    return;
                };
                let Some(text_bounds) = input_for_click.read(cx).text_bounds() else {
                    window.refresh();
                    return;
                };
                pending_click.set(None);
                let hit_pt = if !input_for_click.read(cx).value().contains('\n') {
                    point(pt.x, text_bounds.center().y)
                } else {
                    pt
                };
                let hit = input_for_click.read(cx).hit_test(hit_pt);
                let offset = match hit {
                    Some(gpui_kit::component::input::InputHit {
                        area: gpui_kit::component::input::InputHitArea::Text { offset, .. },
                        ..
                    }) => Some(offset),
                    _ => None,
                };
                let input = input_for_click.clone();
                let editor = editor_for_click.clone();
                let focus = focus_for_click.clone();
                let rendered = rendered_for_click.clone();
                window.defer(cx, move |window, cx| {
                    let doc_offset = if let Some(offset) = offset {
                        input.update(cx, |input, cx| {
                            input.set_selected_range(offset..offset, cx);
                        });
                        unit_start + offset
                    } else {
                        unit_start + input.read(cx).cursor()
                    };
                    let _ = rendered.update(cx, |this, _| {
                        this.last_click_offset = Some(doc_offset);
                    });
                    if editor.read(cx).nvim_ready() {
                        editor.update(cx, |ed, cx| {
                            ed.set_nvim_cursor_at_offset(doc_offset, cx);
                        });
                        if !editor.read(cx).nvim_is_insert() {
                            window.focus(&focus, cx);
                        }
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    fn wrap_active_input_container<E: Styled>(
        &mut self,
        container: E,
        active_kind: &Option<LiveUnitKind>,
        style: ActiveBlockStyle,
        field: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (E, AnyElement) {
        let value = self.input.read(cx).value();
        let is_source = self.display_mode.is_source();
        let content_parts = content_chain("rendered");
        let code_part = theme_parts::PartName::new("code-block");
        let code_bg = cx.theme().muted.opacity(0.45);
        let code_border = cx.theme().border;

        match (active_kind, style) {
            (
                Some(LiveUnitKind::CodeFenceOpen {
                    has_body,
                    has_close,
                    ..
                }),
                _,
            ) => (
                container
                    .mt(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .pl_3()
                    .pr_9()
                    .pt(px(4.))
                    .rounded_t(cx.theme().radius)
                    .when(!has_body && !has_close, |this| {
                        this.pb(px(4.)).rounded_b(cx.theme().radius).border_b_1()
                    })
                    .bg(code_bg)
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .child(field)
                    .into_any_element(),
            ),
            (
                Some(LiveUnitKind::CodeLine {
                    is_last_unclosed, ..
                }),
                _,
            ) => (
                container
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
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
                    .child(field)
                    .into_any_element(),
            ),
            (Some(LiveUnitKind::CodeFenceClose { .. }), _) => (
                container
                    .mb(px(4.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .pb(px(4.))
                    .rounded_b(cx.theme().radius)
                    .bg(code_bg)
                    .border_b_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(code_border)
                    .child(field)
                    .into_any_element(),
            ),
            (_, ActiveBlockStyle::Code) => (
                container
                    .py(px(1.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(code_bg)
                    .border_1()
                    .border_color(code_border)
                    .themed(&within(&content_parts, code_part), cx)
                    .child(field)
                    .into_any_element(),
            ),
            (Some(LiveUnitKind::FrontMatterLine { .. }), _) => (
                container
                    .pl_2()
                    .border_l_2()
                    .border_color(cx.theme().border.opacity(0.6)),
                field.into_any_element(),
            ),
            (Some(LiveUnitKind::FrontMatter), _) => (
                container
                    .py(px(1.))
                    .pl_2()
                    .border_l_2()
                    .border_color(transparent_black()),
                v_flex()
                    .w_full()
                    .children(self.invalid_frontmatter_banner(cx))
                    .child(
                        div()
                            .w_full()
                            .px_3()
                            .py_2()
                            .rounded(cx.theme().radius)
                            .bg(code_bg)
                            .border_1()
                            .border_color(code_border)
                            .child(field),
                    )
                    .into_any_element(),
            ),
            (_, ActiveBlockStyle::Quote) => (
                container
                    .py(px(1.))
                    .pl_3()
                    .border_l_2()
                    .border_color(cx.theme().muted_foreground.opacity(0.5)),
                field.into_any_element(),
            ),
            _ => {
                let preview_below =
                    self.get_inline_attachment_preview(&value, is_source, window, cx);
                (
                    container
                        .py(px(1.))
                        .pl_2()
                        .border_l_2()
                        .border_color(transparent_black()),
                    match preview_below {
                        Some(preview) => v_flex()
                            .w_full()
                            .gap_1()
                            .child(field)
                            .child(preview)
                            .into_any_element(),
                        None => field.into_any_element(),
                    },
                )
            }
        }
    }

    fn get_inline_attachment_preview(
        &mut self,
        value: &SharedString,
        is_source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let source = value.as_ref();
        if is_source || !crate::shared::preview::embeds_attachment(source) {
            return None;
        }
        let view = match self.views.get(source) {
            Some(view) => Some(view.clone()),
            None => {
                let (workspace, document) = {
                    let ed = self.editor.read(cx);
                    (ed.workspace(), ed.resource())
                };
                let created = B::markdown_view(&self.backend, value.clone(), workspace, window, cx);
                if let Some(view) = &created {
                    B::set_markdown_document(view, document, cx);
                    B::set_markdown_attachments(view, self.attachments.clone(), cx);
                    if let Ok(preview) = view.clone().downcast::<crate::shared::preview::Preview>()
                    {
                        preview.update(cx, |preview, cx| preview.set_inline(true, cx));
                    }
                    self.views.insert(source.to_owned(), view.clone());
                }
                created
            }
        };
        view.map(|view| view.into_any_element())
    }

    /// Continues, ends, indents, or outdents the Markdown list item or quote
    /// at the caret of the block being edited (`shared::lists`).
    pub(super) fn list_key(
        &mut self,
        key: ListKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editor.read(cx).editable() {
            return false;
        }
        let handled = crate::shared::lists::apply(&self.input, key, window, cx);
        if handled {
            self.input_changed(window, cx);
        }
        handled
    }
}
