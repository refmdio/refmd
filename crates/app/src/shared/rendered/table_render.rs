//! GFM table rendering with inline cell editing and grab menus.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{DragGhost, DraggedTableCol, DraggedTableRow, RenderedEditor, TableGrabMenu};
use crate::i18n::tr;
use crate::shared::rendered_markdown::{
    ActiveBlockStyle, LiveUnit, ParsedTable, TableAlign, unit_typography,
};
use crate::shared::workbench::Hooks;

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
        let border_color = cx.theme().border;
        let header_bg = cx.theme().muted.opacity(0.45);
        let active_bg = cx.theme().primary.opacity(0.08);
        let active_ring = cx.theme().primary.opacity(0.7);
        let radius = cx.theme().radius;
        let rows_count = table.row_count();
        let cols_count = table.col_count();

        let mut grid = v_flex()
            .w_full()
            .min_w_0()
            .rounded(radius)
            .border_1()
            .border_color(border_color);

        for r in 0..rows_count {
            let is_header = r == 0;
            let row_menu_open = self.table_menu
                == Some(TableGrabMenu::Row {
                    unit_index: index,
                    row: r,
                });
            let mut row_el = h_flex()
                .group("rendered-table-row")
                .relative()
                .w_full()
                .items_stretch()
                .when(is_header, |this| this.bg(header_bg).rounded_t(radius))
                .when(r + 1 < rows_count, |this| {
                    this.border_b_1().border_color(border_color)
                });
            if editable && !is_header {
                let row_handle_id = ElementId::NamedInteger(
                    "table-row-grab".into(),
                    ((index as u64) << 16) | (r as u64),
                );
                row_el = row_el.child(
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
                                row: r,
                            },
                            |_, _, _, cx| cx.new(|_| DragGhost),
                        )
                        .on_drop(
                            cx.listener(move |this, drag: &DraggedTableRow, window, cx| {
                                if drag.unit_index == index {
                                    this.table_move_row(index, drag.row, r, window, cx);
                                }
                            }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_table_menu(
                                TableGrabMenu::Row {
                                    unit_index: index,
                                    row: r,
                                },
                                cx,
                            );
                        }))
                        .child(
                            gpui_kit::component::Icon::new(
                                gpui_kit::assets::IconName::EllipsisVertical,
                            )
                            .size(px(12.)),
                        ),
                );
            }
            for c in 0..cols_count {
                let align = table.alignments.get(c).copied().unwrap_or(TableAlign::None);
                let is_active = active_cell == Some((r, c));
                let cell_id = ElementId::NamedInteger(
                    "rendered-table-cell".into(),
                    ((index as u64) << 16) | ((r as u64) << 8) | (c as u64),
                );
                let cell_weight = if is_header {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                };
                let mut cell_box = div()
                    .id(cell_id.clone())
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .py_1()
                    .min_h(lh)
                    .text_size(fs)
                    .line_height(lh)
                    .font_weight(cell_weight)
                    .text_color(cx.theme().foreground)
                    .when(c + 1 < cols_count, |this| {
                        this.border_r_1().border_color(border_color)
                    })
                    .when(is_active, |this| {
                        this.bg(active_bg).border_1().border_color(active_ring)
                    });
                cell_box = match align {
                    TableAlign::Center => cell_box.text_center(),
                    TableAlign::Right => cell_box.text_right(),
                    TableAlign::None | TableAlign::Left => cell_box.text_left(),
                };
                if is_active {
                    self.input.update(cx, |input, _| {
                        input.set_editor_paddings(Edges::default());
                    });
                    let scroll_to_caret = self.scroll_to_caret.clone();
                    let scroll_for_caret = self.scroll.clone();
                    let table_scroller = canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            if scroll_to_caret.get() {
                                let viewport = scroll_for_caret.bounds();
                                if viewport.size.height <= px(1.) {
                                    window.refresh();
                                } else {
                                    scroll_to_caret.set(false);
                                    let margin = px(48.).min(viewport.size.height / 3.);
                                    let offset = scroll_for_caret.offset();
                                    let max_y = scroll_for_caret.max_offset().y;
                                    let mut next_y = offset.y;
                                    if bounds.bottom() + margin > viewport.bottom() {
                                        next_y -= (bounds.bottom() + margin) - viewport.bottom();
                                    } else if bounds.top() - margin < viewport.top() {
                                        next_y += viewport.top() - (bounds.top() - margin);
                                    }
                                    let clamped_y = next_y.clamp(-max_y, px(0.));
                                    if (f32::from(clamped_y) - f32::from(offset.y)).abs() > 0.5 {
                                        scroll_for_caret.set_offset(point(offset.x, clamped_y));
                                        window.refresh();
                                    }
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0();
                    cell_box = cell_box.child(
                        div()
                            .id("rendered-table-input")
                            .test_support()
                            .relative()
                            .w_full()
                            .min_h(lh)
                            .child(gpui_kit::base::input::Textarea::new(&self.input))
                            .child(table_scroller),
                    );
                } else {
                    let raw = table.cell(r, c);
                    let display = raw.replace("<br>", "\n").replace("<br/>", "\n");
                    cell_box = cell_box
                        .when(editable, |this| {
                            this.cursor_text()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.edit_table_cell(index, r, c, window, cx);
                                }))
                        })
                        .when(!display.is_empty(), |this| {
                            this.child(self.render_inline_for_unit(
                                ElementId::NamedInteger(
                                    "rendered-table-inline".into(),
                                    ((index as u64) << 16) | ((r as u64) << 8) | (c as u64),
                                ),
                                &display,
                                false,
                                cx,
                            ))
                        });
                }
                row_el = row_el.child(cell_box);
            }
            grid = grid.child(row_el);
        }

        // Top hover bar: one Grab handle per column (drag to reorder, click for menu).
        let col_handles = editable.then(|| {
            let mut bar = h_flex()
                .absolute()
                .top(px(-18.))
                .left_0()
                .right_0()
                .h(px(18.))
                .items_center();
            for c in 0..cols_count {
                let col_menu_open = self.table_menu
                    == Some(TableGrabMenu::Col {
                        unit_index: index,
                        col: c,
                    });
                let col_handle_id = ElementId::NamedInteger(
                    "table-col-grab".into(),
                    ((index as u64) << 16) | (c as u64),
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
                                col: c,
                            },
                            |_, _, _, cx| cx.new(|_| DragGhost),
                        )
                        .on_drop(
                            cx.listener(move |this, drag: &DraggedTableCol, window, cx| {
                                if drag.unit_index == index {
                                    this.table_move_col(index, drag.col, c, window, cx);
                                }
                            }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_table_menu(
                                TableGrabMenu::Col {
                                    unit_index: index,
                                    col: c,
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
        });

        // Floating Grab menu opened by clicking a column or row handle.
        let grab_menu = editable
            .then(|| self.table_menu.clone())
            .flatten()
            .and_then(|menu| {
                let item = |id: &'static str, label: SharedString, danger: bool| {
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
                };
                match menu {
                    TableGrabMenu::Col { unit_index, col: c }
                        if unit_index == index && c < cols_count =>
                    {
                        let current_align =
                            table.alignments.get(c).copied().unwrap_or(TableAlign::None);
                        Some(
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
                                .rounded(radius)
                                .bg(cx.theme().popover)
                                .border_1()
                                .border_color(border_color)
                                .shadow_md()
                                .child(
                                    item(
                                        "table-menu-insert-col-left",
                                        tr("table.insert_col_left"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_col_at(index, c, window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    item(
                                        "table-menu-insert-col-right",
                                        tr("table.insert_col_right"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_col_at(index, c + 1, window, cx);
                                        },
                                    )),
                                )
                                .when(c > 0, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-col-left",
                                            tr("table.move_col_left"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_col(index, c, c - 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .when(c + 1 < cols_count, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-col-right",
                                            tr("table.move_col_right"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_col(index, c, c + 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .pt_1()
                                        .gap_1()
                                        .border_t_1()
                                        .border_color(border_color)
                                        .child(
                                            item("table-align-left", tr("table.align.left"), false)
                                                .when(
                                                    matches!(current_align, TableAlign::Left),
                                                    |s| s.text_color(cx.theme().primary),
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.table_set_align(
                                                            index,
                                                            c,
                                                            TableAlign::Left,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            item(
                                                "table-align-center",
                                                tr("table.align.center"),
                                                false,
                                            )
                                            .when(
                                                matches!(current_align, TableAlign::Center),
                                                |s| s.text_color(cx.theme().primary),
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.table_set_align(
                                                        index,
                                                        c,
                                                        TableAlign::Center,
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                        .child(
                                            item(
                                                "table-align-right",
                                                tr("table.align.right"),
                                                false,
                                            )
                                            .when(matches!(current_align, TableAlign::Right), |s| {
                                                s.text_color(cx.theme().primary)
                                            })
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.table_set_align(
                                                        index,
                                                        c,
                                                        TableAlign::Right,
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        ),
                                )
                                .when(cols_count > 1, |this| {
                                    this.child(
                                        item("table-del-col", tr("table.delete_col"), true)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.table_delete_col(index, c, window, cx);
                                            })),
                                    )
                                }),
                        )
                    }
                    TableGrabMenu::Row { unit_index, row: r }
                        if unit_index == index && r > 0 && r < rows_count =>
                    {
                        Some(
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
                                .rounded(radius)
                                .bg(cx.theme().popover)
                                .border_1()
                                .border_color(border_color)
                                .shadow_md()
                                .child(
                                    item(
                                        "table-menu-insert-row-above",
                                        tr("table.insert_row_above"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_row_at(index, r - 1, window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    item(
                                        "table-menu-insert-row-below",
                                        tr("table.insert_row_below"),
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.table_insert_row_at(index, r, window, cx);
                                        },
                                    )),
                                )
                                .when(r > 1, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-row-up",
                                            tr("table.move_row_up"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_row(index, r, r - 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .when(r + 1 < rows_count, |this| {
                                    this.child(
                                        item(
                                            "table-menu-move-row-down",
                                            tr("table.move_row_down"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.table_move_row(index, r, r + 1, window, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    item("table-del-row", tr("table.delete_row"), true).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.table_delete_row(index, r, window, cx);
                                        }),
                                    ),
                                ),
                        )
                    }
                    _ => None,
                }
            });

        // Right-edge hover `+` (append column) & bottom-edge hover `+` (append row).
        let right_add = editable.then(|| {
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
                .rounded(radius)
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
        });
        let bottom_add = editable.then(|| {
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
                .rounded(radius)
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
        });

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
}
