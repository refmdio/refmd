//! Right sidebar panels: outline, bookmarks, outgoing links, and mobile view switchers.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    LeftView, LinksCache, OutlineCache, OutlineRow, RightView, SIDEBAR, outline, same_shared_str,
    window_controls,
};
use crate::i18n::tr;
use crate::shared::theme_parts::{PartName, Themed as _, chain, within};
use crate::shared::workbench::{Hooks, Workbench};
use gpui_kit::assets::IconName as Lucide;

impl<B: Hooks> Workbench<B> {
    /// The right sidebar drawer in a narrow (mobile) window:
    /// top document title + word/character counts header, middle body,
    /// bottom full-width view switcher bar.
    pub(crate) fn render_narrow_right_sidebar(
        &self,
        inset_top: Pixels,
        inset_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.right_sidebar(true, inset_top, inset_bottom, window, cx)
    }

    pub(super) fn render_right_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.right_sidebar(false, px(0.), px(0.), window, cx)
    }

    pub(super) fn right_sidebar(
        &self,
        full: bool,
        inset_top: Pixels,
        inset_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let right = self.shell.right;
        // The comments of the focused document, once their view is made.
        let comments = self.focused_document().and(self.comments_view().cloned());
        let mut views = Vec::new();
        if self.features.outline {
            views.push((
                Self::view_button(
                    "view-outline",
                    Icon::new(Lucide::ListTree),
                    tr("shell.outline"),
                    right == RightView::Outline,
                    |this, _, cx| this.show_right_view(RightView::Outline, cx),
                    cx,
                ),
                right == RightView::Outline,
            ));
        }
        let details = (self.features.backlinks || self.features.outgoing_links)
            .then(|| {
                self.shell
                    .details
                    .as_ref()
                    .filter(|(document, _)| {
                        self.editor.as_ref().is_some_and(|editor| {
                            let editor = editor.read(cx);
                            *document == (editor.workspace(), editor.resource())
                        })
                    })
                    .map(|(_, view)| view.clone())
            })
            .flatten();
        if details.is_some() {
            views.push((
                Self::view_button(
                    "view-links",
                    Icon::new(Lucide::Link),
                    tr("shell.links"),
                    right == RightView::Links,
                    |this, _, cx| this.show_right_view(RightView::Links, cx),
                    cx,
                ),
                right == RightView::Links,
            ));
        }
        if self.focused_document().is_some() {
            views.push((
                Self::view_button(
                    "view-comments",
                    Icon::new(Lucide::MessageSquare),
                    tr("comments.title"),
                    right == RightView::Comments,
                    |this, window, cx| this.show_comments(window, cx),
                    cx,
                ),
                right == RightView::Comments,
            ));
        }
        // The plugins' views that show in the sidebar.
        for own in self.own_views().into_iter().filter(|own| own.sidebar) {
            let selected = right == RightView::Plugin
                && self.shell.right_plugin.as_ref() == Some(&(own.plugin.clone(), own.id.clone()));
            let id = SharedString::from(format!("view-plugin-{}-{}", own.plugin, own.id));
            let (label, icon) = (SharedString::from(own.title.clone()), own.icon.icon());
            views.push((
                Self::view_button(
                    id,
                    icon,
                    label,
                    selected,
                    move |this, window, cx| this.open_own_view(&own, window, cx),
                    cx,
                ),
                selected,
            ));
        }
        let side = (right == RightView::Plugin)
            .then(|| self.render_side_view(cx))
            .flatten();
        let header: Option<AnyElement> = if full {
            Some(self.render_mobile_right_header(inset_top, cx))
        } else {
            Some(
                self.sidebar_header(
                    "right-views",
                    views,
                    None,
                    px(0.),
                    window_controls(window, cx),
                    true,
                    cx,
                )
                .into_any_element(),
            )
        };
        let has_details = details.is_some();
        let has_doc = self.focused_document().is_some();
        let mobile_pill = full
            .then(|| self.render_mobile_right_view_pill(has_details, has_doc, inset_bottom, cx));
        if let Some(side) = side {
            return self.right_sidebar_frame(full, header, side, mobile_pill, cx);
        }
        let body = match (right, comments, details) {
            (RightView::Comments, Some(comments), _) => comments.into_any_element(),
            (RightView::Links, _, details)
                if self.features.backlinks || self.features.outgoing_links =>
            {
                let mut col = v_flex().w_full().gap_4();
                if self.features.backlinks
                    && let Some(details) = details
                {
                    col = col.child(details);
                }
                if self.features.outgoing_links {
                    col = col.child(self.render_outgoing_links(cx));
                }
                div()
                    .id("links-view")
                    .size_full()
                    .overflow_y_scroll()
                    .p_3()
                    .child(col)
                    .into_any_element()
            }
            _ => self.render_outline(cx),
        };
        let _ = window;
        self.right_sidebar_frame(full, header, body, mobile_pill, cx)
    }

    pub(super) fn render_mobile_left_view_pill(
        &self,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let left = self.shell.left;
        let (current_icon, current_label): (Icon, SharedString) = match left {
            LeftView::Files => (Icon::new(Lucide::Files), tr("shell.files")),
            LeftView::Search => (Icon::new(Lucide::Search), tr("shell.search")),
            LeftView::Bookmarks => (Icon::new(Lucide::Bookmark), tr("features.bookmarks")),
            LeftView::Plugin => self
                .own_views()
                .into_iter()
                .find(|own| {
                    own.left
                        && self.shell.left_plugin.as_ref()
                            == Some(&(own.plugin.clone(), own.id.clone()))
                })
                .map(|own| (own.icon.icon(), SharedString::from(own.title)))
                .unwrap_or_else(|| (Icon::new(Lucide::Files), tr("shell.files"))),
        };
        let this = cx.entity().downgrade();
        let bookmarks_on = self.features.bookmarks;
        let own_views: Vec<_> = self
            .own_views()
            .into_iter()
            .filter(|own| own.left)
            .collect();
        let active_plugin = self.shell.left_plugin.clone();
        let bottom_pad = inset_bottom.max(px(12.));
        div()
            .w_full()
            .flex_none()
            .px_3()
            .pt_2()
            .pb(bottom_pad)
            .child(
                Button::new("mobile-left-view-pill")
                    .outline()
                    .w_full()
                    .h(px(52.))
                    .px_4()
                    .rounded(px(26.))
                    .bg(theme.background)
                    .accessibility_label(tr("mobile.switch_view"))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .child(current_icon.with_size(px(20.)).text_color(theme.foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(current_label),
                            )
                            .child(
                                Icon::new(Lucide::ChevronsUpDown)
                                    .with_size(px(18.))
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                        let wb = this.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr("shell.files"))
                                .checked(left == LeftView::Files)
                                .on_click(move |_, _, cx| {
                                    wb.update(cx, |this, cx| {
                                        this.show_left_view(LeftView::Files, cx)
                                    })
                                    .ok();
                                }),
                        );
                        let wb = this.clone();
                        menu = menu.item(
                            PopupMenuItem::new(tr("shell.search"))
                                .checked(left == LeftView::Search)
                                .on_click(move |_, window, cx| {
                                    wb.update(cx, |this, cx| {
                                        this.show_left_view(LeftView::Search, cx);
                                        this.search
                                            .update(cx, |search, cx| search.focus(window, cx));
                                    })
                                    .ok();
                                }),
                        );
                        if bookmarks_on {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("features.bookmarks"))
                                    .checked(left == LeftView::Bookmarks)
                                    .on_click(move |_, _, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.show_left_view(LeftView::Bookmarks, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        for own in own_views.clone() {
                            let selected = left == LeftView::Plugin
                                && active_plugin.as_ref()
                                    == Some(&(own.plugin.clone(), own.id.clone()));
                            let wb = this.clone();
                            let title = SharedString::from(own.title.clone());
                            menu = menu.item(PopupMenuItem::new(title).checked(selected).on_click(
                                move |_, window, cx| {
                                    let own = own.clone();
                                    wb.update(cx, |this, cx| this.open_own_view(&own, window, cx))
                                        .ok();
                                },
                            ));
                        }
                        menu
                    }),
            )
            .into_any_element()
    }

    pub(super) fn render_mobile_right_view_pill(
        &self,
        has_details: bool,
        has_doc: bool,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let right = self.shell.right;
        let (current_icon, current_label): (Icon, SharedString) = match right {
            RightView::Outline => (Icon::new(Lucide::ListTree), tr("shell.outline")),
            RightView::Links => (Icon::new(Lucide::Link), tr("shell.links")),
            RightView::Comments => (Icon::new(Lucide::MessageSquare), tr("comments.title")),
            RightView::Plugin => self
                .own_views()
                .into_iter()
                .find(|own| {
                    own.sidebar
                        && self.shell.right_plugin.as_ref()
                            == Some(&(own.plugin.clone(), own.id.clone()))
                })
                .map(|own| (own.icon.icon(), SharedString::from(own.title)))
                .unwrap_or_else(|| (Icon::new(Lucide::ListTree), tr("shell.outline"))),
        };
        let this = cx.entity().downgrade();
        let outline_on = self.features.outline;
        let own_views: Vec<_> = self
            .own_views()
            .into_iter()
            .filter(|own| own.sidebar)
            .collect();
        let active_plugin = self.shell.right_plugin.clone();
        let bottom_pad = inset_bottom.max(px(12.));
        div()
            .w_full()
            .flex_none()
            .px_3()
            .pt_2()
            .pb(bottom_pad)
            .child(
                Button::new("mobile-right-view-pill")
                    .outline()
                    .w_full()
                    .h(px(52.))
                    .px_4()
                    .rounded(px(26.))
                    .bg(theme.background)
                    .accessibility_label(tr("mobile.switch_view"))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .child(current_icon.with_size(px(20.)).text_color(theme.foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(current_label),
                            )
                            .child(
                                Icon::new(Lucide::ChevronsUpDown)
                                    .with_size(px(18.))
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                        if outline_on {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("shell.outline"))
                                    .checked(right == RightView::Outline)
                                    .on_click(move |_, _, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.show_right_view(RightView::Outline, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        if has_details {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("shell.links"))
                                    .checked(right == RightView::Links)
                                    .on_click(move |_, _, cx| {
                                        wb.update(cx, |this, cx| {
                                            this.show_right_view(RightView::Links, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        if has_doc {
                            let wb = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tr("comments.title"))
                                    .checked(right == RightView::Comments)
                                    .on_click(move |_, window, cx| {
                                        wb.update(cx, |this, cx| this.show_comments(window, cx))
                                            .ok();
                                    }),
                            );
                        }
                        for own in own_views.clone() {
                            let selected = right == RightView::Plugin
                                && active_plugin.as_ref()
                                    == Some(&(own.plugin.clone(), own.id.clone()));
                            let wb = this.clone();
                            let title = SharedString::from(own.title.clone());
                            menu = menu.item(PopupMenuItem::new(title).checked(selected).on_click(
                                move |_, window, cx| {
                                    let own = own.clone();
                                    wb.update(cx, |this, cx| this.open_own_view(&own, window, cx))
                                        .ok();
                                },
                            ));
                        }
                        menu
                    }),
            )
            .into_any_element()
    }

    pub(super) fn render_mobile_right_header(
        &self,
        inset_top: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let tab = self
            .editing
            .layout
            .active_tab()
            .filter(|t| t.page.is_some());
        let title = tab
            .map(|tab| self.tab_title(tab))
            .unwrap_or_else(|| tr("shell.right_sidebar").to_string());
        let count_line = self.active_document_counts(cx).map(|(words, chars)| {
            format!(
                "{}, {}",
                crate::i18n::count("count.words", words),
                crate::i18n::count("count.characters", chars),
            )
        });
        let close_drawer = Button::new(if self.shell.right_open {
            "toggle-right-sidebar"
        } else {
            "mobile-right-drawer-close"
        })
        .ghost()
        .rounded_full()
        .w(px(44.))
        .h(px(44.))
        .p_0()
        .child(Icon::new(Lucide::PanelRightClose).with_size(px(22.)))
        .tooltip(tr("shell.close_right"))
        .accessibility_label(tr("shell.close_right"))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_right_sidebar(cx)));
        h_flex()
            .id("mobile-right-header")
            .test_support()
            .w_full()
            .flex_none()
            .pt(inset_top + px(12.))
            .pb(px(10.))
            .pl(px(16.))
            .pr(px(8.))
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.sidebar_border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .max_w_full()
                            .text_size(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(title),
                    )
                    .children(count_line.map(|line| {
                        div()
                            .text_size(px(13.))
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(line)
                    })),
            )
            .child(close_drawer)
            .into_any_element()
    }

    pub(super) fn right_sidebar_frame(
        &self,
        full: bool,
        header: Option<AnyElement>,
        body: AnyElement,
        mobile_pill: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id("right-sidebar")
            .test_support()
            .role(Role::Complementary)
            .aria_label(tr("shell.right_sidebar"))
            .when(full, |this| this.w_full())
            .when(!full, |this| this.w(rems(SIDEBAR)).flex_none())
            .h_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .border_l_1()
            .border_color(cx.theme().sidebar_border)
            .themed(
                &within(
                    &chain(&["window"]),
                    PartName::new("sidebar").attribute("side", "right"),
                ),
                cx,
            )
            .children(header)
            .child(div().flex_1().min_h_0().child(body))
            .children(mobile_pill)
            .into_any_element()
    }

    /// The headings of the active document, each moving its caret there.
    pub(super) fn render_outline(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.editor.clone() else {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_headings"))
                .into_any_element();
        };
        let (doc, text) = {
            let ed = editor.read(cx);
            ((ed.workspace(), ed.resource()), ed.body().read(cx).value())
        };
        let (lowest, rows) = {
            let (hit, prev_doc) = {
                let borrow = self.shell.outline_cache.borrow();
                let prev_doc = borrow.as_ref().map(|c| c.doc);
                let hit = borrow
                    .as_ref()
                    .filter(|c| c.doc == doc && same_shared_str(&c.text, &text))
                    .map(|c| (c.lowest, std::rc::Rc::clone(&c.rows)));
                (hit, prev_doc)
            };
            match hit {
                Some(cached) => cached,
                None => {
                    let parsed = outline(&text);
                    let lowest = parsed.iter().map(|h| h.level).min().unwrap_or(1);
                    let rows: std::rc::Rc<[OutlineRow]> = parsed
                        .into_iter()
                        .map(|h| OutlineRow {
                            level: h.level,
                            line: h.line,
                            text: SharedString::from(h.text),
                        })
                        .collect::<Vec<_>>()
                        .into();
                    if prev_doc != Some(doc) {
                        self.shell
                            .outline_scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                    }
                    *self.shell.outline_cache.borrow_mut() = Some(OutlineCache {
                        doc,
                        text,
                        lowest,
                        rows: std::rc::Rc::clone(&rows),
                    });
                    (lowest, rows)
                }
            }
        };
        if rows.is_empty() {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_headings"))
                .into_any_element();
        }
        let narrow = self.shell.narrow;
        let wb = cx.entity().downgrade();
        let count = rows.len();
        div()
            .id("outline")
            .role(Role::List)
            .aria_label(tr("shell.outline"))
            .test_support()
            .size_full()
            .child(
                uniform_list("outline-list", count, move |range, _window, cx| {
                    let accent = cx.theme().sidebar_accent;
                    range
                        .filter_map(|index| {
                            let heading = rows.get(index)?;
                            let editor = editor.clone();
                            let wb = wb.clone();
                            let line = heading.line;
                            let heading_text = heading.text.clone();
                            let item = div()
                                .id(("outline-heading", index))
                                .role(Role::ListItem)
                                .aria_label(heading_text.clone())
                                .test_support()
                                .w_full()
                                .h(if narrow { rems(2.625) } else { rems(1.5625) })
                                .flex()
                                .items_center()
                                .pl(rems(
                                    (if narrow { 0.75 } else { 0.5 })
                                        + (if narrow { 1.125 } else { 1.0625 })
                                            * (heading.level - lowest) as f32,
                                ))
                                .pr_2()
                                .rounded(if narrow { rems(0.625) } else { rems(0.5) })
                                .text_size(if narrow { rems(0.9375) } else { rems(0.8125) })
                                .hover(move |this| this.bg(accent))
                                .child(div().truncate().child(heading_text))
                                .on_click(move |_, window, cx| {
                                    editor.update(cx, |editor, cx| {
                                        editor.go_to_line(line, window, cx)
                                    });
                                    if narrow {
                                        wb.update(cx, |this, cx| {
                                            this.shell.right_open = false;
                                            cx.notify();
                                        })
                                        .ok();
                                    }
                                });
                            Some(if narrow {
                                div().w_full().pb(px(2.)).child(item).into_any_element()
                            } else {
                                item.into_any_element()
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.shell.outline_scroll)
                .size_full()
                .when(narrow, |this| this.px_3().py_2())
                .when(!narrow, |this| this.px_2().py_2()),
            )
            .into_any_element()
    }

    /// Left-sidebar bookmarks view (`FeatureId::Bookmarks`).
    pub(super) fn render_bookmarks(&self, cx: &mut Context<Self>) -> AnyElement {
        let narrow = self.shell.narrow;
        let muted = cx.theme().muted_foreground;
        let active_doc = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (ed.workspace(), ed.resource())
        });
        let is_pinned = active_doc.is_some_and(|(w, r)| self.is_bookmarked(w, r));
        let mut col = v_flex()
            .id("bookmarks-list")
            .size_full()
            .when(narrow, |this| this.px_3().py_2().gap_1p5())
            .when(!narrow, |this| this.px_2().py_2().gap_1())
            .overflow_y_scroll();
        if active_doc.is_some() {
            let label = if is_pinned {
                tr("bookmarks.unpin_current")
            } else {
                tr("bookmarks.pin_current")
            };
            let btn = if narrow {
                Button::new("bookmark-toggle-current")
                    .outline()
                    .w_full()
                    .h(px(44.))
                    .rounded(px(12.))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_size(px(15.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(Icon::new(Lucide::Bookmark).with_size(px(18.)))
                            .child(label),
                    )
            } else {
                Button::new("bookmark-toggle-current")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(Icon::new(Lucide::Bookmark))
                    .label(label)
            };
            col = col.child(btn.on_click(cx.listener(|this, _, window, cx| {
                this.toggle_bookmark_current(window, cx);
            })));
        }
        if self.bookmarks.is_empty() {
            col = col.child(
                div()
                    .px_2()
                    .py_2()
                    .when(narrow, |this| this.text_sm())
                    .when(!narrow, |this| this.text_xs())
                    .text_color(muted)
                    .child(tr("bookmarks.empty")),
            );
        } else {
            for (index, bookmark) in self.bookmarks.iter().enumerate() {
                let ws = bookmark.workspace;
                let res = bookmark.resource;
                let title = if bookmark.title.trim().is_empty() {
                    tr("workbench.untitled").to_string()
                } else {
                    bookmark.title.clone()
                };
                let remove = if narrow {
                    Button::new(("bookmark-remove", index))
                        .ghost()
                        .rounded_full()
                        .w(px(40.))
                        .h(px(40.))
                        .p_0()
                        .child(Icon::new(IconName::Close).with_size(px(18.)))
                } else {
                    Button::new(("bookmark-remove", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                };
                col = col.child(
                    h_flex()
                        .id(("bookmark-item", index))
                        .w_full()
                        .items_center()
                        .gap_1()
                        .when(narrow, |this| {
                            this.pl_3().pr_1().h(px(44.)).rounded(px(10.))
                        })
                        .when(!narrow, |this| this.px_2().h(rems(1.75)).rounded(rems(0.4)))
                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                        .child(
                            div()
                                .id(("bookmark-open", index))
                                .flex_1()
                                .min_w_0()
                                .text_size(if narrow { rems(0.9375) } else { rems(0.8125) })
                                .truncate()
                                .child(title)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.workspace == Some(ws) {
                                        this.open_in_new_tab(res, window, cx);
                                    } else {
                                        this.open_item_in_new_tab(ws, res, window, cx);
                                    }
                                    if narrow {
                                        this.sidebar_open = false;
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(remove.on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_bookmark(ws, res, cx);
                        }))),
                );
            }
        }
        col.into_any_element()
    }

    /// Outgoing links and unlinked mentions for the active document
    /// (`FeatureId::OutgoingLinks`).
    pub(super) fn render_outgoing_links(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some((workspace, resource, text)) = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (ed.workspace(), ed.resource(), ed.body().read(cx).value())
        }) else {
            return div().into_any_element();
        };
        let docs_hash = self.documents_hash();
        let (outgoing, unlinked) = {
            let doc = (workspace, resource);
            let hit = self
                .shell
                .links_cache
                .borrow()
                .as_ref()
                .filter(|c| {
                    c.doc == doc && c.docs_hash == docs_hash && same_shared_str(&c.text, &text)
                })
                .map(|c| {
                    (
                        std::rc::Rc::clone(&c.outgoing),
                        std::rc::Rc::clone(&c.unlinked),
                    )
                });
            match hit {
                Some(pair) => pair,
                None => {
                    let out: std::rc::Rc<[_]> = crate::shared::features::outgoing_links(
                        &text,
                        workspace,
                        resource,
                        &self.documents,
                    )
                    .into();
                    let unl: std::rc::Rc<[_]> = crate::shared::features::unlinked_mentions(
                        &text,
                        workspace,
                        resource,
                        &self.documents,
                    )
                    .into();
                    *self.shell.links_cache.borrow_mut() = Some(LinksCache {
                        doc,
                        docs_hash,
                        text,
                        outgoing: std::rc::Rc::clone(&out),
                        unlinked: std::rc::Rc::clone(&unl),
                    });
                    (out, unl)
                }
            }
        };
        let mut out_section = v_flex()
            .gap_1p5()
            .child(crate::shared::workbench::section_heading(
                "heading-outgoing",
                tr("outgoing.title"),
            ));
        if outgoing.is_empty() {
            out_section =
                out_section.child(div().text_xs().text_color(muted).child(tr("outgoing.none")));
        } else {
            for (index, doc) in outgoing.iter().enumerate() {
                let target = doc.resource;
                let title = if doc.title.trim().is_empty() {
                    tr("workbench.untitled").to_string()
                } else {
                    doc.title.clone()
                };
                out_section = out_section.child(
                    div()
                        .id(("outgoing-link", index))
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded(rems(0.4))
                        .text_size(rems(0.8125))
                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                        .child(div().truncate().child(title))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_in_new_tab(target, window, cx);
                        })),
                );
            }
        }
        let mut unlinked_section =
            v_flex()
                .gap_1p5()
                .child(crate::shared::workbench::section_heading(
                    "heading-unlinked",
                    tr("outgoing.unlinked_title"),
                ));
        if unlinked.is_empty() {
            unlinked_section = unlinked_section.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("outgoing.unlinked_none")),
            );
        } else {
            for (index, doc) in unlinked.iter().enumerate() {
                let target = doc.resource;
                let title = doc.title.clone();
                let title_for_link = doc.title.clone();
                unlinked_section = unlinked_section.child(
                    h_flex()
                        .id(("unlinked-mention", index))
                        .w_full()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .rounded(rems(0.4))
                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                        .child(
                            div()
                                .id(("unlinked-open", index))
                                .flex_1()
                                .min_w_0()
                                .text_size(rems(0.8125))
                                .truncate()
                                .child(title)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_in_new_tab(target, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("unlinked-link-btn", index))
                                .ghost()
                                .xsmall()
                                .label(tr("outgoing.link_action"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.link_unlinked_mention(
                                        workspace,
                                        target,
                                        &title_for_link,
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                );
            }
        }
        v_flex()
            .w_full()
            .gap_4()
            .child(out_section)
            .child(unlinked_section)
            .into_any_element()
    }
}
