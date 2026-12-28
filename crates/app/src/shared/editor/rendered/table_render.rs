//! GFM table rendering with inline cell editing and grab menus.

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{DragGhost, DraggedTableCol, DraggedTableRow, RenderedEditor, TableGrabMenu};
use crate::i18n::tr;
use crate::shared::rendered_markdown::{
    ActiveBlockStyle, LiveUnit, ParsedTable, TableAlign, unit_typography,
};
use crate::shared::workbench::Hooks;

struct TableRenderCtx {
    index: usize,
    editable: bool,
    active_cell: Option<(usize, usize)>,
    rows_count: usize,
    cols_count: usize,
    fs: Rems,
    lh: Rems,
    border_color: Hsla,
    header_bg: Hsla,
    active_bg: Hsla,
    active_ring: Hsla,
    radius: Pixels,
}

fn table_menu_item(
    id: &'static str,
    index: usize,
    label: SharedString,
    danger: bool,
    cx: &App,
) -> impl Styled + StatefulInteractiveElement + IntoElement + use<> {
    div()
        .id(ElementId::NamedInteger(id.into(), index as u64))
        .test_support()
        .px_2()
        .py_1()
        .rounded(px(4.))
        .text_xs()
        .cursor_pointer()
        .text_color(if danger {
            cx.theme().danger
        } else {
            cx.theme().foreground
        })
        .hover(|s| s.bg(cx.theme().muted.opacity(0.6)))
        .child(label)
}

impl<B: Hooks> RenderedEditor<B> {
    /// Renders a GFM table with cell-level inline editing (identical visuals in
    /// Rendered editing and read-only View mode).
    pub(super) fn render_table_unit(
        &self,
        index: usize,
        unit: &LiveUnit,
        table: &ParsedTable,
        row_selected: bool,
        visual_bg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editable = !self.read_only && self.editor.read(cx).editable();
        let active_cell = self
            .active_table
            .as_ref()
            .filter(|c| c.table_range == unit.range)
            .map(|c| (c.row, c.col));
        let (fs, lh, _) = unit_typography(ActiveBlockStyle::Body);
        let ctx = TableRenderCtx {
            index,
            editable,
            active_cell,
            rows_count: table.row_count(),
            cols_count: table.col_count(),
            fs,
            lh,
            border_color: cx.theme().border,
            header_bg: cx.theme().muted.opacity(0.45),
            active_bg: cx.theme().primary.opacity(0.08),
            active_ring: cx.theme().primary.opacity(0.7),
            radius: cx.theme().radius,
        };

        let mut grid = v_flex()
            .w_full()
            .min_w_0()
            .rounded(ctx.radius)
            .border_1()
            .border_color(ctx.border_color);
        for row in 0..ctx.rows_count {
            grid = grid.child(self.render_table_row(&ctx, table, row, cx));
        }

        let col_handles = ctx
            .editable
            .then(|| self.render_table_col_handles(&ctx, cx));
        let grab_menu = self.render_table_grab_menu(&ctx, table, cx);
        let right_add = ctx
            .editable
            .then(|| self.render_table_add_col_button(&ctx, cx));
        let bottom_add = ctx
            .editable
            .then(|| self.render_table_add_row_button(&ctx, cx));

        let body = div()
            .group("rendered-table")
            .relative()
            .flex_1()
            .min_w_0()
            .child(grid)
            .children(col_handles)
            .children(right_add)
            .children(bottom_add)
            .children(grab_menu);

        h_flex()
            .id(ElementId::NamedInteger(
                "rendered-block".into(),
                index as u64,
            ))
            .group("rendered-unit")
            .test_support()
            .w_full()
            .items_start()
            .pl_2()
            .py_2()
            .border_l_2()
            .border_color(transparent_black())
            .when(row_selected, |this| this.bg(visual_bg))
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<crate::shared::dragging::DraggedItem>, _, _| {
                    if event.bounds.contains(&event.event.position) {
                        this.drag_block = Some(index);
                    }
                },
            ))
            .child(body)
            .into_any_element()
    }

    fn render_table_row(
        &self,
        ctx: &TableRenderCtx,
        table: &ParsedTable,
        row: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_header = row == 0;
        let mut row_el = h_flex()
            .group("rendered-table-row")
            .relative()
            .w_full()
            .items_stretch()
            .when(is_header, |this| {
                this.bg(ctx.header_bg).rounded_t(ctx.radius)
            })
            .when(row + 1 < ctx.rows_count, |this| {
                this.border_b_1().border_color(ctx.border_color)
            });

        if ctx.editable && !is_header {
            row_el = row_el.child(self.render_table_row_handle(ctx, row, cx));
        }

        for col in 0..ctx.cols_count {
            row_el = row_el.child(self.render_table_cell(ctx, table, row, col, cx));
        }
        row_el
    }

    fn render_table_row_handle(
        &self,
        ctx: &TableRenderCtx,
        row: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        let index = ctx.index;
        let row_menu_open = self.table_menu
            == Some(TableGrabMenu::Row {
                unit_index: index,
                row,
            });
        let row_handle_id = ElementId::NamedInteger(
            "table-row-grab".into(),
            ((index as u64) << 16) | (row as u64),
        );
        div()
            .id(row_handle_id)
            .test_support()
            .absolute()
            .left(px(-20.))
            .top_0()
            .bottom_0()
            .w(px(20.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_grab()
            .text_color(if row_menu_open {
                cx.theme().primary
            } else {
                transparent_black()
            })
            .when(!row_menu_open, |s| {
                s.group_hover("rendered-table-row", |s| {
                    s.text_color(cx.theme().muted_foreground)
                })
            })
            .when(row_menu_open, |s| s.bg(cx.theme().muted.opacity(0.6)))
            .rounded(px(4.))
            .hover(|s| {
                s.text_color(cx.theme().foreground)
                    .bg(cx.theme().muted.opacity(0.6))
            })
            .on_drag(
                DraggedTableRow {
                    unit_index: index,
                    row,
                },
                |_, _, _, cx| cx.new(|_| DragGhost),
            )
            .on_drop(
                cx.listener(move |this, drag: &DraggedTableRow, window, cx| {
                    if drag.unit_index == index {
                        this.table_move_row(index, drag.row, row, window, cx);
                    }
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_table_menu(
                    TableGrabMenu::Row {
                        unit_index: index,
                        row,
                    },
                    cx,
                );
            }))
            .child(
                gpui_kit::component::Icon::new(gpui_kit::assets::IconName::EllipsisVertical)
                    .size(px(12.)),
            )
    }

    fn render_table_cell(
        &self,
        ctx: &TableRenderCtx,
        table: &ParsedTable,
        row: usize,
        col: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        let index = ctx.index;
        let is_header = row == 0;
        let align = table
            .alignments
            .get(col)
            .copied()
            .unwrap_or(TableAlign::None);
        let is_active = ctx.active_cell == Some((row, col));
        let cell_id = ElementId::NamedInteger(
            "rendered-table-cell".into(),
            ((index as u64) << 16) | ((row as u64) << 8) | (col as u64),
        );
        let cell_weight = if is_header {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        };
        let mut cell_box = div()
            .id(cell_id)
            .test_support()
            .flex_1()
            .min_w_0()
            .px_3()
            .py_1()
            .min_h(ctx.lh)
            .text_size(ctx.fs)
            .line_height(ctx.lh)
            .font_weight(cell_weight)
            .text_color(cx.theme().foreground)
            .when(col + 1 < ctx.cols_count, |this| {
                this.border_r_1().border_color(ctx.border_color)
            })
            .when(is_active, |this| {
                this.bg(ctx.active_bg)
                    .border_1()
                    .border_color(ctx.active_ring)
            });
        cell_box = match align {
            TableAlign::Center => cell_box.text_center(),
            TableAlign::Right => cell_box.text_right(),
            TableAlign::None | TableAlign::Left => cell_box.text_left(),
        };

        if is_active {
            cell_box.child(self.render_active_table_cell_input(ctx.lh, cx))
        } else {
            let raw = table.cell(row, col);
            let display = raw.replace("<br>", "\n").replace("<br/>", "\n");
            cell_box
                .when(ctx.editable, |this| {
                    this.cursor_text()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_table_cell(index, row, col, window, cx);
                        }))
                })
                .when(!display.is_empty(), |this| {
                    this.child(self.render_inline_for_unit(
                        ElementId::NamedInteger(
                            "rendered-table-inline".into(),
                            ((index as u64) << 16) | ((row as u64) << 8) | (col as u64),
                        ),
                        &display,
                        false,
                        cx,
                    ))
                })
        }
    }

    fn render_active_table_cell_input(
        &self,
        lh: Rems,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        self.input.update(cx, |input, _| {
            input.set_editor_paddings(Edges::default());
        });
        let scroll_to_caret = self.scroll_to_caret.clone();
        let list_for_caret = self.list_state.clone();
        let table_scroller = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if scroll_to_caret.get() {
                    let viewport = list_for_caret.viewport_bounds();
                    if viewport.size.height <= px(1.) {
                        window.refresh();
                    } else {
                        scroll_to_caret.set(false);
                        let margin = px(48.).min(viewport.size.height / 3.);
                        let mut delta = px(0.);
                        if bounds.bottom() + margin > viewport.bottom() {
                            delta = (bounds.bottom() + margin) - viewport.bottom();
                        } else if bounds.top() - margin < viewport.top() {
                            delta = -((viewport.top()) - (bounds.top() - margin));
                        }
                        if f32::from(delta).abs() > 0.5 {
                            list_for_caret.scroll_by(delta);
                            window.refresh();
                        }
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        let weak_for_token = cx.weak_entity();
        let textarea = gpui_kit::base::input::Textarea::new(&self.input)
            .token(super::live_tokens::render_live_token)
            .on_token_click(move |event, window, cx| {
                let _ = weak_for_token.update(cx, |this, cx| {
                    this.handle_live_token_click(event, window, cx);
                });
            });
        div()
            .id("rendered-table-input")
            .test_support()
            .relative()
            .w_full()
            .min_h(lh)
            .child(textarea)
            .child(table_scroller)
    }

    /// Top hover bar: one Grab handle per column (drag to reorder, click for menu).
    fn render_table_col_handles(&self, ctx: &TableRenderCtx, cx: &mut Context<Self>) -> Div {
        let index = ctx.index;
        let mut bar = h_flex()
            .absolute()
            .top(px(-18.))
            .left_0()
            .right_0()
            .h(px(18.))
            .items_center();
        for col in 0..ctx.cols_count {
            let col_menu_open = self.table_menu
                == Some(TableGrabMenu::Col {
                    unit_index: index,
                    col,
                });
            let col_handle_id = ElementId::NamedInteger(
                "table-col-grab".into(),
                ((index as u64) << 16) | (col as u64),
            );
            bar = bar.child(
                div()
                    .id(col_handle_id)
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_grab()
                    .rounded(px(4.))
                    .text_xs()
                    .text_color(if col_menu_open {
                        cx.theme().primary
                    } else {
                        transparent_black()
                    })
                    .when(!col_menu_open, |s| {
                        s.group_hover("rendered-table", |s| {
                            s.text_color(cx.theme().muted_foreground)
                        })
                    })
                    .when(col_menu_open, |s| s.bg(cx.theme().muted.opacity(0.6)))
                    .hover(|s| {
                        s.text_color(cx.theme().foreground)
                            .bg(cx.theme().muted.opacity(0.6))
                    })
                    .on_drag(
                        DraggedTableCol {
                            unit_index: index,
                            col,
                        },
                        |_, _, _, cx| cx.new(|_| DragGhost),
                    )
                    .on_drop(
                        cx.listener(move |this, drag: &DraggedTableCol, window, cx| {
                            if drag.unit_index == index {
                                this.table_move_col(index, drag.col, col, window, cx);
                            }
                        }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_table_menu(
                            TableGrabMenu::Col {
                                unit_index: index,
                                col,
                            },
                            cx,
                        );
                    }))
                    .child(
                        gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Ellipsis)
                            .size(px(12.)),
                    ),
            );
        }
        bar
    }

    /// Floating Grab menu opened by clicking a column or row handle.
    fn render_table_grab_menu(
        &self,
        ctx: &TableRenderCtx,
        table: &ParsedTable,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !ctx.editable {
            return None;
        }
        let menu_el = match self.table_menu.as_ref()? {
            TableGrabMenu::Col { unit_index, col }
                if *unit_index == ctx.index && *col < ctx.cols_count =>
            {
                self.render_table_col_menu(ctx, table, *col, cx)
                    .into_any_element()
            }
            TableGrabMenu::Row { unit_index, row }
                if *unit_index == ctx.index && *row > 0 && *row < ctx.rows_count =>
            {
                self.render_table_row_menu(ctx, *row, cx).into_any_element()
            }
            _ => return None,
        };
        Some(super::helpers::masked_deferred(
            div().relative().size_full().child(menu_el),
        ))
    }

    fn render_table_col_menu(
        &self,
        ctx: &TableRenderCtx,
        table: &ParsedTable,
        col: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        let index = ctx.index;
        let current_align = table
            .alignments
            .get(col)
            .copied()
            .unwrap_or(TableAlign::None);
        v_flex()
            .id(ElementId::NamedInteger(
                "table-col-menu".into(),
                index as u64,
            ))
            .test_support()
            .absolute()
            .top(px(2.))
            .right_0()
            .min_w(px(150.))
            .p_1()
            .gap(px(2.))
            .rounded(ctx.radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(ctx.border_color)
            .shadow_md()
            .child(
                table_menu_item(
                    "table-menu-insert-col-left",
                    index,
                    tr("table.insert_col_left"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.table_insert_col_at(index, col, window, cx);
                })),
            )
            .child(
                table_menu_item(
                    "table-menu-insert-col-right",
                    index,
                    tr("table.insert_col_right"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.table_insert_col_at(index, col + 1, window, cx);
                })),
            )
            .when(col > 0, |this| {
                this.child(
                    table_menu_item(
                        "table-menu-move-col-left",
                        index,
                        tr("table.move_col_left"),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.table_move_col(index, col, col - 1, window, cx);
                    })),
                )
            })
            .when(col + 1 < ctx.cols_count, |this| {
                this.child(
                    table_menu_item(
                        "table-menu-move-col-right",
                        index,
                        tr("table.move_col_right"),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.table_move_col(index, col, col + 1, window, cx);
                    })),
                )
            })
            .child(
                h_flex()
                    .pt_1()
                    .gap_1()
                    .border_t_1()
                    .border_color(ctx.border_color)
                    .child(
                        table_menu_item(
                            "table-align-left",
                            index,
                            tr("table.align.left"),
                            false,
                            cx,
                        )
                        .when(matches!(current_align, TableAlign::Left), |s| {
                            s.text_color(cx.theme().primary)
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.table_set_align(index, col, TableAlign::Left, window, cx);
                            },
                        )),
                    )
                    .child(
                        table_menu_item(
                            "table-align-center",
                            index,
                            tr("table.align.center"),
                            false,
                            cx,
                        )
                        .when(matches!(current_align, TableAlign::Center), |s| {
                            s.text_color(cx.theme().primary)
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.table_set_align(index, col, TableAlign::Center, window, cx);
                            },
                        )),
                    )
                    .child(
                        table_menu_item(
                            "table-align-right",
                            index,
                            tr("table.align.right"),
                            false,
                            cx,
                        )
                        .when(matches!(current_align, TableAlign::Right), |s| {
                            s.text_color(cx.theme().primary)
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.table_set_align(index, col, TableAlign::Right, window, cx);
                            },
                        )),
                    ),
            )
            .when(ctx.cols_count > 1, |this| {
                this.child(
                    table_menu_item("table-del-col", index, tr("table.delete_col"), true, cx)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.table_delete_col(index, col, window, cx);
                        })),
                )
            })
    }

    fn render_table_row_menu(
        &self,
        ctx: &TableRenderCtx,
        row: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        let index = ctx.index;
        v_flex()
            .id(ElementId::NamedInteger(
                "table-row-menu".into(),
                index as u64,
            ))
            .test_support()
            .absolute()
            .top(px(2.))
            .left_0()
            .min_w(px(150.))
            .p_1()
            .gap(px(2.))
            .rounded(ctx.radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(ctx.border_color)
            .shadow_md()
            .child(
                table_menu_item(
                    "table-menu-insert-row-above",
                    index,
                    tr("table.insert_row_above"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.table_insert_row_at(index, row - 1, window, cx);
                })),
            )
            .child(
                table_menu_item(
                    "table-menu-insert-row-below",
                    index,
                    tr("table.insert_row_below"),
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.table_insert_row_at(index, row, window, cx);
                })),
            )
            .when(row > 1, |this| {
                this.child(
                    table_menu_item(
                        "table-menu-move-row-up",
                        index,
                        tr("table.move_row_up"),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.table_move_row(index, row, row - 1, window, cx);
                    })),
                )
            })
            .when(row + 1 < ctx.rows_count, |this| {
                this.child(
                    table_menu_item(
                        "table-menu-move-row-down",
                        index,
                        tr("table.move_row_down"),
                        false,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.table_move_row(index, row, row + 1, window, cx);
                    })),
                )
            })
            .child(
                table_menu_item("table-del-row", index, tr("table.delete_row"), true, cx).on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.table_delete_row(index, row, window, cx);
                    }),
                ),
            )
    }

    /// Right-edge hover `+` button to append a column.
    fn render_table_add_col_button(
        &self,
        ctx: &TableRenderCtx,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        let index = ctx.index;
        div()
            .id(ElementId::NamedInteger(
                "table-add-col".into(),
                index as u64,
            ))
            .test_support()
            .absolute()
            .right(px(-22.))
            .top_0()
            .bottom_0()
            .w(px(20.))
            .rounded(ctx.radius)
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(transparent_black())
            .group_hover("rendered-table", |s| {
                s.text_color(cx.theme().muted_foreground)
            })
            .cursor_pointer()
            .hover(|s| {
                s.bg(cx.theme().muted.opacity(0.5))
                    .text_color(cx.theme().foreground)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.table_add_col(index, window, cx);
            }))
            .child("+")
    }

    /// Bottom-edge hover `+` button to append a row.
    fn render_table_add_row_button(
        &self,
        ctx: &TableRenderCtx,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        let index = ctx.index;
        div()
            .id(ElementId::NamedInteger(
                "table-add-row".into(),
                index as u64,
            ))
            .test_support()
            .absolute()
            .bottom(px(-22.))
            .left_0()
            .right_0()
            .h(px(20.))
            .rounded(ctx.radius)
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(transparent_black())
            .group_hover("rendered-table", |s| {
                s.text_color(cx.theme().muted_foreground)
            })
            .cursor_pointer()
            .hover(|s| {
                s.bg(cx.theme().muted.opacity(0.5))
                    .text_color(cx.theme().foreground)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.table_add_row(index, window, cx);
            }))
            .child("+")
    }
}
