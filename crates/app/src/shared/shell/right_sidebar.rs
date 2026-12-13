//! Right sidebar panels: outline, bookmarks, outgoing links, and mobile view switchers.

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{LeftView, RightView, SIDEBAR, counts, outline, window_controls};
use crate::i18n::tr;
use crate::shared::theme_parts::{PartName, Themed as _, chain, within};
use crate::shared::workbench::{Hooks, Workbench};
use gpui_kit::assets::IconName as Lucide;

impl<B: Hooks> Workbench<B> {
    /// The right sidebar in place of the document, in a narrow window.
    pub(crate) fn render_narrow_right_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.right_sidebar(true, window, cx)
    }

    pub(super) fn render_right_sidebar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.right_sidebar(false, window, cx)
    }

    pub(super) fn right_sidebar(
        &self,
        full: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let right = self.shell.right;
        // The comments of the focused document, once their view is made.
        let comments = self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document())
            .and(self.comments_view().cloned());
        let mut views = Vec::new();
        if self.core_plugins.outline {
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
        let details = (self.core_plugins.backlinks || self.core_plugins.outgoing_links)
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
        if self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document())
            .is_some()
        {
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
        let header = (!full).then(|| {
            self.sidebar_header(
                "right-views",
                views,
                None,
                px(0.),
                window_controls(window, cx),
                true,
                cx,
            )
        });
        let has_details = details.is_some();
        let has_doc = self
            .editing
            .layout
            .active_tab()
            .and_then(|tab| tab.document())
            .is_some();
        let mobile_pill =
            full.then(|| self.render_mobile_right_view_pill(has_details, has_doc, cx));
        let mobile_footer = full.then(|| self.render_mobile_right_footer(cx)).flatten();
        if let Some(side) = side {
            return self.right_sidebar_frame(full, header, side, mobile_pill, mobile_footer, cx);
        }
        let body = match (right, comments, details) {
            (RightView::Comments, Some(comments), _) => comments.into_any_element(),
            (RightView::Links, _, details)
                if self.core_plugins.backlinks || self.core_plugins.outgoing_links =>
            {
                let mut col = v_flex().w_full().gap_4();
                if self.core_plugins.backlinks
                    && let Some(details) = details
                {
                    col = col.child(details);
                }
                if self.core_plugins.outgoing_links {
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
        self.right_sidebar_frame(full, header, body, mobile_pill, mobile_footer, cx)
    }

    pub(super) fn render_mobile_left_view_pill(&self, cx: &mut Context<Self>) -> AnyElement {
        let left = self.shell.left;
        let current_label: SharedString = match left {
            LeftView::Files => tr("shell.files"),
            LeftView::Search => tr("shell.search"),
            LeftView::Bookmarks => tr("core_plugins.bookmarks"),
            LeftView::Plugin => self
                .own_views()
                .into_iter()
                .find(|own| {
                    own.left
                        && self.shell.left_plugin.as_ref()
                            == Some(&(own.plugin.clone(), own.id.clone()))
                })
                .map(|own| SharedString::from(own.title))
                .unwrap_or_else(|| tr("shell.files")),
        };
        let this = cx.entity().downgrade();
        let bookmarks_on = self.core_plugins.bookmarks;
        let own_views: Vec<_> = self
            .own_views()
            .into_iter()
            .filter(|own| own.left)
            .collect();
        let active_plugin = self.shell.left_plugin.clone();
        h_flex()
            .w_full()
            .flex_none()
            .justify_center()
            .py_2()
            .child(
                Button::new("mobile-left-view-pill")
                    .outline()
                    .rounded_full()
                    .h(px(36.))
                    .px_4()
                    .accessibility_label(tr("mobile.switch_view"))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(current_label)
                            .child(Icon::new(Lucide::ChevronUp).xsmall()),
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
                                PopupMenuItem::new(tr("core_plugins.bookmarks"))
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let right = self.shell.right;
        let current_label: SharedString = match right {
            RightView::Outline => tr("shell.outline"),
            RightView::Links => tr("shell.links"),
            RightView::Comments => tr("comments.title"),
            RightView::Plugin => self
                .own_views()
                .into_iter()
                .find(|own| {
                    own.sidebar
                        && self.shell.right_plugin.as_ref()
                            == Some(&(own.plugin.clone(), own.id.clone()))
                })
                .map(|own| SharedString::from(own.title))
                .unwrap_or_else(|| tr("shell.outline")),
        };
        let this = cx.entity().downgrade();
        let outline_on = self.core_plugins.outline;
        let own_views: Vec<_> = self
            .own_views()
            .into_iter()
            .filter(|own| own.sidebar)
            .collect();
        let active_plugin = self.shell.right_plugin.clone();
        h_flex()
            .w_full()
            .flex_none()
            .justify_center()
            .py_2()
            .child(
                Button::new("mobile-right-view-pill")
                    .outline()
                    .rounded_full()
                    .h(px(36.))
                    .px_4()
                    .accessibility_label(tr("mobile.switch_view"))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(current_label)
                            .child(Icon::new(Lucide::ChevronUp).xsmall()),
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

    pub(super) fn render_mobile_right_footer(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let tab = self
            .editing
            .layout
            .active_tab()
            .filter(|t| t.page.is_some())?;
        let title = self.tab_title(tab);
        let count_line = self.editor.as_ref().map(|editor| {
            let text = editor.read(cx).body().read(cx).value();
            let (words, chars) = counts(&text);
            format!(
                "{}, {}",
                crate::i18n::count("count.words", words),
                crate::i18n::count("count.characters", chars),
            )
        });
        Some(
            v_flex()
                .id("mobile-right-footer")
                .test_support()
                .w_full()
                .flex_none()
                .items_center()
                .px_3()
                .py_2()
                .gap(px(2.))
                .border_t_1()
                .border_color(cx.theme().sidebar_border)
                .child(
                    div()
                        .max_w_full()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .truncate()
                        .child(title),
                )
                .children(count_line.map(|line| {
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(line)
                }))
                .into_any_element(),
        )
    }

    pub(super) fn right_sidebar_frame(
        &self,
        full: bool,
        header: Option<Div>,
        body: AnyElement,
        mobile_pill: Option<AnyElement>,
        mobile_footer: Option<AnyElement>,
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
            .children(mobile_footer)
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
        let text = editor.read(cx).body().read(cx).value();
        let headings = outline(&text);
        if headings.is_empty() {
            return div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("shell.no_headings"))
                .into_any_element();
        }
        let lowest = headings
            .iter()
            .map(|heading| heading.level)
            .min()
            .unwrap_or(1);
        v_flex()
            .id("outline")
            .role(Role::List)
            .aria_label(tr("shell.outline"))
            .size_full()
            .px_2()
            .py_2()
            .overflow_y_scroll()
            .children(headings.into_iter().enumerate().map(|(index, heading)| {
                let editor = editor.clone();
                let line = heading.line;
                div()
                    .id(("outline-heading", index))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(heading.text.clone()))
                    .test_support()
                    .h(rems(1.5625))
                    .flex()
                    .items_center()
                    .pl(rems(0.5 + 1.0625 * (heading.level - lowest) as f32))
                    .pr_2()
                    .rounded(rems(0.5))
                    .text_size(rems(0.8125))
                    .hover(|this| this.bg(cx.theme().sidebar_accent))
                    .child(div().truncate().child(heading.text))
                    .on_click(move |_, window, cx| {
                        editor.update(cx, |editor, cx| editor.go_to_line(line, window, cx));
                    })
            }))
            .into_any_element()
    }

    /// Left-sidebar bookmarks view (`CorePluginId::Bookmarks`).
    pub(super) fn render_bookmarks(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let active_doc = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (ed.workspace(), ed.resource())
        });
        let is_pinned = active_doc.is_some_and(|(w, r)| self.is_bookmarked(w, r));
        let mut col = v_flex()
            .id("bookmarks-list")
            .size_full()
            .px_2()
            .py_2()
            .gap_1()
            .overflow_y_scroll();
        if active_doc.is_some() {
            col = col.child(
                Button::new("bookmark-toggle-current")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(Icon::new(Lucide::Bookmark))
                    .label(if is_pinned {
                        tr("bookmarks.unpin_current")
                    } else {
                        tr("bookmarks.pin_current")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_bookmark_current(window, cx);
                    })),
            );
        }
        if self.bookmarks.is_empty() {
            col = col.child(
                div()
                    .px_2()
                    .py_2()
                    .text_xs()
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
                col = col.child(
                    h_flex()
                        .id(("bookmark-item", index))
                        .w_full()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .h(rems(1.75))
                        .rounded(rems(0.4))
                        .hover(|s| s.bg(cx.theme().sidebar_accent))
                        .child(
                            div()
                                .id(("bookmark-open", index))
                                .flex_1()
                                .min_w_0()
                                .text_size(rems(0.8125))
                                .truncate()
                                .child(title)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.workspace != Some(ws) {
                                        this.select_workspace(ws, cx);
                                    }
                                    this.open_document(res, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("bookmark-remove", index))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_bookmark(ws, res, cx);
                                })),
                        ),
                );
            }
        }
        col.into_any_element()
    }

    /// Outgoing links and unlinked mentions for the active document
    /// (`CorePluginId::OutgoingLinks`).
    pub(super) fn render_outgoing_links(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some((workspace, resource, text)) = self.editor.as_ref().map(|ed| {
            let ed = ed.read(cx);
            (
                ed.workspace(),
                ed.resource(),
                ed.body().read(cx).value().to_string(),
            )
        }) else {
            return div().into_any_element();
        };
        let outgoing = crate::shared::core_plugins::outgoing_links(
            &text,
            workspace,
            resource,
            &self.documents,
        );
        let unlinked = crate::shared::core_plugins::unlinked_mentions(
            &text,
            workspace,
            resource,
            &self.documents,
        );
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
            for (index, doc) in outgoing.into_iter().enumerate() {
                let target = doc.resource;
                let title = if doc.title.trim().is_empty() {
                    tr("workbench.untitled").to_string()
                } else {
                    doc.title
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
                            this.open_document(target, window, cx);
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
            for (index, doc) in unlinked.into_iter().enumerate() {
                let target = doc.resource;
                let title = doc.title.clone();
                let title_for_link = doc.title;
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
                                    this.open_document(target, window, cx);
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
