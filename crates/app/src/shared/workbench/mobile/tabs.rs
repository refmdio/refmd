//! Full-screen mobile Tab Switcher overlay with swipe-to-close cards.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{Icon, h_flex, v_flex};

use super::super::*;
use super::mobile_icon_button;
use crate::shared::layout::PaneId;
use crate::shared::shell::{MobileSheet, MobileTabSwipe};

/// Horizontal drag distance (CSS px) to swipe-close a Tab Switcher card.
const TAB_SWIPE_CLOSE_THRESHOLD: f32 = 72.;

struct TabCardItem {
    index: usize,
    title: String,
    folder: String,
    snippet: String,
}

impl<B: Hooks> Workbench<B> {
    /// Full-screen Tab Switcher: 2-column card grid + bottom bar
    /// (`+`, `N tabs ▾`, `Done`).
    pub(super) fn render_mobile_tab_switcher_overlay(
        &self,
        viewport_width: Pixels,
        inset_top: Pixels,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let pane_id = self.editing.layout.focused;
        let Some(pane) = self.editing.layout.pane(pane_id) else {
            return div().into_any_element();
        };
        let active = pane.active;
        let tabs: Vec<TabCardItem> = if pane.tabs.is_empty() {
            vec![TabCardItem {
                index: 0,
                title: tr("tabs.new_tab").to_string(),
                folder: "/".to_owned(),
                snippet: String::new(),
            }]
        } else {
            pane.tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| {
                    let title = self.tab_title(tab);
                    let folder = {
                        let path = self.folders_of(tab).join("/");
                        if path.is_empty() {
                            "/".to_owned()
                        } else {
                            path
                        }
                    };
                    let snippet = tab
                        .document()
                        .and_then(|(ws, res)| self.editing.open.get(&(pane_id, ws, res)))
                        .map(|open| {
                            let body = open.editor.read(cx).body().read(cx).value();
                            body.lines()
                                .map(str::trim)
                                .find(|line| !line.is_empty())
                                .unwrap_or_default()
                                .chars()
                                .take(80)
                                .collect::<String>()
                        })
                        .unwrap_or_default();
                    TabCardItem {
                        index,
                        title,
                        folder,
                        snippet,
                    }
                })
                .collect()
        };
        let tab_count = tabs.len();
        let two_cols = viewport_width >= px(340.);

        let mut rows: Vec<AnyElement> = Vec::new();
        if two_cols {
            let mut iter = tabs.into_iter();
            while let Some(first) = iter.next() {
                let mut row = h_flex()
                    .w_full()
                    .gap(px(12.))
                    .child(self.render_mobile_tab_card(pane_id, active, tab_count, first, cx));
                if let Some(second) = iter.next() {
                    row = row
                        .child(self.render_mobile_tab_card(pane_id, active, tab_count, second, cx));
                } else {
                    row = row.child(div().flex_1().min_w_0());
                }
                rows.push(row.into_any_element());
            }
        } else {
            for item in tabs {
                rows.push(self.render_mobile_tab_card(pane_id, active, tab_count, item, cx));
            }
        }

        v_flex()
            .id("mobile-tab-switcher-overlay")
            .test_support()
            .size_full()
            .pt(inset_top)
            .bg(theme.sidebar)
            .child(
                v_flex()
                    .id("mobile-tabs-list")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .p(px(14.))
                    .gap(px(12.))
                    .children(rows),
            )
            .child(self.render_mobile_tabs_bottom_bar(pane_id, active, tab_count, inset_bottom, cx))
            .into_any_element()
    }

    fn render_mobile_tab_card(
        &self,
        pane_id: PaneId,
        active: usize,
        tab_count: usize,
        item: TabCardItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let TabCardItem {
            index,
            title,
            folder,
            snippet,
        } = item;
        let selected = index == active;
        let border_color = if selected {
            theme.primary
        } else {
            theme.border
        };
        let title_label: SharedString = title.into();
        let swipe_dx = self
            .shell
            .mobile_tab_swipe
            .filter(|s| s.index == index)
            .map(|s| f32::from(s.current_x - s.start_x))
            .unwrap_or(0.);
        let card_opacity = if tab_count > 1 && swipe_dx.abs() > 4. {
            (1. - (swipe_dx.abs() / 160.)).clamp(0.25, 1.)
        } else {
            1.
        };

        v_flex()
            .id(ElementId::NamedInteger(
                "mobile-tab-card".into(),
                index as u64,
            ))
            .test_support()
            .flex_1()
            .min_w_0()
            .min_h(px(148.))
            .when(swipe_dx.abs() > 4. && tab_count > 1, |this| {
                this.ml(px(swipe_dx)).opacity(card_opacity)
            })
            .rounded(px(14.))
            .when(selected, |this| this.border_2())
            .when(!selected, |this| this.border_1())
            .border_color(border_color)
            .bg(theme.background)
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, _| {
                    if tab_count > 1 {
                        this.shell.mobile_tab_swipe = Some(MobileTabSwipe {
                            index,
                            start_x: event.position.x,
                            current_x: event.position.x,
                        });
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                let Some(mut swipe) = this.shell.mobile_tab_swipe else {
                    return;
                };
                if swipe.index != index {
                    return;
                }
                if event.pressed_button != Some(MouseButton::Left) {
                    this.shell.mobile_tab_swipe = None;
                    cx.notify();
                    return;
                }
                swipe.current_x = event.position.x;
                this.shell.mobile_tab_swipe = Some(swipe);
                if (swipe.current_x - swipe.start_x).abs() > px(4.) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    let Some(swipe) = this.shell.mobile_tab_swipe.take() else {
                        return;
                    };
                    if swipe.index == index
                        && tab_count > 1
                        && (event.position.x - swipe.start_x).abs() >= px(TAB_SWIPE_CLOSE_THRESHOLD)
                    {
                        this.request_close_tab(pane_id, index, window, cx);
                    }
                    cx.notify();
                }),
            )
            .child(
                h_flex()
                    .w_full()
                    .pl_3()
                    .pr_1()
                    .py_1()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .id(ElementId::NamedInteger(
                                "mobile-tab-open".into(),
                                index as u64,
                            ))
                            .role(Role::Button)
                            .aria_label(title_label.clone())
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .min_h(px(36.))
                            .flex()
                            .items_center()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.shell.mobile_tab_swipe = None;
                                this.shell.mobile_sheet = MobileSheet::None;
                                this.activate_tab(pane_id, index, window, cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(title_label),
                            ),
                    )
                    .when(tab_count > 1, |this| {
                        this.child(
                            mobile_icon_button(
                                ElementId::NamedInteger("mobile-tab-close".into(), index as u64),
                                Icon::new(Lucide::X),
                                px(18.),
                                px(36.),
                            )
                            .tooltip(tr("tabs.close"))
                            .accessibility_label(tr("tabs.close"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.shell.mobile_tab_swipe = None;
                                    this.request_close_tab(pane_id, index, window, cx);
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .child(
                v_flex()
                    .id(ElementId::NamedInteger(
                        "mobile-tab-body".into(),
                        index as u64,
                    ))
                    .flex_1()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.shell.mobile_tab_swipe = None;
                        this.shell.mobile_sheet = MobileSheet::None;
                        this.activate_tab(pane_id, index, window, cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(folder),
                    )
                    .when(!snippet.is_empty(), |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(theme.foreground.opacity(0.75))
                                .truncate()
                                .child(snippet),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_mobile_tabs_bottom_bar(
        &self,
        pane_id: PaneId,
        active: usize,
        tab_count: usize,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let this = cx.entity().downgrade();
        let tabs_label = crate::i18n::count("count.tabs", tab_count);

        h_flex()
            .h(px(56.) + inset_bottom)
            .pb(inset_bottom)
            .px_3()
            .flex_none()
            .items_center()
            .justify_between()
            .bg(theme.background)
            .border_t_1()
            .border_color(theme.border)
            .child(
                mobile_icon_button("mobile-tabs-new", Icon::new(Lucide::Plus), px(24.), px(44.))
                    .tooltip(tr("tabs.new_tab"))
                    .accessibility_label(tr("tabs.new_tab"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.shell.mobile_tab_swipe = None;
                        this.shell.mobile_sheet = MobileSheet::None;
                        this.editing.layout.focus(pane_id);
                        this.new_tab(window, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("mobile-tabs-count")
                    .ghost()
                    .rounded_full()
                    .h(px(44.))
                    .px_4()
                    .accessibility_label(tr("mobile.tab_options"))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(tabs_label)
                            .child(Icon::new(Lucide::ChevronDown).with_size(px(16.))),
                    )
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, cx| {
                        let show_temporary = this.upgrade().is_some_and(|wb| {
                            let wb = wb.read(cx);
                            wb.features.temporary_notes && !wb.is_guest()
                        });
                        let wb = this.clone();
                        menu = menu.item(PopupMenuItem::new(tr("tabs.new_tab")).on_click(
                            move |_, window, cx| {
                                wb.update(cx, |this, cx| {
                                    this.shell.mobile_sheet = MobileSheet::None;
                                    this.editing.layout.focus(pane_id);
                                    this.new_tab(window, cx);
                                })
                                .ok();
                            },
                        ));
                        if show_temporary {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("command.new_temporary_note")).on_click(
                                    move |_, window, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.shell.mobile_sheet = MobileSheet::None;
                                            this.editing.layout.focus(pane_id);
                                            this.open_temporary_note(window, cx);
                                        })
                                        .ok();
                                    },
                                ),
                            );
                        }
                        if tab_count > 1 {
                            let wb = this.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new(tr("tabs.close_others")).on_click(
                                    move |_, window, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.close_other_tabs(pane_id, active, window, cx);
                                            this.shell.mobile_sheet = MobileSheet::None;
                                            cx.notify();
                                        })
                                        .ok();
                                    },
                                ),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("mobile-tabs-done")
                    .ghost()
                    .rounded_full()
                    .h(px(44.))
                    .px_4()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr("mobile.done")),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.shell.mobile_tab_swipe = None;
                        this.shell.mobile_sheet = MobileSheet::None;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }
}
