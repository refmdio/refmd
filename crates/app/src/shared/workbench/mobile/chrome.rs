//! Mobile top header bar, status strip, and bottom floating pill navigation bar.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{Icon, IconName, Selectable as _, h_flex, v_flex};

use super::super::*;
use super::mobile_icon_button;
use crate::shared::commands::Command;
use crate::shared::layout::{Mode, PaneId, Tab};
use crate::shared::shell::MobileSheet;

impl<B: Hooks> Workbench<B> {
    /// Compact status strip shown beneath the mobile top bar whenever the
    /// client is not online (connecting / offline / signed out / revoked) or
    /// actively uploading encrypted attachments.
    pub(super) fn render_mobile_status_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let uploading: Option<SharedString> = self
            .uploading_attachment
            .as_ref()
            .map(|u| {
                if u.total > 1 {
                    tr_with(
                        "attach.uploading",
                        &[
                            ("name", u.name.as_str()),
                            ("current", &u.current.to_string()),
                            ("total", &u.total.to_string()),
                        ],
                    )
                } else {
                    tr_with("attach.uploading_single", &[("name", u.name.as_str())])
                }
            })
            .or_else(|| {
                self.plugin_progress
                    .as_ref()
                    .map(|(_, p)| p.display_label().into())
            });
        let status_info: Option<(SharedString, Hsla, Hsla, bool)> = match &self.status {
            Status::Online if self.is_syncing() => Some((
                tr("status.syncing"),
                theme.muted,
                theme.muted_foreground,
                true,
            )),
            Status::Online => None,
            Status::Connecting => Some((
                tr("status.connecting"),
                theme.muted,
                theme.muted_foreground,
                true,
            )),
            Status::Offline(_) => Some((
                tr("status.offline"),
                theme.warning.opacity(0.16),
                theme.warning_foreground,
                false,
            )),
            Status::SignedOut | Status::Revoked => Some((
                tr("status.signed_out"),
                theme.danger.opacity(0.14),
                theme.danger,
                false,
            )),
        };
        if uploading.is_none() && status_info.is_none() {
            return None;
        }
        let mut strip = v_flex().w_full().flex_none();
        if let Some((label, bg, fg, is_loading)) = status_info {
            strip = strip.child(
                h_flex()
                    .id("mobile-status-banner")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .bg(bg)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .text_color(fg)
                            .child(if is_loading {
                                gpui_kit::component::spinner::Spinner::new()
                                    .xsmall()
                                    .color(fg)
                                    .into_any_element()
                            } else {
                                Icon::new(if matches!(self.status, Status::Offline(_)) {
                                    IconName::TriangleAlert
                                } else {
                                    IconName::CircleAlert
                                })
                                .size(px(13.))
                                .into_any_element()
                            })
                            .child(label),
                    )
                    .when(matches!(self.status, Status::SignedOut), |this| {
                        this.child(
                            Button::new("mobile-sign-in-again")
                                .ghost()
                                .xsmall()
                                .label(tr("status.signed_out"))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(WorkbenchEvent::SignInAgain);
                                })),
                        )
                    }),
            );
        }
        if let Some(upload_label) = uploading {
            strip = strip.child(
                h_flex()
                    .id("mobile-uploading-banner")
                    .test_support()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .bg(theme.muted)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(
                        gpui_kit::component::spinner::Spinner::new()
                            .xsmall()
                            .color(theme.primary),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(upload_label)),
            );
        }
        Some(strip.into_any_element())
    }

    /// Single mobile header bar (44px on phones, 52px on compact tablets):
    /// `[Left Drawer]   Title   [Edit/Read] [More …] [Right Drawer]`
    pub(super) fn render_mobile_top_bar(
        &self,
        left_open: bool,
        right_open: bool,
        bar_height: Pixels,
        inset_top: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let pane_id = self.editing.layout.focused;
        let pane = self.editing.layout.pane(pane_id);
        let tab = pane
            .and_then(|pane| pane.active_tab())
            .filter(|tab| tab.page.is_some())
            .cloned();
        let can_close_tab = pane.is_some_and(|pane| pane.tabs.len() > 1);

        let scratch_id = tab
            .as_ref()
            .filter(|tab| tab.is_scratch())
            .and_then(Tab::document)
            .map(|(_, res)| res);
        let mode = tab.as_ref().map(|tab| tab.mode);
        let open_doc = tab
            .as_ref()
            .and_then(Tab::document)
            .and_then(|(ws, res)| self.editing.open.get(&(pane_id, ws, res)));
        let typed = open_doc.is_some_and(|open| open.kind.is_some() && !open.as_text);
        let reading = mode == Some(Mode::Preview);

        let show_inline_markdown_title =
            !left_open && !right_open && !typed && scratch_id.is_none() && open_doc.is_some();
        let title = if show_inline_markdown_title {
            String::new()
        } else if let Some(tab) = &tab {
            self.tab_title(tab)
        } else {
            self.workspace
                .map(|ws| self.workspace_name(ws).to_string())
                .unwrap_or_else(|| tr("tabs.new_tab").to_string())
        };

        let view_switch = (!left_open && !right_open && tab.is_some() && !typed).then(|| {
            let label = if reading {
                tr("tabs.current_reading")
            } else {
                tr("tabs.current_editing")
            };
            mobile_icon_button(
                ElementId::NamedInteger("toggle-reading".into(), u64::from(pane_id.0)),
                if reading {
                    Icon::new(Lucide::Pencil)
                } else {
                    Icon::new(Lucide::BookOpen)
                },
                px(22.),
                px(44.),
            )
            .tooltip(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.editing.layout.focus(pane_id);
                this.toggle_preview_mode(window, cx);
            }))
        });

        let more = (!left_open && !right_open)
            .then_some(tab.as_ref())
            .flatten()
            .map(|tab| self.render_mobile_document_menu(pane_id, tab, can_close_tab, cx));

        let sidebar_label = if left_open {
            tr("shell.close_left")
        } else {
            tr("shell.open_left")
        };
        let controls = crate::shared::shell::window_controls(window, cx);
        let has_controls = controls.is_some();

        h_flex()
            .id("mobile-top-bar")
            .h(bar_height + inset_top)
            .pt(inset_top)
            .flex_none()
            .pl(px(6.) + crate::shared::shell::macos_header_left_inset(false))
            .when(!has_controls, |this| this.pr(px(6.)))
            .gap(px(2.))
            .bg(theme.background)
            .when(!show_inline_markdown_title, |this| {
                this.border_b_1().border_color(theme.border)
            })
            .items_center()
            .child(
                mobile_icon_button(
                    if left_open {
                        "toggle-sidebar-underlay"
                    } else {
                        "toggle-sidebar"
                    },
                    Icon::new(if left_open {
                        Lucide::PanelLeftClose
                    } else {
                        Lucide::PanelLeft
                    }),
                    px(22.),
                    px(44.),
                )
                .tooltip(sidebar_label.clone())
                .accessibility_label(sidebar_label)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_left_sidebar(cx))),
            )
            .child(
                div()
                    .id("mobile-top-title")
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(!title.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .truncate()
                                .child(title),
                        )
                    }),
            )
            .children(view_switch)
            .children(more)
            .child(self.right_toggle(cx))
            .children(controls)
            .into_any_element()
    }

    fn render_mobile_document_menu(
        &self,
        pane_id: PaneId,
        tab: &Tab,
        can_close_tab: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<B> {
        let scratch_id = tab
            .is_scratch()
            .then(|| tab.document().map(|(_, res)| res))
            .flatten();
        let scratch_ttl = scratch_id.and_then(|id| self.scratch_note(id).map(|note| note.ttl));
        let can_save_scratch = self.workspace.is_some_and(|ws| self.can_edit_in(ws));
        let mode = Some(tab.mode);
        let open_doc = tab
            .document()
            .and_then(|(ws, res)| self.editing.open.get(&(pane_id, ws, res)));
        let typed = open_doc.is_some_and(|open| open.kind.is_some() && !open.as_text);
        let text_toggle =
            open_doc.and_then(|open| Some((open.as_text, self.type_name(open.kind.as_deref()?))));

        let this = cx.entity().downgrade();
        let plugin_actions = self.plugin_document_actions(cx);
        let doc_id = tab.document();
        let can_share = !self.is_guest() && doc_id.is_some();

        mobile_icon_button(
            "document-menu",
            Icon::new(IconName::EllipsisVertical),
            px(22.),
            px(44.),
        )
        .tooltip(tr("tabs.document_menu"))
        .accessibility_label(tr("tabs.document_menu"))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
            if can_close_tab {
                let wb = this.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new(tr("common.close")).on_click(move |_, window, cx| {
                            wb.update(cx, |this, cx| {
                                this.editing.layout.focus(pane_id);
                                this.run_command(Command::CloseTab, window, cx);
                            })
                            .ok();
                        }),
                    )
                    .separator();
            }
            if let Some((as_text, name)) = text_toggle.clone() {
                let label = if as_text {
                    tr_with("tabs.open_as_type", &[("type", &name)])
                } else {
                    tr("tabs.open_as_markdown")
                };
                let wb = this.clone();
                menu = menu
                    .item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        wb.update(cx, |this, cx| {
                            this.editing.layout.focus(pane_id);
                            this.show_as_text(pane_id, !as_text, window, cx);
                        })
                        .ok();
                    }))
                    .separator();
            }
            if !typed {
                let wb = this.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("tabs.mode_source"))
                        .checked(mode == Some(Mode::Source))
                        .on_click(move |_, window, cx| {
                            wb.update(cx, |this, cx| {
                                this.editing.layout.focus(pane_id);
                                this.set_mode(Mode::Source, window, cx);
                            })
                            .ok();
                        }),
                );
                let wb = this.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("tabs.mode_preview"))
                        .checked(mode == Some(Mode::Preview))
                        .on_click(move |_, window, cx| {
                            wb.update(cx, |this, cx| {
                                this.editing.layout.focus(pane_id);
                                this.set_mode(Mode::Preview, window, cx);
                            })
                            .ok();
                        }),
                );
                let wb = this.clone();
                menu = menu
                    .item(
                        PopupMenuItem::new(tr("tabs.mode_rendered"))
                            .checked(mode == Some(Mode::Rendered))
                            .on_click(move |_, window, cx| {
                                wb.update(cx, |this, cx| {
                                    this.editing.layout.focus(pane_id);
                                    this.set_mode(Mode::Rendered, window, cx);
                                })
                                .ok();
                            }),
                    )
                    .separator();
            }
            if let Some(scratch_res) = scratch_id {
                if can_save_scratch {
                    let wb = this.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr("scratch.save_to_workspace")).on_click(
                            move |_, window, cx| {
                                wb.update(cx, |this, cx| {
                                    this.save_scratch_to_workspace(scratch_res, window, cx);
                                })
                                .ok();
                            },
                        ),
                    );
                }
                menu = menu.separator();
                for ttl in crate::shared::scratch::ScratchTtl::ALL {
                    let wb = this.clone();
                    menu = menu.item(
                        PopupMenuItem::new(ttl.label())
                            .checked(scratch_ttl == Some(ttl))
                            .on_click(move |_, _, cx| {
                                wb.update(cx, |this, cx| {
                                    this.set_scratch_ttl(scratch_res, ttl, cx);
                                })
                                .ok();
                            }),
                    );
                }
                return menu;
            }
            if can_share && let Some(document) = doc_id {
                let wb = this.clone();
                menu = menu.item(PopupMenuItem::new(tr("tree.share")).on_click(
                    move |_, window, cx| {
                        wb.update(cx, |this, cx| {
                            this.open_share_dialog(document, window, cx);
                        })
                        .ok();
                    },
                ));
            }
            let menu = B::document_menu(&this, menu, window, cx);
            Workbench::<B>::with_plugin_actions(&this, menu, &plugin_actions)
        })
    }

    /// 54px floating pill bottom navigation bar with 48x48px touch targets (24px icons):
    /// `‹` (Back) · `›` (Forward) · `Search` (Quick Switcher) · `+` (New tab) · `[N]` (Tabs) · `≡` (Menu)
    pub(super) fn render_mobile_nav_bar(
        &self,
        inset_bottom: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let pane_id = self.editing.layout.focused;
        let pane = self.editing.layout.pane(pane_id);
        let (can_back, can_forward) = pane
            .and_then(|pane| pane.active_tab())
            .map_or((false, false), |tab| {
                (!tab.back.is_empty(), !tab.forward.is_empty())
            });
        let tab_count = pane.map_or(1, |pane| pane.tabs.len().max(1));
        let count_text = if tab_count > 99 {
            "99+".to_owned()
        } else {
            tab_count.to_string()
        };

        let tabs_active = self.shell.mobile_sheet == MobileSheet::Tabs;
        let ribbon_active = self.shell.mobile_sheet == MobileSheet::Ribbon;

        let tab_badge_color = if tabs_active {
            theme.primary
        } else {
            theme.foreground
        };

        let bottom_pad = inset_bottom.max(px(12.));

        div()
            .w_full()
            .flex_none()
            .px(px(12.))
            .pt(px(4.))
            .pb(bottom_pad)
            .bg(theme.background)
            .flex()
            .justify_center()
            .child(
                h_flex()
                    .id("mobile-bottom-bar")
                    .role(Role::Toolbar)
                    .aria_label(tr("mobile.navigation"))
                    .test_support()
                    .w_full()
                    .max_w(px(336.))
                    .h(px(54.))
                    .px(px(6.))
                    .rounded(px(27.))
                    .bg(theme.sidebar)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_lg()
                    .items_center()
                    .justify_around()
                    .child(
                        div().flex_1().flex().justify_center().child(
                            mobile_icon_button(
                                "mobile-nav-back",
                                Icon::new(Lucide::ChevronLeft),
                                px(24.),
                                px(48.),
                            )
                            .disabled(!can_back)
                            .tooltip(tr("tabs.go_back"))
                            .accessibility_label(tr("tabs.go_back"))
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.sidebar_open = false;
                                    this.shell.right_open = false;
                                    this.shell.mobile_sheet = MobileSheet::None;
                                    this.go_back(window, cx);
                                },
                            )),
                        ),
                    )
                    .child(
                        div().flex_1().flex().justify_center().child(
                            mobile_icon_button(
                                "mobile-nav-forward",
                                Icon::new(Lucide::ChevronRight),
                                px(24.),
                                px(48.),
                            )
                            .disabled(!can_forward)
                            .tooltip(tr("tabs.go_forward"))
                            .accessibility_label(tr("tabs.go_forward"))
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.sidebar_open = false;
                                    this.shell.right_open = false;
                                    this.shell.mobile_sheet = MobileSheet::None;
                                    this.go_forward(window, cx);
                                },
                            )),
                        ),
                    )
                    .child(
                        div().flex_1().flex().justify_center().child(
                            mobile_icon_button(
                                "mobile-nav-search",
                                Icon::new(Lucide::Search),
                                px(24.),
                                px(48.),
                            )
                            .tooltip(Command::GoToDocument.title())
                            .accessibility_label(Command::GoToDocument.title())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.sidebar_open = false;
                                    this.shell.right_open = false;
                                    this.shell.mobile_sheet = MobileSheet::None;
                                    this.run_command(Command::GoToDocument, window, cx);
                                },
                            )),
                        ),
                    )
                    .child(
                        div().flex_1().flex().justify_center().child(
                            mobile_icon_button(
                                "mobile-nav-new",
                                Icon::new(Lucide::Plus),
                                px(24.),
                                px(48.),
                            )
                            .tooltip(tr("tabs.new_tab"))
                            .accessibility_label(tr("tabs.new_tab"))
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.sidebar_open = false;
                                    this.shell.right_open = false;
                                    this.shell.mobile_sheet = MobileSheet::None;
                                    this.new_tab(window, cx);
                                },
                            )),
                        ),
                    )
                    .child(
                        div().flex_1().flex().justify_center().child(
                            Button::new("mobile-nav-tabs")
                                .ghost()
                                .rounded_full()
                                .w(px(48.))
                                .h(px(48.))
                                .p_0()
                                .selected(tabs_active)
                                .aria_expanded(tabs_active)
                                .tooltip(tr("mobile.tabs"))
                                .accessibility_label(tr_with(
                                    "mobile.tabs_count",
                                    &[("count", &tab_count.to_string())],
                                ))
                                .child(
                                    div()
                                        .w(px(24.))
                                        .h(px(24.))
                                        .rounded(px(7.))
                                        .border(px(1.8))
                                        .border_color(tab_badge_color)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(tab_badge_color)
                                        .child(count_text),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sidebar_open = false;
                                    this.shell.right_open = false;
                                    this.shell.mobile_sheet =
                                        if this.shell.mobile_sheet == MobileSheet::Tabs {
                                            MobileSheet::None
                                        } else {
                                            MobileSheet::Tabs
                                        };
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        div().flex_1().flex().justify_center().child(
                            mobile_icon_button(
                                "mobile-nav-ribbon",
                                Icon::new(Lucide::Menu),
                                px(24.),
                                px(48.),
                            )
                            .selected(ribbon_active)
                            .aria_expanded(ribbon_active)
                            .tooltip(tr("shell.ribbon"))
                            .accessibility_label(tr("shell.ribbon"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar_open = false;
                                this.shell.right_open = false;
                                this.shell.mobile_sheet =
                                    if this.shell.mobile_sheet == MobileSheet::Ribbon {
                                        MobileSheet::None
                                    } else {
                                        MobileSheet::Ribbon
                                    };
                                cx.notify();
                            })),
                        ),
                    ),
            )
            .into_any_element()
    }
}
