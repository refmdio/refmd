//! A pane of the workbench: its tabs along the top, like a browser's, the
//! header of the shown tab with going back and forward, where the document
//! is, how it is shown, and its commands, and the document itself at a
//! readable width. A pane without a document offers to create one or go to
//! one.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, tr_with};
use crate::shared::commands::{self, Command};
use crate::shared::dragging::{DragChip, DraggedItem, DraggedTab, DropTarget, TEXT_EDGE, side_at};
use crate::shared::layout::{Axis, Mode, PaneId, Side, Tab};
use crate::shared::shell::HEADER;
use crate::shared::tabs::{NARROWEST_DOCUMENT, PLUGIN_PANES_WIDTH};
use crate::shared::text::display_title;
use crate::shared::theme_parts::{PartName, Themed as _, within};
use crate::shared::theme_style::States;
use crate::shared::workbench::{Hooks, Workbench};
use gpui_kit::assets::IconName as Lucide;

/// The widest a document's text column is shown, in rem (700px at 16px base).
pub const READABLE: f32 = 43.75;

/// Horizontal margin on each side of the document column, in rem (32px at 16px base).
pub const DOCUMENT_MARGIN_X: f32 = 2.0;

/// Outer box max-width for padded document columns so the inner text column
/// reaches the full [`READABLE`] width (`700px` content + `32px` margins on
/// each side under border-box sizing).
pub const READABLE_WITH_MARGINS: f32 = READABLE + DOCUMENT_MARGIN_X * 2.0;

/// The height of a tab and the widest a tab is, in rem.
const TAB_HEIGHT: f32 = 2.125;
const TAB_WIDTH: f32 = 12.5;

/// The group of a tab's elements, whose close button shows while the
/// pointer is over the tab.
const TAB_GROUP: &str = "pane-tab";

/// The height of a tab's header with its commands, in rem.
pub(crate) const VIEW_HEADER: f32 = 2.375;

struct TabItemContext<'a> {
    active: usize,
    count: usize,
    empty: bool,
    drop: Option<DropTarget>,
    bar_chain: &'a [PartName],
}

impl<B: Hooks> Workbench<B> {
    pub(crate) fn render_pane(
        &self,
        id: PaneId,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pane) = self.editing.layout.pane(id) else {
            return div().into_any_element();
        };
        let focused = self.editing.layout.focused == id;
        let pane_chain = vec![
            PartName::new("window"),
            PartName::new("pane").state(States::FOCUS, focused),
        ];
        // The shown tab's document; a new tab shows none.
        let tab = pane.active_tab().filter(|tab| tab.page.is_some()).cloned();
        v_flex()
            .id(ElementId::NamedInteger("pane".into(), u64::from(id.0)))
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .themed(&pane_chain, cx)
            .on_any_mouse_down(
                cx.listener(move |this, _, window, cx| this.focus_pane(id, window, cx)),
            )
            .when(!self.shell.narrow, |this| {
                this.child(self.render_tab_header(id, &pane_chain, window, cx))
                    .child(self.render_view_header(id, tab.as_ref(), focused, cx))
            })
            .child(
                // A dragged tab or document drops into the pane, or near an
                // edge into a new pane on that side, which a tint shows.
                div()
                    .id(ElementId::NamedInteger("pane-drop".into(), u64::from(id.0)))
                    .test_support()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(match &tab {
                        Some(_) => self.render_pane_body(id, focused, cx),
                        None => self.render_empty_tab(focused, cx),
                    })
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                            this.hover_pane(id, event.bounds, event.event.position, false, cx)
                        },
                    ))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedItem>, _, cx| {
                            this.hover_pane(id, event.bounds, event.event.position, true, cx)
                        },
                    ))
                    .on_drop(cx.listener(|this, dragged: &DraggedTab, window, cx| {
                        this.drop_tab(dragged, window, cx)
                    }))
                    .on_drop(cx.listener(|this, dragged: &DraggedItem, window, cx| {
                        this.drop_item(dragged, window, cx)
                    }))
                    // Files from the system are attached in the text or active plugin view.
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                            let inside = event.bounds.contains(&event.event.position)
                                && this.accepts_file_drop(id, cx);
                            this.drag_over(DropTarget::Text { pane: id }, inside, cx)
                        },
                    ))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                        this.drop_files(paths, window, cx)
                    }))
                    .children(self.drop_tint(id, cx)),
            )
            .into_any_element()
    }

    /// Notes the place among a pane's tabs that a drag over one of its tabs
    /// points at: before the tab, or after it past its middle.
    fn hover_tab(
        &mut self,
        pane: PaneId,
        index: usize,
        bounds: Bounds<Pixels>,
        point: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if bounds.contains(&point) {
            let position = if point.x < bounds.center().x {
                index
            } else {
                index + 1
            };
            self.drag_over(DropTarget::Tabs { pane, position }, true, cx);
        }
    }

    /// Notes where a drag over a pane's document would drop: near an edge
    /// into a new pane on that side; otherwise into the pane, or, for a
    /// document over text being edited, into the text as a link.
    fn hover_pane(
        &mut self,
        pane: PaneId,
        bounds: Bounds<Pixels>,
        point: Point<Pixels>,
        document: bool,
        cx: &mut Context<Self>,
    ) {
        let text = document && self.edits_text(pane, cx);
        let reach = if text { TEXT_EDGE } else { Pixels::MAX };
        let side = side_at(bounds, point, reach);
        let target = if text && side.is_none() {
            DropTarget::Text { pane }
        } else {
            DropTarget::Pane { pane, side }
        };
        self.drag_over(target, bounds.contains(&point), cx);
    }

    /// The tint over the part of a pane a drag would drop into.
    fn drop_tint(&self, pane: PaneId, cx: &App) -> Option<AnyElement> {
        let Some(DropTarget::Pane { pane: over, side }) = self.drop_target() else {
            return None;
        };
        if over != pane {
            return None;
        }
        let theme = cx.theme();
        let tint = div().absolute().bg(theme.drop_target).rounded(rems(0.375));
        Some(
            match side {
                None => tint.inset_0(),
                Some(Side::Left) => tint.left_0().top_0().bottom_0().w(relative(0.5)),
                Some(Side::Right) => tint.right_0().top_0().bottom_0().w(relative(0.5)),
                Some(Side::Top) => tint.left_0().right_0().top_0().h(relative(0.5)),
                Some(Side::Bottom) => tint.left_0().right_0().bottom_0().h(relative(0.5)),
            }
            .into_any_element(),
        )
    }

    /// A tab's menu: moving it along its pane's tabs or into a new pane, as
    /// dragging does, and closing it or the others.
    fn tab_menu(
        workbench: &WeakEntity<Self>,
        pane: PaneId,
        index: usize,
        count: usize,
        menu: PopupMenu,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let mut menu = menu.item(tab_menu_item(
            workbench,
            tr("command.close_tab"),
            move |this, window, cx| this.request_close_tab(pane, index, window, cx),
        ));
        if count > 1 {
            menu = menu.item(tab_menu_item(
                workbench,
                tr("tabs.close_others"),
                move |this, window, cx| this.close_other_tabs(pane, index, window, cx),
            ));
        }
        menu = menu.separator();
        if index > 0 {
            menu = menu.item(tab_menu_item(
                workbench,
                tr("tabs.move_left"),
                move |this, window, cx| this.place_tab(pane, index, pane, index - 1, window, cx),
            ));
        }
        if index + 1 < count {
            menu = menu.item(tab_menu_item(
                workbench,
                tr("tabs.move_right"),
                move |this, window, cx| this.place_tab(pane, index, pane, index + 2, window, cx),
            ));
        }
        let mut menu = menu
            .item(tab_menu_item(
                workbench,
                tr("command.split_right"),
                move |this, window, cx| this.split_tab(pane, index, pane, Side::Right, window, cx),
            ))
            .item(tab_menu_item(
                workbench,
                tr("command.split_down"),
                move |this, window, cx| this.split_tab(pane, index, pane, Side::Bottom, window, cx),
            ));
        if let Some(doc) = workbench.upgrade().and_then(|wb| {
            wb.read(cx)
                .editing
                .layout
                .pane(pane)?
                .tabs
                .get(index)?
                .document()
        }) {
            menu = Self::with_plugin_menu_commands(
                workbench,
                menu,
                "tab",
                crate::shared::plugins::ui::CommandTarget::Tab(doc.0, doc.1),
                cx,
            );
        }
        menu
    }

    /// Closes the tabs of a pane other than the one at `keep`.
    pub fn close_other_tabs(
        &mut self,
        pane: PaneId,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self
            .editing
            .layout
            .pane(pane)
            .map_or(0, |found| found.tabs.len());
        for index in (0..count).rev() {
            if index != keep {
                self.close_tab(pane, index, window, cx);
            }
        }
    }

    fn render_tab_item(
        &self,
        id: PaneId,
        index: usize,
        title: &str,
        pane_tabs: &[Tab],
        tab_ctx: &TabItemContext<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let selected = index == tab_ctx.active;
        // Where a dragged tab or document would go: a line before this
        // tab, or after the last.
        let insert_before = tab_ctx.drop
            == Some(DropTarget::Tabs {
                pane: id,
                position: index,
            });
        let insert_after = index + 1 == tab_ctx.count
            && tab_ctx.drop
                == Some(DropTarget::Tabs {
                    pane: id,
                    position: tab_ctx.count,
                });
        let insertion = |left: bool| {
            div()
                .absolute()
                .when(left, |this| this.left(px(-1.)))
                .when(!left, |this| this.right(px(-1.)))
                .top(px(6.))
                .bottom(px(4.))
                .w(px(2.))
                .rounded_full()
                .bg(theme.primary)
        };
        // A short line between two tabs neither of which is shown.
        let separated = !selected && index + 1 < tab_ctx.count && index + 1 != tab_ctx.active;
        let is_scratch = pane_tabs.get(index).is_some_and(Tab::is_scratch);
        let decoration = pane_tabs
            .get(index)
            .and_then(|tab| tab.document())
            .filter(|(ws, _)| !crate::shared::scratch::is_scratch_workspace(*ws))
            .and_then(|(ws, res)| self.tree_decoration(ws, res))
            .cloned();
        let tab_color = decoration
            .as_ref()
            .and_then(|dec| dec.color.as_ref())
            .map(|color| color.resolve(cx));
        let tab_icon = decoration.as_ref().and_then(|dec| dec.icon.clone());
        let tab_badge = decoration.and_then(|dec| dec.badge);
        let label: SharedString = title.to_owned().into();
        let part = PartName::new("tab").state(States::SELECTED, selected);
        let empty = tab_ctx.empty;
        let count = tab_ctx.count;
        let close = Button::new(ElementId::NamedInteger(
            format!("close-tab-{}", id.0).into(),
            index as u64,
        ))
        .ghost()
        .small()
        .icon(IconName::Close)
        .tooltip(tr_with("tabs.close_named", &[("title", title)]))
        .accessibility_label(tr_with("tabs.close_named", &[("title", title)]))
        // Other tabs show theirs while the pointer is over them; the
        // keyboard closes the shown tab.
        .when(!selected, |this| {
            this.tab_stop(false)
                .invisible()
                .group_hover(TAB_GROUP, |style| style.visible())
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.request_close_tab(id, index, window, cx)
        }));
        let tab = div()
            .id(ElementId::NamedInteger(
                format!("tab-{}", id.0).into(),
                index as u64,
            ))
            .role(Role::Tab)
            .aria_label(label.clone())
            .aria_selected(selected)
            .test_support()
            .group(TAB_GROUP)
            .flex()
            .items_center()
            .gap_1()
            .relative()
            .h(rems(TAB_HEIGHT))
            .w(rems(TAB_WIDTH))
            .min_w(rems(3.))
            .flex_shrink(1.)
            .pl_2p5()
            .pr_1()
            .rounded_t(rems(0.625))
            .text_size(rems(0.8125))
            .when(selected, |this| {
                this.text_color(theme.foreground)
                    .child(tab_shape(theme.background, theme.border))
            })
            .when(!selected, |this| {
                this.text_color(theme.muted_foreground)
                    .hover(|this| this.bg(theme.secondary_hover))
            })
            .when(separated, |this| {
                this.child(
                    div()
                        .absolute()
                        .right_0()
                        .top(px(8.))
                        .w(px(1.))
                        .h(px(15.))
                        .bg(theme.border),
                )
            })
            .themed(&within(tab_ctx.bar_chain, part), cx)
            .when_some(tab_icon, |this, icon| {
                this.child(
                    div()
                        .flex_none()
                        .when_some(tab_color, |this, color| this.text_color(color))
                        .child(icon.icon().xsmall()),
                )
            })
            .when(is_scratch, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(Lucide::StickyNote).xsmall()),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(is_scratch, |this| this.italic())
                    .when_some(tab_color, |this, color| this.text_color(color))
                    .child(label.clone()),
            )
            .when_some(tab_badge, |this, badge| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(badge),
                )
            })
            .when(!empty, |this| this.child(close))
            .when(insert_before, |this| this.child(insertion(true)))
            .when(insert_after, |this| this.child(insertion(false)))
            .on_click(cx.listener(move |this, _, window, cx| {
                if !empty {
                    this.activate_tab(id, index, window, cx)
                }
            }))
            .when(!empty, |this| {
                this.on_drag(
                    DraggedTab {
                        pane: id,
                        index,
                        title: label.clone(),
                    },
                    |dragged, _, _, cx| DragChip::new(dragged.title.clone(), false, cx),
                )
            })
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                    this.hover_tab(id, index, event.bounds, event.event.position, cx)
                }),
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DraggedItem>, _, cx| {
                    this.hover_tab(id, index, event.bounds, event.event.position, cx)
                }),
            )
            .on_drop(cx.listener(|this, dragged: &DraggedTab, window, cx| {
                this.drop_tab(dragged, window, cx)
            }))
            .on_drop(cx.listener(|this, dragged: &DraggedItem, window, cx| {
                this.drop_item(dragged, window, cx)
            }));
        if empty {
            return tab.into_any_element();
        }
        let workbench = cx.entity().downgrade();
        tab.context_menu(move |menu, _, cx| {
            Workbench::<B>::tab_menu(&workbench, id, index, count, menu, cx)
        })
        .into_any_element()
    }

    fn render_tab_list_button(
        &self,
        id: PaneId,
        titles: &[String],
        active: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let titles = titles.to_vec();
        Button::new(ElementId::NamedInteger("tab-list".into(), u64::from(id.0)))
            .ghost()
            .small()
            .icon(IconName::ChevronDown)
            .tooltip(tr("tabs.list"))
            .accessibility_label(tr("tabs.list"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, _| {
                let mut popup = popup;
                for (index, title) in titles.iter().enumerate() {
                    let this = this.clone();
                    popup = popup.item(
                        PopupMenuItem::new(title.clone())
                            .checked(index == active)
                            .on_click(move |_, window, cx| {
                                this.update(cx, |this, cx| {
                                    this.activate_tab(id, index, window, cx)
                                })
                                .ok();
                            }),
                    );
                }
                popup
            })
            .into_any_element()
    }

    /// The tabs of a pane, like a browser's, with a new tab and the list of
    /// tabs after them; the sidebars' toggles sit in the outer corners.
    fn render_tab_header(
        &self,
        id: PaneId,
        pane_chain: &[PartName],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pane) = self.editing.layout.pane(id) else {
            return div().into_any_element();
        };
        let header_chain = within(pane_chain, PartName::new("pane-header"));
        let bar_chain = within(&header_chain, PartName::new("tab-bar"));
        let theme = cx.theme().clone();
        let is_top =
            !self.shell.narrow && crate::shared::shell::is_top_pane(&self.editing.layout.root, id);
        let is_top_left = !self.shell.narrow
            && crate::shared::shell::top_left_pane(&self.editing.layout.root) == id;
        let is_top_right = !self.shell.narrow
            && crate::shared::shell::top_right_pane(&self.editing.layout.root) == id;
        let left_toggle = (is_top_left
            && !self.shell.left_open
            && (!crate::shared::shell::ribbon_shown(cx) || cfg!(target_os = "macos")))
        .then(|| self.left_toggle(cx));
        let left_inset = if is_top_left && !self.shell.left_open {
            crate::shared::shell::macos_header_left_inset(crate::shared::shell::ribbon_shown(cx))
        } else {
            px(0.)
        };
        let right_toggle = is_top_right.then(|| self.right_toggle(cx));
        let win_controls = (is_top_right && !self.shell.right_open)
            .then(|| crate::shared::shell::window_controls(window, cx))
            .flatten();
        let titles: Vec<String> = if pane.tabs.is_empty() {
            vec![tr("tabs.new_tab").to_string()]
        } else {
            pane.tabs.iter().map(|tab| self.tab_title(tab)).collect()
        };
        let active = pane.active;
        let empty = pane.tabs.is_empty();
        let real_count = pane.tabs.len();
        let tab_ctx = TabItemContext {
            active,
            count: titles.len(),
            empty,
            drop: self.drop_target(),
            bar_chain: &bar_chain,
        };
        let tabs: Vec<AnyElement> = titles
            .iter()
            .enumerate()
            .map(|(index, title)| self.render_tab_item(id, index, title, &pane.tabs, &tab_ctx, cx))
            .collect();
        let list = self.render_tab_list_button(id, &titles, active, cx);
        h_flex()
            .id(ElementId::NamedInteger(
                "pane-header".into(),
                u64::from(id.0),
            ))
            .relative()
            .h(rems(HEADER))
            .flex_none()
            .w_full()
            .items_end()
            .pl(px(8.) + left_inset)
            // The tabs are on the window's frame, as the sidebars are; the
            // document under them has its own color.
            .bg(theme.sidebar)
            .themed(&header_chain, cx)
            // The line under the tabs, drawn before them so that the shown
            // tab covers it and opens onto the document.
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(1.))
                    .bg(theme.sidebar_border),
            )
            // The button that opens the left sidebar over the header's back
            // button.
            .children(left_toggle.map(|toggle| {
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .pl_1()
                    .pr_1()
                    .child(toggle)
            }))
            .child(
                h_flex()
                    .id(ElementId::NamedInteger("tabs".into(), u64::from(id.0)))
                    .role(Role::TabList)
                    .aria_label(tr("tabs.tabs"))
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_end()
                    .themed(&bar_chain, cx)
                    // Past the last tab, a drop puts it at the end.
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                            let target = DropTarget::Tabs {
                                pane: id,
                                position: real_count,
                            };
                            this.drag_over(target, event.bounds.contains(&event.event.position), cx)
                        },
                    ))
                    .on_drag_move(cx.listener(
                        move |this, event: &DragMoveEvent<DraggedItem>, _, cx| {
                            let target = DropTarget::Tabs {
                                pane: id,
                                position: real_count,
                            };
                            this.drag_over(target, event.bounds.contains(&event.event.position), cx)
                        },
                    ))
                    .on_drop(cx.listener(|this, dragged: &DraggedTab, window, cx| {
                        this.drop_tab(dragged, window, cx)
                    }))
                    .on_drop(cx.listener(|this, dragged: &DraggedItem, window, cx| {
                        this.drop_item(dragged, window, cx)
                    }))
                    .children(tabs)
                    .child(
                        div().h_full().flex().items_center().pl_1().child(
                            Button::new(ElementId::NamedInteger("new-tab".into(), u64::from(id.0)))
                                .ghost()
                                .small()
                                .icon(IconName::Plus)
                                .tooltip(tr("tabs.new_tab"))
                                .accessibility_label(tr("tabs.new_tab"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.editing.layout.focus(id);
                                    this.new_tab(window, cx)
                                })),
                        ),
                    )
                    .when(is_top, |this| {
                        this.child(crate::shared::shell::window_drag_area(
                            ElementId::NamedInteger("tab-bar-drag".into(), u64::from(id.0)),
                        ))
                    }),
            )
            // The last button over the header's last, as far from the edge.
            .child({
                let has_controls = win_controls.is_some();
                h_flex()
                    .h_full()
                    .pl_1()
                    .when(!has_controls, |this| this.pr_3())
                    .when(has_controls, |this| this.pr_1())
                    .gap_1()
                    .items_center()
                    .when(!empty, |this| this.child(list))
                    .children(right_toggle)
            })
            .children(win_controls)
            .into_any_element()
    }

    /// The header of a pane's shown tab: back and forward, where the
    /// document is, and how it is shown, with its commands.
    fn render_view_header(
        &self,
        id: PaneId,
        tab: Option<&Tab>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let (can_back, can_forward) = tab.map_or((false, false), |tab| {
            (!tab.back.is_empty(), !tab.forward.is_empty())
        });
        let navigation = h_flex()
            .gap_0p5()
            .child(
                Button::new(ElementId::NamedInteger("go-back".into(), u64::from(id.0)))
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::ArrowLeft))
                    .disabled(!can_back)
                    .tooltip(tr("tabs.go_back"))
                    .accessibility_label(tr("tabs.go_back"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.editing.layout.focus(id);
                        this.go_back(window, cx)
                    })),
            )
            .child(
                Button::new(ElementId::NamedInteger(
                    "go-forward".into(),
                    u64::from(id.0),
                ))
                .ghost()
                .small()
                .icon(Icon::new(Lucide::ArrowRight))
                .disabled(!can_forward)
                .tooltip(tr("tabs.go_forward"))
                .accessibility_label(tr("tabs.go_forward"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.editing.layout.focus(id);
                    this.go_forward(window, cx)
                })),
            );
        // Where the document is: its folders. Its title is the tab's, above.
        let folders = tab.map(|tab| self.folders_of(tab)).unwrap_or_default();
        let location = h_flex()
            .id(ElementId::NamedInteger("location".into(), u64::from(id.0)))
            .test_support()
            .flex_1()
            .min_w_0()
            .text_size(rems(0.8125))
            .text_color(theme.muted_foreground)
            .when(!folders.is_empty(), |this| {
                let path = folders.join(" / ");
                this.aria_label(SharedString::from(path.clone()))
                    .child(div().truncate().child(path))
            });
        let mode = tab.map(|tab| tab.mode);
        let open = tab
            .and_then(Tab::document)
            .and_then(|(workspace, resource)| self.editing.open.get(&(id, workspace, resource)));
        // A document of a plugin's type, unless it shows its text.
        let typed = open.is_some_and(|open| open.kind.is_some() && !open.as_text);
        // Its plugin's view or its text, and the type's name.
        let text_toggle =
            open.and_then(|open| Some((open.as_text, self.type_name(open.kind.as_deref()?))));
        let scratch_id = tab
            .filter(|tab| tab.is_scratch())
            .and_then(Tab::document)
            .map(|(_, resource)| resource);
        let scratch_controls: Vec<AnyElement> = if let Some(scratch_res) = scratch_id {
            let mut items = Vec::new();
            let now = crate::shared::text::now_millis();
            let (remaining, current_ttl) = self
                .scratch_note(scratch_res)
                .map(|note| (note.remaining_label(now), note.ttl))
                .unwrap_or_else(|| {
                    (
                        tr("scratch.until_close_short"),
                        crate::shared::scratch::ScratchTtl::default(),
                    )
                });
            let this_ttl = cx.entity().downgrade();
            let ttl_btn = Button::new(ElementId::NamedInteger(
                "scratch-ttl".into(),
                u64::from(id.0),
            ))
            .ghost()
            .small()
            .icon(Icon::new(Lucide::Clock))
            .label(remaining)
            .tooltip(tr("scratch.ttl_menu"))
            .accessibility_label(tr("scratch.ttl_menu"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for ttl in crate::shared::scratch::ScratchTtl::ALL {
                    let wb = this_ttl.clone();
                    menu = menu.item(
                        PopupMenuItem::new(ttl.label())
                            .checked(ttl == current_ttl)
                            .on_click(move |_, _, cx| {
                                wb.update(cx, |this, cx| {
                                    this.set_scratch_ttl(scratch_res, ttl, cx)
                                })
                                .ok();
                            }),
                    );
                }
                menu
            });
            items.push(ttl_btn.into_any_element());
            let can_save = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
            let save_btn = Button::new(ElementId::NamedInteger(
                "scratch-save".into(),
                u64::from(id.0),
            ))
            .ghost()
            .small()
            .disabled(!can_save)
            .icon(Icon::new(Lucide::FolderInput))
            .label(tr("scratch.save_to_workspace"))
            .tooltip(tr("scratch.save_to_workspace"))
            .accessibility_label(tr("scratch.save_to_workspace"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.save_scratch_to_workspace(scratch_res, window, cx);
            }));
            items.push(save_btn.into_any_element());
            items
        } else {
            Vec::new()
        };
        let commands = if focused && tab.is_some() && scratch_id.is_none() {
            B::document_commands(self, cx)
        } else {
            Vec::new()
        };
        let reading = mode == Some(Mode::Preview);
        let view_switch = (tab.is_some() && !typed).then(|| {
            let label = if reading {
                tr("tabs.current_reading")
            } else {
                tr("tabs.current_editing")
            };
            Button::new(ElementId::NamedInteger(
                "toggle-reading".into(),
                u64::from(id.0),
            ))
            .ghost()
            .small()
            .icon(if reading {
                Icon::new(Lucide::Pencil)
            } else {
                Icon::new(Lucide::BookOpen)
            })
            .tooltip(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.editing.layout.focus(id);
                this.toggle_preview_mode(window, cx)
            }))
        });
        let split_active = self.is_split_view(id);
        let unlink = self.editing.layout.leader_of(id).is_some().then(|| {
            Button::new(ElementId::NamedInteger(
                "unlink-pane".into(),
                u64::from(id.0),
            ))
            .ghost()
            .small()
            .icon(Icon::new(Lucide::Link))
            .tooltip(tr("tabs.unlink_pane"))
            .accessibility_label(tr("tabs.unlink_pane"))
            .on_click(cx.listener(move |this, _, window, cx| this.unlink_pane(id, window, cx)))
        });
        let more = tab.is_some().then(|| {
            let this = cx.entity().downgrade();
            let plugin_actions = if scratch_id.is_some() {
                Vec::new()
            } else {
                self.plugin_document_actions(cx)
            };
            let is_scratch = scratch_id.is_some();
            Button::new("document-menu")
                .ghost()
                .small()
                .icon(IconName::EllipsisVertical)
                .tooltip(tr("tabs.document_menu"))
                .accessibility_label(tr("tabs.document_menu"))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                    let menu = Workbench::<B>::view_menu(
                        &this,
                        id,
                        mode,
                        split_active,
                        (typed, text_toggle.clone()),
                        menu,
                        cx,
                    );
                    if is_scratch {
                        return menu;
                    }
                    let menu = B::document_menu(&this, menu, window, cx);
                    Workbench::<B>::with_plugin_actions(&this, menu, &plugin_actions)
                })
        });
        let carets = tab
            .and_then(Tab::document)
            .map(|document| self.editing.peers.of(document))
            .unwrap_or_default();
        h_flex()
            .id(ElementId::NamedInteger(
                "view-header".into(),
                u64::from(id.0),
            ))
            .h(rems(VIEW_HEADER))
            .flex_none()
            .px_3()
            .gap_2()
            .items_center()
            .child(navigation)
            .child(location)
            .when(!carets.is_empty(), |this| {
                let peers = carets.clone();
                let count = peers.len().to_string();
                let icon = if peers.len() > 1 {
                    gpui_kit::assets::IconName::Users
                } else {
                    gpui_kit::assets::IconName::User
                };
                let trigger =
                    Button::new(ElementId::NamedInteger("present".into(), u64::from(id.0)))
                        .ghost()
                        .small()
                        .icon(icon)
                        .label(count)
                        .tooltip(tr("presence.collaborators"));
                this.child(
                    gpui_kit::component::popover::Popover::new(ElementId::NamedInteger(
                        "present-popover".into(),
                        u64::from(id.0),
                    ))
                    .anchor(gpui_kit::Anchor::TopRight)
                    .trigger(trigger)
                    .content(move |_, _, cx| {
                        v_flex()
                            .id("present-list")
                            .test_support()
                            .min_w(rems(12.))
                            .max_w(rems(18.))
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr("presence.editing_now")),
                            )
                            .children(peers.iter().map(|caret| {
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .size_2()
                                            .rounded_full()
                                            .flex_none()
                                            .bg(crate::shared::presence::color(caret.color, cx)),
                                    )
                                    .child(Label::new(caret.name.clone()).text_sm().truncate())
                            }))
                    }),
                )
            })
            .children(scratch_controls)
            .children(commands)
            .children(if scratch_id.is_none() {
                self.render_plugin_pane_buttons(id, cx)
            } else {
                Vec::new()
            })
            .children(unlink)
            .children(view_switch)
            .children(more)
            .into_any_element()
    }

    /// The first items of a document's menu: how it is shown, and opening it
    /// beside or below.
    fn view_menu(
        this: &WeakEntity<Self>,
        id: PaneId,
        mode: Option<Mode>,
        split_active: bool,
        (typed, text_toggle): (bool, Option<(bool, String)>),
        menu: PopupMenu,
        _: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let run = |label: SharedString,
                   checked: Option<bool>,
                   action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            let item = PopupMenuItem::new(label).on_click(move |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.editing.layout.focus(id);
                    action(this, window, cx)
                })
                .ok();
            });
            match checked {
                Some(checked) => item.checked(checked),
                None => item,
            }
        };
        // A document of a plugin's type shows its plugin's view or its text.
        let mut menu = menu;
        if let Some((as_text, name)) = text_toggle {
            let label = if as_text {
                tr_with("tabs.open_as_type", &[("type", &name)])
            } else {
                tr("tabs.open_as_markdown")
            };
            let this = this.clone();
            menu = menu
                .item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.editing.layout.focus(id);
                        this.show_as_text(id, !as_text, window, cx)
                    })
                    .ok();
                }))
                .separator();
        }
        // How the document shows: plain Markdown, the view, rendered
        // editing, or plain Markdown with the view beside it.
        if !typed {
            menu = menu
                .item(run(
                    tr("tabs.mode_source"),
                    Some(mode == Some(Mode::Source)),
                    |this, window, cx| this.set_mode(Mode::Source, window, cx),
                ))
                .item(run(
                    tr("tabs.mode_preview"),
                    Some(mode == Some(Mode::Preview)),
                    |this, window, cx| this.set_mode(Mode::Preview, window, cx),
                ))
                .item(run(
                    tr("tabs.mode_rendered"),
                    Some(mode == Some(Mode::Rendered)),
                    |this, window, cx| this.set_mode(Mode::Rendered, window, cx),
                ))
                .item(run(
                    tr("tabs.split_view"),
                    Some(split_active),
                    |this, window, cx| this.split_view(window, cx),
                ))
                .separator();
        }
        menu.item(run(tr("command.split_right"), None, |this, window, cx| {
            this.split(Axis::Row, window, cx)
        }))
        .item(run(tr("command.split_down"), None, |this, window, cx| {
            this.split(Axis::Column, window, cx)
        }))
        .separator()
    }

    /// The titles of the folders a tab's document is in, outermost first.
    pub(crate) fn folders_of(&self, tab: &Tab) -> Vec<String> {
        let Some((workspace, resource)) = tab.document() else {
            return Vec::new();
        };
        if Some(workspace) != self.workspace {
            return Vec::new();
        }
        let mut folders = Vec::new();
        let mut parent = self
            .documents
            .iter()
            .find(|document| document.resource == resource)
            .and_then(|document| document.parent);
        while let Some(folder) = parent {
            let Some(document) = self
                .documents
                .iter()
                .find(|document| document.resource == folder)
            else {
                break;
            };
            folders.insert(0, display_title(&document.title));
            parent = document.parent;
            if folders.len() > 32 {
                break;
            }
        }
        folders
    }

    /// A pane without a document: commands to create one or go to one, with
    /// their shortcuts.
    fn render_empty_tab(&self, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let narrow = self.shell.narrow;
        let keymap = &self.editing.keymap;
        let empty_focus = self.empty_focus.clone();
        // Buttons, reached with Tab and pressed with Enter or Space, drawn as
        // pills with their shortcut on desktop, or full-width touch buttons on
        // narrow mobile viewports.
        let action = |id: &'static str,
                      icon: Icon,
                      label: SharedString,
                      command: Command,
                      first: bool,
                      cx: &mut Context<Self>| {
            let shortcut = (!narrow)
                .then(|| {
                    keymap
                        .shortcut(command)
                        .and_then(|shortcut| commands::keystroke(&shortcut))
                })
                .flatten();
            Button::new(id)
                .outline()
                .when(narrow, |this| {
                    this.w_full().h(px(48.)).rounded(px(10.)).px_4()
                })
                .when(!narrow, |this| {
                    this.rounded(px(999.))
                        .min_w(rems(10.5))
                        .h(rems(2.375))
                        .px_3()
                })
                .accessibility_label(label.clone())
                .when(first && focused, |this| this.track_focus(&empty_focus))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .when(narrow, |this| this.justify_center().text_size(px(15.)))
                        .when(!narrow, |this| this.text_size(rems(0.875)))
                        .child(icon.small())
                        .child(div().when(!narrow, |this| this.flex_1()).child(label))
                        .children(shortcut.map(Kbd::new)),
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.run_command(command, window, cx)),
                )
        };
        let editable = !self.is_guest()
            && self
                .workspace
                .is_some_and(|workspace| self.can_edit_in(workspace));
        let can_close = narrow
            && self
                .editing
                .layout
                .pane(self.editing.layout.focused)
                .is_some_and(|pane| pane.tabs.len() > 1);
        // A document of each plugin's type, as a journal, after Markdown.
        let types: Vec<AnyElement> = if editable {
            self.document_types()
                .into_iter()
                .map(|kind| {
                    let label = tr_with("plugins.new_typed", &[("type", &kind.name)]);
                    let id = SharedString::from(format!("empty-new-{}", kind.kind()));
                    let icon = kind.icon.icon();
                    Button::new(id)
                        .outline()
                        .when(narrow, |this| {
                            this.w_full().h(px(48.)).rounded(px(10.)).px_4()
                        })
                        .when(!narrow, |this| {
                            this.rounded(px(999.))
                                .min_w(rems(10.5))
                                .h(rems(2.375))
                                .px_3()
                        })
                        .accessibility_label(label.clone())
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .when(narrow, |this| this.justify_center().text_size(px(15.)))
                                .when(!narrow, |this| this.text_size(rems(0.875)))
                                .child(icon.small())
                                .child(div().when(!narrow, |this| this.flex_1()).child(label)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.new_typed_document(kind.clone(), window, cx)
                        }))
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        v_flex()
            .id("empty-tab")
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .when(narrow, |this| this.px_4())
            // One column, each command as wide as the widest (or capped to
            // 320px on mobile).
            .child(
                v_flex()
                    .when(narrow, |this| this.w_full().max_w(px(320.)).gap_3())
                    .when(!narrow, |this| this.gap_2())
                    .when(editable, |this| {
                        this.child(action(
                            "empty-new-note",
                            Icon::new(Lucide::FilePlus),
                            tr("workbench.new_document"),
                            Command::NewDocument,
                            true,
                            cx,
                        ))
                    })
                    .when(self.features.temporary_notes && !self.is_guest(), |this| {
                        this.child(action(
                            "empty-new-temporary",
                            Icon::new(Lucide::StickyNote),
                            tr("command.new_temporary_note"),
                            Command::NewTemporaryNote,
                            false,
                            cx,
                        ))
                    })
                    .children(types)
                    .child(action(
                        "empty-go-to",
                        Icon::new(IconName::Search),
                        tr("command.go_to_document"),
                        Command::GoToDocument,
                        !editable,
                        cx,
                    ))
                    .when(can_close, |this| {
                        this.child(action(
                            "empty-close-tab",
                            Icon::new(Lucide::X),
                            tr("common.close"),
                            Command::CloseTab,
                            false,
                            cx,
                        ))
                    }),
            )
            .into_any_element()
    }

    /// Opens a new tab after the shown one, which offers to create a
    /// document or go to one; the document opened next shows in it.
    pub fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_editor(cx);
        self.editing.layout.open(Tab::blank());
        self.place = crate::shared::workbench::Place::Nothing;
        self.sync_editor(window, cx);
        self.layout_changed(cx);
        window.focus(&self.focus, cx);
    }

    /// The document of a pane, with what plugins show beside it.
    fn render_pane_body(&self, id: PaneId, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let plugin_panes = if focused {
            self.render_plugin_panes(cx)
        } else {
            None
        };
        let rem = cx.theme().font_size;
        let needed = plugin_panes.as_ref().map_or(0., |_| PLUGIN_PANES_WIDTH);
        let width = self.editing.pane_widths.borrow().get(&id.0).copied();
        let beside =
            needed == 0. || width.is_none_or(|width| width >= rem * (needed + NARROWEST_DOCUMENT));
        // The body's width, measured in each frame; a change draws the
        // window again in the next one.
        let widths = self.editing.pane_widths.clone();
        let measure = canvas(
            move |bounds, window, _| {
                let changed =
                    widths.borrow_mut().insert(id.0, bounds.size.width) != Some(bounds.size.width);
                if changed {
                    // Not now: the window is being drawn.
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        if beside {
            h_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .items_start()
                .child(measure)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_tab_content(id, cx)),
                )
                .children(plugin_panes.map(|panes| {
                    div()
                        .w(rem * PLUGIN_PANES_WIDTH)
                        .flex_none()
                        .h_full()
                        .child(panes)
                }))
                .into_any_element()
        } else {
            // Too narrow for both: the panes in place of the document.
            h_flex()
                .relative()
                .flex_1()
                .min_h_0()
                .child(measure)
                .children(plugin_panes.map(|panes| div().size_full().child(panes)))
                .into_any_element()
        }
    }

    /// What a pane shows of its active tab.
    fn render_tab_content(&self, id: PaneId, cx: &mut Context<Self>) -> AnyElement {
        let Some(pane) = self.editing.layout.pane(id) else {
            return div().into_any_element();
        };
        let Some((tab, (workspace, resource))) = pane
            .active_tab()
            .and_then(|tab| Some((tab, tab.document()?)))
        else {
            // A plugin's own view, or a new tab.
            if let Some(view) = pane.active_tab().and_then(|tab| tab.plugin_view.as_ref()) {
                return self.render_own_view_tab(id, view, cx);
            }
            return self.render_empty_tab(self.editing.layout.focused == id, cx);
        };
        let Some(open) = self.editing.open.get(&(id, workspace, resource)) else {
            return div().into_any_element();
        };
        if let Some(kind) = open.kind.as_ref().filter(|_| !open.as_text) {
            return match &open.view {
                // The plugin's view fills the tab, and scrolls in it.
                Some(view) => {
                    let plugin_id = view.read(cx).plugin().to_owned();
                    let bar = self.render_plugin_permission_bar(&plugin_id, cx);
                    let header = Self::render_plugin_view_header(view, false, None, cx);
                    if bar.is_some() || header.is_some() {
                        v_flex()
                            .id(ElementId::NamedInteger("typed".into(), u64::from(id.0)))
                            .test_support()
                            .size_full()
                            .children(bar)
                            .children(header)
                            .child(div().flex_1().min_h_0().w_full().child(view.clone()))
                            .into_any_element()
                    } else {
                        div()
                            .id(ElementId::NamedInteger("typed".into(), u64::from(id.0)))
                            .test_support()
                            .size_full()
                            .child(view.clone())
                            .into_any_element()
                    }
                }
                None => Self::render_missing_plugin(kind, id, cx),
            };
        }
        let mut top = self.render_document_headers((workspace, resource));
        if tab.mode != Mode::Preview {
            top.extend(self.render_plugin_editor_bars(&open.editor, cx));
        }
        let main = match tab.mode {
            Mode::Source => {
                let split = self.is_split_view(id);
                open.editor
                    .update(cx, |ed, cx| ed.set_show_line_numbers(split, cx));
                if let Some(rendered) = &open.rendered {
                    rendered.update(cx, |r, cx| r.set_show_line_numbers(split, cx));
                    rendered.clone().into_any_element()
                } else {
                    open.editor.clone().into_any_element()
                }
            }
            Mode::Rendered => match &open.rendered {
                Some(rendered) => {
                    rendered.update(cx, |r, cx| r.set_show_line_numbers(false, cx));
                    rendered.clone().into_any_element()
                }
                None => open.editor.clone().into_any_element(),
            },
            Mode::Preview => {
                if let Some((_, _, plugin_preview)) = open
                    .plugin_preview
                    .as_ref()
                    .filter(|_| !open.use_builtin_preview)
                {
                    div()
                        .id(ElementId::NamedInteger(
                            "plugin-preview".into(),
                            u64::from(id.0),
                        ))
                        .test_support()
                        .size_full()
                        .child(plugin_preview.clone())
                        .into_any_element()
                } else if let Some(rendered) = &open.rendered {
                    rendered.clone().into_any_element()
                } else {
                    open.editor.clone().into_any_element()
                }
            }
        };
        if top.is_empty() {
            main
        } else {
            v_flex()
                .size_full()
                .children(top)
                .child(div().flex_1().min_h_0().w_full().child(main))
                .into_any_element()
        }
    }
}

/// The shown tab's outline: rounded at the top, and flaring out at the foot
/// into the line under the tabs, so that the tab and the document under it
/// read as one surface. Drawn behind the tab's title, reaching past its
/// sides by the flare.
pub(crate) fn tab_shape(fill: Hsla, line: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let radius = px(FLARE);
            let (x0, x1) = (bounds.left(), bounds.right());
            let (left, right) = (x0 + radius, x1 - radius);
            let (top, bottom) = (bounds.top(), bounds.bottom());
            let half = px(0.5);
            let mut shape = PathBuilder::fill();
            shape.move_to(point(x0, bottom - px(1.)));
            shape.curve_to(point(left, bottom - radius), point(left, bottom - px(1.)));
            shape.line_to(point(left, top + radius));
            shape.curve_to(point(left + radius, top), point(left, top));
            shape.line_to(point(right - radius, top));
            shape.curve_to(point(right, top + radius), point(right, top));
            shape.line_to(point(right, bottom - radius));
            shape.curve_to(point(x1, bottom - px(1.)), point(right, bottom - px(1.)));
            shape.line_to(point(x1, bottom));
            shape.line_to(point(x0, bottom));
            shape.close();
            if let Ok(path) = shape.build() {
                window.paint_path(path, fill);
            }
            let mut outline = PathBuilder::stroke(px(1.));
            outline.move_to(point(x0, bottom - half));
            outline.curve_to(
                point(left + half, bottom - radius),
                point(left + half, bottom - half),
            );
            outline.line_to(point(left + half, top + radius));
            outline.curve_to(
                point(left + radius, top + half),
                point(left + half, top + half),
            );
            outline.line_to(point(right - radius, top + half));
            outline.curve_to(
                point(right - half, top + radius),
                point(right - half, top + half),
            );
            outline.line_to(point(right - half, bottom - radius));
            outline.curve_to(point(x1, bottom - half), point(right - half, bottom - half));
            if let Ok(path) = outline.build() {
                window.paint_path(path, line);
            }
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .left(px(-FLARE))
    .right(px(-FLARE))
}

/// The radius of the shown tab's corners and of the flare at its foot, in
/// pixels.
const FLARE: f32 = 10.;

/// An item of a tab's menu that runs `run` on the workbench.
fn tab_menu_item<B: Hooks>(
    workbench: &WeakEntity<Workbench<B>>,
    label: SharedString,
    run: impl Fn(&mut Workbench<B>, &mut Window, &mut Context<Workbench<B>>) + 'static,
) -> PopupMenuItem {
    let workbench = workbench.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        workbench.update(cx, |this, cx| run(this, window, cx)).ok();
    })
}
